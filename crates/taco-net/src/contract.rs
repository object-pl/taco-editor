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
//!   other's back. Every node polls its peers on an interval, so the list of members is the
//!   set of peers that answered within the time to live. A node that stops answering drops
//!   out of the list, and `Scheduler::reap` announces its tasks again.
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
}

/// A device that answered gossip: what it said last and how long ago.
#[derive(Clone, Debug)]
pub struct Heard {
    pub device: DeviceId,
    pub state: NodeState,
    pub age: Duration,
    /// It answered within the time to live.
    pub online: bool,
}

/// What this node has heard by gossip. An entry older than the time to live is not a member.
pub struct GossipCache {
    ttl: Duration,
    entries: Mutex<BTreeMap<NodeId, Entry>>,
}

impl GossipCache {
    pub fn new(ttl: Duration) -> Self {
        Self { ttl, entries: Mutex::new(BTreeMap::new()) }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<NodeId, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn record(&self, device: DeviceId, state: NodeState) {
        let mut entries = self.lock();
        // A device keeps one entry: a rename replaces the old name.
        entries.retain(|_, e| e.device != device);
        entries.insert(state.id.clone(), Entry { device, state, seen: Instant::now() });
    }

    /// Remembers which device answers to a name, without a state (a bid names its sender).
    fn learn_name(&self, device: DeviceId, node: &NodeId) {
        if let Some(e) = self.lock().get_mut(node) {
            e.device = device;
        }
    }

    pub fn members(&self) -> Vec<NodeState> {
        let ttl = self.ttl;
        self.lock().values().filter(|e| e.seen.elapsed() <= ttl).map(|e| e.state.clone()).collect()
    }

    /// Every device that ever answered, with its last state and how long ago, so that a device that
    /// went quiet is still listed (as offline) with what it last said.
    pub fn entries(&self) -> Vec<Heard> {
        let ttl = self.ttl;
        self.lock()
            .values()
            .map(|e| Heard {
                device: e.device,
                state: e.state.clone(),
                age: e.seen.elapsed(),
                online: e.seen.elapsed() <= ttl,
            })
            .collect()
    }

    pub fn device_of(&self, node: &NodeId) -> Option<DeviceId> {
        self.lock().get(node).filter(|e| e.seen.elapsed() <= self.ttl).map(|e| e.device)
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
            Some(known) if known.addr == addr && known.direct == direct => false,
            Some(known) => {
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
}

impl ContractService {
    pub fn new(
        agent: Arc<Mutex<NodeAgent>>,
        cache: Arc<GossipCache>,
        awards: mpsc::UnboundedSender<Awarded>,
        reports: mpsc::UnboundedSender<TaskReport>,
    ) -> Self {
        Self { agent, cache, awards, reports, outputs: None, cancels: None, introductions: None }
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

    /// Lets this node answer a `Hello`: it learns the sender's address into `peers`, takes in the
    /// sender's device list through `group`, and answers with the peers it knows and its own list.
    /// Without it a `Hello` is answered with nothing.
    pub fn with_introductions(mut self, peers: PeerBook, group: GroupLink) -> Self {
        self.introductions = Some((peers, group));
        self
    }
}

fn lock_agent(agent: &Mutex<NodeAgent>) -> MutexGuard<'_, NodeAgent> {
    agent.lock().unwrap_or_else(|e| e.into_inner())
}

impl Handler for ContractService {
    async fn handle(&self, from: DeviceId, request: Vec<u8>) -> Result<Vec<u8>> {
        let response = match decode::<Request>(&request)? {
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
}

/// What a node needs to say hello: where it can be reached and the group it keeps.
#[derive(Clone)]
struct Introducer {
    own: PeerAddr,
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
        };
        Self { inner: Arc::new(inner) }
    }

    /// How many peers this node has an address for (itself not counted).
    pub fn peer_count(&self) -> usize {
        self.inner.peers.all().iter().filter(|p| p.device != self.inner.me).count()
    }

    /// Makes this node say hello to its peers (see the module comment): `own` is the address it
    /// gives, `group` the device list it sends, merges what comes back into and checks the
    /// addresses it learns against. Without it the node only gossips.
    pub fn introduce_as(&self, own: PeerAddr, group: GroupLink) {
        *self.inner.introducer.write().unwrap_or_else(|e| e.into_inner()) = Some(Introducer { own, group });
    }

    /// Says hello to `peer` unless it was said recently with the same device list. What comes
    /// back is learned: the peer's device list, and the addresses of the group's nodes it knows.
    /// An error that is not the peer's answer is tried again in the next round.
    async fn greet(&self, peer: &PeerAddr) -> Result<()> {
        let Some(intro) = self.inner.introducer.read().unwrap_or_else(|e| e.into_inner()).clone() else {
            return Ok(());
        };
        let state = intro.group.state_bytes();
        let stamp = fingerprint(&state);
        let fresh = |greeted: &HashMap<DeviceId, (Instant, u64)>| {
            greeted.get(&peer.device).is_some_and(|(at, seen)| *seen == stamp && at.elapsed() < REGREET)
        };
        if fresh(&self.inner.greeted.lock().unwrap_or_else(|e| e.into_inner())) {
            return Ok(());
        }
        let hello = Request::Hello(Hello { addr: intro.own.clone(), state });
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
        let bytes = encode(request)?;
        let answer = tokio::time::timeout(self.inner.call_timeout, self.inner.transport.call(peer, bytes))
            .await
            .map_err(|_| NetError::Io(format!("no answer from {} in time", peer.device.short())))??;
        decode(&answer)
    }

    /// One round of gossip: sends this node's state to every peer and records the states that
    /// come back. Peers that do not answer are simply not refreshed.
    pub async fn gossip_round(&self) {
        let state = lock_agent(&self.inner.agent).state.clone();
        let mut calls = JoinSet::new();
        for peer in self.inner.peers.all().into_iter().filter(|p| p.device != self.inner.me) {
            let this = self.clone();
            let request = Request::Gossip(state.clone());
            calls.spawn(async move {
                // A peer that cannot be reached for hello is not gossiped to this round either.
                let answer = match this.greet(&peer).await {
                    Ok(()) => this.call(&peer, &request).await,
                    Err(e) => Err(e),
                };
                (peer, answer)
            });
        }
        while let Some(Ok((peer, answer))) = calls.join_next().await {
            match answer {
                Ok(Response::State(theirs)) => self.inner.cache.record(peer.device, theirs),
                Ok(_) => tracing::debug!(peer = %peer.device.short(), "unexpected answer to gossip"),
                Err(e) => tracing::debug!(peer = %peer.device.short(), error = %e, "gossip failed"),
            }
        }
    }

    /// Gossips every `interval` until the handle is dropped.
    pub fn spawn_gossip(&self, interval: Duration) -> GossipHandle {
        let this = self.clone();
        GossipHandle(tokio::spawn(async move {
            loop {
                this.gossip_round().await;
                tokio::time::sleep(interval).await;
            }
        }))
    }

    async fn announce_async(&self, ann: &Announcement) -> Vec<(NodeId, Bid)> {
        let mut out = {
            let agent = lock_agent(&self.inner.agent);
            vec![(agent.id().clone(), agent.bid(ann))]
        };
        let mut calls = JoinSet::new();
        for peer in self.inner.peers.all().into_iter().filter(|p| p.device != self.inner.me) {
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
}
