//! The Agent Client Protocol adapter (version 1, with a layer that allows moving to version 2)
//! and the approvals inbox. A request is handled by the automatic policy first and then by the
//! user, and only devices of the session owner's group can approve (spec 9).
//!
//! The core runs agents locally; [`host`] hosts them on a node and [`wire`] is the service the
//! devices of the group talk to it with (`taco/agents/1`). The network itself is in `apps/taco-node`.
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
pub mod connector;
pub mod dialect;
pub mod error;
pub mod host;
pub mod inbox;
pub mod model;
pub mod present;
pub mod present_mcp;
pub mod publish;
pub mod review;
pub mod rpc;
pub mod status;
pub mod wire;
pub mod worktree;

pub use agent::{Agent, AgentSpec, ResumeMode, relative_to_worktree};
pub use connector::{AgentsConnector, InProcess};
pub use dialect::{Dialect, V1};
pub use error::AgentError;
pub use host::{AgentHost, HostConfig};
pub use inbox::{
    ApprovalDecision, Change, Inbox, InboxError, Pending, PermissionRequest, RequestId, ResolvedBy, Submitted,
};
pub use model::{Outcome, StopReason, ToolKind};
pub use present::{
    CommandArgSpec, CommandInfo, EditorGroupInfo, EditorViewInfo, ElementKind, FileEditSpec, FocusedInfo,
    HighlightStyle, LayoutInfo, MarkTarget, NamedElement, PRESENT_PROTOCOL_VERSION, PRESENT_TOOL_NAMES, PanelState,
    PathScope, PresentCommand, PresentEnvelope, PresentHub, PresentToolClass, SettingInfo, SettingLayer, TabState,
    TextRange, ThemeInfo, Tone, UiAction, UiActionReply, UiControlMode, UiEvent, UiSnapshot, classify_present_mcp_tool,
    classify_present_tool_name, extract_present_mcp_tool, validate_web_url,
};
pub use status::{AgentEvent, AgentSnapshot, AgentStatus, Tokens, derive_session_title};
pub use wire::{
    AGENTS_ALPN, ActivityEntry, AgentRequest, AgentResponse, DeleteInfo, Deleted, NodeInfo, PendingView, StartSpec,
};
pub use worktree::{Worktree, WorktreeManager};
