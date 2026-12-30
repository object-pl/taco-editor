//! What the agents panel shows for one agent (spec 9): repository, node, status, current task,
//! changed files, tokens and cost. [`AgentSnapshot`] is plain data that can be sent to another
//! device; [`AgentEvent`] is what changed, read through a versioned log.

use serde::{Deserialize, Serialize};

use crate::inbox::{RequestId, ResolvedBy};
use crate::model::{Cost, PlanEntry, SessionMode, StopReason, ToolCall, ToolUpdate};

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
    /// Human-readable session title (first line of the first prompt or custom name as typed,
    /// preserving non-ASCII characters such as Polish letters). Falls back to `name` when absent.
    #[serde(default)]
    pub title: Option<String>,
    /// Agent kind/model label configured on the node (e.g. `"claude"`, `"codex"`, `"taco"`),
    /// shown as the message author in chat rather than repeating the long session title.
    #[serde(default)]
    pub kind: Option<String>,
    /// The mode the session is in, when it is one a device may choose; `None` for an agent
    /// without modes or in a mode Taco does not offer (protocol 5).
    #[serde(default)]
    pub mode: Option<SessionMode>,
    /// The modes the agent offers that a device may choose, in the order of [`SessionMode::ALL`];
    /// empty for an agent without modes (protocol 5).
    #[serde(default)]
    pub modes: Vec<SessionMode>,
}

/// Derives a short human-readable session title from the first non-empty line of `raw`, keeping
/// non-ASCII letters intact and collapsing whitespace.
pub fn derive_session_title(raw: &str) -> Option<String> {
    const MAX_CHARS: usize = 60;
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let collapsed: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= MAX_CHARS {
        Some(collapsed)
    } else {
        let mut out: String = collapsed.chars().take(MAX_CHARS).collect();
        while out.ends_with(' ') {
            out.pop();
        }
        out.push_str("...");
        Some(out)
    }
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
    /// The session's mode changed, by a device or by the agent itself.
    ModeChanged(Option<SessionMode>),
    /// The agent started a turn without a prompt, for example after a background task of its own
    /// ended. It ends with `TurnEnded` like a prompted turn.
    AgentTurnStarted,
}
