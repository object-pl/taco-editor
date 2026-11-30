//! The transport the scheduler talks through. Gossip and bids run over this trait: in tests in
//! one process ([`InProcessHub`]), later over iroh (`taco-net`, phase 5), so the bidding does
//! not know which one it has (review checklist, item 6: two implementations).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use taco_exec::Task;
use taco_policy::NodeId;

use crate::bid::{Announcement, Bid, NodeAgent};
use crate::caps::NodeState;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
    /// The node is not reachable (gone, or the connection broke).
    Unreachable(NodeId),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransportError::Unreachable(n) => write!(f, "node {n} is not reachable"),
        }
    }
}

impl std::error::Error for TransportError {}

/// The announcer's side of the network.
pub trait Transport {
    /// The nodes the gossip currently lists, with their last announced state. A node can be
    /// listed and still not answer (it just went offline).
    fn members(&self) -> Vec<NodeState>;

    /// Announces a task and returns the answers that arrived before the deadline. A node
    /// that did not answer is absent from the result.
    fn announce(&self, ann: &Announcement) -> Vec<(NodeId, Bid)>;

    /// Sends the task to the node that won. An error means the node did not take it.
    fn award(&self, node: &NodeId, task: &Task) -> Result<(), TransportError>;
}

struct Member {
    agent: NodeAgent,
    online: bool,
    /// Tasks awarded to it.
    awarded: Vec<Task>,
}

/// A group of nodes in one process. Cloning gives another handle to the same group.
#[derive(Clone, Default)]
pub struct InProcessHub {
    nodes: Arc<Mutex<BTreeMap<NodeId, Member>>>,
}

impl InProcessHub {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<NodeId, Member>> {
        self.nodes.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn join(&self, agent: NodeAgent) {
        let id = agent.id().clone();
        self.lock().insert(id, Member { agent, online: true, awarded: Vec::new() });
    }

    /// A node that is offline stays in the gossip list for a while but answers nothing.
    pub fn set_online(&self, node: &str, online: bool) {
        if let Some(m) = self.lock().get_mut(&NodeId::new(node)) {
            m.online = online;
        }
    }

    /// The node leaves the group altogether.
    pub fn leave(&self, node: &str) {
        self.lock().remove(&NodeId::new(node));
    }

    /// Tasks the node was awarded.
    pub fn awarded_to(&self, node: &str) -> Vec<Task> {
        self.lock().get(&NodeId::new(node)).map(|m| m.awarded.clone()).unwrap_or_default()
    }

    pub fn with_agent<R>(&self, node: &str, f: impl FnOnce(&mut NodeAgent) -> R) -> Option<R> {
        self.lock().get_mut(&NodeId::new(node)).map(|m| f(&mut m.agent))
    }
}

impl Transport for InProcessHub {
    fn members(&self) -> Vec<NodeState> {
        self.lock().values().map(|m| m.agent.state.clone()).collect()
    }

    fn announce(&self, ann: &Announcement) -> Vec<(NodeId, Bid)> {
        self.lock().iter().filter(|(_, m)| m.online).map(|(id, m)| (id.clone(), m.agent.bid(ann))).collect()
    }

    fn award(&self, node: &NodeId, task: &Task) -> Result<(), TransportError> {
        let mut nodes = self.lock();
        match nodes.get_mut(node) {
            Some(m) if m.online => {
                m.agent.begin(task);
                m.awarded.push(task.clone());
                Ok(())
            }
            _ => Err(TransportError::Unreachable(node.clone())),
        }
    }
}
