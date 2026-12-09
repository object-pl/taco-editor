//! What the agents panel shows for one agent (spec 9): repository, node, status, current task,
//! changed files, tokens and cost. [`AgentSnapshot`] is plain data that can be sent to another
//! device; [`AgentEvent`] is what changed, read through a versioned log.

use serde::{Deserialize, Serialize};

use crate::inbox::{RequestId, ResolvedBy};
use crate::model::{Cost, PlanEntry, StopReason, ToolCall, ToolUpdate};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentStatus {
    Starting,
    Idle,
    Working,
    WaitingForApproval,
    Error(String),
    Stopped,
}

/// Token use as far as the agent reports it. `spent` adds up the turns that reported a total;
/// the context fields are the latest the agent sent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub spent: u64,
    pub context_used: Option<u64>,
    pub context_size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentSnapshot {
    pub name: String,
    pub node: String,
    pub repo: String,
    pub branch: String,
    pub status: AgentStatus,
    pub task: Option<String>,
    /// Relative to the worktree, sorted.
    pub changed_files: Vec<String>,
    /// `None` until the agent reports any usage.
    pub tokens: Option<Tokens>,
    pub cost: Option<Cost>,
    pub pending_approvals: usize,
    /// Rises with every event; a panel that holds version `n` asks for `changes_since(n)`.
    pub version: u64,
    /// True once the agent has connected to the session's loopback `taco-present` MCP server
    /// (for example through a user-scope MCP registration when client sideload flags are blocked).
    #[serde(default)]
    pub present_connected: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AgentEvent {
    Status(AgentStatus),
    Message(String),
    Thought(String),
    ToolCall(ToolCall),
    ToolUpdate(ToolUpdate),
    Plan(Vec<PlanEntry>),
    /// Tokens or cost changed; read them from the snapshot.
    UsageChanged,
    /// A request waits in the inbox for a person.
    PermissionRequested(RequestId),
    /// A request was answered, by the policy (`id` is `None`, it never waited) or by a device.
    PermissionAnswered {
        id: Option<RequestId>,
        by: ResolvedBy,
    },
    TurnEnded(StopReason),
}
