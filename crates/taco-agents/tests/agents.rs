//! The agents core against a scripted ACP agent (`fake-agent/`) in real git worktrees.
//! Needs `git` on the PATH; without it the tests say so and pass, unless `TACO_REQUIRE_GIT` is set.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use taco_agents::worktree::changed_files;
use taco_agents::{
    Agent, AgentError, AgentEvent, AgentSpec, AgentStatus, Inbox, InboxError, Outcome, StopReason, Submitted,
    WorktreeManager,
};
use taco_identity::{DeviceKey, GroupState, RecoveryKey};
use taco_policy::{AgentPolicy, AgentRule, Verdict};

const FAKE: &str = env!("CARGO_BIN_EXE_taco-fake-acp-agent");
const NOW: u64 = 1_000;

fn have_git() -> bool {
    let ok = Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success());
    if !ok {
        assert!(std::env::var_os("TACO_REQUIRE_GIT").is_none(), "git is missing");
        eprintln!("skipped: git not found");
    }
    ok
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test User", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A repository with one commit, and a directory for worktrees next to it.
struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    manager: WorktreeManager,
}

impl Fixture {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "agents-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "demo\n").unwrap();
        std::fs::write(repo.join(".env"), "SECRET=fake\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let manager = WorktreeManager::new(&repo, root.join("worktrees"));
        Self { root, repo, manager }
    }

    fn start(&self, name: &str, policy: AgentPolicy) -> Agent {
        self.start_with(name, policy, &[])
    }

    fn start_with(&self, name: &str, policy: AgentPolicy, env: &[(&str, &str)]) -> Agent {
        self.try_start(name, policy, env, FAKE).unwrap()
    }

    fn try_start(
        &self,
        name: &str,
        policy: AgentPolicy,
        env: &[(&str, &str)],
        program: &str,
    ) -> Result<Agent, AgentError> {
        let worktree = self.manager.create(name, "main").unwrap();
        let mut command = taco_exec::Command::new(program, &[]);
        command.env = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let spec = AgentSpec { name: name.into(), command, node: "desk".into(), repo: "demo".into(), title: None };
        Agent::start(spec, worktree, policy, Duration::from_secs(20))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct Devices {
    desktop: DeviceKey,
    tablet: DeviceKey,
    group: GroupState,
}

fn devices() -> Devices {
    let recovery = RecoveryKey::generate();
    let desktop = DeviceKey::generate();
    let mut group = GroupState::create(&recovery, &desktop, "desktop", 1).unwrap();
    let tablet = DeviceKey::generate();
    group.add_device(&desktop, tablet.id(), "tablet", 2).unwrap();
    Devices { desktop, tablet, group }
}

/// Pumps until `done` holds, and fails the test after 30 seconds.
fn pump_until(agent: &mut Agent, inbox: &mut Inbox, mut done: impl FnMut(&Agent, &Inbox) -> bool) -> Vec<AgentEvent> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut events = Vec::new();
    while !done(agent, inbox) {
        assert!(Instant::now() < deadline, "timed out; status {:?}", agent.status());
        events.extend(agent.pump(inbox, NOW, Duration::from_millis(100)).unwrap());
    }
    events
}

fn waiting(agent: &Agent, _: &Inbox) -> bool {
    *agent.status() == AgentStatus::WaitingForApproval
}

fn idle(agent: &Agent, _: &Inbox) -> bool {
    *agent.status() == AgentStatus::Idle
}

fn rule(action: Verdict, kinds: &[&str], paths: &[&str]) -> AgentRule {
    AgentRule {
        action,
        kinds: kinds.iter().map(|s| s.to_string()).collect(),
        paths: paths.iter().map(|s| s.to_string()).collect(),
    }
}

#[test]
fn each_agent_gets_its_own_worktree_and_branch() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let one = fx.manager.create("one", "main").unwrap();
    let two = fx.manager.create("two", "main").unwrap();
    assert_eq!(one.branch, "agent/one");
    assert_ne!(one.path, two.path);
    assert!(one.path.join("README.md").exists());
    let mut names: Vec<String> = fx.manager.list().unwrap().into_iter().map(|w| w.name).collect();
    names.sort();
    assert_eq!(names, ["one", "two"]);

    // Work in one worktree is invisible in the other and in the main checkout.
    std::fs::write(one.path.join("only-in-one.txt"), "x").unwrap();
    assert!(!two.path.join("only-in-one.txt").exists());
    assert!(!fx.repo.join("only-in-one.txt").exists());
    assert_eq!(changed_files(&one.path).unwrap(), ["only-in-one.txt"]);
    assert!(changed_files(&two.path).unwrap().is_empty());

    // Creating again reuses the worktree and keeps the work in it.
    let again = fx.manager.create("one", "main").unwrap();
    assert_eq!(again.name, "one");
    assert!(one.path.join("only-in-one.txt").exists());
}

#[test]
fn removing_a_worktree_keeps_the_branch_unless_asked() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let wt = fx.manager.create("keep", "main").unwrap();
    fx.manager.remove("keep", false).unwrap();
    assert!(!wt.path.exists());
    assert!(fx.manager.list().unwrap().is_empty());
    // The branch is still there, so a new worktree picks it up again.
    let back = fx.manager.create("keep", "main").unwrap();
    assert!(back.path.exists());
    fx.manager.remove("keep", true).unwrap();
    let branches =
        Command::new("git").arg("-C").arg(&fx.repo).args(["branch", "--list", "agent/keep"]).output().unwrap();
    assert!(String::from_utf8_lossy(&branches.stdout).trim().is_empty());
}

#[test]
fn bad_names_never_reach_git() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    for bad in ["../x", "a/b", "", "-rf", "a b"] {
        assert!(matches!(fx.manager.create(bad, "main"), Err(AgentError::BadName(_))), "{bad}");
    }
    assert!(!fx.root.join("x").exists());
}

#[test]
fn a_turn_without_permission_updates_the_status_model() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let mut inbox = Inbox::new();
    let mut agent = fx.start("one", AgentPolicy::default());
    assert_eq!(agent.protocol_version(), 1);
    assert_eq!(*agent.status(), AgentStatus::Idle);
    let before = agent.snapshot();
    assert_eq!((before.node.as_str(), before.repo.as_str(), before.branch.as_str()), ("desk", "demo", "agent/one"));
    assert!(before.tokens.is_none() && before.cost.is_none() && before.task.is_none());

    agent.prompt("say hello there").unwrap();
    assert_eq!(*agent.status(), AgentStatus::Working);
    assert_eq!(agent.snapshot().task.as_deref(), Some("say hello there"));
    assert!(matches!(agent.prompt("again"), Err(AgentError::Busy)));
    let events = pump_until(&mut agent, &mut inbox, idle);
    assert!(events.contains(&AgentEvent::Message("hello there".into())));
    assert!(events.contains(&AgentEvent::TurnEnded(StopReason::EndTurn)));
    let after = agent.snapshot();
    assert_eq!(after.task, None);
    assert_eq!(after.tokens.as_ref().map(|t| t.spent), Some(15));
    assert!(after.version > before.version);
    // The panel can follow the log from the version it holds.
    let seen = agent.changes_since(before.version);
    assert!(seen.windows(2).all(|w| w[0].0 < w[1].0));
    assert!(agent.changes_since(after.version).is_empty());
}

#[test]
fn an_edit_waits_for_a_group_device_then_lands_in_the_worktree_only() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let d = devices();
    let mut inbox = Inbox::new();
    let mut agent = fx.start("one", AgentPolicy::default());
    let path = agent.worktree().path.join("a.txt");

    agent.prompt("edit a.txt").unwrap();
    let events = pump_until(&mut agent, &mut inbox, waiting);
    assert!(events.iter().any(|e| matches!(e, AgentEvent::PermissionRequested(_))));
    assert_eq!(inbox.pending().len(), 1);
    assert_eq!(agent.snapshot().pending_approvals, 1);
    assert!(!path.exists(), "nothing is written before the approval");

    let pending = inbox.pending()[0].clone();
    assert_eq!(pending.request.paths, ["a.txt"]);
    assert!(!pending.request.outside_worktree);
    let signed = pending.sign(&d.tablet, Outcome::Selected("allow".into())).unwrap();
    inbox.approve(&d.group, &signed, NOW).unwrap();
    let events = pump_until(&mut agent, &mut inbox, idle);
    assert!(events.iter().any(|e| matches!(e, AgentEvent::PermissionAnswered { id: Some(_), .. })));

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "edited by the fake agent\n");
    assert!(!fx.repo.join("a.txt").exists(), "the main checkout is untouched");
    let snap = agent.snapshot();
    assert_eq!(snap.changed_files, ["a.txt"]);
    assert_eq!(snap.cost.as_ref().map(|c| c.currency.as_str()), Some("USD"));
    let tokens = snap.tokens.unwrap();
    assert_eq!((tokens.context_used, tokens.context_size), (Some(1500), Some(200_000)));

    // Git agrees with what the agent announced.
    agent.refresh_changed_files().unwrap();
    assert_eq!(agent.snapshot().changed_files, ["a.txt"]);
    let _ = &d.desktop;
}

#[test]
fn a_rejection_leaves_the_worktree_clean() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let d = devices();
    let mut inbox = Inbox::new();
    let mut agent = fx.start("one", AgentPolicy::default());
    agent.prompt("edit a.txt").unwrap();
    pump_until(&mut agent, &mut inbox, waiting);
    let signed = inbox.pending()[0].sign(&d.desktop, Outcome::Selected("reject".into())).unwrap();
    inbox.approve(&d.group, &signed, NOW).unwrap();
    pump_until(&mut agent, &mut inbox, idle);
    assert!(!agent.worktree().path.join("a.txt").exists());
    assert!(agent.snapshot().changed_files.is_empty());
}

#[test]
fn a_device_outside_the_group_cannot_approve() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let d = devices();
    let stranger = DeviceKey::generate();
    let mut inbox = Inbox::new();
    let mut agent = fx.start("one", AgentPolicy::default());
    agent.prompt("edit a.txt").unwrap();
    pump_until(&mut agent, &mut inbox, waiting);

    let forged = inbox.pending()[0].sign(&stranger, Outcome::Selected("allow".into())).unwrap();
    assert!(matches!(inbox.approve(&d.group, &forged, NOW), Err(InboxError::Identity(_))));
    for _ in 0..5 {
        agent.pump(&mut inbox, NOW, Duration::from_millis(100)).unwrap();
    }
    assert_eq!(*agent.status(), AgentStatus::WaitingForApproval);
    assert!(!agent.worktree().path.join("a.txt").exists());

    let real = inbox.pending()[0].sign(&d.tablet, Outcome::Selected("allow".into())).unwrap();
    inbox.approve(&d.group, &real, NOW).unwrap();
    pump_until(&mut agent, &mut inbox, idle);
    assert!(agent.worktree().path.join("a.txt").exists());
}

#[test]
fn the_policy_answers_before_the_user_sees_anything() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let mut inbox = Inbox::new();
    let policy = AgentPolicy {
        default: Verdict::Ask,
        rules: vec![rule(Verdict::Allow, &["read"], &[]), rule(Verdict::Deny, &[], &[".env"])],
        ..Default::default()
    };
    let mut agent = fx.start("one", policy);

    agent.prompt("read README.md").unwrap();
    let events = pump_until(&mut agent, &mut inbox, idle);
    assert!(events.iter().any(|e| matches!(e, AgentEvent::PermissionAnswered { id: None, .. })));
    assert!(inbox.pending().is_empty());

    agent.prompt("edit .env").unwrap();
    pump_until(&mut agent, &mut inbox, idle);
    // Git may have checked the file out with CRLF line ends.
    assert_eq!(std::fs::read_to_string(agent.worktree().path.join(".env")).unwrap().trim_end(), "SECRET=fake");
    assert!(inbox.pending().is_empty());
    assert_eq!(inbox.history().count(), 2);
    assert!(agent.snapshot().changed_files.is_empty());

    // What no rule covers still goes to the user.
    agent.prompt("edit src.txt").unwrap();
    pump_until(&mut agent, &mut inbox, waiting);
    assert_eq!(inbox.pending().len(), 1);
}

#[test]
fn an_allow_all_policy_does_not_cover_a_file_outside_the_worktree() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let d = devices();
    let mut inbox = Inbox::new();
    let policy =
        AgentPolicy { default: Verdict::Ask, rules: vec![rule(Verdict::Allow, &[], &[])], ..Default::default() };
    let mut agent = fx.start("one", policy);
    agent.prompt("escape").unwrap();
    pump_until(&mut agent, &mut inbox, waiting);
    let pending = inbox.pending()[0].clone();
    assert!(pending.request.outside_worktree);
    let signed = pending.sign(&d.tablet, Outcome::Selected("reject".into())).unwrap();
    inbox.approve(&d.group, &signed, NOW).unwrap();
    pump_until(&mut agent, &mut inbox, idle);
    assert!(!fx.root.join("worktrees").join("outside.txt").exists());
}

#[test]
fn cancel_answers_pending_requests_and_ends_the_turn() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let mut inbox = Inbox::new();
    let mut agent = fx.start("one", AgentPolicy::default());
    agent.prompt("edit a.txt").unwrap();
    pump_until(&mut agent, &mut inbox, waiting);
    agent.cancel(&mut inbox, NOW).unwrap();
    assert!(inbox.pending().is_empty());
    let events = pump_until(&mut agent, &mut inbox, idle);
    assert!(events.contains(&AgentEvent::TurnEnded(StopReason::Cancelled)));
    assert!(!agent.worktree().path.join("a.txt").exists());
}

#[test]
fn cancel_stops_a_turn_that_never_finishes() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let mut inbox = Inbox::new();
    let mut agent = fx.start("one", AgentPolicy::default());
    agent.prompt("wait").unwrap();
    for _ in 0..3 {
        agent.pump(&mut inbox, NOW, Duration::from_millis(50)).unwrap();
    }
    assert_eq!(*agent.status(), AgentStatus::Working);
    agent.cancel(&mut inbox, NOW).unwrap();
    let events = pump_until(&mut agent, &mut inbox, idle);
    assert!(events.contains(&AgentEvent::TurnEnded(StopReason::Cancelled)));
    // The session is usable afterwards.
    agent.prompt("say again").unwrap();
    pump_until(&mut agent, &mut inbox, idle);
}

#[test]
fn a_method_the_client_does_not_offer_gets_an_error_and_the_turn_goes_on() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let mut inbox = Inbox::new();
    let mut agent = fx.start("one", AgentPolicy::default());
    agent.prompt("unknown").unwrap();
    pump_until(&mut agent, &mut inbox, idle);
}

#[test]
fn a_crashing_agent_becomes_an_error_with_its_stderr() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let mut inbox = Inbox::new();
    let mut agent = fx.start("one", AgentPolicy::default());
    agent.prompt("crash").unwrap();
    pump_until(&mut agent, &mut inbox, |a, _| matches!(a.status(), AgentStatus::Error(_)));
    let AgentStatus::Error(message) = agent.status().clone() else { unreachable!() };
    assert!(message.contains("process ended"), "{message}");
    assert!(message.contains("crashed on purpose"), "{message}");
    assert!(matches!(agent.prompt("say hi"), Err(AgentError::NotRunning)));
}

#[test]
fn stop_closes_the_session() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let mut inbox = Inbox::new();
    let mut agent = fx.start("one", AgentPolicy::default());
    agent.stop(&mut inbox, NOW, Duration::from_secs(10)).unwrap();
    assert_eq!(*agent.status(), AgentStatus::Stopped);
    assert!(matches!(agent.prompt("say hi"), Err(AgentError::NotRunning)));
}

#[test]
fn an_agent_that_speaks_another_version_is_refused() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let refused = fx.try_start("one", AgentPolicy::default(), &[("TACO_FAKE_VERSION", "2")], FAKE);
    assert!(matches!(refused, Err(AgentError::UnsupportedVersion(2))));
}

#[test]
fn a_missing_program_is_an_error_not_a_hang() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let missing = fx.root.join("no-such-agent");
    let refused = fx.try_start("one", AgentPolicy::default(), &[], &missing.to_string_lossy());
    assert!(matches!(refused, Err(AgentError::Io(_))));
}

#[test]
fn two_agents_in_one_repository_run_side_by_side() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let d = devices();
    let mut inbox = Inbox::new();
    let mut a = fx.start("alpha", AgentPolicy::default());
    let mut b = fx.start("beta", AgentPolicy::default());
    a.prompt("edit same.txt").unwrap();
    b.prompt("edit same.txt").unwrap();
    pump_until(&mut a, &mut inbox, waiting);
    pump_until(&mut b, &mut inbox, waiting);
    assert_eq!(inbox.pending().len(), 2);
    let names: Vec<String> = inbox.pending().iter().map(|p| p.request.agent.clone()).collect();
    assert!(names.contains(&"alpha".to_string()) && names.contains(&"beta".to_string()));
    // Approve only alpha's request; beta keeps waiting.
    let alpha_request = inbox.pending().into_iter().find(|p| p.request.agent == "alpha").unwrap().clone();
    let signed = alpha_request.sign(&d.tablet, Outcome::Selected("allow".into())).unwrap();
    inbox.approve(&d.group, &signed, NOW).unwrap();
    pump_until(&mut a, &mut inbox, idle);
    assert_eq!(*b.status(), AgentStatus::WaitingForApproval);
    assert!(a.worktree().path.join("same.txt").exists());
    assert!(!b.worktree().path.join("same.txt").exists());
}

#[test]
fn the_snapshot_travels_as_data() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let agent = fx.start("one", AgentPolicy::default());
    let snap = agent.snapshot();
    let json = serde_json::to_string(&snap).unwrap();
    let back: taco_agents::AgentSnapshot = serde_json::from_str(&json).unwrap();
    assert_eq!(back, snap);
}

#[test]
fn submit_decides_by_policy_without_an_agent() {
    // The inbox needs no process: the same call the agent makes, with a hand-built request.
    use taco_agents::PermissionRequest;
    use taco_agents::model::{OptionKind, PermissionOption, ToolCall, ToolKind, ToolStatus};
    let mut inbox = Inbox::new();
    let request = PermissionRequest {
        agent: "x".into(),
        session: "s".into(),
        tool: ToolCall {
            id: "t".into(),
            title: "t".into(),
            kind: ToolKind::Execute,
            status: ToolStatus::Pending,
            paths: vec![],
        },
        options: vec![PermissionOption { id: "ok".into(), name: "ok".into(), kind: OptionKind::AllowOnce }],
        paths: vec![],
        outside_worktree: false,
        edits: vec![],
        meta_tool_name: None,
        command: None,
    };
    assert!(matches!(inbox.submit(&AgentPolicy::default(), request, NOW), Submitted::Pending(_)));
}

#[test]
fn a_session_that_starts_in_an_auto_mode_is_put_where_the_agent_asks() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let mut inbox = Inbox::new();
    // This agent offers modes, like the Claude adapter, and starts in `auto`, where it asks nothing.
    let mut asking = fx.start_with("one", AgentPolicy::default(), &[("TACO_FAKE_MODES", "1")]);
    asking.prompt("mode").unwrap();
    let events = pump_until(&mut asking, &mut inbox, idle);
    assert!(events.contains(&AgentEvent::Message("mode:default".into())), "{events:?}");
    // An agent that offers no modes is left as it is.
    let mut plain = fx.start("two", AgentPolicy::default());
    plain.prompt("mode").unwrap();
    let events = pump_until(&mut plain, &mut inbox, idle);
    assert!(events.contains(&AgentEvent::Message("mode:auto".into())), "{events:?}");
}

#[test]
fn the_replay_of_a_loaded_session_is_not_a_turn_of_the_agent() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let worktree = fx.manager.create("replay", "main").unwrap();
    let mut command = taco_exec::Command::new(FAKE, &[]);
    command.env = vec![("TACO_FAKE_LOAD_SESSION".into(), "1".into()), ("TACO_FAKE_REPLAY".into(), "1".into())];
    let spec = AgentSpec { name: "replay".into(), command, node: "desk".into(), repo: "demo".into(), title: None };
    let (mut agent, mode) = Agent::resume_with_mcp(
        spec,
        worktree,
        AgentPolicy::default(),
        Duration::from_secs(20),
        None,
        Some("earlier-session"),
        false,
        taco_agents::model::SessionMode::Default,
    )
    .unwrap();
    assert_eq!(mode, taco_agents::ResumeMode::Loaded);
    let mut inbox = Inbox::new();
    let mut events = Vec::new();
    let until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < until {
        events.extend(agent.pump(&mut inbox, NOW, Duration::from_millis(50)).unwrap());
    }
    assert!(events.contains(&AgentEvent::Message("replayed history".into())), "{events:?}");
    assert!(!events.contains(&AgentEvent::AgentTurnStarted), "{events:?}");
    assert_eq!(*agent.status(), AgentStatus::Idle);
}

#[test]
fn replayed_edits_are_ignored_in_changed_files_while_live_edits_are_kept() {
    use serde_json::json;

    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let d = devices();
    let worktree = fx.manager.create("replay-edits", "main").unwrap();
    let old_file = worktree.path.join("README.md").to_string_lossy().into_owned();
    let replay_path = fx.root.join("replay.jsonl");
    let lines = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": true},
                "agentInfo": {"name": "fake", "version": "0"}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "earlier-session",
                "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "update readme"}}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "earlier-session",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "updated readme"}}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "earlier-session",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "old-edit-1",
                    "title": "edit README.md",
                    "kind": "edit",
                    "status": "completed",
                    "locations": [{"path": old_file}]
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "earlier-session",
                "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "anything else?"}}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "earlier-session",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "all committed"}}
            }
        }),
        json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "earlier-session"}}),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "earlier-session",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "ready"}}
            }
        }),
        json!({"jsonrpc": "2.0", "id": 3, "result": {"stopReason": "end_turn"}}),
    ];
    let script = lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
    std::fs::write(&replay_path, script).unwrap();

    let mut command = taco_exec::Command::new(FAKE, &[]);
    command.env = vec![("TACO_FAKE_REPLAY_FILE".into(), replay_path.to_string_lossy().into_owned())];
    let spec =
        AgentSpec { name: "replay-edits".into(), command, node: "desk".into(), repo: "demo".into(), title: None };
    let (mut agent, mode) = Agent::resume_with_mcp(
        spec,
        worktree,
        AgentPolicy::default(),
        Duration::from_secs(20),
        None,
        Some("earlier-session"),
        false,
        taco_agents::model::SessionMode::Default,
    )
    .unwrap();
    assert_eq!(mode, taco_agents::ResumeMode::Loaded);

    let mut inbox = Inbox::new();
    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !events.contains(&AgentEvent::Message("all committed".into())) {
        assert!(Instant::now() < deadline, "timed out pumping replay; events: {events:?}");
        events.extend(agent.pump(&mut inbox, NOW, Duration::from_millis(50)).unwrap());
    }
    assert!(events.contains(&AgentEvent::Message("updated readme".into())), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, AgentEvent::ToolCall(c) if c.id == "old-edit-1")), "{events:?}");
    assert!(agent.snapshot().changed_files.is_empty(), "{:?}", agent.snapshot().changed_files);

    // Consume the scripted prompt response, then run a real live edit turn through the fake agent.
    agent.prompt("say ready").unwrap();
    pump_until(&mut agent, &mut inbox, idle);
    assert!(agent.snapshot().changed_files.is_empty());

    agent.prompt("edit live.txt").unwrap();
    pump_until(&mut agent, &mut inbox, waiting);
    assert_eq!(agent.snapshot().changed_files, ["live.txt"]);
    let signed = inbox.pending()[0].sign(&d.desktop, Outcome::Selected("allow".into())).unwrap();
    inbox.approve(&d.group, &signed, NOW).unwrap();
    pump_until(&mut agent, &mut inbox, idle);
    assert_eq!(agent.snapshot().changed_files, ["live.txt"]);
}

#[test]
fn failed_session_load_discards_stashed_updates_before_falling_back() {
    use serde_json::json;

    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let worktree = fx.manager.create("failed-load", "main").unwrap();
    let replay_path = fx.root.join("failed_load.jsonl");
    let lines = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": true},
                "agentInfo": {"name": "fake", "version": "0"}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "dead-session",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "ghost from failed load"}
                }
            }
        }),
        json!({"jsonrpc": "2.0", "id": 2, "error": {"code": -32002, "message": "session not found"}}),
    ];
    let script = lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
    std::fs::write(&replay_path, script).unwrap();

    let mut command = taco_exec::Command::new(FAKE, &[]);
    command.env = vec![("TACO_FAKE_REPLAY_FILE".into(), replay_path.to_string_lossy().into_owned())];
    let spec = AgentSpec { name: "failed-load".into(), command, node: "desk".into(), repo: "demo".into(), title: None };
    let (mut agent, mode) = Agent::resume_with_mcp(
        spec,
        worktree,
        AgentPolicy::default(),
        Duration::from_secs(20),
        None,
        Some("dead-session"),
        false,
        taco_agents::model::SessionMode::Default,
    )
    .unwrap();
    assert_eq!(mode, taco_agents::ResumeMode::FreshConversation);

    let mut inbox = Inbox::new();
    agent.prompt("say alive").unwrap();
    let events = pump_until(&mut agent, &mut inbox, idle);
    assert!(events.contains(&AgentEvent::Message("alive".into())), "{events:?}");
    assert!(!events.contains(&AgentEvent::Message("ghost from failed load".into())), "{events:?}");
}

#[test]
fn an_open_edit_survives_refresh_changed_files() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let d = devices();
    let mut inbox = Inbox::new();
    let mut agent = fx.start("open-edit", AgentPolicy::default());

    agent.prompt("edit pending.txt").unwrap();
    pump_until(&mut agent, &mut inbox, waiting);
    assert!(!agent.worktree().path.join("pending.txt").exists());
    assert_eq!(agent.snapshot().changed_files, ["pending.txt"]);

    // While the edit call is still pending, a git refresh must keep it in changed_files.
    agent.refresh_changed_files().unwrap();
    assert_eq!(agent.snapshot().changed_files, ["pending.txt"]);

    let signed = inbox.pending()[0].sign(&d.desktop, Outcome::Selected("allow".into())).unwrap();
    inbox.approve(&d.group, &signed, NOW).unwrap();
    pump_until(&mut agent, &mut inbox, idle);
    git(&agent.worktree().path, &["add", "pending.txt"]);
    git(&agent.worktree().path, &["commit", "-q", "-m", "commit pending"]);

    // Once completed and committed, refresh_changed_files forgets the finished call.
    agent.refresh_changed_files().unwrap();
    assert!(agent.snapshot().changed_files.is_empty());
}

#[test]
fn an_edit_whose_end_never_came_is_forgotten_after_the_turn() {
    use serde_json::json;

    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let worktree = fx.manager.create("open-end", "main").unwrap();
    let file = worktree.path.join("ghost.txt").to_string_lossy().into_owned();
    let update = |update: serde_json::Value| json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s", "update": update}});
    let lines = [
        json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}}),
        json!({"jsonrpc": "2.0", "id": 2, "result": {}}),
        update(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "editing"}})),
        update(json!({"sessionUpdate": "tool_call", "toolCallId": "e1", "title": "edit ghost.txt", "kind": "edit",
                      "status": "in_progress", "locations": [{"path": file}]})),
        json!({"jsonrpc": "2.0", "id": 3, "result": {"stopReason": "cancelled"}}),
    ];
    let replay_path = fx.root.join("open_end.jsonl");
    std::fs::write(&replay_path, lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")).unwrap();
    let mut command = taco_exec::Command::new(FAKE, &[]);
    command.env = vec![("TACO_FAKE_REPLAY_FILE".into(), replay_path.to_string_lossy().into_owned())];
    let spec = AgentSpec { name: "open-end".into(), command, node: "desk".into(), repo: "demo".into(), title: None };
    let (mut agent, _) = Agent::resume_with_mcp(
        spec,
        worktree,
        AgentPolicy::default(),
        Duration::from_secs(20),
        None,
        Some("s"),
        false,
        taco_agents::model::SessionMode::Default,
    )
    .unwrap();
    agent.prompt("edit").unwrap();
    let mut inbox = Inbox::new();
    pump_until(&mut agent, &mut inbox, idle);
    assert_eq!(agent.snapshot().changed_files, ["ghost.txt"]);
    // The next turn starts before anyone looked at git: only its own open edit stays.
    agent.prompt("edit next.txt").unwrap();
    pump_until(&mut agent, &mut inbox, waiting);
    agent.refresh_changed_files().unwrap();
    assert_eq!(agent.snapshot().changed_files, ["next.txt"]);
}
