//! A device that just paired finds the other nodes of the group without a `peers.txt`: three
//! nodes in one process over real iroh endpoints on the loopback interface (no relay).
//!
//! `a` and `c` are a group that knows each other. `b` is enrolled by `a` (the pairing), and all
//! `b` has is the address of `a`, as the grant of a pairing hands it over. Through the hello
//! that follows, `b` learns `c`, `a` learns `b`, and `c` learns that `b` is a member.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use taco_identity::{DeviceId, DeviceKey, GroupState, RecoveryKey};
use taco_net::contract::{Awarded, ContractNet, ContractService, GossipCache, GossipHandle, NODE_ALPN, PeerBook};
use taco_net::{
    Auto, Compressed, GroupLink, Logged, Membership, NetConfig, Node, PeerAddr, Reconnecting, RelayChoice, ServerHandle,
};
use taco_net::{Handler, NetError};
use taco_node::bid::NodeAgent;
use taco_node::caps::{Capabilities, FormFactor, NodeState, PowerProbe};
use taco_node::transport::Transport as _;
use taco_policy::{MachineSettings, PowerState};
use tokio::sync::mpsc;

struct Mains;
impl PowerProbe for Mains {
    fn power(&self) -> PowerState {
        PowerState::Mains
    }
}

type NetOverIroh = ContractNet<Reconnecting<Compressed<Logged<taco_net::IrohTransport<Auto>>>>>;

struct Peer {
    key: DeviceKey,
    node: Node,
    membership: Membership,
    book: PeerBook,
    net: NetOverIroh,
    /// What the node would save to `group.state` when a hello changed the device list.
    saved: Arc<Mutex<Vec<GroupState>>>,
    _awards: mpsc::UnboundedReceiver<Awarded>,
    _server: ServerHandle,
    gossip: Option<GossipHandle>,
}

/// A node of an earlier version: the variant `Hello` (the seventh of the requests) does not exist
/// for it, so the request does not decode and the answer is an error.
struct EarlierNode<H>(H);

impl<H: Handler> Handler for EarlierNode<H> {
    async fn handle(&self, from: DeviceId, request: Vec<u8>) -> Result<Vec<u8>, NetError> {
        if request.first() == Some(&6) {
            return Err(NetError::Frame("node message"));
        }
        self.0.handle(from, request).await
    }
}

fn config() -> NetConfig {
    NetConfig::default().with_relay(RelayChoice::None).with_bind("127.0.0.1:0".parse().unwrap())
}

/// A node with `state` as its device list. `introduces` is false for a node of an earlier version.
async fn peer(name: &'static str, key: DeviceKey, state: GroupState, introduces: bool) -> Peer {
    let membership = Membership::new(state);
    let node = Node::bind(&key, &config()).await.unwrap();
    let settings = MachineSettings::from_toml("").unwrap();
    let mut caps = Capabilities::gather_local(&settings, FormFactor::Desktop, &Mains);
    caps.cores = 4;
    let agent = Arc::new(Mutex::new(NodeAgent::new(NodeState::new(name, caps), settings)));
    let cache = Arc::new(GossipCache::new(Duration::from_secs(2)));
    let (awards_tx, awards) = mpsc::unbounded_channel();
    let (reports_tx, _reports) = mpsc::unbounded_channel();
    let book = PeerBook::default();
    let saved: Arc<Mutex<Vec<GroupState>>> = Arc::default();
    let link = {
        let saved = saved.clone();
        GroupLink::new(membership.clone()).on_change(move |s| saved.lock().unwrap().push(s.clone()))
    };
    let mut service = ContractService::new(agent.clone(), cache.clone(), awards_tx.clone(), reports_tx);
    if introduces {
        service = service.with_introductions(book.clone(), link.clone());
    }
    let server = if introduces {
        node.serve(membership.clone()).service(NODE_ALPN, Compressed(Logged::new("node", service))).spawn()
    } else {
        node.serve(membership.clone()).service(NODE_ALPN, Compressed(Logged::new("node", EarlierNode(service)))).spawn()
    };
    let transport = Reconnecting::new(
        Compressed(Logged::new("node", node.transport(NODE_ALPN, Auto))),
        2,
        Duration::from_millis(20),
    );
    let net = ContractNet::new(key.id(), agent, transport, book.clone(), cache, awards_tx, Duration::from_millis(800));
    if introduces {
        net.introduce_as(node.addr().await, link);
    }
    Peer { key, node, membership, book, net, saved, _awards: awards, _server: server, gossip: None }
}

impl Peer {
    fn start_gossip(&mut self) {
        self.gossip = Some(self.net.spawn_gossip(Duration::from_millis(100)));
    }
}

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !ready() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

struct Group {
    code: RecoveryKey,
    a: Peer,
    b_key: DeviceKey,
    c: Peer,
}

/// `a` and `c` know each other. The state with `b` in it exists only at `a`, as after a pairing.
async fn three(c_is_new: bool) -> (Group, GroupState) {
    let code = RecoveryKey::generate();
    let (a_key, b_key, c_key) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
    let mut before = GroupState::create(&code, &a_key, "a", 1).unwrap();
    before.add_device(&a_key, c_key.id(), "c", 2).unwrap();
    let mut after = before.clone();
    after.add_device(&a_key, b_key.id(), "b", 3).unwrap();
    let mut a = peer("a", a_key, before.clone(), true).await;
    let mut c = peer("c", c_key, before.clone(), c_is_new).await;
    a.book.replace(vec![c.node.addr().await]);
    c.book.replace(vec![a.node.addr().await]);
    a.start_gossip();
    c.start_gossip();
    (Group { code, a, b_key, c }, after)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_joined_node_finds_the_introducer_and_a_third_peer_and_both_find_it() {
    let (g, after) = three(true).await;
    // The pairing: a adds b to its device list. b gets the state and the address of a, nothing else.
    g.a.membership.update(|s| s.merge(&after)).unwrap();
    let mut b = peer("b", DeviceKey::from_secret_bytes(g.b_key.secret_bytes()), after.clone(), true).await;
    let a_addr = g.a.node.addr().await;
    assert!(b.book.learn(a_addr.clone(), false), "the introduction of the grant");
    assert_eq!(b.book.all(), vec![a_addr], "b knows a and nobody else");
    b.start_gossip();

    // b hears a and c, with no peers.txt and no peer list anywhere.
    wait_for("b does not hear both nodes", || b.net.members().len() == 3).await;
    let c_id = g.c.key.id();
    assert!(b.book.get(&c_id).is_some(), "b learned the address of c from a");
    // a learned the address of b from its hello, and gossips to it.
    wait_for("a does not know b", || g.a.book.get(&g.b_key.id()).is_some()).await;
    wait_for("a does not hear b", || g.a.net.members().len() == 3).await;
    // c took in the device list that has b, saved it, and now answers b.
    wait_for("c does not admit b", || g.c.membership.admits(&g.b_key.id())).await;
    wait_for("c did not save the new device list", || {
        g.c.saved.lock().unwrap().iter().any(|s| s.admits(&g.b_key.id()))
    })
    .await;
    wait_for("c does not hear b", || g.c.net.members().len() == 3).await;
    assert!(g.c.book.get(&g.b_key.id()).is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stranger_is_not_made_a_member_by_an_address() {
    let (g, after) = three(true).await;
    g.a.membership.update(|s| s.merge(&after)).unwrap();
    // d never paired: its own group, its own device list. It has the address of a.
    let d_key = DeviceKey::generate();
    let own_group = GroupState::create(&RecoveryKey::generate(), &d_key, "d", 1).unwrap();
    let d = peer("d", d_key, own_group, true).await;
    d.book.learn(g.a.node.addr().await, false);
    d.net.gossip_round().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(d.net.members().len() == 1, "a refuses a device that is not in its list");
    assert!(g.a.book.get(&d.key.id()).is_none());
    assert!(g.c.book.get(&d.key.id()).is_none());
    assert!(!g.a.membership.admits(&d.key.id()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_of_an_earlier_version_still_gossips_with_a_new_one() {
    // c answers every hello with an error, as a node that does not know the request does.
    let (mut g, after) = three(false).await;
    g.a.membership.update(|s| s.merge(&after)).unwrap();
    g.c.membership.update(|s| s.merge(&after)).unwrap();
    let mut b = peer("b", DeviceKey::from_secret_bytes(g.b_key.secret_bytes()), after, true).await;
    b.book.learn(g.c.node.addr().await, false);
    b.book.learn(g.a.node.addr().await, false);
    b.start_gossip();
    wait_for("b does not hear a and c", || b.net.members().len() == 3).await;
    assert!(g.c.book.get(&g.b_key.id()).is_none(), "an earlier node learns nothing from hello");
    g.a.gossip.take();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hello_gives_no_address_for_a_removed_device() {
    let (g, after) = three(true).await;
    g.a.membership.update(|s| s.merge(&after)).unwrap();
    // c is removed at a, which is the only one that knows. b joins and is told about a only.
    g.a.membership.update(|s| s.remove_with_code(&g.code, &[g.c.key.id()], 5)).unwrap();
    let state = g.a.membership.snapshot();
    let mut b = peer("b", DeviceKey::from_secret_bytes(g.b_key.secret_bytes()), state, true).await;
    b.book.learn(g.a.node.addr().await, false);
    b.start_gossip();
    wait_for("b does not hear a", || b.net.members().iter().any(|m| m.id.0 == "a")).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(b.book.get(&g.c.key.id()).is_none(), "a does not name a device the group no longer admits");
    let _ = PeerAddr::new(g.c.key.id());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_renames_itself_is_renamed_on_every_node_without_the_recovery_code() {
    let (a_key, b_key, c_key) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
    let mut state = GroupState::create(&RecoveryKey::generate(), &a_key, "desk-a", 1).unwrap();
    state.add_device(&a_key, b_key.id(), "tablet", 2).unwrap();
    state.add_device(&a_key, c_key.id(), "tablet", 3).unwrap();
    let b_id = b_key.id();
    let c_id = c_key.id();
    let mut a = peer("a", a_key, state.clone(), true).await;
    let mut b = peer("b", b_key, state.clone(), true).await;
    let mut c = peer("c", c_key, state, true).await;
    for (x, others) in [(&a, [&b, &c]), (&b, [&a, &c]), (&c, [&a, &b])] {
        let mut addrs = Vec::new();
        for o in others {
            addrs.push(o.node.addr().await);
        }
        x.book.replace(addrs);
    }
    a.start_gossip();
    b.start_gossip();
    c.start_gossip();
    wait_for("the nodes do not hear each other", || a.net.members().len() == 3 && c.net.members().len() == 3).await;

    // b says its own name; the members stay as the lists and `Add` entries make them.
    let members_before = a.membership.snapshot().members().unwrap().len();
    let b_secret = DeviceKey::from_secret_bytes(b.key.secret_bytes());
    assert!(b.membership.update(|s| s.rename_self(&b_secret, "Fake Tab S9", 100)).unwrap());
    wait_for("a does not show the new name", || {
        a.membership.snapshot().name_of(&b_id).as_deref() == Some("Fake Tab S9")
    })
    .await;
    wait_for("c does not show the new name", || {
        c.membership.snapshot().name_of(&b_id).as_deref() == Some("Fake Tab S9")
    })
    .await;
    let after = a.membership.snapshot();
    assert_eq!((after.epoch(), after.members().unwrap().len()), (1, members_before), "membership stays");
    // The save follows the change of the state, so it is waited for as well.
    wait_for("a did not save the state with the name", || {
        a.saved.lock().unwrap().iter().any(|s| s.name_of(&b_id).as_deref() == Some("Fake Tab S9"))
    })
    .await;
    assert_eq!(c.membership.snapshot().name_of(&c_id).as_deref(), Some("tablet"), "the other tablet keeps its own");

    // c renames itself later: both names are in the group, each from its own device.
    let c_secret = DeviceKey::from_secret_bytes(c.key.secret_bytes());
    assert!(c.membership.update(|s| s.rename_self(&c_secret, "Fake Tab A9", 200)).unwrap());
    wait_for("b does not show c's name", || b.membership.snapshot().name_of(&c_id).as_deref() == Some("Fake Tab A9"))
        .await;
    wait_for("a shows both names", || {
        let s = a.membership.snapshot();
        s.name_of(&c_id).as_deref() == Some("Fake Tab A9") && s.name_of(&b_id).as_deref() == Some("Fake Tab S9")
    })
    .await;
}
