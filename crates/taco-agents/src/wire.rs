//! What a device and a node say to each other about agents: the service `taco/agents/1`.
//!
//! The exchange is request and response like every other service of the node. Every request
//! reaches the node only from a device of the group (the transport refuses the others), and a
//! permission decision is a [`taco_identity::Signed`] document that the inbox opens against the
//! group's signed device list again, so the answer of a device that was revoked after the
//! connection was made changes nothing either.
//!
//! The messages are plain data (`postcard`). The node side is [`crate::host::AgentHost`], the
//! calling side is anything that implements [`crate::connector::AgentsConnector`].

use serde::{Deserialize, Serialize};
use taco_identity::{DeviceKey, Signed};

use crate::error::AgentError;
use crate::inbox::{ApprovalDecision, Pending};
use crate::model::{EditPreview, Outcome, PermissionOption};
use crate::present::{PresentEnvelope, UiSnapshot};
use crate::review::{Accepted, ReviewSummary, Sides};
use crate::status::AgentSnapshot;

/// The ALPN of the service.
pub const AGENTS_ALPN: &[u8] = b"taco/agents/1";

/// What a node offers: the repositories agents can work in and the agents it can run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub node: String,
    pub repos: Vec<String>,
    pub kinds: Vec<String>,
}

/// Starts an agent. `kind` names an entry of the node's own list (the client never sends a
/// program or arguments), `repo` one of the repositories the node offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartSpec {
    pub name: String,
    pub kind: String,
    pub repo: String,
    /// The branch or commit the agent's branch starts from; the branch checked out in the
    /// repository when empty.
    pub base: String,
    /// Sent to the agent as its first prompt when not empty.
    pub task: String,
    /// Optional human-readable title (as typed, preserving non-ASCII characters). When `None`,
    /// the host derives it from the first non-empty line of `task`.
    #[serde(default)]
    pub title: Option<String>,
}

/// One line of an agent's activity log with its Unix timestamp in seconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityEntry {
    pub at: u64,
    pub text: String,
}

/// Information shown in the confirmation dialog before deleting an agent session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteInfo {
    pub agent: String,
    pub branch: String,
    pub base: String,
    pub unmerged_commits: usize,
    pub running: bool,
}

/// Outcome of deleting an agent session on the host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deleted {
    pub agent: String,
    pub branch: String,
    pub branch_deleted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentRequest {
    Info,
    List,
    /// The lines of an agent's activity from sequence number `since` on.
    Activity {
        agent: String,
        since: u64,
    },
    Approvals,
    Start(StartSpec),
    Stop {
        agent: String,
    },
    Prompt {
        agent: String,
        text: String,
    },
    Cancel {
        agent: String,
    },
    /// A signed [`ApprovalDecision`], in the bytes of `Signed::to_bytes`.
    Decide {
        signed: Vec<u8>,
    },
    Review {
        agent: String,
    },
    ReviewFile {
        agent: String,
        path: String,
    },
    Accept {
        agent: String,
        message: String,
    },
    /// Versioned presentation sync (appended so old devices and nodes keep wire compatibility).
    PresentSync {
        version: u16,
        agent: String,
        since: u64,
        ui: Option<UiSnapshot>,
    },
    /// Timestamped activity log entries from sequence number `since` on (appended for wire compatibility).
    ActivityLog {
        agent: String,
        since: u64,
    },
    /// Inspects a session's branch merge status before confirming deletion (appended for wire compatibility).
    DeleteInfo {
        agent: String,
    },
    /// Stops (if running), drops pending approvals, removes the session and worktree, and deletes
    /// the branch when merged or when `delete_branch` is true (appended for wire compatibility).
    Delete {
        agent: String,
        delete_branch: bool,
    },
    /// Restarts a stopped session in its existing worktree, loading the previous conversation when
    /// the adapter supports ACP `session/load` (appended for wire compatibility).
    Resume {
        agent: String,
        /// Optional agent kind override when no saved kind is recorded for a legacy worktree.
        kind: Option<String>,
    },
}

/// A request waiting for a person, with what the person needs to answer it. The nonce binds a
/// decision to this request; it is not a secret, only devices of the group see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingView {
    pub id: u64,
    pub nonce: u128,
    pub agent: String,
    pub title: String,
    pub kind: String,
    /// Relative to the agent's worktree where the agent's path lay inside it.
    pub paths: Vec<String>,
    pub outside_worktree: bool,
    pub options: Vec<PermissionOption>,
    pub edits: Vec<EditPreview>,
    /// Unix seconds on the node.
    pub since: u64,
}

impl PendingView {
    pub fn of(p: &Pending) -> Self {
        Self {
            id: p.id.0,
            nonce: p.nonce,
            agent: p.request.agent.clone(),
            title: p.request.tool.title.clone(),
            kind: p.request.tool.kind.as_str().to_owned(),
            paths: p.request.paths.clone(),
            outside_worktree: p.request.outside_worktree,
            options: p.request.options.clone(),
            edits: p.request.edits.clone(),
            since: p.since,
        }
    }

    /// The decision of this device for this request, ready to send.
    pub fn sign(&self, device: &DeviceKey, outcome: Outcome) -> Result<Vec<u8>, AgentError> {
        let decision = ApprovalDecision { request: crate::inbox::RequestId(self.id), nonce: self.nonce, outcome };
        let signed = Signed::sign(device, &decision).map_err(|e| AgentError::Protocol(e.to_string()))?;
        signed.to_bytes().map_err(|e| AgentError::Protocol(e.to_string()))
    }

    /// The option of the given kind, for the buttons of a panel.
    pub fn option(&self, kind: crate::model::OptionKind) -> Option<&PermissionOption> {
        self.options.iter().find(|o| o.kind == kind)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AgentResponse {
    Info(NodeInfo),
    Agents(Vec<AgentSnapshot>),
    Activity {
        lines: Vec<String>,
        next: u64,
    },
    Approvals(Vec<PendingView>),
    /// The request was done (start, stop, prompt, cancel).
    Done,
    /// A decision was taken for this request.
    Decided(u64),
    Review(ReviewSummary),
    File(Sides),
    Accepted(Accepted),
    /// The node refused or could not do it; the text is for the person.
    Error(String),
    /// Versioned presentation commands queued since `since` (appended for backward compatibility).
    PresentSync {
        version: u16,
        commands: Vec<PresentEnvelope>,
        next: u64,
    },
    /// Timestamped activity log entries from sequence number `since` on (appended for wire compatibility).
    ActivityLog {
        entries: Vec<ActivityEntry>,
        next: u64,
    },
    /// Merge status and details for the session delete confirmation dialog.
    DeleteInfo(DeleteInfo),
    /// The session and its worktree were removed.
    Deleted(Deleted),
    /// A stopped session was restarted in its existing worktree (appended for wire compatibility).
    Resumed {
        /// True when the agent loaded the previous conversation through ACP `session/load`.
        loaded_conversation: bool,
    },
}

pub fn encode_request(request: &AgentRequest) -> Result<Vec<u8>, AgentError> {
    postcard::to_stdvec(request).map_err(|e| AgentError::Protocol(format!("request does not encode: {e}")))
}

pub fn decode_request(bytes: &[u8]) -> Result<AgentRequest, AgentError> {
    postcard::from_bytes(bytes).map_err(|e| AgentError::Protocol(format!("request: {e}")))
}

pub fn encode_response(response: &AgentResponse) -> Result<Vec<u8>, AgentError> {
    postcard::to_stdvec(response).map_err(|e| AgentError::Protocol(format!("response does not encode: {e}")))
}

pub fn decode_response(bytes: &[u8]) -> Result<AgentResponse, AgentError> {
    postcard::from_bytes(bytes).map_err(|e| AgentError::Protocol(format!("response: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::OptionKind;

    #[test]
    fn requests_and_responses_round_trip() {
        let start = AgentRequest::Start(StartSpec {
            name: "a1".into(),
            kind: "fake".into(),
            repo: "demo".into(),
            base: String::new(),
            task: "do it".into(),
            title: Some("Do it".into()),
        });
        for r in [
            AgentRequest::Info,
            start,
            AgentRequest::Decide { signed: vec![1, 2, 3] },
            AgentRequest::Activity { agent: "a1".into(), since: 7 },
            AgentRequest::ActivityLog { agent: "a1".into(), since: 7 },
            AgentRequest::DeleteInfo { agent: "a1".into() },
            AgentRequest::Delete { agent: "a1".into(), delete_branch: false },
            AgentRequest::Resume { agent: "a1".into(), kind: None },
            AgentRequest::PresentSync {
                version: crate::present::PRESENT_PROTOCOL_VERSION,
                agent: "a1".into(),
                since: 2,
                ui: Some(UiSnapshot::default()),
            },
        ] {
            assert_eq!(decode_request(&encode_request(&r).unwrap()).unwrap(), r);
        }
        let present_resp = AgentResponse::PresentSync {
            version: crate::present::PRESENT_PROTOCOL_VERSION,
            commands: vec![PresentEnvelope {
                seq: 2,
                agent: "a1".into(),
                command: crate::present::PresentCommand::Clear { id: None },
            }],
            next: 3,
        };
        assert_eq!(decode_response(&encode_response(&present_resp).unwrap()).unwrap(), present_resp);
        let view = PendingView {
            id: 3,
            nonce: u128::MAX - 5,
            agent: "a1".into(),
            title: "edit x".into(),
            kind: "edit".into(),
            paths: vec!["x".into()],
            outside_worktree: false,
            options: vec![PermissionOption { id: "o".into(), name: "Allow".into(), kind: OptionKind::AllowOnce }],
            edits: vec![EditPreview::new("x", None, "y\n")],
            since: 9,
        };
        let answer = AgentResponse::Approvals(vec![view.clone()]);
        assert_eq!(decode_response(&encode_response(&answer).unwrap()).unwrap(), answer);
        assert!(view.option(OptionKind::AllowOnce).is_some() && view.option(OptionKind::RejectOnce).is_none());
        let resumed = AgentResponse::Resumed { loaded_conversation: true };
        assert_eq!(decode_response(&encode_response(&resumed).unwrap()).unwrap(), resumed);
        assert!(decode_request(&[0xff, 0xff, 0xff, 0xff]).is_err());
    }
}
