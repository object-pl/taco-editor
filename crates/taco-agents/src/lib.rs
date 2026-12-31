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

/// The version this program was built as: `TACO_VERSION` in a release (the release workflow sets it), else the crate
/// version, which is `0.0.0`. Every program prints it for `--version`, and `scripts/package-release.sh` refuses a
/// program that prints another one than the release.
pub fn build_version() -> &'static str {
    let (_, rest) = BUILD_MARK.split_at(MARK_START.len());
    std::str::from_utf8(&rest[..VERSION.len()]).unwrap_or(VERSION)
}

const VERSION: &str = version_of(option_env!("TACO_VERSION"));

/// The version of the release when the build was given one, else the one of the crate. An empty `TACO_VERSION` is none.
const fn version_of(release: Option<&'static str>) -> &'static str {
    match release {
        Some(v) if !v.is_empty() => v,
        _ => env!("CARGO_PKG_VERSION"),
    }
}
const MARK_START: &[u8] = b"taco-build-version=";

/// `taco-build-version=<version>;`, which the release workflow looks for in the library of the APK: nothing can ask that
/// file for its version, and a bare `0.1.1` is also in the paths of the dependencies. [`build_version`] reads the
/// version from here, so the text stays in every program.
static BUILD_MARK: [u8; MARK_START.len() + VERSION.len() + 1] = {
    let mut mark = [b';'; MARK_START.len() + VERSION.len() + 1];
    let mut i = 0;
    while i < MARK_START.len() + VERSION.len() {
        mark[i] = if i < MARK_START.len() { MARK_START[i] } else { VERSION.as_bytes()[i - MARK_START.len()] };
        i += 1;
    }
    mark
};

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_the_one_of_the_release_or_of_the_crate() {
        assert_eq!(version_of(Some("9.8.7-preview.1")), "9.8.7-preview.1");
        assert_eq!(version_of(Some("")), env!("CARGO_PKG_VERSION"));
        assert_eq!(version_of(None), env!("CARGO_PKG_VERSION"));
        assert_eq!(build_version(), VERSION);
    }

    #[test]
    fn the_mark_in_the_program_is_the_text_the_release_looks_for() {
        assert_eq!(std::str::from_utf8(&BUILD_MARK).unwrap(), format!("taco-build-version={VERSION};"));
    }
}
