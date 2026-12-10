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
use crate::model::{EditPreview, Outcome, PermissionOption, SessionMode};
use crate::present::{PresentEnvelope, UiSnapshot};
use crate::publish::{PublishInfo, PullRequest, Pushed};
use crate::review::{Accepted, ReviewSummary, Sides};
use crate::status::AgentSnapshot;

/// The ALPN of the service.
pub const AGENTS_ALPN: &[u8] = b"taco/agents/1";

/// Protocol version of the agents wire service (`taco/agents/1`). Older nodes that do not advertise
/// a version are treated as version 1.
pub const AGENTS_PROTOCOL_VERSION: u32 = 5;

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
        ui: Option<Box<UiSnapshot>>,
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
    /// What a push or a pull request of the session's branch would do, for the confirmation
    /// dialog. `remote` `None` picks `origin` (appended for wire compatibility, protocol 4).
    PublishInfo {
        agent: String,
        remote: Option<String>,
    },
    /// `git push -u <remote> agent/<name>` on the node, after committing the agent's
    /// uncommitted work (appended for wire compatibility, protocol 4).
    Push {
        agent: String,
        remote: String,
    },
    /// `gh pr create` for the session's branch, which `remote` must have at its tip (appended
    /// for wire compatibility, protocol 4).
    OpenPullRequest {
        agent: String,
        remote: String,
    },
    /// Switches a running session to one of the modes its agent offers (appended for wire
    /// compatibility, protocol 5). Answered with `Done`.
    SetMode {
        agent: String,
        mode: SessionMode,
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
    /// The answer to [`AgentRequest::PublishInfo`] (appended for wire compatibility).
    PublishInfo(PublishInfo),
    /// The branch was pushed (appended for wire compatibility).
    Pushed(Pushed),
    /// A pull request was created (appended for wire compatibility).
    PullRequest(PullRequest),
}

pub fn encode_request(request: &AgentRequest) -> Result<Vec<u8>, AgentError> {
    postcard::to_stdvec(request).map_err(|e| AgentError::Protocol(format!("request does not encode: {e}")))
}

/// Legacy `StartSpec` without the trailing `title` field (protocol 1).
#[derive(Deserialize)]
struct LegacyStartSpec {
    name: String,
    kind: String,
    repo: String,
    base: String,
    task: String,
}

/// Legacy `AgentRequest` variant prefix for decoding `Start` requests from older clients whose
/// `StartSpec` omitted `title`.
#[derive(Deserialize)]
enum LegacyAgentRequest {
    _Info,
    _List,
    _Activity { _agent: String, _since: u64 },
    _Approvals,
    Start(LegacyStartSpec),
}

/// Legacy `AgentSnapshot` without `present_connected` and `title`.
#[derive(Deserialize)]
struct LegacyAgentSnapshotV1 {
    name: String,
    node: String,
    repo: String,
    branch: String,
    status: crate::status::AgentStatus,
    task: Option<String>,
    changed_files: Vec<String>,
    tokens: Option<crate::status::Tokens>,
    cost: Option<crate::model::Cost>,
    pending_approvals: usize,
    version: u64,
}

/// Legacy `AgentSnapshot` with `present_connected` but without `title`.
#[derive(Deserialize)]
struct LegacyAgentSnapshotV2 {
    name: String,
    node: String,
    repo: String,
    branch: String,
    status: crate::status::AgentStatus,
    task: Option<String>,
    changed_files: Vec<String>,
    tokens: Option<crate::status::Tokens>,
    cost: Option<crate::model::Cost>,
    pending_approvals: usize,
    version: u64,
    present_connected: bool,
}

/// Legacy `AgentSnapshot` with `present_connected` and `title` but without `kind` (protocol 2).
#[derive(Deserialize)]
struct LegacyAgentSnapshotV3 {
    name: String,
    node: String,
    repo: String,
    branch: String,
    status: crate::status::AgentStatus,
    task: Option<String>,
    changed_files: Vec<String>,
    tokens: Option<crate::status::Tokens>,
    cost: Option<crate::model::Cost>,
    pending_approvals: usize,
    version: u64,
    present_connected: bool,
    title: Option<String>,
}

/// Legacy `AgentSnapshot` with `kind` but without `mode` and `modes` (protocols 3 and 4).
#[derive(Deserialize)]
struct LegacyAgentSnapshotV4 {
    name: String,
    node: String,
    repo: String,
    branch: String,
    status: crate::status::AgentStatus,
    task: Option<String>,
    changed_files: Vec<String>,
    tokens: Option<crate::status::Tokens>,
    cost: Option<crate::model::Cost>,
    pending_approvals: usize,
    version: u64,
    present_connected: bool,
    title: Option<String>,
    kind: Option<String>,
}

#[derive(Deserialize)]
enum LegacyAgentResponseV4 {
    _Info(()),
    Agents(Vec<LegacyAgentSnapshotV4>),
}

#[derive(Deserialize)]
enum LegacyAgentResponseV1 {
    _Info(()),
    Agents(Vec<LegacyAgentSnapshotV1>),
}

#[derive(Deserialize)]
enum LegacyAgentResponseV2 {
    _Info(()),
    Agents(Vec<LegacyAgentSnapshotV2>),
}

#[derive(Deserialize)]
enum LegacyAgentResponseV3 {
    _Info(()),
    Agents(Vec<LegacyAgentSnapshotV3>),
}

pub fn decode_request(bytes: &[u8]) -> Result<AgentRequest, AgentError> {
    match postcard::from_bytes(bytes) {
        Ok(req) => Ok(req),
        Err(err) => {
            if let Ok(LegacyAgentRequest::Start(old)) = postcard::from_bytes(bytes) {
                return Ok(AgentRequest::Start(StartSpec {
                    name: old.name,
                    kind: old.kind,
                    repo: old.repo,
                    base: old.base,
                    task: old.task,
                    title: None,
                }));
            }
            Err(AgentError::Protocol(format!("request: {err}")))
        }
    }
}

pub fn encode_response(response: &AgentResponse) -> Result<Vec<u8>, AgentError> {
    postcard::to_stdvec(response).map_err(|e| AgentError::Protocol(format!("response does not encode: {e}")))
}

pub fn decode_response(bytes: &[u8]) -> Result<AgentResponse, AgentError> {
    match postcard::from_bytes(bytes) {
        Ok(resp) => Ok(resp),
        Err(err) => {
            if let Ok(LegacyAgentResponseV4::Agents(list)) = postcard::from_bytes(bytes) {
                return Ok(AgentResponse::Agents(
                    list.into_iter()
                        .map(|s| AgentSnapshot {
                            name: s.name,
                            node: s.node,
                            repo: s.repo,
                            branch: s.branch,
                            status: s.status,
                            task: s.task,
                            changed_files: s.changed_files,
                            tokens: s.tokens,
                            cost: s.cost,
                            pending_approvals: s.pending_approvals,
                            version: s.version,
                            present_connected: s.present_connected,
                            title: s.title,
                            kind: s.kind,
                            mode: None,
                            modes: Vec::new(),
                        })
                        .collect(),
                ));
            }
            if let Ok(LegacyAgentResponseV3::Agents(list)) = postcard::from_bytes(bytes) {
                return Ok(AgentResponse::Agents(
                    list.into_iter()
                        .map(|s| AgentSnapshot {
                            name: s.name,
                            node: s.node,
                            repo: s.repo,
                            branch: s.branch,
                            status: s.status,
                            task: s.task,
                            changed_files: s.changed_files,
                            tokens: s.tokens,
                            cost: s.cost,
                            pending_approvals: s.pending_approvals,
                            version: s.version,
                            present_connected: s.present_connected,
                            title: s.title,
                            kind: None,
                            mode: None,
                            modes: Vec::new(),
                        })
                        .collect(),
                ));
            }
            if let Ok(LegacyAgentResponseV2::Agents(list)) = postcard::from_bytes(bytes) {
                return Ok(AgentResponse::Agents(
                    list.into_iter()
                        .map(|s| AgentSnapshot {
                            name: s.name,
                            node: s.node,
                            repo: s.repo,
                            branch: s.branch,
                            status: s.status,
                            task: s.task,
                            changed_files: s.changed_files,
                            tokens: s.tokens,
                            cost: s.cost,
                            pending_approvals: s.pending_approvals,
                            version: s.version,
                            present_connected: s.present_connected,
                            title: None,
                            kind: None,
                            mode: None,
                            modes: Vec::new(),
                        })
                        .collect(),
                ));
            }
            if let Ok(LegacyAgentResponseV1::Agents(list)) = postcard::from_bytes(bytes) {
                return Ok(AgentResponse::Agents(
                    list.into_iter()
                        .map(|s| AgentSnapshot {
                            name: s.name,
                            node: s.node,
                            repo: s.repo,
                            branch: s.branch,
                            status: s.status,
                            task: s.task,
                            changed_files: s.changed_files,
                            tokens: s.tokens,
                            cost: s.cost,
                            pending_approvals: s.pending_approvals,
                            version: s.version,
                            present_connected: false,
                            title: None,
                            kind: None,
                            mode: None,
                            modes: Vec::new(),
                        })
                        .collect(),
                ));
            }
            Err(AgentError::Protocol(format!("response: {err}")))
        }
    }
}

/// Returns `true` when an error message from a node looks like a wire-level decode error caused by
/// talking to a device running an incompatible Taco version.
pub fn is_decode_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    message.starts_with("request: ")
        || message.starts_with("response: ")
        || lower.contains("hit the end of buffer")
        || lower.contains("expected more data")
        || lower.contains("serde_enum variant")
        || lower.contains("invalid enum")
        || lower.contains("unknown variant")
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
            AgentRequest::PublishInfo { agent: "a1".into(), remote: None },
            AgentRequest::Push { agent: "a1".into(), remote: "origin".into() },
            AgentRequest::OpenPullRequest { agent: "a1".into(), remote: "origin".into() },
            AgentRequest::SetMode { agent: "a1".into(), mode: SessionMode::AcceptEdits },
            AgentRequest::PresentSync {
                version: crate::present::PRESENT_PROTOCOL_VERSION,
                agent: "a1".into(),
                since: 2,
                ui: Some(Box::new(UiSnapshot::default())),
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
        for r in [
            AgentResponse::PublishInfo(crate::publish::PublishInfo {
                agent: "a1".into(),
                remote: Some("origin".into()),
                remote_url: "/srv/git/demo.git".into(),
                remotes: vec!["origin".into()],
                branch: "agent/a1".into(),
                base: "develop".into(),
                ahead: 2,
                uncommitted: 1,
                pushed: false,
                gh: true,
            }),
            AgentResponse::Pushed(crate::publish::Pushed {
                remote: "origin".into(),
                branch: "agent/a1".into(),
                commit: "0123abcd".into(),
                committed_files: 1,
            }),
            AgentResponse::PullRequest(crate::publish::PullRequest {
                url: "https://git.example/demo/pull/1".into(),
                base: "develop".into(),
                branch: "agent/a1".into(),
            }),
        ] {
            assert_eq!(decode_response(&encode_response(&r).unwrap()).unwrap(), r);
        }
        assert!(decode_request(&[0xff, 0xff, 0xff, 0xff]).is_err());
    }

    #[test]
    fn legacy_start_and_agent_snapshots_decode_with_default_optional_fields() {
        #[derive(Serialize)]
        struct OldStartSpec {
            name: String,
            kind: String,
            repo: String,
            base: String,
            task: String,
        }
        #[derive(Serialize)]
        enum OldReq {
            _Info,
            _List,
            _Activity,
            _Approvals,
            Start(OldStartSpec),
        }
        let old_bytes = postcard::to_stdvec(&OldReq::Start(OldStartSpec {
            name: "a1".into(),
            kind: "claude".into(),
            repo: "demo".into(),
            base: "main".into(),
            task: "hello".into(),
        }))
        .unwrap();
        let decoded = decode_request(&old_bytes).expect("legacy Start decodes");
        assert_eq!(
            decoded,
            AgentRequest::Start(StartSpec {
                name: "a1".into(),
                kind: "claude".into(),
                repo: "demo".into(),
                base: "main".into(),
                task: "hello".into(),
                title: None,
            })
        );

        // Forward compatibility: a new StartSpec with trailing `title` still decodes on a legacy reader.
        let new_bytes = encode_request(&AgentRequest::Start(StartSpec {
            name: "a1".into(),
            kind: "claude".into(),
            repo: "demo".into(),
            base: "main".into(),
            task: "hello".into(),
            title: Some("Hello".into()),
        }))
        .unwrap();
        let legacy: LegacyAgentRequest = postcard::from_bytes(&new_bytes).expect("old decoder ignores trailing title");
        assert!(matches!(legacy, LegacyAgentRequest::Start(s) if s.name == "a1" && s.task == "hello"));

        // Legacy AgentSnapshot without present_connected/title decodes cleanly into current AgentSnapshot.
        #[derive(Serialize)]
        struct OldSnap {
            name: String,
            node: String,
            repo: String,
            branch: String,
            status: crate::status::AgentStatus,
            task: Option<String>,
            changed_files: Vec<String>,
            tokens: Option<crate::status::Tokens>,
            cost: Option<crate::model::Cost>,
            pending_approvals: usize,
            version: u64,
        }
        #[derive(Serialize)]
        enum OldResp {
            _Info,
            Agents(Vec<OldSnap>),
        }
        let old_resp = postcard::to_stdvec(&OldResp::Agents(vec![OldSnap {
            name: "a1".into(),
            node: "beta".into(),
            repo: "demo".into(),
            branch: "agent/a1".into(),
            status: crate::status::AgentStatus::Idle,
            task: Some("hi".into()),
            changed_files: vec!["src/lib.rs".into()],
            tokens: None,
            cost: None,
            pending_approvals: 0,
            version: 1,
        }]))
        .unwrap();
        let AgentResponse::Agents(snaps) = decode_response(&old_resp).expect("legacy Agents decodes") else {
            panic!("expected Agents")
        };
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].name, "a1");
        assert!(!snaps[0].present_connected);
        assert_eq!(snaps[0].title, None);
        assert_eq!(snaps[0].kind, None);

        // Protocol-2 AgentSnapshot with present_connected and title (without kind) decodes cleanly.
        #[derive(Serialize)]
        struct V3Snap {
            name: String,
            node: String,
            repo: String,
            branch: String,
            status: crate::status::AgentStatus,
            task: Option<String>,
            changed_files: Vec<String>,
            tokens: Option<crate::status::Tokens>,
            cost: Option<crate::model::Cost>,
            pending_approvals: usize,
            version: u64,
            present_connected: bool,
            title: Option<String>,
        }
        #[derive(Serialize)]
        enum V3Resp {
            _Info,
            Agents(Vec<V3Snap>),
        }
        let v3_bytes = postcard::to_stdvec(&V3Resp::Agents(vec![V3Snap {
            name: "a2".into(),
            node: "beta".into(),
            repo: "demo".into(),
            branch: "agent/a2".into(),
            status: crate::status::AgentStatus::Idle,
            task: None,
            changed_files: Vec::new(),
            tokens: None,
            cost: None,
            pending_approvals: 0,
            version: 2,
            present_connected: true,
            title: Some("A2 title".into()),
        }]))
        .unwrap();
        let AgentResponse::Agents(snaps_v3) = decode_response(&v3_bytes).expect("v3 Agents decodes") else {
            panic!("expected Agents")
        };
        assert_eq!(snaps_v3[0].name, "a2");
        assert!(snaps_v3[0].present_connected);
        assert_eq!(snaps_v3[0].title.as_deref(), Some("A2 title"));
        assert_eq!(snaps_v3[0].kind, None);
        // Protocol-4 AgentSnapshot with kind (without mode and modes) decodes cleanly.
        #[derive(Serialize)]
        struct V4Snap {
            name: String,
            node: String,
            repo: String,
            branch: String,
            status: crate::status::AgentStatus,
            task: Option<String>,
            changed_files: Vec<String>,
            tokens: Option<crate::status::Tokens>,
            cost: Option<crate::model::Cost>,
            pending_approvals: usize,
            version: u64,
            present_connected: bool,
            title: Option<String>,
            kind: Option<String>,
        }
        #[derive(Serialize)]
        enum V4Resp {
            _Info,
            Agents(Vec<V4Snap>),
        }
        let v4_bytes = postcard::to_stdvec(&V4Resp::Agents(vec![V4Snap {
            name: "a3".into(),
            node: "beta".into(),
            repo: "demo".into(),
            branch: "agent/a3".into(),
            status: crate::status::AgentStatus::Idle,
            task: None,
            changed_files: Vec::new(),
            tokens: None,
            cost: None,
            pending_approvals: 0,
            version: 3,
            present_connected: false,
            title: None,
            kind: Some("claude".into()),
        }]))
        .unwrap();
        let AgentResponse::Agents(snaps_v4) = decode_response(&v4_bytes).expect("v4 Agents decodes") else {
            panic!("expected Agents")
        };
        assert_eq!(snaps_v4[0].kind.as_deref(), Some("claude"));
        assert_eq!((snaps_v4[0].mode, snaps_v4[0].modes.len()), (None, 0));
        assert!(is_decode_error("request: Hit the end of buffer, expected more data"));
        assert!(!is_decode_error("no agent named `a1` on this node"));
    }
}
