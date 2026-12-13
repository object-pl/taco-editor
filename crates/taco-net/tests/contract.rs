//! Three nodes in one process over real iroh endpoints on the loopback interface (no relay):
//! gossip, Contract Net bidding, the "why here" record and the re-announcement of a task
//! whose node disappeared.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use taco_exec::{Command, Task, WorkKind};
use taco_identity::{DeviceKey, GroupState, RecoveryKey};
use taco_net::contract::{Awarded, ContractNet, ContractService, GossipCache, GossipHandle, NODE_ALPN, PeerBook};
use taco_net::{Auto, Compressed, Logged, Membership, NetConfig, Node, Reconnecting, RelayChoice, ServerHandle};
use taco_node::bid::NodeAgent;
use taco_node::caps::{Capabilities, FormFactor, NodeState, PowerProbe};
use taco_node::sched::{Outcome, Scheduler};
use taco_node::score::BiddingProfile;
use taco_policy::{MachineSettings, NodeId, PowerState, ProjectPolicy};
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
    agent: Arc<Mutex<NodeAgent>>,
    awards: mpsc::UnboundedReceiver<Awarded>,
    net: NetOverIroh,
    server: Option<ServerHandle>,
    gossip: Option<GossipHandle>,
}

impl Peer {
    /// The node leaves the network: it stops answering and closes its endpoint.
    async fn disappear(&mut self) {
        self.gossip.take();
        self.server.take();
        self.node.close().await;
    }
}

fn config() -> NetConfig {
    NetConfig::default().with_relay(RelayChoice::None).with_bind("127.0.0.1:0".parse().unwrap())
}

async fn group(specs: &[(&'static str, &str, bool)]) -> Vec<Peer> {
    let gk = RecoveryKey::generate();
    let keys: Vec<DeviceKey> = specs.iter().map(|_| DeviceKey::generate()).collect();
    let mut state = GroupState::create(&gk, &keys[0], specs[0].0, 1).unwrap();
    for (key, spec) in keys.iter().zip(specs).skip(1) {
        state.add_device(&keys[0], key.id(), spec.0, 2).unwrap();
    }
    let mut peers = Vec::new();
    for (key, (name, settings, warm)) in keys.into_iter().zip(specs) {
        let membership = Membership::new(state.clone());
        let node = Node::bind(&key, &config()).await.unwrap();
        let settings = MachineSettings::from_toml(settings).unwrap();
        let mut caps = Capabilities::gather_local(&settings, FormFactor::Desktop, &Mains);
        caps.cores = 8;
        let mut node_state = NodeState::new(name, caps);
        if *warm {
            node_state.warm_projects.insert("demo".into());
        }
        let agent = Arc::new(Mutex::new(NodeAgent::new(node_state, settings)));
        let cache = Arc::new(GossipCache::new(Duration::from_millis(900)));
        let (awards_tx, awards) = mpsc::unbounded_channel();
        let (reports_tx, _reports) = mpsc::unbounded_channel();
        let service = ContractService::new(agent.clone(), cache.clone(), awards_tx.clone(), reports_tx);
        let server = node.serve(membership).service(NODE_ALPN, Compressed(Logged::new("node", service))).spawn();
        let transport = Reconnecting::new(
            Compressed(Logged::new("node", node.transport(NODE_ALPN, Auto))),
            2,
            Duration::from_millis(20),
        );
        let net = ContractNet::new(
            key.id(),
            agent.clone(),
            transport,
            PeerBook::default(),
            cache,
            awards_tx,
            Duration::from_millis(800),
        );
        peers.push(Peer { key, node, agent, awards, net, server: Some(server), gossip: None });
    }
    // Everybody knows everybody's address, then gossip starts.
    let mut addrs = Vec::new();
    for p in &peers {
        addrs.push(p.node.addr().await);
    }
    for p in &mut peers {
        p.net.set_peers(addrs.clone());
        p.gossip = Some(p.net.spawn_gossip(Duration::from_millis(100)));
    }
    peers
}

async fn wait_members(net: &NetOverIroh, count: usize) {
    use taco_node::transport::Transport;
    let deadline = Instant::now() + Duration::from_secs(10);
    while net.members().len() != count {
        assert!(Instant::now() < deadline, "gossip did not reach {count} members: {}", net.members().len());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until the gossip no longer lists `name` (a count alone can be met by another node
/// dropping out for a moment).
async fn wait_gone(net: &NetOverIroh, name: &str) {
    use taco_node::transport::Transport;
    let deadline = Instant::now() + Duration::from_secs(10);
    while net.members().iter().any(|m| m.id.0 == name) {
        assert!(Instant::now() < deadline, "{name} is still listed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn build_task(id: u64) -> Task {
    Task::new(id, "demo", "abc123", WorkKind::Build, Command::new("cargo", &["build"]))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gossip_bids_and_an_award_over_iroh() {
    // a announces. b has a warm target/. c excludes builds.
    let mut peers = group(&[("a", "", false), ("b", "", true), ("c", "[[exclude]]\nkind = \"build\"\n", false)]).await;
    let a_net = peers[0].net.clone();
    wait_members(&a_net, 3).await;

    let placement = tokio::task::spawn_blocking(move || {
        let mut scheduler = Scheduler::new(a_net, BiddingProfile::standard());
        scheduler.place(&build_task(1), &ProjectPolicy::default(), None)
    })
    .await
    .unwrap();

    assert_eq!(placement.outcome, Outcome::Awarded(NodeId::new("b")), "{}", placement.why.render());
    let why = &placement.why;
    assert_eq!(why.offers.len(), 2, "a and b made offers: {}", why.render());
    assert_eq!(why.filtered.len(), 1);
    assert_eq!(why.filtered[0].0, NodeId::new("c"));
    assert!(why.filtered[0].1.reason.contains("build"), "{:?}", why.filtered[0].1);
    assert!(why.silent.is_empty());

    let got = tokio::time::timeout(Duration::from_secs(5), peers[1].awards.recv()).await.unwrap().unwrap();
    assert_eq!(got.task.id.0, 1);
    assert_eq!(got.from, peers[0].key.id());
    assert_eq!(peers[1].agent.lock().unwrap().state.running, 1);
    assert_eq!(peers[0].agent.lock().unwrap().state.running, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_whose_node_disappears_is_announced_again() {
    let mut peers = group(&[("a", "", false), ("b", "", true), ("c", "", false)]).await;
    let a_net = peers[0].net.clone();
    wait_members(&a_net, 3).await;

    let scheduler = Arc::new(Mutex::new(Scheduler::new(a_net.clone(), BiddingProfile::standard())));
    let s = scheduler.clone();
    let first =
        tokio::task::spawn_blocking(move || s.lock().unwrap().place(&build_task(7), &ProjectPolicy::default(), None))
            .await
            .unwrap();
    assert_eq!(first.outcome, Outcome::Awarded(NodeId::new("b")));

    // b goes away. Its gossip entry expires, and the next reap announces the task again.
    peers[1].disappear().await;
    wait_gone(&a_net, "b").await;
    let s = scheduler.clone();
    let again = tokio::task::spawn_blocking(move || s.lock().unwrap().reap()).await.unwrap();
    assert_eq!(again.len(), 1, "one task was lost");
    let placement = &again[0];
    let winner = match &placement.outcome {
        Outcome::Awarded(n) => n.clone(),
        other => panic!("not placed again: {other:?}\n{}", placement.why.render()),
    };
    assert_ne!(winner, NodeId::new("b"));
    assert!(placement.why.offers.iter().all(|o| o.offer.node != NodeId::new("b")));
    let new_owner = if winner == NodeId::new("a") { 0 } else { 2 };
    if new_owner == 2 {
        let got = tokio::time::timeout(Duration::from_secs(5), peers[2].awards.recv()).await.unwrap().unwrap();
        assert_eq!(got.task.id.0, 7);
    } else {
        let got = tokio::time::timeout(Duration::from_secs(5), peers[0].awards.recv()).await.unwrap().unwrap();
        assert_eq!(got.from, peers[0].key.id(), "the announcer ran it itself");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_outside_the_group_gets_no_bids_and_sends_none() {
    // d is not in the group the three share, so the others refuse it and it hears nothing.
    let peers = group(&[("a", "", false), ("b", "", false)]).await;
    let outsider = group(&[("d", "", false)]).await;
    let d_net = outsider[0].net.clone();
    d_net.set_peers(vec![peers[0].node.addr().await]);
    d_net.gossip_round().await;
    use taco_node::transport::Transport;
    assert_eq!(d_net.members().len(), 1, "only itself");
    let names: Vec<String> = peers[0].net.members().into_iter().map(|s| s.id.0).collect();
    assert!(!names.contains(&"d".to_string()), "the outsider never entered a's list: {names:?}");
}
