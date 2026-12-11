//! Gossip and Contract Net over the network (spec 7): the second implementation of
//! `taco_node::transport::Transport`, next to the in-process hub.
//!
//! One service ([`NODE_ALPN`]) carries these requests between admitted devices:
//!
//! - `Hello`: a node says where it can be reached and what it knows of the group (its signed
//!   device list), and gets the same back: the addresses of the group's nodes it knows and its
//!   own device list. It is how a device that just paired finds the other nodes without a
//!   `peers.txt`, how the node that introduced it learns its address, and how the other nodes
//!   learn that it is a member. The addresses are hints for dialing: a device is dialed by its
//!   id, and who is a member is decided by the signed device list alone. A node of an earlier
//!   version answers `Hello` with an error and is gossiped to as before.
//!
//! - `Gossip`: a node sends its own state (capabilities, load, warm caches) and gets the
//!   other's back. Every node polls its peers (the pace is in [`crate::presence`]: fast while
//!   something happens, one round in minutes while idle, none in the background), so the list of
//!   members is the set of peers that are online or asleep. A node that stops answering is
//!   dialed again after a growing wait and drops out of the list after three failed dials, and
//!   `Scheduler::reap` announces its tasks again.
//! - `Announce`: step 1 of Contract Net. The answer is the node's offer or the reason it
//!   dropped out in the filter phase.
//! - `Award`: the task goes to the node that won.
//! - `Output`: while the task runs, the node sends the announcer the terminal bytes as they
//!   come, numbered, in order (each call waits for its answer, so a slow link batches chunks
//!   instead of reordering them). The bytes are raw, escape sequences included.
//! - `Cancel`: the announcer asks the node to interrupt a task (Ctrl+C).
//! - `Done`: the node that ran the task tells the announcer how it ended.
//!
//! `taco_node`'s transport trait is synchronous (the scheduler is plain code). The adapter
//! therefore blocks on the async calls with a runtime handle, so the scheduler has to run on
//! a thread that is not a runtime worker (`spawn_blocking`).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use taco_exec::{Task, TaskId, WorkKind};
use taco_identity::{DeviceId, GroupState};
use taco_node::bid::{Announcement, Bid, NodeAgent};
use taco_node::caps::NodeState;
use taco_node::transport::{Transport as NodeTransport, TransportError};
use taco_policy::NodeId;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

use crate::access::Membership;
use crate::error::{NetError, Result};
use crate::peers::PeerAddr;
use crate::presence::{Away, BOOST, CONNECTED_FOR, Health, OFFLINE_AFTER, Pace, Presence, judge};
use crate::transport::{Handler, Transport};

/// The ALPN of this service.
pub const NODE_ALPN: &[u8] = b"taco/node/1";

/// How much of the end of a task's output travels back with its report.
pub const TAIL_BYTES: usize = 4096;

#[derive(Debug, Serialize, Deserialize)]
enum Request {
    Gossip(NodeState),
    Announce(Box<Announcement>),
    Award(Task),
    Done(TaskReport),
    Output(TaskOutput),
    Cancel(TaskId),
    /// Added after the others: the variant numbers of the earlier requests do not change.
    Hello(Hello),
}

#[derive(Debug, Serialize, Deserialize)]
enum Response {
    State(NodeState),
    Bid(NodeId, Bid),
    Accepted,
    Ack,
    Peers(Peers),
}

/// A node introducing itself.
#[derive(Debug, Serialize, Deserialize)]
struct Hello {
    /// Where the sender can be reached. Only taken when it names the device the connection is from.
    addr: PeerAddr,
    /// The sender's `GroupState`, or nothing.
    state: Vec<u8>,
}

/// The answer to a [`Hello`].
#[derive(Debug, Default, Serialize, Deserialize)]
struct Peers {
    peers: Vec<PeerAddr>,
    state: Vec<u8>,
}

/// How many addresses a `Hello` answer carries.
const MAX_PEERS: usize = 64;
/// How long a node waits before it says hello to the same peer again with an unchanged device list.
const REGREET: Duration = Duration::from_secs(300);
/// How many times a gossip call sends its state again because the state changed meanwhile.
const MAX_STATE_RESENDS: usize = 3;

type ChangeHook = Arc<dyn Fn(&GroupState) + Send + Sync>;

/// The group as the networking code sees it: the device list a node checks and merges into,
/// and what to do when a merge brought something new (the node saves it).
#[derive(Clone)]
pub struct GroupLink {
    membership: Membership,
    on_change: Option<ChangeHook>,
}

impl GroupLink {
    pub fn new(membership: Membership) -> Self {
        Self { membership, on_change: None }
    }

    /// Called with the merged state after a state from another device added something (a device,
    /// a revocation). The node saves it to `group.state` there.
    pub fn on_change(mut self, hook: impl Fn(&GroupState) + Send + Sync + 'static) -> Self {
        self.on_change = Some(Arc::new(hook));
        self
    }

    fn admits(&self, device: &DeviceId) -> bool {
        self.membership.admits(device)
    }

    fn state_bytes(&self) -> Vec<u8> {
        self.membership.snapshot().to_bytes().unwrap_or_default()
    }

    /// Merges a received `GroupState`. What does not verify, is of another group or is empty
    /// changes nothing.
    fn take(&self, bytes: &[u8]) {
        let Ok(theirs) = GroupState::from_bytes(bytes) else { return };
        let before = self.state_bytes();
        if self.membership.merge(&theirs).is_err() {
            return;
        }
        let after = self.membership.snapshot();
        if after.to_bytes().unwrap_or_default() != before
            && let Some(hook) = &self.on_change
        {
            hook(&after);
        }
    }
}

fn fingerprint(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn reachable(addr: &PeerAddr) -> bool {
    addr.relay.is_some() || !addr.direct.is_empty()
}

/// How a task ended, as the node that ran it reports to the announcer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskReport {
    pub task: TaskId,
    pub node: NodeId,
    pub kind: WorkKind,
    pub elapsed_ms: u64,
    pub exit_code: i32,
    /// The end of the terminal output, lossy UTF-8, at most [`TAIL_BYTES`]. The whole output
    /// arrives as [`TaskOutput`] chunks; the tail is what a client that missed them still has.
    pub tail: String,
    /// The task was interrupted at the announcer's request.
    pub cancelled: bool,
    /// The node had a warm worktree (a `target/` from an earlier run) for the project.
    pub warm: bool,
    /// Cores of the node, to normalise the elapsed time into the history of the project.
    pub cores: u32,
}

/// A chunk of the terminal output of a running task, in the order the program wrote it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskOutput {
    pub task: TaskId,
    pub node: NodeId,
    /// 0, 1, 2, ... per task; a gap means a chunk was lost.
    pub seq: u64,
    pub bytes: Vec<u8>,
}

/// A task that was awarded to this node and the device that awarded it.
#[derive(Clone, Debug)]
pub struct Awarded {
    pub task: Task,
    pub from: DeviceId,
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    postcard::to_stdvec(value).map_err(|_| NetError::Frame("node message does not encode"))
}

fn decode<T: for<'a> Deserialize<'a>>(bytes: &[u8]) -> Result<T> {
    postcard::from_bytes(bytes).map_err(|_| NetError::Frame("node message"))
}

struct Entry {
    device: DeviceId,
    state: NodeState,
    seen: Instant,
    /// The dials to the device failed in a row; cleared by the next word from it.
    down: bool,
}

/// A device that answered gossip: what it said last and how long ago.
#[derive(Clone, Debug)]
pub struct Heard {
    pub device: DeviceId,
    pub state: NodeState,
    pub age: Duration,
    /// Online or asleep: work can be sent there.
    pub online: bool,
    pub presence: Presence,
    /// The device said it went to the background (and closed its network): idle, and a failed dial
    /// to it is no failure.
    pub away: bool,
}

/// What this node has heard by gossip. A device is online while it was heard from within
/// `connected_for` (the connection can still be open), idle until `offline_after` (asleep,
/// dialed on demand), and offline after that or when the dials to it failed in a row.
pub struct GossipCache {
    connected_for: Duration,
    offline_after: Duration,
    entries: Mutex<BTreeMap<DeviceId, Entry>>,
    /// The device that answered the last bid of a node name: two devices may share a name, and an award
    /// must go to the one that bid.
    bidders: Mutex<HashMap<NodeId, DeviceId>>,
    /// The devices that closed a connection with the reason `background`.
    away: Arc<Away>,
}

impl GossipCache {
    /// A cache without an idle state: a device is online for `ttl` after it was heard from, then offline.
    pub fn new(ttl: Duration) -> Self {
        Self::with_windows(ttl, ttl)
    }

    /// The cache of a node whose connections sleep: [`CONNECTED_FOR`] and [`OFFLINE_AFTER`].
    pub fn for_sleeping_connections() -> Self {
        Self::with_windows(CONNECTED_FOR, OFFLINE_AFTER)
    }

    pub fn with_windows(connected_for: Duration, offline_after: Duration) -> Self {
        Self {
            connected_for,
            offline_after,
            entries: Mutex::new(BTreeMap::new()),
            bidders: Mutex::default(),
            away: Away::new(),
        }
    }

    /// Takes the devices that closed a connection with the reason `background` from `away` (the one
    /// of the node's endpoint, `taco_net::Node::away`).
    pub fn with_away(mut self, away: Arc<Away>) -> Self {
        self.away = away;
        self
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<DeviceId, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the device went to the background: it closed a connection saying so after it was last heard
    /// from, or its last state said `background` and the dials to it fail now. Not for longer than
    /// the offline window.
    fn is_away(&self, e: &Entry) -> bool {
        e.seen.elapsed() <= self.offline_after
            && (self.away.since(&e.device, e.seen) || (e.down && e.state.caps.background()))
    }

    fn presence_of(&self, e: &Entry) -> Presence {
        if self.is_away(e) {
            return Presence::Idle;
        }
        judge(e.seen.elapsed(), e.down, self.connected_for, self.offline_after)
    }

    pub fn record(&self, device: DeviceId, state: NodeState) {
        let mut entries = self.lock();
        // One entry for each device, keyed by its id (the public key): the name is only what is shown, so a
        // rename replaces the old name and two devices with one name keep an entry each.
        entries.insert(device, Entry { device, state, seen: Instant::now(), down: false });
    }

    /// Any message from a device is a sign of life, even one that carries no state.
    pub fn touch(&self, device: DeviceId) {
        if let Some(e) = self.lock().get_mut(&device) {
            e.seen = Instant::now();
            e.down = false;
        }
    }

    /// Forgets a device (it was removed from the group): its last state no longer counts for a
    /// placement, and the panel does not list it from gossip.
    pub fn forget(&self, device: &DeviceId) {
        self.lock().remove(device);
        self.bidders.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, d| d != device);
    }

    /// The dials to a device failed in a row: it is offline until it is heard from again.
    pub fn mark_down(&self, device: DeviceId) {
        if let Some(e) = self.lock().get_mut(&device) {
            e.down = true;
        }
    }

    /// How long ago the device was last heard from, if it ever was.
    pub fn age_of(&self, device: &DeviceId) -> Option<Duration> {
        self.lock().get(device).map(|e| e.seen.elapsed())
    }

    /// Remembers which device answers to a name (a bid names its sender).
    fn learn_name(&self, device: DeviceId, node: &NodeId) {
        self.bidders.lock().unwrap_or_else(|e| e.into_inner()).insert(node.clone(), device);
    }

    /// The states of the devices that are online or asleep.
    pub fn members(&self) -> Vec<NodeState> {
        self.lock().values().filter(|e| self.presence_of(e).reachable()).map(|e| e.state.clone()).collect()
    }

    /// Every device that ever answered, with its last state and how long ago, so that a device that
    /// went quiet is still listed (as idle or offline) with what it last said.
    pub fn entries(&self) -> Vec<Heard> {
        self.lock()
            .values()
            .map(|e| {
                let presence = self.presence_of(e);
                Heard {
                    device: e.device,
                    state: e.state.clone(),
                    age: e.seen.elapsed(),
                    online: presence.reachable(),
                    presence,
                    away: self.is_away(e),
                }
            })
            .collect()
    }

    /// How the device is shown now, `None` when it never answered.
    pub fn presence_of_device(&self, device: &DeviceId) -> Option<Presence> {
        self.lock().get(device).map(|e| self.presence_of(e))
    }

    /// The device behind a node name: the one that last bid under it, else a reachable device announcing
    /// the name. Two devices that share a name are told apart by the bid.
    pub fn device_of(&self, node: &NodeId) -> Option<DeviceId> {
        let entries = self.lock();
        let reachable = |e: &Entry| self.presence_of(e).reachable();
        let bidder = self.bidders.lock().unwrap_or_else(|e| e.into_inner()).get(node).copied();
        if let Some(e) = bidder.and_then(|d| entries.get(&d)).filter(|e| &e.state.id == node && reachable(e)) {
            return Some(e.device);
        }
        entries.values().find(|e| &e.state.id == node && reachable(e)).map(|e| e.device)
    }
}

/// The devices this node calls. Addresses come from the peer list or a file; this node's own
/// device may be listed and is skipped. Addresses learned from a `Hello` or from the pairing
/// (`peers.known`) are kept apart: they fill in devices that the list and the file do not have,
/// and `replace` does not drop them.
#[derive(Clone, Default)]
pub struct PeerBook(Arc<RwLock<Book>>);

#[derive(Default)]
struct Book {
    set: Vec<PeerAddr>,
    learned: Vec<Learned>,
}

struct Learned {
    addr: PeerAddr,
    /// The device said it itself (a `Hello` over its own connection), not somebody else.
    direct: bool,
}

impl PeerBook {
    pub fn new(peers: Vec<PeerAddr>) -> Self {
        Self(Arc::new(RwLock::new(Book { set: peers, learned: Vec::new() })))
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Book> {
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Replaces the addresses of the peer list and the file; learned ones stay.
    pub fn replace(&self, peers: Vec<PeerAddr>) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).set = peers;
    }

    /// Remembers an address that was learned. One that the device gave itself replaces any other;
    /// one that came from somebody else only replaces another of that kind. Returns whether the
    /// book changed. An address without a relay or a direct address is not kept.
    pub fn learn(&self, addr: PeerAddr, direct: bool) -> bool {
        if !reachable(&addr) {
            return false;
        }
        let mut book = self.0.write().unwrap_or_else(|e| e.into_inner());
        match book.learned.iter_mut().find(|l| l.addr.device == addr.device) {
            Some(known) if known.direct && !direct => false,
            Some(known) => {
                // An address that came without a relay does not make the device forget its relay.
                let mut addr = addr;
                addr.keep_relay_of(&known.addr);
                if known.addr == addr && known.direct == direct {
                    return false;
                }
                *known = Learned { addr, direct };
                true
            }
            None => {
                book.learned.push(Learned { addr, direct });
                true
            }
        }
    }

    /// The configured addresses, then the learned ones of devices that are not configured.
    pub fn all(&self) -> Vec<PeerAddr> {
        let book = self.read();
        let mut out = book.set.clone();
        // A configured address with no relay (a `peers.txt` line with an IP) takes the relay that was
        // learned for the device, so the relay is the way in when the IP is stale or blocked.
        for configured in &mut out {
            if configured.relay.is_none()
                && let Some(learned) = book.learned.iter().find(|l| l.addr.device == configured.device)
            {
                configured.keep_relay_of(&learned.addr);
            }
        }
        out.extend(
            book.learned.iter().filter(|l| !book.set.iter().any(|s| s.device == l.addr.device)).map(|l| l.addr.clone()),
        );
        out
    }

    pub fn get(&self, device: &DeviceId) -> Option<PeerAddr> {
        self.all().into_iter().find(|p| &p.device == device)
    }
}

/// The serving side: answers gossip, bids, takes awards and reports.
pub struct ContractService {
    agent: Arc<Mutex<NodeAgent>>,
    cache: Arc<GossipCache>,
    awards: mpsc::UnboundedSender<Awarded>,
    reports: mpsc::UnboundedSender<TaskReport>,
    outputs: Option<mpsc::UnboundedSender<TaskOutput>>,
    cancels: Option<mpsc::UnboundedSender<TaskId>>,
    introductions: Option<(PeerBook, GroupLink)>,
    pace: Option<Arc<Pace>>,
}

impl ContractService {
    pub fn new(
        agent: Arc<Mutex<NodeAgent>>,
        cache: Arc<GossipCache>,
        awards: mpsc::UnboundedSender<Awarded>,
        reports: mpsc::UnboundedSender<TaskReport>,
    ) -> Self {
        Self { agent, cache, awards, reports, outputs: None, cancels: None, introductions: None, pace: None }
    }

    /// Where output chunks of tasks this node announced go. Without it they are dropped.
    pub fn with_outputs(mut self, outputs: mpsc::UnboundedSender<TaskOutput>) -> Self {
        self.outputs = Some(outputs);
        self
    }

    /// Where requests to cancel a task running on this node go.
    pub fn with_cancels(mut self, cancels: mpsc::UnboundedSender<TaskId>) -> Self {
        self.cancels = Some(cancels);
        self
    }

    /// The pace of this node: a request that is not gossip keeps it at its active rate for a while.
    pub fn with_pace(mut self, pace: Arc<Pace>) -> Self {
        self.pace = Some(pace);
        self
    }

    /// Lets this node answer a `Hello`: it learns the sender's address into `peers`, takes in the
    /// sender's device list through `group`, and answers with the peers it knows and its own list.
    /// Without it a `Hello` is answered with nothing.
    pub fn with_introductions(mut self, peers: PeerBook, group: GroupLink) -> Self {
        self.introductions = Some((peers, group));
        self
    }
}

/// A request that is somebody doing something, as opposed to gossip and hello.
fn is_work(request: &Request) -> bool {
    !matches!(request, Request::Gossip(_) | Request::Hello(_))
}

fn lock_agent(agent: &Mutex<NodeAgent>) -> MutexGuard<'_, NodeAgent> {
    agent.lock().unwrap_or_else(|e| e.into_inner())
}

impl Handler for ContractService {
    async fn handle(&self, from: DeviceId, request: Vec<u8>) -> Result<Vec<u8>> {
        let request = decode::<Request>(&request)?;
        // Whatever the message is, the device that sent it is there.
        self.cache.touch(from);
        if let (Some(pace), true) = (&self.pace, is_work(&request)) {
            pace.boost(BOOST);
        }
        let response = match request {
            Request::Gossip(state) => {
                self.cache.record(from, state);
                Response::State(lock_agent(&self.agent).state.clone())
            }
            Request::Announce(ann) => {
                let agent = lock_agent(&self.agent);
                Response::Bid(agent.id().clone(), agent.bid(&ann))
            }
            Request::Award(task) => {
                lock_agent(&self.agent).begin(&task);
                let _ = self.awards.send(Awarded { task, from });
                Response::Accepted
            }
            Request::Done(report) => {
                let _ = self.reports.send(report);
                Response::Ack
            }
            Request::Output(chunk) => {
                if let Some(outputs) = &self.outputs {
                    let _ = outputs.send(chunk);
                }
                Response::Ack
            }
            Request::Cancel(task) => {
                if let Some(cancels) = &self.cancels {
                    let _ = cancels.send(task);
                }
                Response::Ack
            }
            Request::Hello(hello) => match &self.introductions {
                None => Response::Peers(Peers::default()),
                Some((book, group)) => {
                    group.take(&hello.state);
                    // The connection says who `from` is; an address for another device is not taken.
                    if hello.addr.device == from && group.admits(&from) {
                        book.learn(hello.addr, true);
                    }
                    let peers = book
                        .all()
                        .into_iter()
                        .filter(|p| p.device != from && reachable(p) && group.admits(&p.device))
                        .take(MAX_PEERS)
                        .collect();
                    Response::Peers(Peers { peers, state: group.state_bytes() })
                }
            },
        };
        encode(&response)
    }
}

struct Inner<T> {
    me: DeviceId,
    agent: Arc<Mutex<NodeAgent>>,
    transport: T,
    peers: PeerBook,
    cache: Arc<GossipCache>,
    awards: mpsc::UnboundedSender<Awarded>,
    handle: Handle,
    call_timeout: Duration,
    introducer: RwLock<Option<Introducer>>,
    greeted: Mutex<HashMap<DeviceId, (Instant, u64)>>,
    pace: Arc<Pace>,
    health: Mutex<HashMap<DeviceId, Health>>,
}

/// What a node needs to say hello: where it can be reached and the group it keeps.
#[derive(Clone)]
struct Introducer {
    own: Arc<dyn Fn() -> PeerAddr + Send + Sync>,
    group: GroupLink,
}

/// The calling side, and the `Transport` the scheduler talks through. Cloning gives another
/// handle to the same node.
pub struct ContractNet<T> {
    inner: Arc<Inner<T>>,
}

impl<T> Clone for ContractNet<T> {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone() }
    }
}

impl<T: Transport + 'static> ContractNet<T> {
    /// `transport` is the calling transport for [`NODE_ALPN`], with whatever layers the node
    /// wants. Awards for this node itself go to `awards`, as the ones that arrive by network.
    /// Call from inside the runtime that `handle` belongs to.
    pub fn new(
        me: DeviceId,
        agent: Arc<Mutex<NodeAgent>>,
        transport: T,
        peers: PeerBook,
        cache: Arc<GossipCache>,
        awards: mpsc::UnboundedSender<Awarded>,
        call_timeout: Duration,
    ) -> Self {
        let inner = Inner {
            me,
            agent,
            transport,
            peers,
            cache,
            awards,
            handle: Handle::current(),
            call_timeout,
            introducer: RwLock::new(None),
            greeted: Mutex::new(HashMap::new()),
            pace: Arc::new(Pace::new(Duration::from_secs(2))),
            health: Mutex::new(HashMap::new()),
        };
        Self { inner: Arc::new(inner) }
    }

    /// Uses `pace` (shared with the serving side and the app lifecycle) instead of the default.
    /// Call before the net is cloned.
    pub fn with_pace(mut self, pace: Arc<Pace>) -> Self {
        Arc::get_mut(&mut self.inner).expect("with_pace is called before the net is cloned").pace = pace;
        self
    }

    /// The pace of the gossip: boost it for a real action, tell it about the foreground of the app.
    pub fn pace(&self) -> Arc<Pace> {
        self.inner.pace.clone()
    }

    /// Closes the connections that carry nothing now (the app went to the background). Real
    /// traffic dials them again.
    pub fn sleep(&self) {
        self.inner.transport.sleep();
    }

    /// How many peers this node has an address for (itself not counted).
    pub fn peer_count(&self) -> usize {
        self.others().len()
    }

    /// The peers this node talks to: every address it has, but its own, and, once it knows the
    /// group ([`introduce_as`](Self::introduce_as)), only the devices the group admits now. A device
    /// removed from the group gets no gossip, no hello and no announcement of a task, even while
    /// `peers.txt` or the peer list on the remote still name it.
    fn others(&self) -> Vec<PeerAddr> {
        let group = self.inner.introducer.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(|i| i.group.clone());
        self.inner
            .peers
            .all()
            .into_iter()
            .filter(|p| p.device != self.inner.me && group.as_ref().is_none_or(|g| g.admits(&p.device)))
            .collect()
    }

    /// Makes this node say hello to its peers (see the module comment): `own` is the address it
    /// gives, `group` the device list it sends, merges what comes back into and checks the
    /// addresses it learns against. Without it the node only gossips.
    pub fn introduce_as(&self, own: PeerAddr, group: GroupLink) {
        self.introduce_with(move || own.clone(), group);
    }

    /// Like [`introduce_as`](Self::introduce_as), with the address asked for at every hello: the
    /// relay of the node and its IP addresses are known a while after the start and change with
    /// the network, and a hello that carries a stale address leaves the others without the relay.
    /// A changed address is said again at the next round, not after the usual wait.
    pub fn introduce_with(&self, own: impl Fn() -> PeerAddr + Send + Sync + 'static, group: GroupLink) {
        *self.inner.introducer.write().unwrap_or_else(|e| e.into_inner()) =
            Some(Introducer { own: Arc::new(own), group });
    }

    /// Says hello to `peer` unless it was said recently with the same device list. What comes
    /// back is learned: the peer's device list, and the addresses of the group's nodes it knows.
    /// An error that is not the peer's answer is tried again in the next round.
    async fn greet(&self, peer: &PeerAddr) -> Result<()> {
        let Some(intro) = self.inner.introducer.read().unwrap_or_else(|e| e.into_inner()).clone() else {
            return Ok(());
        };
        let state = intro.group.state_bytes();
        let own = (intro.own)();
        let stamp = fingerprint(&state) ^ fingerprint(&own.to_hints().join("\n").into_bytes());
        let fresh = |greeted: &HashMap<DeviceId, (Instant, u64)>| {
            greeted.get(&peer.device).is_some_and(|(at, seen)| *seen == stamp && at.elapsed() < REGREET)
        };
        if fresh(&self.inner.greeted.lock().unwrap_or_else(|e| e.into_inner())) {
            return Ok(());
        }
        let hello = Request::Hello(Hello { addr: own, state });
        let outcome = match self.call(peer, &hello).await {
            Ok(Response::Peers(theirs)) => {
                intro.group.take(&theirs.state);
                for addr in theirs.peers.into_iter().take(MAX_PEERS) {
                    if addr.device != self.inner.me && intro.group.admits(&addr.device) {
                        let direct = addr.device == peer.device;
                        if self.inner.peers.learn(addr, direct) {
                            tracing::debug!(via = %peer.device.short(), "learned the address of a peer");
                        }
                    }
                }
                Ok(())
            }
            Ok(_) => Ok(()),
            // The peer answered with an error: it is a node of an earlier version, it does not know hello.
            Err(NetError::Remote(_)) => Ok(()),
            Err(e) => {
                tracing::debug!(peer = %peer.device.short(), error = %e, "hello failed");
                Err(e)
            }
        };
        if outcome.is_ok() {
            // The stamp of what was sent, not of the list now: the list may have changed while the
            // call was on its way, and then the next round sends the newer one.
            self.inner.greeted.lock().unwrap_or_else(|e| e.into_inner()).insert(peer.device, (Instant::now(), stamp));
        }
        outcome
    }

    /// Replaces the addresses this node calls.
    pub fn set_peers(&self, peers: Vec<PeerAddr>) {
        self.inner.peers.replace(peers);
    }

    async fn call(&self, peer: &PeerAddr, request: &Request) -> Result<Response> {
        // Nothing goes to a device that was removed from the group: not a task, not its output.
        let removed = self
            .inner
            .introducer
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|i| !i.group.admits(&peer.device));
        if removed {
            return Err(NetError::NotMember(peer.device.short()));
        }
        if is_work(request) {
            self.inner.pace.boost(BOOST);
        }
        let bytes = encode(request)?;
        let answer = tokio::time::timeout(self.inner.call_timeout, self.inner.transport.call(peer, bytes))
            .await
            .map_err(|_| NetError::Io(format!("no answer from {} in time", peer.device.short())))??;
        // An answer is a sign of life, as a request from the peer is (see `ContractService::handle`).
        self.inner.cache.touch(peer.device);
        decode(&answer)
    }

    /// One dial to `peer`: hello when due, then this node's state, and the state that comes back
    /// is recorded.
    ///
    /// The state is read when it is sent, not when the round started: the hello and the wait for the
    /// connection can take long, and a state read before them would reach the peer after a newer one
    /// that [`announce_state`](Self::announce_state) sent meanwhile, and replace it. If the state
    /// changed while the call was on its way, it is sent again, so that the last state the peer
    /// receives from this call is the newest.
    async fn gossip_once(&self, peer: &PeerAddr) -> Result<()> {
        // A peer that cannot be reached for hello is not gossiped to this round either.
        self.greet(peer).await?;
        for _ in 0..MAX_STATE_RESENDS {
            let state = lock_agent(&self.inner.agent).state.clone();
            match self.call(peer, &Request::Gossip(state.clone())).await? {
                Response::State(theirs) => self.inner.cache.record(peer.device, theirs),
                _ => tracing::debug!(peer = %peer.device.short(), "unexpected answer to gossip"),
            }
            if lock_agent(&self.inner.agent).state == state {
                break;
            }
        }
        Ok(())
    }

    fn health<R>(&self, device: DeviceId, f: impl FnOnce(&mut Health) -> R) -> R {
        f(self.inner.health.lock().unwrap_or_else(|e| e.into_inner()).entry(device).or_default())
    }

    /// Why the last dial to `device` failed, until one succeeds. One line: "cannot connect to 1a2b3c4d: timed out".
    pub fn last_failure(&self, device: &DeviceId) -> Option<String> {
        self.inner.health.lock().unwrap_or_else(|e| e.into_inner()).get(device).and_then(|h| h.last_error.clone())
    }

    /// Tells the peers this node has a connection to (heard from within [`CONNECTED_FOR`], not
    /// down) its state now, once: the app went to the background or came back, the owner paused
    /// or resumed the node. It is one small request each and wakes no sleeping connection; the
    /// others learn the change within seconds instead of at the next idle round. With
    /// `sleep_after` the connections that carry nothing are closed when the last peer has been told.
    pub fn announce_state(&self, sleep_after: bool) -> JoinHandle<()> {
        let this = self.clone();
        self.inner.handle.spawn(async move {
            this.push_state().await;
            if sleep_after {
                this.sleep();
            }
        })
    }

    /// The calls of [`announce_state`](Self::announce_state); returns how many peers were told.
    async fn push_state(&self) -> usize {
        let state = lock_agent(&self.inner.agent).state.clone();
        let mut calls = JoinSet::new();
        for peer in self.others() {
            if self.inner.cache.presence_of_device(&peer.device) != Some(Presence::Online) {
                continue;
            }
            let this = self.clone();
            let request = Request::Gossip(state.clone());
            calls.spawn(async move {
                let answer = this.call(&peer, &request).await;
                (peer, answer)
            });
        }
        let mut told = 0;
        while let Some(Ok((peer, answer))) = calls.join_next().await {
            match answer {
                Ok(Response::State(theirs)) => {
                    self.inner.cache.record(peer.device, theirs);
                    told += 1;
                }
                Ok(_) => told += 1,
                // Not worth a retry: the next round of the gossip finds out.
                Err(e) => tracing::debug!(peer = %peer.device.short(), error = %e, "state update failed"),
            }
        }
        told
    }

    /// A failed dial: the peer is tried again after a growing wait, and counts as down after
    /// [`crate::presence::DOWN_AFTER`] of them in a row. Returns whether it is down now.
    fn dial_failed(&self, device: DeviceId, error: &NetError) -> bool {
        tracing::debug!(peer = %device.short(), %error, "gossip failed");
        let down = self.health(device, |h| {
            h.last_error = Some(error.to_string());
            h.failed(Instant::now())
        });
        if down {
            self.inner.cache.mark_down(device);
        }
        down
    }

    /// One round of gossip, now, to every peer, and all of them are waited for: sends this
    /// node's state and records the states that come back. Peers that do not answer are not
    /// refreshed.
    pub async fn gossip_round(&self) {
        let mut calls = JoinSet::new();
        for peer in self.others() {
            let this = self.clone();
            calls.spawn(async move {
                let outcome = this.gossip_once(&peer).await;
                (peer, outcome)
            });
        }
        while let Some(Ok((peer, outcome))) = calls.join_next().await {
            match outcome {
                Ok(()) => self.health(peer.device, Health::succeeded),
                Err(e) => {
                    self.dial_failed(peer.device, &e);
                }
            }
        }
    }

    /// One tick of the gossip loop: every peer that is due gets a dial of its own, which is not
    /// waited for. A peer that does not answer therefore delays nobody, and one that failed
    /// is not due again until its wait is over.
    fn gossip_tick(&self) {
        let now = Instant::now();
        for peer in self.others() {
            // A word from the peer (it dialed this node) is as good as an answer.
            let heard = self.inner.cache.age_of(&peer.device);
            let due = self.health(peer.device, |h| {
                if h.failures > 0 && !h.inflight && heard.zip(h.failed_at).is_some_and(|(age, at)| age < at.elapsed()) {
                    h.succeeded();
                }
                let due = h.due(now);
                if due {
                    h.inflight = true;
                }
                due
            });
            if !due {
                continue;
            }
            let this = self.clone();
            self.inner.handle.spawn(async move { this.gossip_until_settled(peer).await });
        }
    }

    /// Dials a peer; when that fails, again after the backoff, until it answers or counts as down.
    /// Later dials of a down peer come from the ticks of the gossip loop, further and further apart.
    async fn gossip_until_settled(&self, peer: PeerAddr) {
        loop {
            match self.gossip_once(&peer).await {
                Ok(()) => {
                    self.health(peer.device, Health::succeeded);
                    return;
                }
                Err(e) => {
                    if self.dial_failed(peer.device, &e) {
                        return;
                    }
                    let wait = crate::presence::backoff(self.health(peer.device, |h| h.failures));
                    self.health(peer.device, |h| h.inflight = true);
                    tokio::time::sleep(wait).await;
                }
            }
        }
    }

    /// Gossips every `interval` until the handle is dropped, in every round to every peer that
    /// is not waiting out a failure. For a node that follows what is going on (idle, active, in
    /// the background) use [`spawn_paced_gossip`](Self::spawn_paced_gossip).
    pub fn spawn_gossip(&self, interval: Duration) -> GossipHandle {
        self.inner.pace.fix(interval);
        self.spawn_paced_gossip()
    }

    /// Gossips at the rate of [`pace`](Self::pace) until the handle is dropped.
    pub fn spawn_paced_gossip(&self) -> GossipHandle {
        let this = self.clone();
        GossipHandle(tokio::spawn(async move {
            loop {
                this.gossip_tick();
                this.inner.pace.tick().await;
            }
        }))
    }

    async fn announce_async(&self, ann: &Announcement) -> Vec<(NodeId, Bid)> {
        let mut out = {
            let agent = lock_agent(&self.inner.agent);
            vec![(agent.id().clone(), agent.bid(ann))]
        };
        let mut calls = JoinSet::new();
        for peer in self.others() {
            let this = self.clone();
            let request = Request::Announce(Box::new(ann.clone()));
            calls.spawn(async move {
                let answer = this.call(&peer, &request).await;
                (peer, answer)
            });
        }
        while let Some(Ok((peer, answer))) = calls.join_next().await {
            match answer {
                Ok(Response::Bid(node, bid)) => {
                    self.inner.cache.learn_name(peer.device, &node);
                    out.push((node, bid));
                }
                Ok(_) => tracing::debug!(peer = %peer.device.short(), "unexpected answer to an announcement"),
                // No answer is no offer. The "why here" record lists the node as silent.
                Err(e) => tracing::debug!(peer = %peer.device.short(), error = %e, "no bid"),
            }
        }
        out
    }

    async fn award_async(&self, node: &NodeId, task: &Task) -> std::result::Result<(), TransportError> {
        let unreachable = || TransportError::Unreachable(node.clone());
        if lock_agent(&self.inner.agent).id() == node {
            lock_agent(&self.inner.agent).begin(task);
            self.inner.awards.send(Awarded { task: task.clone(), from: self.inner.me }).map_err(|_| unreachable())?;
            return Ok(());
        }
        let device = self.inner.cache.device_of(node).ok_or_else(unreachable)?;
        let peer = self.inner.peers.get(&device).ok_or_else(unreachable)?;
        match self.call(&peer, &Request::Award(task.clone())).await {
            Ok(Response::Accepted) => Ok(()),
            _ => Err(unreachable()),
        }
    }

    /// Tells the device that awarded a task how it ended.
    pub async fn report(&self, to: &DeviceId, report: TaskReport) -> Result<()> {
        let peer = self.inner.peers.get(to).ok_or_else(|| NetError::NoPath(to.short()))?;
        match self.call(&peer, &Request::Done(report)).await? {
            Response::Ack => Ok(()),
            _ => Err(NetError::Frame("unexpected answer to a report")),
        }
    }

    /// Sends the device that awarded a task a chunk of its output.
    pub async fn output(&self, to: &DeviceId, chunk: TaskOutput) -> Result<()> {
        let peer = self.inner.peers.get(to).ok_or_else(|| NetError::NoPath(to.short()))?;
        match self.call(&peer, &Request::Output(chunk)).await? {
            Response::Ack => Ok(()),
            _ => Err(NetError::Frame("unexpected answer to output")),
        }
    }

    /// Asks the node that runs `task` to interrupt it (Ctrl+C, then a kill if it lingers).
    pub async fn cancel(&self, node: &NodeId, task: TaskId) -> Result<()> {
        let device = self.inner.cache.device_of(node).ok_or_else(|| NetError::NoPath(node.to_string()))?;
        let peer = self.inner.peers.get(&device).ok_or_else(|| NetError::NoPath(device.short()))?;
        match self.call(&peer, &Request::Cancel(task)).await? {
            Response::Ack => Ok(()),
            _ => Err(NetError::Frame("unexpected answer to a cancel")),
        }
    }
}

/// Stops the gossip task when dropped.
pub struct GossipHandle(JoinHandle<()>);

impl Drop for GossipHandle {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl<T: Transport + 'static> NodeTransport for ContractNet<T> {
    fn members(&self) -> Vec<NodeState> {
        let own = lock_agent(&self.inner.agent).state.clone();
        let mut all = vec![own.clone()];
        all.extend(self.inner.cache.members().into_iter().filter(|s| s.id != own.id));
        all
    }

    fn announce(&self, ann: &Announcement) -> Vec<(NodeId, Bid)> {
        self.inner.handle.block_on(self.announce_async(ann))
    }

    fn award(&self, node: &NodeId, task: &Task) -> std::result::Result<(), TransportError> {
        self.inner.handle.block_on(self.award_async(node, task))
    }
}

/// Keeps the last [`TAIL_BYTES`] of a stream of output chunks.
#[derive(Default)]
pub struct Tail(Vec<u8>);

impl Tail {
    pub fn push(&mut self, chunk: &[u8]) {
        self.0.extend_from_slice(chunk);
        if self.0.len() > 2 * TAIL_BYTES {
            let cut = self.0.len() - TAIL_BYTES;
            self.0.drain(..cut);
        }
    }

    pub fn text(&self) -> String {
        let start = self.0.len().saturating_sub(TAIL_BYTES);
        String::from_utf8_lossy(&self.0[start..]).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tail_keeps_the_end() {
        let mut t = Tail::default();
        for i in 0..2000 {
            t.push(format!("line {i}\n").as_bytes());
        }
        let text = t.text();
        assert!(text.len() <= TAIL_BYTES);
        assert!(text.ends_with("line 1999\n"));
    }

    use taco_identity::{DeviceKey, GroupKey};
    use taco_node::caps::{Capabilities, FormFactor, PowerProbe};
    use taco_policy::{MachineSettings, PowerState};

    struct Mains;
    impl PowerProbe for Mains {
        fn power(&self) -> PowerState {
            PowerState::Mains
        }
    }

    fn addr(device: DeviceId, port: u16) -> PeerAddr {
        PeerAddr { device, relay: None, direct: vec![format!("192.0.2.7:{port}").parse().unwrap()] }
    }

    struct Fixture {
        gk: GroupKey,
        a: DeviceKey,
        b: DeviceKey,
        service: ContractService,
        book: PeerBook,
        group: Membership,
        saved: Arc<Mutex<Vec<GroupState>>>,
    }

    fn service_with(book: &PeerBook, link: Option<GroupLink>) -> ContractService {
        let settings = MachineSettings::from_toml("").unwrap();
        let caps = Capabilities::gather_local(&settings, FormFactor::Desktop, &Mains);
        let agent = Arc::new(Mutex::new(NodeAgent::new(NodeState::new("a", caps), settings)));
        let (awards, _) = mpsc::unbounded_channel();
        let (reports, _) = mpsc::unbounded_channel();
        let service = ContractService::new(agent, Arc::new(GossipCache::new(Duration::from_secs(1))), awards, reports);
        match link {
            Some(link) => service.with_introductions(book.clone(), link),
            None => service,
        }
    }

    /// A service of device `a`, whose group has `a` only; `b` is a device that joins later.
    fn fixture() -> Fixture {
        let gk = GroupKey::generate();
        let (a, b) = (DeviceKey::generate(), DeviceKey::generate());
        let group = Membership::new(GroupState::create(&gk, &a, "a", 1).unwrap());
        let book = PeerBook::default();
        let saved: Arc<Mutex<Vec<GroupState>>> = Arc::default();
        let link = {
            let saved = saved.clone();
            GroupLink::new(group.clone()).on_change(move |s| saved.lock().unwrap().push(s.clone()))
        };
        let service = service_with(&book, Some(link));
        Fixture { gk, a, b, service, book, group, saved }
    }

    fn hello(addr: PeerAddr, state: Vec<u8>) -> Vec<u8> {
        encode(&Request::Hello(Hello { addr, state })).unwrap()
    }

    fn answer(bytes: &[u8]) -> Peers {
        match decode::<Response>(bytes).unwrap() {
            Response::Peers(p) => p,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn learned_addresses_fill_gaps_and_the_list_wins() {
        let (a, b) = (DeviceKey::generate().id(), DeviceKey::generate().id());
        let book = PeerBook::new(vec![addr(a, 1)]);
        assert!(book.learn(addr(a, 2), true));
        assert!(book.learn(addr(b, 3), false));
        assert_eq!(book.all().len(), 2);
        assert_eq!(book.get(&a).unwrap().direct[0].port(), 1, "the configured address wins");
        assert_eq!(book.get(&b).unwrap().direct[0].port(), 3);
        // A replace drops the configured ones and keeps what was learned.
        book.replace(vec![]);
        assert_eq!(book.get(&a).unwrap().direct[0].port(), 2);
        assert!(book.get(&b).is_some());
    }

    #[test]
    fn what_a_device_said_itself_is_not_replaced_by_hearsay() {
        let b = DeviceKey::generate().id();
        let book = PeerBook::default();
        assert!(book.learn(addr(b, 1), false));
        assert!(book.learn(addr(b, 2), true));
        assert!(!book.learn(addr(b, 3), false));
        assert!(!book.learn(addr(b, 2), true), "nothing changed");
        assert_eq!(book.get(&b).unwrap().direct[0].port(), 2);
        assert!(!book.learn(PeerAddr::new(DeviceKey::generate().id()), true), "an address with no route is not kept");
    }

    fn with_relay(mut a: PeerAddr) -> PeerAddr {
        a.relay = Some("https://relay.example/".into());
        a
    }

    #[test]
    fn a_newer_address_without_a_relay_keeps_the_relay_that_was_known() {
        let b = DeviceKey::generate().id();
        let book = PeerBook::default();
        assert!(book.learn(with_relay(addr(b, 1)), false));
        // The device says itself, with a new IP address and without the relay (an early hello).
        assert!(book.learn(addr(b, 2), true));
        let got = book.get(&b).unwrap();
        assert_eq!(got.direct[0].port(), 2, "the direct address is the new one");
        assert_eq!(got.relay.as_deref(), Some("https://relay.example/"), "the relay is kept");
        assert!(!book.learn(addr(b, 2), true), "nothing changed");
    }

    #[test]
    fn a_configured_address_with_an_ip_only_takes_the_learned_relay() {
        let b = DeviceKey::generate().id();
        let book = PeerBook::new(vec![addr(b, 1)]);
        assert!(book.get(&b).unwrap().relay.is_none());
        book.learn(with_relay(addr(b, 2)), true);
        let got = book.get(&b).unwrap();
        assert_eq!(got.direct[0].port(), 1, "the configured IP address still wins");
        assert_eq!(got.relay.as_deref(), Some("https://relay.example/"));
    }

    #[tokio::test]
    async fn a_hello_teaches_the_sender_and_answers_with_the_device_list() {
        let f = fixture();
        f.group.update(|s| s.add_device(&f.gk, f.b.id(), "b", 2)).unwrap();
        let reply = answer(&f.service.handle(f.b.id(), hello(addr(f.b.id(), 4), Vec::new())).await.unwrap());
        assert_eq!(f.book.get(&f.b.id()).unwrap().direct[0].port(), 4);
        assert!(reply.peers.is_empty(), "the caller is not named to itself");
        let theirs = GroupState::from_bytes(&reply.state).unwrap();
        assert!(theirs.admits(&f.a.id()) && theirs.admits(&f.b.id()));
    }

    #[tokio::test]
    async fn a_hello_answer_names_the_members_that_are_known_but_not_the_caller_or_strangers() {
        let f = fixture();
        let third = DeviceKey::generate();
        f.group.update(|s| s.add_device(&f.gk, f.b.id(), "b", 2)).unwrap();
        f.group.update(|s| s.add_device(&f.gk, third.id(), "c", 3)).unwrap();
        let stranger = DeviceKey::generate().id();
        f.book.learn(addr(third.id(), 5), false);
        f.book.learn(addr(stranger, 6), false);
        f.book.learn(addr(f.b.id(), 7), false);
        let reply = answer(&f.service.handle(f.b.id(), hello(addr(f.b.id(), 8), Vec::new())).await.unwrap());
        let ids: Vec<DeviceId> = reply.peers.iter().map(|p| p.device).collect();
        assert_eq!(ids, [third.id()]);
    }

    #[tokio::test]
    async fn an_address_for_another_device_is_not_taken() {
        let f = fixture();
        f.group.update(|s| s.add_device(&f.gk, f.b.id(), "b", 2)).unwrap();
        let victim = DeviceKey::generate().id();
        // The sender says that another device is at an address of its choosing.
        f.service.handle(f.b.id(), hello(addr(victim, 1), Vec::new())).await.unwrap();
        assert!(f.book.get(&victim).is_none() && f.book.get(&f.b.id()).is_none());
    }

    #[tokio::test]
    async fn a_device_list_of_another_group_or_garbage_changes_nothing() {
        let f = fixture();
        f.group.update(|s| s.add_device(&f.gk, f.b.id(), "b", 2)).unwrap();
        let before = f.group.snapshot().to_bytes().unwrap();
        let other = GroupState::create(&GroupKey::generate(), &DeviceKey::generate(), "x", 9).unwrap();
        f.service.handle(f.b.id(), hello(addr(f.b.id(), 1), other.to_bytes().unwrap())).await.unwrap();
        f.service.handle(f.b.id(), hello(addr(f.b.id(), 1), vec![1, 2, 3])).await.unwrap();
        assert_eq!(f.group.snapshot().to_bytes().unwrap(), before);
        assert!(f.saved.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_new_device_list_is_handed_to_the_hook_once() {
        let f = fixture();
        f.group.update(|s| s.add_device(&f.gk, f.b.id(), "b", 2)).unwrap();
        let third = DeviceKey::generate();
        let mut newer = f.group.snapshot();
        newer.add_device(&f.gk, third.id(), "c", 3).unwrap();
        let bytes = newer.to_bytes().unwrap();
        f.service.handle(f.b.id(), hello(addr(f.b.id(), 1), bytes.clone())).await.unwrap();
        f.service.handle(f.b.id(), hello(addr(f.b.id(), 1), bytes)).await.unwrap();
        assert!(f.group.admits(&third.id()));
        let saved = f.saved.lock().unwrap();
        assert_eq!(saved.len(), 1, "the second copy brought nothing");
        assert!(saved[0].admits(&third.id()));
    }

    #[tokio::test]
    async fn a_service_without_introductions_answers_a_hello_with_nothing() {
        let b = DeviceKey::generate().id();
        let plain = service_with(&PeerBook::default(), None);
        let reply = answer(&plain.handle(b, hello(addr(b, 1), Vec::new())).await.unwrap());
        assert!(reply.peers.is_empty() && reply.state.is_empty());
    }

    // ----- presence, backoff and calls that do not wait for each other ---------------------------

    fn state_of(name: &str) -> NodeState {
        let settings = MachineSettings::from_toml("").unwrap();
        NodeState::new(name, Capabilities::gather_local(&settings, FormFactor::Desktop, &Mains))
    }

    /// A transport that answers gossip for the devices it knows, hangs for the ones in `hang`, and
    /// counts the calls to each.
    struct Scripted {
        states: HashMap<DeviceId, NodeState>,
        hang: Mutex<Vec<DeviceId>>,
        calls: Mutex<HashMap<DeviceId, u32>>,
        /// The states the node sent in its gossip requests, per peer.
        sent: Mutex<HashMap<DeviceId, Vec<NodeState>>>,
        /// Runs once, when the first gossip request arrives: the node changes its state while the call is on its way.
        during_first_gossip: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl Scripted {
        fn calls_to(&self, device: &DeviceId) -> u32 {
            self.calls.lock().unwrap().get(device).copied().unwrap_or(0)
        }
    }

    impl Transport for Scripted {
        async fn call(&self, peer: &PeerAddr, request: Vec<u8>) -> Result<Vec<u8>> {
            *self.calls.lock().unwrap().entry(peer.device).or_default() += 1;
            if self.hang.lock().unwrap().contains(&peer.device) {
                std::future::pending::<()>().await;
            }
            match decode::<Request>(&request)? {
                Request::Gossip(state) => {
                    self.sent.lock().unwrap().entry(peer.device).or_default().push(state);
                    if let Some(change) = self.during_first_gossip.lock().unwrap().take() {
                        change();
                    }
                    encode(&Response::State(self.states[&peer.device].clone()))
                }
                _ => encode(&Response::Peers(Peers::default())),
            }
        }
    }

    struct Net {
        net: ContractNet<Arc<Scripted>>,
        agent: Arc<Mutex<NodeAgent>>,
        script: Arc<Scripted>,
        cache: Arc<GossipCache>,
        good: DeviceId,
        hung: DeviceId,
    }

    fn net(call_timeout: Duration) -> Net {
        let (me, good, hung) = (DeviceKey::generate().id(), DeviceKey::generate().id(), DeviceKey::generate().id());
        let script = Arc::new(Scripted {
            states: HashMap::from([(good, state_of("good")), (hung, state_of("hung"))]),
            hang: Mutex::new(vec![hung]),
            calls: Mutex::default(),
            sent: Mutex::default(),
            during_first_gossip: Mutex::default(),
        });
        let settings = MachineSettings::from_toml("").unwrap();
        let caps = Capabilities::gather_local(&settings, FormFactor::Desktop, &Mains);
        let agent = Arc::new(Mutex::new(NodeAgent::new(NodeState::new("me", caps), settings)));
        let cache = Arc::new(GossipCache::for_sleeping_connections());
        let (awards, _) = mpsc::unbounded_channel();
        let net = ContractNet::new(
            me,
            agent.clone(),
            script.clone(),
            PeerBook::new(vec![addr(good, 1), addr(hung, 2)]),
            cache.clone(),
            awards,
            call_timeout,
        );
        Net { net, agent, script, cache, good, hung }
    }

    /// The root cause of the flapping laptop: one round waited for every peer, so a peer that did
    /// not answer (a sleeping tablet, three seconds of call timeout) made the round, and the gossip
    /// to everybody else, as long as the time to live. Now every peer has its dial.
    #[tokio::test]
    async fn a_peer_that_does_not_answer_does_not_slow_the_gossip_to_the_others() {
        let n = net(Duration::from_millis(300));
        let _gossip = n.net.spawn_gossip(Duration::from_millis(50));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let good = n.script.calls_to(&n.good);
        assert!(good >= 15, "the reachable peer is gossiped to at the interval: {good} calls in 1.5 s");
        let heard = n.cache.age_of(&n.good).expect("the reachable peer was heard");
        assert!(heard < Duration::from_millis(200), "{heard:?}");
        assert!(n.cache.entries().iter().all(|h| h.presence == Presence::Online));
    }

    /// A gossip call that was on its way when the state changed (the app went to the background) must
    /// not leave the older state as the last one the peer received: the call sends the new state again.
    #[tokio::test]
    async fn a_gossip_call_sends_the_state_again_when_it_changed_on_the_way() {
        let n = net(Duration::from_secs(5));
        let agent = n.agent.clone();
        *n.script.during_first_gossip.lock().unwrap() = Some(Box::new(move || {
            lock_agent(&agent).state.caps.labels.insert(taco_node::caps::BACKGROUND_LABEL.to_owned());
        }));
        n.net.gossip_once(&addr(n.good, 1)).await.unwrap();
        let sent = n.script.sent.lock().unwrap()[&n.good].clone();
        assert_eq!(sent.len(), 2, "the old state, then the new one");
        assert!(!sent[0].caps.background() && sent[1].caps.background());
        // Nothing changed during the second call: no third.
        n.net.gossip_once(&addr(n.good, 1)).await.unwrap();
        assert_eq!(n.script.sent.lock().unwrap()[&n.good].len(), 3);
    }

    #[tokio::test]
    async fn a_peer_that_does_not_answer_is_tried_again_after_a_growing_wait() {
        let n = net(Duration::from_millis(100));
        let _gossip = n.net.spawn_gossip(Duration::from_millis(20));
        tokio::time::sleep(Duration::from_millis(2500)).await;
        // Without backoff this is one dial per 20 ms tick, as soon as the previous one timed out
        // (about 20 in 2.5 s). With it: at 0 s, after 1 s and after 3 s (1 s and 2 s waits).
        let hung = n.script.calls_to(&n.hung);
        assert!((2..=3).contains(&hung), "{hung} dials in 2.5 s");
    }

    #[tokio::test]
    async fn a_peer_is_offline_after_three_failed_dials_in_a_row_and_not_after_one() {
        let n = net(Duration::from_millis(100));
        // Heard once, then it stops answering.
        n.cache.record(n.hung, state_of("hung"));
        let _gossip = n.net.spawn_gossip(Duration::from_millis(20));
        let presence = || n.cache.entries().into_iter().find(|h| h.device == n.hung).unwrap().presence;
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(presence(), Presence::Online, "one failed dial, the second is waiting out its second");
        // Dials at 0 s, 1.1 s and 3.2 s; the third failure comes at about 3.3 s.
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert_eq!(presence(), Presence::Offline);
        assert!(!n.net.members().iter().any(|s| s.id.0 == "hung"));
        // A word from the device is enough to bring it back.
        n.cache.touch(n.hung);
        assert_eq!(presence(), Presence::Online);
    }

    #[test]
    fn a_device_goes_from_online_to_idle_to_offline_by_the_time_since_its_last_word() {
        let cache = GossipCache::with_windows(Duration::from_millis(60), Duration::from_millis(200));
        let device = DeviceKey::generate().id();
        let state = state_of("tablet");
        cache.record(device, state.clone());
        let presence = || cache.entries()[0].presence;
        assert_eq!(presence(), Presence::Online);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(presence(), Presence::Idle);
        assert!(cache.entries()[0].online, "idle is reachable on demand");
        assert_eq!(cache.members().len(), 1);
        assert_eq!(cache.device_of(&state.id), Some(device));
        cache.touch(device);
        assert_eq!(presence(), Presence::Online, "any message wakes the entry");
        std::thread::sleep(Duration::from_millis(260));
        assert_eq!(presence(), Presence::Offline);
        assert!(cache.members().is_empty() && cache.device_of(&state.id).is_none());
        assert!(!cache.entries()[0].online);
    }

    #[test]
    fn a_failed_wake_up_makes_a_device_offline_at_once_and_its_next_word_online() {
        let cache = GossipCache::for_sleeping_connections();
        let device = DeviceKey::generate().id();
        cache.record(device, state_of("tablet"));
        cache.mark_down(device);
        assert_eq!(cache.entries()[0].presence, Presence::Offline);
        cache.record(device, state_of("tablet"));
        assert_eq!(cache.entries()[0].presence, Presence::Online);
    }

    #[tokio::test]
    async fn work_keeps_the_node_at_its_active_pace_and_gossip_does_not() {
        use crate::presence::Pace;
        let book = PeerBook::default();
        let pace = Arc::new(Pace::new(Duration::from_secs(2)));
        let service = service_with(&book, None).with_pace(pace.clone());
        let b = DeviceKey::generate().id();
        assert_eq!(pace.interval(), Some(Duration::from_secs(300)));
        service.handle(b, encode(&Request::Gossip(state_of("b"))).unwrap()).await.unwrap();
        assert_eq!(pace.interval(), Some(Duration::from_secs(300)), "gossip is not work");
        service.handle(b, encode(&Request::Cancel(TaskId(1))).unwrap()).await.unwrap();
        assert_eq!(pace.interval(), Some(Duration::from_secs(2)), "a cancel is");
    }

    #[tokio::test]
    async fn a_state_update_goes_at_once_to_the_peers_that_are_online_and_to_no_other() {
        let n = net(Duration::from_millis(200));
        // `good` was heard a moment ago; `hung` never answered, so no connection to it is known.
        n.cache.record(n.good, state_of("good"));
        n.net.inner.agent.lock().unwrap().state.caps.labels.insert("background".to_owned());
        n.net.announce_state(false).await.unwrap();
        assert_eq!(n.script.calls_to(&n.good), 1, "one message");
        assert_eq!(n.script.calls_to(&n.hung), 0, "a peer that is not connected is not woken for it");
        let sent = n.script.sent.lock().unwrap();
        assert!(sent[&n.good][0].caps.labels.contains("background"), "it carries the state as it is now");
    }

    #[tokio::test]
    async fn a_state_update_does_not_wake_a_peer_that_sleeps() {
        let n = net(Duration::from_millis(200));
        // `good` was heard longer ago than the window in which its connection can still be open.
        let idle = Arc::new(GossipCache::with_windows(Duration::from_millis(30), Duration::from_secs(600)));
        idle.record(n.good, state_of("good"));
        let slept = {
            let (me, other) = (DeviceKey::generate().id(), n.good);
            let settings = MachineSettings::from_toml("").unwrap();
            let caps = Capabilities::gather_local(&settings, FormFactor::Desktop, &Mains);
            let agent = Arc::new(Mutex::new(NodeAgent::new(NodeState::new("me", caps), settings)));
            let (awards, _) = mpsc::unbounded_channel();
            ContractNet::new(
                me,
                agent,
                n.script.clone(),
                PeerBook::new(vec![addr(other, 1)]),
                idle.clone(),
                awards,
                Duration::from_millis(200),
            )
        };
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(slept.push_state().await, 0);
        assert_eq!(n.script.calls_to(&n.good), 0);
    }

    #[tokio::test]
    async fn the_last_failed_dial_is_kept_as_one_line_until_the_peer_answers() {
        let n = net(Duration::from_millis(100));
        assert_eq!(n.net.last_failure(&n.hung), None);
        let _gossip = n.net.spawn_gossip(Duration::from_millis(20));
        tokio::time::sleep(Duration::from_millis(400)).await;
        let line = n.net.last_failure(&n.hung).expect("the dial failed");
        assert!(line.contains("no answer from") && !line.contains('\n'), "{line}");
        assert_eq!(n.net.last_failure(&n.good), None, "a peer that answers has no failure");
    }

    #[tokio::test]
    async fn an_answer_to_any_call_is_a_sign_of_life() {
        let n = net(Duration::from_millis(200));
        n.cache.record(n.good, state_of("good"));
        n.cache.mark_down(n.good);
        assert_eq!(n.cache.entries()[0].presence, Presence::Offline);
        n.net.call(&addr(n.good, 1), &Request::Cancel(TaskId(1))).await.unwrap();
        assert_eq!(n.cache.entries()[0].presence, Presence::Online);
    }

    #[test]
    fn a_device_that_closed_for_the_background_is_idle_and_not_offline_until_heard_again() {
        let away = Away::new();
        let cache = GossipCache::for_sleeping_connections().with_away(away.clone());
        let tablet = DeviceKey::generate().id();
        cache.record(tablet, state_of("tablet"));
        assert_eq!(cache.presence_of_device(&tablet), Some(Presence::Online));
        std::thread::sleep(Duration::from_millis(5));
        // It closed its connection saying `background`, and every dial to it fails from now on.
        away.mark(tablet);
        cache.mark_down(tablet);
        assert_eq!(cache.presence_of_device(&tablet), Some(Presence::Idle), "asleep, not gone");
        let heard = cache.entries().remove(0);
        assert!(heard.online && heard.away, "idle is reachable on demand: {heard:?}");
        // Any word from it ends that: online again, and a later failure counts as one.
        std::thread::sleep(Duration::from_millis(5));
        cache.touch(tablet);
        assert_eq!(cache.presence_of_device(&tablet), Some(Presence::Online));
        assert!(!cache.entries().remove(0).away);
        cache.mark_down(tablet);
        assert_eq!(cache.presence_of_device(&tablet), Some(Presence::Offline));
    }

    #[test]
    fn a_device_that_said_background_and_then_stopped_answering_is_idle_until_the_offline_window_ends() {
        let cache = GossipCache::with_windows(Duration::from_millis(10), Duration::from_millis(400));
        let tablet = DeviceKey::generate().id();
        let mut state = state_of("tablet");
        state.caps.labels.insert(taco_node::caps::BACKGROUND_LABEL.to_owned());
        cache.record(tablet, state);
        cache.mark_down(tablet);
        assert_eq!(cache.presence_of_device(&tablet), Some(Presence::Idle));
        std::thread::sleep(Duration::from_millis(450));
        assert_eq!(cache.presence_of_device(&tablet), Some(Presence::Offline), "the long threshold still applies");
        // A device that did not say so is offline as soon as its dials fail.
        let other = DeviceKey::generate().id();
        cache.record(other, state_of("laptop"));
        cache.mark_down(other);
        assert_eq!(cache.presence_of_device(&other), Some(Presence::Offline));
    }

    #[test]
    fn two_devices_with_one_name_keep_an_entry_each() {
        let cache = GossipCache::for_sleeping_connections();
        let (first, second) = (DeviceKey::generate().id(), DeviceKey::generate().id());
        let mut busy = state_of("tablet");
        busy.running = 3;
        cache.record(first, state_of("tablet"));
        cache.record(second, busy);
        let entries = cache.entries();
        assert_eq!(entries.len(), 2, "the second did not overwrite the first");
        assert_eq!(entries.iter().find(|h| h.device == first).unwrap().state.running, 0);
        assert_eq!(entries.iter().find(|h| h.device == second).unwrap().state.running, 3);
        assert_eq!(cache.members().len(), 2);
        // Presence is a thing of the device, not of the name.
        cache.mark_down(first);
        assert_eq!(cache.presence_of_device(&first), Some(Presence::Offline));
        assert_eq!(cache.presence_of_device(&second), Some(Presence::Online));
        assert_eq!(cache.members().len(), 1);
        cache.touch(first);
        assert_eq!(cache.presence_of_device(&first), Some(Presence::Online));
        assert!(cache.age_of(&first).is_some() && cache.age_of(&second).is_some());
        // A rename replaces the name of the device and adds no entry.
        cache.record(first, state_of("tablet-2"));
        assert_eq!(cache.entries().len(), 2);
        assert!(cache.entries().iter().any(|h| h.device == first && h.state.id.0 == "tablet-2"));
    }

    #[test]
    fn an_award_goes_to_the_device_that_bid_when_two_share_a_name() {
        let cache = GossipCache::for_sleeping_connections();
        let (first, second) = (DeviceKey::generate().id(), DeviceKey::generate().id());
        cache.record(first, state_of("tablet"));
        cache.record(second, state_of("tablet"));
        let node = state_of("tablet").id;
        cache.learn_name(second, &node);
        assert_eq!(cache.device_of(&node), Some(second));
        cache.learn_name(first, &node);
        assert_eq!(cache.device_of(&node), Some(first));
        // The bidder went offline: any other reachable device with that name will do.
        cache.mark_down(first);
        assert_eq!(cache.device_of(&node), Some(second));
        cache.mark_down(second);
        assert_eq!(cache.device_of(&node), None);
    }
}
