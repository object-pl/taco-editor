//! The Agent Client Protocol adapter (version 1, with a layer that allows moving to version 2)
//! and the approvals inbox. A request is handled by the automatic policy first and then by the
//! user, and only devices of the session owner's group can approve (spec 9).
//!
//! This is the local core: everything a node needs to run agents, with no UI and no network.
//!
//! - [`rpc`]: JSON-RPC lines on the agent's stdio.
//! - [`dialect`]: [`Dialect`], the protocol version. [`dialect::V1`] is the only one so far.
//! - [`model`]: protocol-independent types (tool calls, permission options, usage).
//! - [`worktree`]: one worktree and branch `agent/<name>` per agent.
//! - [`inbox`]: [`Inbox`], automatic policy first, then a signed decision of a group device.
//! - [`status`]: [`AgentSnapshot`] and [`AgentEvent`] for the agents panel.
//! - [`agent`]: [`Agent`], the process and the loop that ties the rest together.
//!
//! Patterns: Adapter (the dialect), State (the status), Observer (versioned change logs, no
//! callbacks), Chain of Responsibility (policy, then user). Nothing here is global: the inbox,
//! the policy and the clock (`now`, unix seconds) are passed in.

pub mod agent;
pub mod dialect;
pub mod error;
pub mod inbox;
pub mod model;
pub mod rpc;
pub mod status;
pub mod worktree;

pub use agent::{Agent, AgentSpec, relative_to_worktree};
pub use dialect::{Dialect, V1};
pub use error::AgentError;
pub use inbox::{
    ApprovalDecision, Change, Inbox, InboxError, Pending, PermissionRequest, RequestId, ResolvedBy, Submitted,
};
pub use model::{Outcome, StopReason, ToolKind};
pub use status::{AgentEvent, AgentSnapshot, AgentStatus, Tokens};
pub use worktree::{Worktree, WorktreeManager};
