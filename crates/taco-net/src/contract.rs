//! Gossip and Contract Net over the network (spec 7): the second implementation of
//! `taco_node::transport::Transport`, next to the in-process hub.
//!
//! One service ([`NODE_ALPN`]) carries four requests between admitted devices:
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

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use taco_exec::{Task, TaskId, WorkKind};
use taco_identity::DeviceId;
use taco_node::bid::{Announcement, Bid, NodeAgent};
use taco_node::caps::NodeState;
use taco_node::transport::{Transport as NodeTransport, TransportError};
use taco_policy::NodeId;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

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
}

#[derive(Debug, Serialize, Deserialize)]
enum Response {
    State(NodeState),
    Bid(NodeId, Bid),
    Accepted,
    Ack,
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
/// device may be listed and is skipped.
#[derive(Clone, Default)]
pub struct PeerBook(Arc<RwLock<Vec<PeerAddr>>>);

impl PeerBook {
    pub fn new(peers: Vec<PeerAddr>) -> Self {
        Self(Arc::new(RwLock::new(peers)))
    }

    pub fn replace(&self, peers: Vec<PeerAddr>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = peers;
    }

    pub fn all(&self) -> Vec<PeerAddr> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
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
}

impl ContractService {
    pub fn new(
        agent: Arc<Mutex<NodeAgent>>,
        cache: Arc<GossipCache>,
        awards: mpsc::UnboundedSender<Awarded>,
        reports: mpsc::UnboundedSender<TaskReport>,
    ) -> Self {
        Self { agent, cache, awards, reports, outputs: None, cancels: None }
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
        let inner = Inner { me, agent, transport, peers, cache, awards, handle: Handle::current(), call_timeout };
        Self { inner: Arc::new(inner) }
    }

    /// How many peers this node has an address for (itself not counted).
    pub fn peer_count(&self) -> usize {
        self.inner.peers.all().iter().filter(|p| p.device != self.inner.me).count()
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
                let answer = this.call(&peer, &request).await;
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
}
