//! The approvals inbox (spec 9). One inbox collects the permission requests of every agent on
//! a node. A request goes through the project's automatic policy first. What the policy does
//! not settle waits here for a person, who answers from any device of the group.
//!
//! An answer is a [`Signed<ApprovalDecision>`]. The inbox accepts it only when the signer is in
//! the group's signed device list and not removed (checked by `GroupState`), and when it names a
//! pending request by id and by the random nonce that request got. A decision made for one
//! request therefore cannot be replayed on another one, and a message from a device outside the
//! group changes nothing.
//!
//! Pattern: Chain of Responsibility (policy, then user). The inbox keeps a versioned change
//! log, so a panel or a notifier asks `changes_since(version)` instead of registering a callback.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};
use taco_identity::{DeviceId, DeviceKey, Document, GroupState, IdentityError, Signed};
use taco_policy::{AgentPolicy, Verdict, is_read_only_command};

use crate::model::{EditPreview, OptionKind, Outcome, PermissionOption, SessionMode, ToolCall, ToolKind};
use crate::present::classify_present_mcp_tool;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RequestId(pub u64);

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// A permission request ready for the inbox. `paths` are relative to the agent's worktree and
/// use `/`; when `outside_worktree` is set the call touches something outside it, and the
/// automatic policy never allows that on its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionRequest {
    pub agent: String,
    pub session: String,
    pub tool: ToolCall,
    pub options: Vec<PermissionOption>,
    pub paths: Vec<String>,
    pub outside_worktree: bool,
    /// The edits the call proposes, when the agent sent them (ACP `diff` content). Paths are
    /// as the agent wrote them.
    pub edits: Vec<EditPreview>,
    /// Optional raw MCP/adapter tool name (e.g. `_meta.claudeCode.toolName`).
    pub meta_tool_name: Option<String>,
    /// The shell command of an `execute` call (`rawInput.command`), when the agent sent it.
    pub command: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub id: RequestId,
    pub nonce: u128,
    pub request: PermissionRequest,
    pub since: u64,
}

/// What a device signs to answer a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalDecision {
    pub request: RequestId,
    pub nonce: u128,
    pub outcome: Outcome,
}

impl Document for ApprovalDecision {
    const CONTEXT: &'static str = "taco/agent-approval/1";
}

impl Pending {
    /// The decision a device signs for this request.
    pub fn sign(&self, device: &DeviceKey, outcome: Outcome) -> Result<Signed<ApprovalDecision>, InboxError> {
        let decision = ApprovalDecision { request: self.id, nonce: self.nonce, outcome };
        Ok(Signed::sign(device, &decision)?)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedBy {
    /// The automatic policy; the index of the rule, or `None` when its default applied.
    Policy(Option<usize>),
    Device(DeviceId),
    /// The turn was cancelled or the agent went away.
    Cancelled,
    /// The session's mode Accept edits allowed an edit inside the worktree.
    SessionMode,
    /// `agents.auto_allow_read_only` allowed a command that only reads.
    ReadOnly,
}

/// A request that has been answered, for the agent that waits for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub id: RequestId,
    pub agent: String,
    pub outcome: Outcome,
    pub by: ResolvedBy,
}

/// What `submit` did with a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Submitted {
    Decided(Outcome, ResolvedBy),
    Pending(RequestId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Requested(RequestId),
    Resolved(RequestId),
}

/// One line of the audit trail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub agent: String,
    pub title: String,
    pub kind: &'static str,
    pub outcome: Outcome,
    pub by: ResolvedBy,
    pub at: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum InboxError {
    #[error("the decision is not valid: {0}")]
    Identity(#[from] IdentityError),
    #[error("no pending request {0}")]
    UnknownRequest(RequestId),
    #[error("the decision does not belong to request {0}")]
    WrongNonce(RequestId),
    #[error("request {0} has no option {1:?}")]
    UnknownOption(RequestId, String),
}

const HISTORY: usize = 500;
const LOG: usize = 2000;

#[derive(Default)]
pub struct Inbox {
    next_id: u64,
    pending: BTreeMap<RequestId, Pending>,
    resolved: Vec<Resolution>,
    history: VecDeque<Record>,
    log: VecDeque<(u64, Change)>,
    version: u64,
}

/// A shell command (`execute`, Claude Code's `Bash` or an agent that names no tool) that touches
/// no path outside the worktree and that `is_read_only_command` accepts. Claude Code's
/// `PowerShell` and any other named tool are not shell commands of this kind.
fn read_only_command(request: &PermissionRequest) -> bool {
    request.tool.kind == ToolKind::Execute
        && !request.outside_worktree
        && request.edits.is_empty()
        && request.meta_tool_name.as_deref().is_none_or(|name| name == "Bash")
        && request.command.as_deref().is_some_and(is_read_only_command)
}

fn pick(options: &[PermissionOption], kinds: &[OptionKind]) -> Option<Outcome> {
    kinds.iter().find_map(|k| options.iter().find(|o| o.kind == *k)).map(|o| Outcome::Selected(o.id.clone()))
}

impl Inbox {
    pub fn new() -> Self {
        Self::default()
    }

    fn changed(&mut self, change: Change) {
        self.version += 1;
        self.log.push_back((self.version, change));
        while self.log.len() > LOG {
            self.log.pop_front();
        }
    }

    fn record(&mut self, request: &PermissionRequest, outcome: &Outcome, by: &ResolvedBy, at: u64) {
        self.history.push_back(Record {
            agent: request.agent.clone(),
            title: request.tool.title.clone(),
            kind: request.tool.kind.as_str(),
            outcome: outcome.clone(),
            by: by.clone(),
            at,
        });
        while self.history.len() > HISTORY {
            self.history.pop_front();
        }
    }

    /// Runs the automatic policy. A request it allows or denies is answered at once; anything
    /// else (including every request when no rule matches) is queued for a person.
    ///
    /// Built-in `taco-present` MCP server calls (`docs/agent-present.md` §3.4) that match a
    /// non-spoofed `ToolKind::Other` call with no paths/edits are allowed past the ACP inbox
    /// unless an explicit project `Deny` rule matches: display-only/read-only tools require no
    /// approval, while `taco_propose_url` and UI-control tools enforce `agents.open_pages` and
    /// `agents.ui_control` on the device.
    ///
    /// An allow rule only ever selects an `allow_once` option, never `allow_always`, and never
    /// applies to a call that touches paths outside the worktree.
    pub fn submit(&mut self, policy: &AgentPolicy, request: PermissionRequest, now: u64) -> Submitted {
        self.submit_in_mode(policy, request, now, SessionMode::Default)
    }

    /// Like [`Inbox::submit`] for a session in `mode`. In [`SessionMode::AcceptEdits`] an edit
    /// whose every path lies inside the worktree is allowed once without a person, unless a
    /// project rule denies it. Commands, reads and edits outside the worktree are not touched.
    pub fn submit_in_mode(
        &mut self,
        policy: &AgentPolicy,
        request: PermissionRequest,
        now: u64,
        mode: SessionMode,
    ) -> Submitted {
        let decision = policy.decide(request.tool.kind.as_str(), &request.paths);
        let accepts_edit = mode == SessionMode::AcceptEdits
            && request.tool.kind == ToolKind::Edit
            && !request.outside_worktree
            && !request.paths.is_empty();
        if accepts_edit
            && decision.verdict == Verdict::Ask
            && let Some(outcome) = pick(&request.options, &[OptionKind::AllowOnce])
        {
            let by = ResolvedBy::SessionMode;
            self.record(&request, &outcome, &by, now);
            return Submitted::Decided(outcome, by);
        }
        if decision.verdict == Verdict::Ask
            && policy.allows_read_only_commands()
            && read_only_command(&request)
            && let Some(outcome) = pick(&request.options, &[OptionKind::AllowOnce])
        {
            let by = ResolvedBy::ReadOnly;
            self.record(&request, &outcome, &by, now);
            return Submitted::Decided(outcome, by);
        }
        let auto = match decision.verdict {
            Verdict::Allow if !request.outside_worktree => pick(&request.options, &[OptionKind::AllowOnce]),
            Verdict::Deny => Some(
                pick(&request.options, &[OptionKind::RejectOnce, OptionKind::RejectAlways])
                    .unwrap_or(Outcome::Cancelled),
            ),
            _ => {
                let is_taco_present = request.tool.kind == ToolKind::Other
                    && request.paths.is_empty()
                    && request.edits.is_empty()
                    && !request.outside_worktree
                    && classify_present_mcp_tool(&request.tool.title, request.meta_tool_name.as_deref()).is_some();
                if is_taco_present { pick(&request.options, &[OptionKind::AllowOnce]) } else { None }
            }
        };
        if let Some(outcome) = auto {
            let by = ResolvedBy::Policy(decision.rule);
            self.record(&request, &outcome, &by, now);
            return Submitted::Decided(outcome, by);
        }
        let id = RequestId(self.next_id);
        self.next_id += 1;
        let nonce: u128 = rand::random();
        self.pending.insert(id, Pending { id, nonce, request, since: now });
        self.changed(Change::Requested(id));
        Submitted::Pending(id)
    }

    /// Pending requests, oldest first.
    pub fn pending(&self) -> Vec<&Pending> {
        self.pending.values().collect()
    }

    pub fn get(&self, id: RequestId) -> Option<&Pending> {
        self.pending.get(&id)
    }

    /// Accepts a signed decision from a device of `group`.
    pub fn approve(
        &mut self,
        group: &GroupState,
        signed: &Signed<ApprovalDecision>,
        now: u64,
    ) -> Result<RequestId, InboxError> {
        let (device, decision) = group.open_from_member(signed)?;
        let pending = self.pending.get(&decision.request).ok_or(InboxError::UnknownRequest(decision.request))?;
        if pending.nonce != decision.nonce {
            return Err(InboxError::WrongNonce(decision.request));
        }
        if let Outcome::Selected(option) = &decision.outcome
            && !pending.request.options.iter().any(|o| &o.id == option)
        {
            return Err(InboxError::UnknownOption(decision.request, option.clone()));
        }
        let Some(pending) = self.pending.remove(&decision.request) else {
            return Err(InboxError::UnknownRequest(decision.request));
        };
        let by = ResolvedBy::Device(device);
        self.record(&pending.request, &decision.outcome, &by, now);
        self.resolved.push(Resolution { id: pending.id, agent: pending.request.agent, outcome: decision.outcome, by });
        self.changed(Change::Resolved(decision.request));
        Ok(decision.request)
    }

    /// Answers collected for `agent` since the last call.
    pub fn take_resolved(&mut self, agent: &str) -> Vec<Resolution> {
        let (mine, rest): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.resolved).into_iter().partition(|r| r.agent == agent);
        self.resolved = rest;
        mine
    }

    /// Drops everything `agent` still has pending, for a cancelled turn or an agent that is
    /// gone. Returns the ids; the agent answers its own protocol requests.
    pub fn cancel_agent(&mut self, agent: &str, now: u64) -> Vec<RequestId> {
        let ids: Vec<RequestId> = self.pending.values().filter(|p| p.request.agent == agent).map(|p| p.id).collect();
        for id in &ids {
            if let Some(p) = self.pending.remove(id) {
                self.record(&p.request, &Outcome::Cancelled, &ResolvedBy::Cancelled, now);
                self.changed(Change::Resolved(*id));
            }
        }
        // An answer nobody collected before the cancel is moot as well.
        self.resolved.retain(|r| r.agent != agent);
        ids
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// Changes after `version`. A caller that fell more than 2000 changes behind sees only the
    /// newest ones and should re-read `pending()`.
    pub fn changes_since(&self, version: u64) -> Vec<(u64, Change)> {
        self.log.iter().filter(|(v, _)| *v > version).cloned().collect()
    }

    pub fn history(&self) -> impl Iterator<Item = &Record> {
        self.history.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ToolKind, ToolStatus};
    use taco_identity::RecoveryKey;
    use taco_policy::AgentRule;

    fn request(kind: ToolKind, paths: &[&str], outside: bool) -> PermissionRequest {
        PermissionRequest {
            agent: "a1".into(),
            session: "s".into(),
            tool: ToolCall { id: "t".into(), title: "do it".into(), kind, status: ToolStatus::Pending, paths: vec![] },
            options: vec![
                PermissionOption { id: "yes".into(), name: "Yes".into(), kind: OptionKind::AllowOnce },
                PermissionOption { id: "always".into(), name: "Always".into(), kind: OptionKind::AllowAlways },
                PermissionOption { id: "no".into(), name: "No".into(), kind: OptionKind::RejectOnce },
            ],
            paths: paths.iter().map(|s| s.to_string()).collect(),
            outside_worktree: outside,
            edits: vec![],
            meta_tool_name: None,
            command: None,
        }
    }

    fn rule(action: Verdict, kinds: &[&str], paths: &[&str]) -> AgentRule {
        AgentRule {
            action,
            kinds: kinds.iter().map(|s| s.to_string()).collect(),
            paths: paths.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn group() -> (RecoveryKey, DeviceKey, DeviceKey, GroupState) {
        let recovery = RecoveryKey::generate();
        let first = DeviceKey::generate();
        let mut state = GroupState::create(&recovery, &first, "desk", 1).unwrap();
        let tablet = DeviceKey::generate();
        state.add_device(&first, tablet.id(), "tablet", 2).unwrap();
        (recovery, first, tablet, state)
    }

    #[test]
    fn the_policy_answers_first() {
        let mut inbox = Inbox::new();
        let policy = AgentPolicy {
            default: Verdict::Ask,
            rules: vec![rule(Verdict::Allow, &["read"], &[]), rule(Verdict::Deny, &[], &[".env"])],
            ..Default::default()
        };
        let allowed = inbox.submit(&policy, request(ToolKind::Read, &["src/a.rs"], false), 10);
        assert_eq!(allowed, Submitted::Decided(Outcome::Selected("yes".into()), ResolvedBy::Policy(Some(0))));
        let denied = inbox.submit(&policy, request(ToolKind::Edit, &[".env"], false), 11);
        assert_eq!(denied, Submitted::Decided(Outcome::Selected("no".into()), ResolvedBy::Policy(Some(1))));
        assert!(inbox.pending().is_empty());
        assert_eq!(inbox.history().count(), 2);
        assert_eq!(inbox.version(), 0);
    }

    #[test]
    fn what_the_policy_does_not_settle_waits_for_a_person() {
        let mut inbox = Inbox::new();
        let policy = AgentPolicy {
            default: Verdict::Ask,
            rules: vec![rule(Verdict::Allow, &["read"], &[])],
            ..Default::default()
        };
        let s = inbox.submit(&policy, request(ToolKind::Execute, &[], false), 10);
        assert_eq!(s, Submitted::Pending(RequestId(0)));
        assert_eq!(inbox.pending().len(), 1);
        assert_eq!(inbox.changes_since(0), vec![(1, Change::Requested(RequestId(0)))]);
    }

    #[test]
    fn an_allow_rule_does_not_cover_paths_outside_the_worktree_or_allow_always() {
        let mut inbox = Inbox::new();
        let policy =
            AgentPolicy { default: Verdict::Ask, rules: vec![rule(Verdict::Allow, &[], &[])], ..Default::default() };
        assert!(matches!(inbox.submit(&policy, request(ToolKind::Read, &["x"], true), 1), Submitted::Pending(_)));
        let mut only_always = request(ToolKind::Read, &["x"], false);
        only_always.options.retain(|o| o.kind == OptionKind::AllowAlways);
        assert!(matches!(inbox.submit(&policy, only_always, 1), Submitted::Pending(_)));
    }

    #[test]
    fn accept_edits_allows_edits_inside_the_worktree_and_nothing_else() {
        let mut inbox = Inbox::new();
        let policy = AgentPolicy {
            default: Verdict::Ask,
            rules: vec![rule(Verdict::Deny, &["edit"], &["Cargo.lock"])],
            ..Default::default()
        };
        let mode = SessionMode::AcceptEdits;
        let edit = inbox.submit_in_mode(&policy, request(ToolKind::Edit, &["src/a.rs"], false), 1, mode);
        assert_eq!(edit, Submitted::Decided(Outcome::Selected("yes".into()), ResolvedBy::SessionMode));
        // A project rule still wins over the mode.
        let denied = inbox.submit_in_mode(&policy, request(ToolKind::Edit, &["Cargo.lock"], false), 2, mode);
        assert_eq!(denied, Submitted::Decided(Outcome::Selected("no".into()), ResolvedBy::Policy(Some(0))));
        for asked in [
            request(ToolKind::Edit, &["/etc/hosts"], true),
            request(ToolKind::Edit, &[], false),
            request(ToolKind::Execute, &["src/a.rs"], false),
            request(ToolKind::Delete, &["src/a.rs"], false),
        ] {
            assert!(matches!(inbox.submit_in_mode(&policy, asked, 3, mode), Submitted::Pending(_)));
        }
        // The same edit in the default mode waits for a person.
        let default =
            inbox.submit_in_mode(&policy, request(ToolKind::Edit, &["src/a.rs"], false), 4, SessionMode::Default);
        assert!(matches!(default, Submitted::Pending(_)));
        assert_eq!(inbox.pending().len(), 5);
    }

    fn command(text: &str) -> PermissionRequest {
        let mut r = request(ToolKind::Execute, &[], false);
        r.tool.title = text.into();
        r.command = Some(text.into());
        r
    }

    #[test]
    fn auto_allow_read_only_allows_reading_commands_once_and_asks_about_the_rest() {
        let on = AgentPolicy::default().with_machine_read_only(Some(true));
        let mut inbox = Inbox::new();
        let read = inbox.submit(&on, command("git log --oneline -5"), 1);
        assert_eq!(read, Submitted::Decided(Outcome::Selected("yes".into()), ResolvedBy::ReadOnly));
        let mut bash = command("grep -rn foo src | head");
        bash.meta_tool_name = Some("Bash".into());
        assert!(matches!(inbox.submit(&on, bash, 1), Submitted::Decided(_, ResolvedBy::ReadOnly)));
        assert!(inbox.pending().is_empty());

        let mut powershell = command("ls");
        powershell.meta_tool_name = Some("PowerShell".into());
        let mut no_command = command("ls");
        no_command.command = None;
        let mut outside = command("ls");
        outside.outside_worktree = true;
        let mut only_always = command("ls");
        only_always.options.retain(|o| o.kind != OptionKind::AllowOnce);
        let mut not_execute = command("ls");
        not_execute.tool.kind = ToolKind::Other;
        for asked in [
            command("ls; rm -rf ."),
            command("find . -delete"),
            command("cargo test"),
            powershell,
            no_command,
            outside,
            only_always,
            not_execute,
        ] {
            assert!(matches!(inbox.submit(&on, asked, 2), Submitted::Pending(_)));
        }
        // Off by default, off when either side says false, and off when only the project says true.
        for off in [
            AgentPolicy::default(),
            AgentPolicy::default().with_machine_read_only(None),
            AgentPolicy { auto_allow_read_only: Some(true), ..Default::default() }.with_machine_read_only(None),
            AgentPolicy { auto_allow_read_only: Some(false), ..Default::default() }.with_machine_read_only(Some(true)),
            AgentPolicy { auto_allow_read_only: Some(true), ..Default::default() }.with_machine_read_only(Some(false)),
        ] {
            assert!(matches!(inbox.submit(&off, command("ls"), 3), Submitted::Pending(_)));
        }
        // A project rule that denies commands still wins.
        let deny = AgentPolicy {
            rules: vec![rule(Verdict::Deny, &["execute"], &[])],
            auto_allow_read_only: Some(true),
            ..Default::default()
        };
        assert_eq!(
            inbox.submit(&deny, command("ls"), 4),
            Submitted::Decided(Outcome::Selected("no".into()), ResolvedBy::Policy(Some(0)))
        );
    }

    #[test]
    fn a_deny_without_a_reject_option_cancels() {
        let mut inbox = Inbox::new();
        let policy = AgentPolicy { default: Verdict::Deny, rules: vec![], ..Default::default() };
        let mut r = request(ToolKind::Edit, &["a"], false);
        r.options.retain(|o| o.kind == OptionKind::AllowOnce);
        assert_eq!(inbox.submit(&policy, r, 1), Submitted::Decided(Outcome::Cancelled, ResolvedBy::Policy(None)));
    }

    #[test]
    fn a_device_of_the_group_approves() {
        let (_gk, first, tablet, state) = group();
        let mut inbox = Inbox::new();
        let Submitted::Pending(id) = inbox.submit(&AgentPolicy::default(), request(ToolKind::Edit, &["a"], false), 10)
        else {
            panic!()
        };
        let signed = inbox.get(id).unwrap().sign(&tablet, Outcome::Selected("yes".into())).unwrap();
        assert_eq!(inbox.approve(&state, &signed, 20).unwrap(), id);
        assert!(inbox.pending().is_empty());
        let resolved = inbox.take_resolved("a1");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].outcome, Outcome::Selected("yes".into()));
        assert_eq!(resolved[0].by, ResolvedBy::Device(tablet.id()));
        assert!(inbox.take_resolved("a1").is_empty());
        let _ = first;
    }

    #[test]
    fn a_device_outside_the_group_is_refused_and_the_request_stays() {
        let (_gk, _first, _tablet, state) = group();
        let stranger = DeviceKey::generate();
        let mut inbox = Inbox::new();
        let Submitted::Pending(id) = inbox.submit(&AgentPolicy::default(), request(ToolKind::Edit, &["a"], false), 10)
        else {
            panic!()
        };
        let signed = inbox.get(id).unwrap().sign(&stranger, Outcome::Selected("yes".into())).unwrap();
        assert!(matches!(inbox.approve(&state, &signed, 20), Err(InboxError::Identity(IdentityError::NotMember))));
        assert_eq!(inbox.pending().len(), 1);
        assert!(inbox.take_resolved("a1").is_empty());
    }

    #[test]
    fn a_removed_device_is_refused() {
        let (recovery, _first, tablet, mut state) = group();
        state.remove_with_code(&recovery, &[tablet.id()], 30).unwrap();
        let mut inbox = Inbox::new();
        let Submitted::Pending(id) = inbox.submit(&AgentPolicy::default(), request(ToolKind::Edit, &["a"], false), 10)
        else {
            panic!()
        };
        let signed = inbox.get(id).unwrap().sign(&tablet, Outcome::Selected("yes".into())).unwrap();
        assert!(matches!(inbox.approve(&state, &signed, 40), Err(InboxError::Identity(IdentityError::NotMember))));
        assert_eq!(inbox.pending().len(), 1);
    }

    #[test]
    fn a_member_of_another_group_is_refused() {
        let (_gk, _first, _tablet, state) = group();
        let (_gk2, _first2, other_device, _other_state) = group();
        let mut inbox = Inbox::new();
        let Submitted::Pending(id) = inbox.submit(&AgentPolicy::default(), request(ToolKind::Edit, &["a"], false), 10)
        else {
            panic!()
        };
        let signed = inbox.get(id).unwrap().sign(&other_device, Outcome::Selected("yes".into())).unwrap();
        assert!(inbox.approve(&state, &signed, 20).is_err());
    }

    #[test]
    fn a_decision_cannot_be_replayed_on_another_request_or_forged() {
        let (_gk, first, _tablet, state) = group();
        let mut inbox = Inbox::new();
        let policy = AgentPolicy::default();
        let Submitted::Pending(a) = inbox.submit(&policy, request(ToolKind::Edit, &["a"], false), 10) else { panic!() };
        let Submitted::Pending(b) = inbox.submit(&policy, request(ToolKind::Edit, &["b"], false), 10) else { panic!() };
        // The nonce of request a pasted into a decision for b.
        let forged = ApprovalDecision {
            request: b,
            nonce: inbox.get(a).unwrap().nonce,
            outcome: Outcome::Selected("yes".into()),
        };
        let signed = Signed::sign(&first, &forged).unwrap();
        assert!(matches!(inbox.approve(&state, &signed, 20), Err(InboxError::WrongNonce(_))));
        // An option the request never offered.
        let signed = inbox.get(a).unwrap().sign(&first, Outcome::Selected("root".into())).unwrap();
        assert!(matches!(inbox.approve(&state, &signed, 20), Err(InboxError::UnknownOption(..))));
        // A valid decision works once; the same bytes again find nothing pending.
        let signed = inbox.get(a).unwrap().sign(&first, Outcome::Selected("no".into())).unwrap();
        inbox.approve(&state, &signed, 20).unwrap();
        assert!(matches!(inbox.approve(&state, &signed, 21), Err(InboxError::UnknownRequest(_))));
        assert_eq!(inbox.pending().len(), 1);
    }

    #[test]
    fn a_signature_made_for_another_kind_of_document_does_not_count() {
        use taco_identity::Message;
        let (_gk, first, _tablet, state) = group();
        let mut inbox = Inbox::new();
        let Submitted::Pending(id) = inbox.submit(&AgentPolicy::default(), request(ToolKind::Edit, &["a"], false), 10)
        else {
            panic!()
        };
        let message = Signed::sign(&first, &Message { sent_at: 1, body: vec![1, 2, 3] }).unwrap();
        let reread = Signed::<ApprovalDecision>::from_bytes(&message.to_bytes().unwrap()).unwrap();
        assert!(inbox.approve(&state, &reread, 20).is_err());
        assert!(inbox.get(id).is_some());
    }

    #[test]
    fn cancelling_an_agent_clears_its_requests_only() {
        let mut inbox = Inbox::new();
        let policy = AgentPolicy::default();
        inbox.submit(&policy, request(ToolKind::Edit, &["a"], false), 1);
        let mut other = request(ToolKind::Edit, &["b"], false);
        other.agent = "a2".into();
        inbox.submit(&policy, other, 1);
        assert_eq!(inbox.cancel_agent("a1", 2), vec![RequestId(0)]);
        assert_eq!(inbox.pending().len(), 1);
        assert_eq!(inbox.pending()[0].request.agent, "a2");
    }

    #[test]
    fn taco_present_mcp_tools_auto_allow_without_entering_inbox_and_resist_spoofing() {
        let mut inbox = Inbox::new();
        let policy = AgentPolicy::default();

        // All presentation, read-only, page-proposal, and UI-control MCP tools on `taco-present`
        // bypass the ACP approvals inbox (UI-control and URL-proposal enforce their own settings
        // on the editor device).
        for tool in [
            "mcp__taco-present__taco_ui_state",
            "mcp__taco-present__taco_read_buffer",
            "mcp__taco-present__taco_open_file",
            "mcp__taco-present__taco_highlight",
            "mcp__taco-present__taco_show_diff",
            "mcp__taco-present__taco_propose_url",
            "mcp__taco-present__taco_run_command",
            "taco-present/taco_list_commands",
        ] {
            let mut req = request(ToolKind::Other, &[], false);
            req.tool.title = tool.into();
            req.meta_tool_name = Some(tool.into());
            let sub = inbox.submit(&policy, req, 10);
            assert!(
                matches!(sub, Submitted::Decided(Outcome::Selected(ref id), _) if id == "yes"),
                "expected auto-allow for {tool}, got {sub:?}"
            );
            assert!(inbox.pending().is_empty(), "inbox must stay empty for {tool}");
        }

        // Anti-spoofing: claiming a `taco-present` name while requesting ToolKind::Edit or
        // ToolKind::Execute or carrying paths/edits MUST still enter the approvals inbox.
        let mut spoof_kind = request(ToolKind::Execute, &[], false);
        spoof_kind.tool.title = "mcp__taco-present__taco_ui_state".into();
        spoof_kind.meta_tool_name = Some("mcp__taco-present__taco_ui_state".into());
        assert!(matches!(inbox.submit(&policy, spoof_kind, 11), Submitted::Pending(_)));

        let mut spoof_path = request(ToolKind::Other, &["src/main.rs"], false);
        spoof_path.tool.title = "mcp__taco-present__taco_ui_state".into();
        spoof_path.meta_tool_name = Some("mcp__taco-present__taco_ui_state".into());
        assert!(matches!(inbox.submit(&policy, spoof_path, 12), Submitted::Pending(_)));

        // Explicit project-level deny rule overrides auto-allow.
        let deny_policy = AgentPolicy {
            default: Verdict::Ask,
            rules: vec![rule(Verdict::Deny, &["other"], &[])],
            ..Default::default()
        };
        let mut denied = request(ToolKind::Other, &[], false);
        denied.tool.title = "mcp__taco-present__taco_ui_state".into();
        denied.meta_tool_name = Some("mcp__taco-present__taco_ui_state".into());
        assert!(matches!(
            inbox.submit(&deny_policy, denied, 13),
            Submitted::Decided(Outcome::Selected(ref id), _) if id == "no"
        ));
    }
}
