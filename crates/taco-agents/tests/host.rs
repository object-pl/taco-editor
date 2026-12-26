//! The agent host on a node: start an agent through the wire requests, a permission request that
//! waits for a device, a signed decision, the review of the agent's branch and its acceptance.
//! Needs `git` on the PATH; without it the tests say so and pass, unless `TACO_REQUIRE_GIT` is set.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use taco_agents::model::{OptionKind, SessionMode};
use taco_agents::review::ChangeKind;
use taco_agents::{
    AgentHost, AgentRequest, AgentResponse, AgentStatus, AgentsConnector, HostConfig, InProcess, Outcome, PendingView,
    StartSpec,
};
use taco_identity::{DeviceKey, GroupState, RecoveryKey};

const FAKE: &str = env!("CARGO_BIN_EXE_taco-fake-acp-agent");
const FAKE_GH: &str = env!("CARGO_BIN_EXE_taco-fake-gh");

fn have_git() -> bool {
    let ok = Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success());
    if !ok {
        assert!(std::env::var_os("TACO_REQUIRE_GIT").is_none(), "git is missing");
        eprintln!("skipped: git not found");
    }
    ok
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test User", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    desktop: DeviceKey,
    tablet: DeviceKey,
    outsider: DeviceKey,
    host: Arc<AgentHost>,
    connector: InProcess,
}

impl Fixture {
    fn new() -> Self {
        Self::with_gh(None)
    }

    /// `gh` is the GitHub CLI the host uses; `None` leaves the host's default (`gh` in `PATH`).
    fn with_gh(gh: Option<PathBuf>) -> Self {
        Self::with_publish(gh, taco_agents::publish::DEFAULT_TIMEOUT)
    }

    /// Also sets how long a push or `gh` may run.
    fn with_publish(gh: Option<PathBuf>, publish_timeout: Duration) -> Self {
        Self::build(gh, publish_timeout, &[])
    }

    /// The scripted agent gets `env` in its environment.
    fn with_fake_env(env: &[(&str, &str)]) -> Self {
        Self::build(None, taco_agents::publish::DEFAULT_TIMEOUT, env)
    }

    fn build(gh: Option<PathBuf>, publish_timeout: Duration, env: &[(&str, &str)]) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "host-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join("README.md"), "demo\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn one() -> u32 { 1 }\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "first"]);

        let recovery = RecoveryKey::generate();
        let desktop = DeviceKey::generate();
        let mut group = GroupState::create(&recovery, &desktop, "desktop", 1).unwrap();
        let tablet = DeviceKey::generate();
        group.add_device(&desktop, tablet.id(), "tablet", 2).unwrap();
        let outsider = DeviceKey::generate();

        let config = HostConfig::new("node-a", root.join("worktrees"), Arc::new(move || group.clone()))
            .repo("demo", &repo)
            .kind("fake", {
                let mut fake = taco_exec::Command::new(FAKE, &[]);
                fake.env = env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
                fake
            });
        let mut config = match gh {
            Some(gh) => config.gh(gh),
            None => config,
        };
        config.publish_timeout = publish_timeout;
        let host = AgentHost::start(config);
        let connector = InProcess::new(vec![host.clone()]);
        Self { root, repo, desktop, tablet, outsider, host, connector }
    }

    fn call(&self, request: AgentRequest) -> AgentResponse {
        self.connector.call("node-a", &request).unwrap()
    }

    fn start(&self, name: &str, task: &str) {
        let answer = self.call(AgentRequest::Start(StartSpec {
            name: name.into(),
            kind: "fake".into(),
            repo: "demo".into(),
            base: String::new(),
            task: task.into(),
            title: None,
        }));
        assert_eq!(answer, AgentResponse::Done, "start");
    }

    fn snapshot(&self, name: &str) -> taco_agents::AgentSnapshot {
        let AgentResponse::Agents(all) = self.call(AgentRequest::List) else { panic!("not a list") };
        all.into_iter().find(|a| a.name == name).expect("the agent is listed")
    }

    fn wait<T>(&self, what: &str, mut check: impl FnMut(&Self) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(v) = check(self) {
                return v;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn pending(&self) -> Vec<PendingView> {
        let AgentResponse::Approvals(p) = self.call(AgentRequest::Approvals) else { panic!("not approvals") };
        p
    }

    fn decide(&self, view: &PendingView, device: &DeviceKey, kind: OptionKind) -> AgentResponse {
        let option = view.option(kind).expect("the option is offered");
        let signed = view.sign(device, Outcome::Selected(option.id.clone())).unwrap();
        self.call(AgentRequest::Decide { signed })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = &self.host;
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn an_edit_waits_for_the_tablet_and_is_reviewed_and_accepted() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    fx.start("claude", "edit src/new.rs pub fn two() -> u32 { 2 }");

    // The request waits in the inbox, with the proposed edit.
    let view = fx.wait("a pending request", |fx| fx.pending().into_iter().next());
    assert_eq!(view.agent, "claude");
    assert_eq!(view.kind, "edit");
    assert_eq!(view.paths, ["src/new.rs"]);
    assert_eq!(view.edits.len(), 1);
    assert_eq!(view.edits[0].old, None);
    assert_eq!(view.edits[0].new, "pub fn two() -> u32 { 2 }\n");
    assert_eq!(fx.snapshot("claude").status, AgentStatus::WaitingForApproval);
    assert_eq!(fx.snapshot("claude").pending_approvals, 1);
    // Nothing is written before the answer.
    let worktree = fx.root.join("worktrees/demo/claude");
    assert!(!worktree.join("src/new.rs").exists());

    // The tablet allows it once.
    assert_eq!(fx.decide(&view, &fx.tablet, OptionKind::AllowOnce), AgentResponse::Decided(view.id));
    fx.wait("the turn to end", |fx| (fx.snapshot("claude").status == AgentStatus::Idle).then_some(()));
    assert_eq!(std::fs::read_to_string(worktree.join("src/new.rs")).unwrap(), "pub fn two() -> u32 { 2 }\n");
    assert!(fx.pending().is_empty());
    let snap = fx.snapshot("claude");
    assert_eq!(snap.branch, "agent/claude");
    assert_eq!(snap.changed_files, ["src/new.rs"]);
    assert!(snap.tokens.is_some_and(|t| t.spent > 0));
    assert!(snap.cost.is_some());

    // The activity says what happened.
    let AgentResponse::Activity { lines, .. } = fx.call(AgentRequest::Activity { agent: "claude".into(), since: 0 })
    else {
        panic!("not activity")
    };
    assert!(lines.iter().any(|l| l.starts_with("tool edit")), "{lines:?}");

    // The review lists the file; the user's branch has nothing yet.
    let AgentResponse::Review(review) = fx.call(AgentRequest::Review { agent: "claude".into() }) else {
        panic!("not a review")
    };
    assert_eq!((review.into.as_str(), review.branch.as_str()), ("main", "agent/claude"));
    assert_eq!(review.files.len(), 1);
    assert_eq!((review.files[0].path.as_str(), review.files[0].kind), ("src/new.rs", ChangeKind::Added));
    let AgentResponse::File(sides) =
        fx.call(AgentRequest::ReviewFile { agent: "claude".into(), path: "src/new.rs".into() })
    else {
        panic!("not a file")
    };
    assert_eq!((sides.old, sides.new.as_deref()), (None, Some("pub fn two() -> u32 { 2 }\n")));
    assert!(!fx.repo.join("src/new.rs").exists());

    // Accepting merges the branch into main.
    let AgentResponse::Accepted(done) =
        fx.call(AgentRequest::Accept { agent: "claude".into(), message: "Add two".into() })
    else {
        panic!("not accepted")
    };
    assert_eq!((done.into.as_str(), done.files), ("main", 1));
    assert_eq!(std::fs::read_to_string(fx.repo.join("src/new.rs")).unwrap(), "pub fn two() -> u32 { 2 }\n");
    assert!(git(&fx.repo, &["log", "--format=%s", "-3"]).contains("Merge agent/claude into main"));
    // A second accept has nothing left to take.
    assert!(matches!(
        fx.call(AgentRequest::Accept { agent: "claude".into(), message: String::new() }),
        AgentResponse::Error(_)
    ));
}

#[test]
fn a_device_outside_the_group_cannot_approve_and_a_decision_cannot_be_replayed() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    fx.start("a1", "run cargo test");
    let first = fx.wait("a pending request", |fx| fx.pending().into_iter().next());
    assert_eq!(first.kind, "execute");

    // A signature of a key that is not in the device list.
    let AgentResponse::Error(e) = fx.decide(&first, &fx.outsider, OptionKind::AllowOnce) else {
        panic!("an outsider was accepted")
    };
    assert!(e.contains("not valid") || e.contains("not"), "{e}");
    assert_eq!(fx.pending().len(), 1, "the request still waits");
    assert_eq!(fx.snapshot("a1").status, AgentStatus::WaitingForApproval);

    // A decision for another request's nonce is refused too.
    let mut forged = first.clone();
    forged.nonce ^= 1;
    assert!(matches!(fx.decide(&forged, &fx.desktop, OptionKind::AllowOnce), AgentResponse::Error(_)));
    assert_eq!(fx.pending().len(), 1);

    // The desktop rejects; the same signed bytes sent again change nothing.
    let option = first.option(OptionKind::RejectOnce).unwrap();
    let signed = first.sign(&fx.desktop, Outcome::Selected(option.id.clone())).unwrap();
    assert_eq!(fx.call(AgentRequest::Decide { signed: signed.clone() }), AgentResponse::Decided(first.id));
    assert!(matches!(fx.call(AgentRequest::Decide { signed }), AgentResponse::Error(_)));
    fx.wait("the turn to end", |fx| (fx.snapshot("a1").status == AgentStatus::Idle).then_some(()));
}

#[test]
fn a_node_runs_only_what_its_owner_listed_and_only_one_agent_per_name() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let start = |name: &str, kind: &str, repo: &str, base: &str| {
        fx.call(AgentRequest::Start(StartSpec {
            name: name.into(),
            kind: kind.into(),
            repo: repo.into(),
            base: base.into(),
            task: String::new(),
            title: None,
        }))
    };
    for answer in [
        start("x", "rm -rf", "demo", ""),
        start("x", "fake", "/etc", ""),
        start("../x", "fake", "demo", ""),
        start("x", "fake", "demo", "--help"),
    ] {
        assert!(matches!(answer, AgentResponse::Error(_)), "{answer:?}");
    }
    assert_eq!(start("one", "fake", "demo", ""), AgentResponse::Done);
    assert!(matches!(start("one", "fake", "demo", ""), AgentResponse::Error(e) if e.contains("already running")));
    let AgentResponse::Info(info) = fx.call(AgentRequest::Info) else { panic!("not info") };
    assert_eq!(
        (info.node.as_str(), info.repos, info.kinds),
        ("node-a", vec!["demo".to_owned()], vec!["fake".to_owned()])
    );
    assert_eq!(fx.connector.place("demo").as_deref(), Ok("node-a"));
    assert!(fx.connector.place("other").is_err());
}

#[test]
fn accepting_refuses_a_dirty_repository_and_undoes_a_conflicting_merge() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    fx.start("w", "edit src/lib.rs pub fn one() -> u32 { 11 }");
    let view = fx.wait("a pending request", |fx| fx.pending().into_iter().next());
    fx.decide(&view, &fx.desktop, OptionKind::AllowOnce);
    fx.wait("the turn to end", |fx| (fx.snapshot("w").status == AgentStatus::Idle).then_some(()));

    // Uncommitted work of the user in the repository: refused, nothing changes.
    std::fs::write(fx.repo.join("README.md"), "demo, edited\n").unwrap();
    let AgentResponse::Error(e) = fx.call(AgentRequest::Accept { agent: "w".into(), message: String::new() }) else {
        panic!("accepted into a dirty repository")
    };
    assert!(e.contains("uncommitted"), "{e}");
    git(&fx.repo, &["checkout", "--", "README.md"]);

    // The user changed the same line on main: the merge conflicts and is undone.
    std::fs::write(fx.repo.join("src/lib.rs"), "pub fn one() -> u32 { 111 }\n").unwrap();
    git(&fx.repo, &["commit", "-q", "-am", "user edit"]);
    let AgentResponse::Error(e) = fx.call(AgentRequest::Accept { agent: "w".into(), message: String::new() }) else {
        panic!("a conflicting merge was accepted")
    };
    assert!(e.contains("undone"), "{e}");
    assert_eq!(git(&fx.repo, &["status", "--porcelain"]), "");
    assert_eq!(std::fs::read_to_string(fx.repo.join("src/lib.rs")).unwrap(), "pub fn one() -> u32 { 111 }\n");
    // The branch keeps the work.
    assert!(git(&fx.repo, &["show", "agent/w:src/lib.rs"]).contains("11 }"));
}

#[test]
fn an_agent_calls_presentation_mcp_tools_and_a_device_syncs_them() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    fx.start("presenter", "");
    fx.wait("presenter idle", |fx| (fx.snapshot("presenter").status == AgentStatus::Idle).then_some(()));
    assert!(fx.host.present_mcp_url("presenter").is_some());

    // Prompt the scripted agent to call taco_highlight and taco_mark through its loopback MCP URL.
    let prompt_hl = r#"present taco_highlight {"path":"src/lib.rs","ranges":[{"start_line":1,"end_line":1}],"style":"underline","tone":"cue","label":"entry"}"#;
    assert_eq!(
        fx.call(AgentRequest::Prompt { agent: "presenter".into(), text: prompt_hl.into() }),
        AgentResponse::Done
    );
    fx.wait("highlight turn done", |fx| (fx.snapshot("presenter").status == AgentStatus::Idle).then_some(()));

    let prompt_mk =
        r#"present taco_mark {"target":{"type":"element","kind":"panel","name":"Explorer"},"label":"files"}"#;
    assert_eq!(
        fx.call(AgentRequest::Prompt { agent: "presenter".into(), text: prompt_mk.into() }),
        AgentResponse::Done
    );
    fx.wait("mark turn done", |fx| (fx.snapshot("presenter").status == AgentStatus::Idle).then_some(()));

    // A device fetches the queued presentation commands via versioned PresentSync.
    let AgentResponse::PresentSync { version, commands, next } = fx.call(AgentRequest::PresentSync {
        version: taco_agents::PRESENT_PROTOCOL_VERSION,
        agent: "presenter".into(),
        since: 0,
        ui: Some(Box::new(taco_agents::UiSnapshot {
            active_pane: Some("editor".into()),
            active_file: Some("src/lib.rs".into()),
            visible_panels: vec!["Explorer".into(), "Editor".into()],
            ..Default::default()
        })),
    }) else {
        panic!("expected PresentSync response");
    };
    assert_eq!(version, taco_agents::PRESENT_PROTOCOL_VERSION);
    assert_eq!(commands.len(), 2);
    assert_eq!(next, 2);
    assert!(matches!(commands[0].command, taco_agents::PresentCommand::Highlight { .. }));
    assert!(matches!(commands[1].command, taco_agents::PresentCommand::Mark { .. }));
}

#[test]
fn delete_removes_worktree_drops_approvals_keeps_unmerged_branch_unless_requested() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();

    // 1. Clean session (no unmerged commits): DeleteInfo reports 0 unmerged commits;
    //    Delete removes the session, worktree, AND branch automatically.
    fx.start("clean", "");
    fx.wait("clean idle", |fx| (fx.snapshot("clean").status == AgentStatus::Idle).then_some(()));
    let clean_wt = fx.root.join("worktrees").join("demo").join("clean");
    assert!(clean_wt.is_dir(), "clean worktree exists");

    let AgentResponse::DeleteInfo(info) = fx.call(AgentRequest::DeleteInfo { agent: "clean".into() }) else {
        panic!("expected DeleteInfo");
    };
    assert_eq!(info.branch, "agent/clean");
    assert_eq!(info.unmerged_commits, 0);
    assert!(!info.running);

    let AgentResponse::Deleted(done) = fx.call(AgentRequest::Delete { agent: "clean".into(), delete_branch: false })
    else {
        panic!("expected Deleted");
    };
    assert!(done.branch_deleted, "merged/empty branch should be deleted automatically");
    assert!(!clean_wt.exists(), "clean worktree removed");
    let AgentResponse::Agents(list) = fx.call(AgentRequest::List) else { panic!("not list") };
    assert!(!list.iter().any(|a| a.name == "clean"));

    // 2. Session with an unmerged commit: Delete { delete_branch: false } removes worktree
    //    and session from List, but KEEPS branch agent/unmerged.
    fx.start("unmerged", "");
    fx.wait("unmerged idle", |fx| (fx.snapshot("unmerged").status == AgentStatus::Idle).then_some(()));
    let unmerged_wt = fx.root.join("worktrees").join("demo").join("unmerged");
    std::fs::write(unmerged_wt.join("note.txt"), "keep me\n").unwrap();
    git(&unmerged_wt, &["add", "note.txt"]);
    git(&unmerged_wt, &["commit", "-q", "-m", "unmerged work"]);

    let AgentResponse::DeleteInfo(info) = fx.call(AgentRequest::DeleteInfo { agent: "unmerged".into() }) else {
        panic!("expected DeleteInfo");
    };
    assert_eq!(info.unmerged_commits, 1);

    let AgentResponse::Deleted(done) = fx.call(AgentRequest::Delete { agent: "unmerged".into(), delete_branch: false })
    else {
        panic!("expected Deleted");
    };
    assert!(!done.branch_deleted, "unmerged branch must be kept when delete_branch is false");
    assert!(!unmerged_wt.exists(), "unmerged worktree removed");
    assert!(git(&fx.repo, &["show", "agent/unmerged:note.txt"]).contains("keep me"));

    // 3. Running session with a pending approval + unmerged commit, deleted with delete_branch: true:
    //    stops agent, drops pending approval, removes worktree AND deletes branch.
    fx.start("running-del", "edit src/lib.rs pub fn one() -> u32 { 77 }");
    let _req = fx.wait("pending approval", |fx| fx.pending().into_iter().find(|p| p.agent == "running-del"));
    let running_wt = fx.root.join("worktrees").join("demo").join("running-del");
    std::fs::write(running_wt.join("extra.txt"), "drop me\n").unwrap();
    git(&running_wt, &["add", "extra.txt"]);
    git(&running_wt, &["commit", "-q", "-m", "extra commit"]);

    let AgentResponse::DeleteInfo(info) = fx.call(AgentRequest::DeleteInfo { agent: "running-del".into() }) else {
        panic!("expected DeleteInfo");
    };
    assert!(info.running);
    assert_eq!(info.unmerged_commits, 1);

    let AgentResponse::Deleted(done) =
        fx.call(AgentRequest::Delete { agent: "running-del".into(), delete_branch: true })
    else {
        panic!("expected Deleted");
    };
    assert!(done.branch_deleted, "branch deleted when delete_branch is true");
    assert!(!running_wt.exists());
    assert!(fx.pending().iter().all(|p| p.agent != "running-del"), "pending approvals must be dropped");
    let AgentResponse::Agents(list) = fx.call(AgentRequest::List) else { panic!("not list") };
    assert!(list.is_empty(), "all deleted sessions gone from List");
}

#[test]
fn sessions_survive_node_restart_and_support_review_resume_and_delete() {
    if !have_git() {
        return;
    }
    let mut fx = Fixture::new();
    let group_fn = {
        let recovery = RecoveryKey::generate();
        let desktop = DeviceKey::generate();
        let group = GroupState::create(&recovery, &desktop, "desktop", 1).unwrap();
        Arc::new(move || group.clone())
    };
    let make_host = |worktrees: PathBuf, repo: PathBuf, group: Arc<dyn Fn() -> GroupState + Send + Sync>| {
        let mut loadable = taco_exec::Command::new(FAKE, &[]);
        loadable.env.push(("TACO_FAKE_LOAD_SESSION".into(), "1".into()));
        loadable.env.push(("TACO_FAKE_SESSION_ID".into(), "sess-persist-42".into()));
        loadable.env.push(("TACO_FAKE_REPLAY".into(), "1".into()));
        let config = HostConfig::new("node-a", worktrees, group)
            .repo("demo", repo)
            .kind("fake", taco_exec::Command::new(FAKE, &[]))
            .kind("claude-like", loadable);
        AgentHost::start(config)
    };

    // Replace default host with one that has both `fake` (no loadSession) and `claude-like` (loadSession: true).
    fx.host = make_host(fx.root.join("worktrees"), fx.repo.clone(), group_fn.clone());
    fx.connector = InProcess::new(vec![fx.host.clone()]);

    // 1. Start a session with a non-loadSession kind, talk to it, then stop it.
    assert_eq!(
        fx.call(AgentRequest::Start(StartSpec {
            name: "stopped-one".into(),
            kind: "fake".into(),
            repo: "demo".into(),
            base: String::new(),
            task: "say first reply".into(),
            title: Some("Zażółć gęślą jaźń".into()),
        })),
        AgentResponse::Done
    );
    fx.wait("stopped-one idle", |fx| (fx.snapshot("stopped-one").status == AgentStatus::Idle).then_some(()));
    assert_eq!(fx.call(AgentRequest::Stop { agent: "stopped-one".into() }), AgentResponse::Done);
    assert_eq!(fx.snapshot("stopped-one").status, AgentStatus::Stopped);

    // 2. Start a session with a loadSession-capable kind and give it an unmerged commit.
    assert_eq!(
        fx.call(AgentRequest::Start(StartSpec {
            name: "with-commit".into(),
            kind: "claude-like".into(),
            repo: "demo".into(),
            base: String::new(),
            task: "say hello before restart".into(),
            title: Some("Fix totals".into()),
        })),
        AgentResponse::Done
    );
    fx.wait("with-commit idle", |fx| (fx.snapshot("with-commit").status == AgentStatus::Idle).then_some(()));
    let commit_wt = fx.root.join("worktrees/demo/with-commit");
    std::fs::write(commit_wt.join("feature.rs"), "pub fn answer() -> u32 { 42 }\n").unwrap();
    git(&commit_wt, &["add", "feature.rs"]);
    git(&commit_wt, &["commit", "-q", "-m", "add answer"]);

    // 3. Also create a worktree OUTSIDE the agents worktrees folder: it must never appear in List.
    let outside_wt = fx.root.join("outside-wt");
    git(&fx.repo, &["worktree", "add", "-b", "agent/external", outside_wt.to_str().unwrap(), "main"]);

    // Shut down and restart the node host cleanly.
    fx.host.shutdown();
    let restarted = make_host(fx.root.join("worktrees"), fx.repo.clone(), group_fn.clone());
    fx.host = restarted;
    fx.connector = InProcess::new(vec![fx.host.clone()]);

    // Both owned sessions come back as stopped with their titles, branches and transcripts; external does not.
    let AgentResponse::Agents(list) = fx.call(AgentRequest::List) else { panic!("not list") };
    let names: Vec<&str> = list.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["stopped-one", "with-commit"]);
    assert!(!names.contains(&"external"));

    let s1 = fx.snapshot("stopped-one");
    assert_eq!(s1.status, AgentStatus::Stopped);
    assert_eq!(s1.title.as_deref(), Some("Zażółć gęślą jaźń"));
    assert_eq!(s1.branch, "agent/stopped-one");

    let s2 = fx.snapshot("with-commit");
    assert_eq!(s2.status, AgentStatus::Stopped);
    assert_eq!(s2.title.as_deref(), Some("Fix totals"));
    assert_eq!(s2.branch, "agent/with-commit");

    // Saved transcript is still available after restart.
    let AgentResponse::ActivityLog { entries, .. } =
        fx.call(AgentRequest::ActivityLog { agent: "with-commit".into(), since: 0 })
    else {
        panic!("not activity log")
    };
    assert!(entries.iter().any(|e| e.text.contains("hello before restart")), "{entries:?}");

    // Review works on a restored stopped session with unmerged commits.
    let AgentResponse::Review(rev) = fx.call(AgentRequest::Review { agent: "with-commit".into() }) else {
        panic!("expected review")
    };
    assert_eq!(rev.files.len(), 1);
    assert_eq!(rev.files[0].path, "feature.rs");

    // Resume on the loadSession-capable session loads the previous ACP session id without duplicating replay.
    assert_eq!(
        fx.call(AgentRequest::Resume { agent: "with-commit".into(), kind: None }),
        AgentResponse::Resumed { loaded_conversation: true }
    );
    assert_eq!(fx.snapshot("with-commit").status, AgentStatus::Idle);
    assert_eq!(
        fx.call(AgentRequest::Prompt { agent: "with-commit".into(), text: "session".into() }),
        AgentResponse::Done
    );
    fx.wait("loaded session reply", |fx| (fx.snapshot("with-commit").status == AgentStatus::Idle).then_some(()));
    let AgentResponse::ActivityLog { entries, .. } =
        fx.call(AgentRequest::ActivityLog { agent: "with-commit".into(), since: 0 })
    else {
        panic!("not activity log")
    };
    assert!(entries.iter().any(|e| e.text.contains("loaded:sess-persist-42")), "{entries:?}");
    assert!(
        !entries.iter().any(|e| e.text.contains("replayed history")),
        "replay should not duplicate saved log: {entries:?}"
    );

    // Resume on a non-loadSession session starts a new conversation in the same worktree and says so in chat.
    assert_eq!(
        fx.call(AgentRequest::Resume { agent: "stopped-one".into(), kind: None }),
        AgentResponse::Resumed { loaded_conversation: false }
    );
    assert_eq!(fx.snapshot("stopped-one").status, AgentStatus::Idle);
    let AgentResponse::ActivityLog { entries, .. } =
        fx.call(AgentRequest::ActivityLog { agent: "stopped-one".into(), since: 0 })
    else {
        panic!("not activity log")
    };
    assert!(entries.iter().any(|e| e.text.contains("new conversation")), "{entries:?}");

    // Delete works after restart (including keeping unmerged branch when delete_branch is false).
    fx.host.shutdown();
    fx.host = make_host(fx.root.join("worktrees"), fx.repo.clone(), group_fn.clone());
    fx.connector = InProcess::new(vec![fx.host.clone()]);

    let AgentResponse::DeleteInfo(info) = fx.call(AgentRequest::DeleteInfo { agent: "with-commit".into() }) else {
        panic!("expected DeleteInfo")
    };
    assert_eq!(info.unmerged_commits, 1);
    assert!(!info.running);

    let AgentResponse::Deleted(done) =
        fx.call(AgentRequest::Delete { agent: "with-commit".into(), delete_branch: false })
    else {
        panic!("expected Deleted")
    };
    assert!(!done.branch_deleted, "unmerged branch stays when delete_branch is false");
    assert!(!commit_wt.exists());
    assert!(git(&fx.repo, &["show", "agent/with-commit:feature.rs"]).contains("42"));

    let AgentResponse::Deleted(done_stopped) =
        fx.call(AgentRequest::Delete { agent: "stopped-one".into(), delete_branch: false })
    else {
        panic!("expected Deleted")
    };
    assert!(done_stopped.branch_deleted, "branch with 0 unmerged commits is deleted");

    // Restart once more: deleted sessions stay gone.
    fx.host.shutdown();
    fx.host = make_host(fx.root.join("worktrees"), fx.repo.clone(), group_fn);
    fx.connector = InProcess::new(vec![fx.host.clone()]);
    let AgentResponse::Agents(list) = fx.call(AgentRequest::List) else { panic!("not list") };
    assert!(list.is_empty(), "deleted sessions must not reappear: {list:?}");
}

#[test]
fn resumed_session_first_prompt_reply_reaches_transcript_in_both_modes() {
    if !have_git() {
        return;
    }
    let mut fx = Fixture::new();
    let group_fn = {
        let recovery = RecoveryKey::generate();
        let desktop = DeviceKey::generate();
        let group = GroupState::create(&recovery, &desktop, "desktop", 1).unwrap();
        Arc::new(move || group.clone())
    };
    let make_host = |worktrees: PathBuf, repo: PathBuf, group: Arc<dyn Fn() -> GroupState + Send + Sync>| {
        let mut loadable = taco_exec::Command::new(FAKE, &[]);
        loadable.env.push(("TACO_FAKE_LOAD_SESSION".into(), "1".into()));
        loadable.env.push(("TACO_FAKE_SESSION_ID".into(), "sess-resume-stream-1".into()));
        loadable.env.push(("TACO_FAKE_REPLAY".into(), "1".into()));
        let config = HostConfig::new("node-a", worktrees, group)
            .repo("demo", repo)
            .kind("fake", taco_exec::Command::new(FAKE, &[]))
            .kind("claude-like", loadable);
        AgentHost::start(config)
    };

    fx.host = make_host(fx.root.join("worktrees"), fx.repo.clone(), group_fn.clone());
    fx.connector = InProcess::new(vec![fx.host.clone()]);

    // Start two sessions: one with loadSession: true, one with loadSession: false.
    for (name, kind) in [("loaded-s", "claude-like"), ("fresh-s", "fake")] {
        assert_eq!(
            fx.call(AgentRequest::Start(StartSpec {
                name: name.into(),
                kind: kind.into(),
                repo: "demo".into(),
                base: String::new(),
                task: "say banan".into(),
                title: None,
            })),
            AgentResponse::Done
        );
        fx.wait("initial turn idle", |fx| (fx.snapshot(name).status == AgentStatus::Idle).then_some(()));
    }

    // Restart the host so both sessions come back as stopped.
    fx.host.shutdown();
    fx.host = make_host(fx.root.join("worktrees"), fx.repo.clone(), group_fn);
    fx.connector = InProcess::new(vec![fx.host.clone()]);

    // Helper: poll ActivityLog incrementally while a streamed turn runs (just like the editor).
    let run_first_and_second_prompt = |fx: &Fixture, name: &str, expect_loaded: bool| {
        let AgentResponse::ActivityLog { entries: initial, next: mut cursor } =
            fx.call(AgentRequest::ActivityLog { agent: name.into(), since: 0 })
        else {
            panic!("not activity log")
        };
        let mut seen: Vec<String> = initial.into_iter().map(|e| e.text).collect();

        assert_eq!(
            fx.call(AgentRequest::Resume { agent: name.into(), kind: None }),
            AgentResponse::Resumed { loaded_conversation: expect_loaded }
        );
        // Poll right after Resume.
        let AgentResponse::ActivityLog { entries, next } =
            fx.call(AgentRequest::ActivityLog { agent: name.into(), since: cursor })
        else {
            panic!("not activity log")
        };
        cursor = next;
        seen.extend(entries.into_iter().map(|e| e.text));

        // First prompt after Resume: streams a leading MCP notice line followed by multi-chunk Polish reply.
        let streamed = "stream Session s-1 starts without MCP server taco-present: disableSideloadFlags.\\n\\n|Napisałem |słowo |„banan”.";
        assert_eq!(fx.call(AgentRequest::Prompt { agent: name.into(), text: streamed.into() }), AgentResponse::Done);
        // Poll aggressively every 5ms mid-stream until Idle (and once more after Idle).
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let AgentResponse::ActivityLog { entries, next } =
                fx.call(AgentRequest::ActivityLog { agent: name.into(), since: cursor })
            else {
                panic!("not activity log")
            };
            cursor = next;
            seen.extend(entries.into_iter().map(|e| e.text));
            if fx.snapshot(name).status == AgentStatus::Idle {
                let AgentResponse::ActivityLog { entries, next } =
                    fx.call(AgentRequest::ActivityLog { agent: name.into(), since: cursor })
                else {
                    panic!("not activity log")
                };
                cursor = next;
                seen.extend(entries.into_iter().map(|e| e.text));
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for first prompt after resume on {name}");
            std::thread::sleep(Duration::from_millis(5));
        }

        // The incrementally polled transcript must have the complete first reply as its own entry before EndTurn.
        let reply_pos = seen
            .iter()
            .position(|l| l == "agent: Napisałem słowo „banan”.")
            .unwrap_or_else(|| panic!("first prompt reply missing on {name} (loaded={expect_loaded}): {seen:?}"));
        let end_pos = seen[reply_pos..]
            .iter()
            .position(|l| l == "turn ended: EndTurn")
            .map(|p| reply_pos + p)
            .unwrap_or_else(|| panic!("turn ended missing after reply on {name}: {seen:?}"));
        assert!(reply_pos < end_pos);
        assert!(!seen.iter().any(|l| l.contains("replayed history")), "replay must not duplicate: {seen:?}");

        // Second prompt also reaches the transcript cleanly.
        assert_eq!(
            fx.call(AgentRequest::Prompt { agent: name.into(), text: "stream druga |odpowiedź".into() }),
            AgentResponse::Done
        );
        fx.wait("second turn idle", |fx| (fx.snapshot(name).status == AgentStatus::Idle).then_some(()));
        let AgentResponse::ActivityLog { entries, .. } =
            fx.call(AgentRequest::ActivityLog { agent: name.into(), since: cursor })
        else {
            panic!("not activity log")
        };
        seen.extend(entries.into_iter().map(|e| e.text));
        assert!(seen.iter().any(|l| l == "agent: druga odpowiedź"), "second reply missing on {name}: {seen:?}");
    };

    run_first_and_second_prompt(&fx, "loaded-s", true);
    run_first_and_second_prompt(&fx, "fresh-s", false);
}

#[test]
fn claude_resume_capture_delivers_mcp_warning_and_multi_chunk_reply() {
    if !have_git() {
        return;
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude_resume_capture.jsonl");
    assert!(fixture.is_file(), "missing fixture: {}", fixture.display());

    for post_load_at in ["load", "prompt"] {
        let mut fx = Fixture::new();
        let group_fn = {
            let recovery = RecoveryKey::generate();
            let desktop = DeviceKey::generate();
            let group = GroupState::create(&recovery, &desktop, "desktop", 1).unwrap();
            Arc::new(move || group.clone())
        };
        let make_host = |worktrees: PathBuf, repo: PathBuf, group: Arc<dyn Fn() -> GroupState + Send + Sync>| {
            let mut cmd = taco_exec::Command::new(FAKE, &[]);
            cmd.env.push(("TACO_FAKE_REPLAY_FILE".into(), fixture.to_string_lossy().into_owned()));
            cmd.env.push(("TACO_FAKE_SESSION_ID".into(), "5307459b-064f-42b4-a50d-5d2a810fe3e6".into()));
            cmd.env.push(("TACO_FAKE_REPLAY_POST_LOAD_AT".into(), post_load_at.into()));
            cmd.env.push(("TACO_FAKE_REPLAY_CHUNK_MS".into(), "15".into()));
            let config = HostConfig::new("node-a", worktrees, group).repo("demo", repo).kind("claude", cmd);
            AgentHost::start(config)
        };

        fx.host = make_host(fx.root.join("worktrees"), fx.repo.clone(), group_fn.clone());
        fx.connector = InProcess::new(vec![fx.host.clone()]);

        // Initial session before node restart.
        assert_eq!(
            fx.call(AgentRequest::Start(StartSpec {
                name: "owoce".into(),
                kind: "claude".into(),
                repo: "demo".into(),
                base: String::new(),
                task: "say śliwka".into(),
                title: Some("Owoce".into()),
            })),
            AgentResponse::Done
        );
        fx.wait("initial turn idle", |fx| (fx.snapshot("owoce").status == AgentStatus::Idle).then_some(()));

        // Restart host so the session comes back as stopped with saved acp_session_id & transcript.
        fx.host.shutdown();
        fx.host = make_host(fx.root.join("worktrees"), fx.repo.clone(), group_fn);
        fx.connector = InProcess::new(vec![fx.host.clone()]);

        let AgentResponse::ActivityLog { entries: initial, next: mut cursor } =
            fx.call(AgentRequest::ActivityLog { agent: "owoce".into(), since: 0 })
        else {
            panic!("not activity log")
        };
        let mut seen: Vec<String> = initial.into_iter().map(|e| e.text).collect();

        // Resume via session/load (replays L2..L18, then L19..L25).
        assert_eq!(
            fx.call(AgentRequest::Resume { agent: "owoce".into(), kind: None }),
            AgentResponse::Resumed { loaded_conversation: true }
        );

        // Immediately send the first prompt after Resume (as in the capture).
        assert_eq!(
            fx.call(AgentRequest::Prompt {
                agent: "owoce".into(),
                text: "Jakie owoce padły wcześniej w tej rozmowie? Odpowiedz jednym zdaniem.".into(),
            }),
            AgentResponse::Done
        );

        // Poll incrementally every 5ms until Idle (and once more after Idle).
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let AgentResponse::ActivityLog { entries, next } =
                fx.call(AgentRequest::ActivityLog { agent: "owoce".into(), since: cursor })
            else {
                panic!("not activity log")
            };
            cursor = next;
            seen.extend(entries.into_iter().map(|e| e.text));
            if fx.snapshot("owoce").status == AgentStatus::Idle {
                let AgentResponse::ActivityLog { entries, .. } =
                    fx.call(AgentRequest::ActivityLog { agent: "owoce".into(), since: cursor })
                else {
                    panic!("not activity log")
                };
                seen.extend(entries.into_iter().map(|e| e.text));
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for idle (post_load_at={post_load_at})");
            std::thread::sleep(Duration::from_millis(5));
        }

        let expected_reply = "agent: W tej rozmowie padły trzy owoce: banan, gruszka i śliwka.";
        assert!(
            seen.iter().any(|l| l == expected_reply),
            "post_load_at={post_load_at}: streamed reply missing from polled transcript: {seen:#?}"
        );
        assert!(
            seen.iter().any(|l| l.contains("taco-present") && l.contains("disableSideloadFlags")),
            "post_load_at={post_load_at}: MCP warning missing from polled transcript: {seen:#?}"
        );
        // Check persisted sessions.json on disk also has the full reply.
        let persisted = std::fs::read_to_string(fx.root.join("worktrees").join("sessions.json")).unwrap();
        assert!(
            persisted.contains("W tej rozmowie padły trzy owoce: banan, gruszka i śliwka."),
            "post_load_at={post_load_at}: sessions.json missing reply: {persisted}"
        );
    }
}

fn activity_lines(fx: &Fixture, agent: &str) -> Vec<String> {
    let AgentResponse::ActivityLog { entries, .. } =
        fx.call(AgentRequest::ActivityLog { agent: agent.into(), since: 0 })
    else {
        panic!("not an activity log")
    };
    entries.into_iter().map(|e| e.text).collect()
}

#[test]
fn a_prompt_during_a_turn_waits_and_is_sent_when_the_turn_ends() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    fx.start("queue", "run cargo test");
    fx.wait("the command waits for a person", |fx| fx.pending().into_iter().next());

    // Two prompts while the turn runs: both are taken, neither is lost.
    for text in ["say first", "say second"] {
        let answer = fx.call(AgentRequest::Prompt { agent: "queue".into(), text: text.into() });
        assert_eq!(answer, AgentResponse::Done, "{text}");
    }
    let lines = activity_lines(&fx, "queue");
    assert!(lines.contains(&"queued: say first".to_owned()), "{lines:?}");
    assert!(lines.contains(&"queued: say second".to_owned()), "{lines:?}");
    assert!(!lines.contains(&"you: say first".to_owned()), "{lines:?}");

    // The turn ends with the rejection; the waiting prompts go to the agent one turn each, in order.
    let view = fx.pending().remove(0);
    assert_eq!(fx.decide(&view, &fx.desktop, OptionKind::RejectOnce), AgentResponse::Decided(view.id));
    let lines = fx.wait("both queued prompts answered", |fx| {
        let lines = activity_lines(fx, "queue");
        lines.contains(&"agent: second".to_owned()).then_some(lines)
    });
    let at = |line: &str| lines.iter().position(|l| l == line).unwrap_or_else(|| panic!("{line} in {lines:?}"));
    assert!(at("you: say first") < at("agent: first"), "{lines:?}");
    assert!(at("agent: first") < at("you: say second"), "{lines:?}");
    assert!(at("you: say second") < at("agent: second"), "{lines:?}");
    fx.wait("idle after the queue", |fx| (fx.snapshot("queue").status == AgentStatus::Idle).then_some(()));

    // A stop drops what still waits, and says so.
    assert_eq!(fx.call(AgentRequest::Prompt { agent: "queue".into(), text: "wait".into() }), AgentResponse::Done);
    assert_eq!(fx.call(AgentRequest::Prompt { agent: "queue".into(), text: "say never".into() }), AgentResponse::Done);
    assert_eq!(fx.call(AgentRequest::Stop { agent: "queue".into() }), AgentResponse::Done);
    let lines = activity_lines(&fx, "queue");
    assert!(lines.contains(&"queued message dropped: the session ended".to_owned()), "{lines:?}");
    assert!(!lines.contains(&"you: say never".to_owned()), "{lines:?}");
}

/// A bare repository next to the fixture's repository, added to it as `origin`. Nothing in
/// these tests talks to a real remote.
fn bare_origin(fx: &Fixture) -> PathBuf {
    let bare = fx.root.join("remote.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "-q", "--bare"]);
    git(&fx.repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    bare
}

fn edited_and_idle(fx: &Fixture, name: &str) {
    fx.start(name, "edit src/lib.rs pub fn one() -> u32 { 11 }");
    let view = fx.wait("a pending request", |fx| fx.pending().into_iter().find(|p| p.agent == name));
    fx.decide(&view, &fx.desktop, OptionKind::AllowOnce);
    fx.wait("the turn to end", |fx| (fx.snapshot(name).status == AgentStatus::Idle).then_some(()));
}

#[test]
fn a_branch_is_pushed_to_a_local_bare_remote_and_a_pull_request_is_opened_through_gh() {
    if !have_git() {
        return;
    }
    let fx = Fixture::with_gh(Some(FAKE_GH.into()));
    let bare = bare_origin(&fx);
    edited_and_idle(&fx, "pub");

    // The dialog's facts: origin by default, one file not committed yet, nothing pushed.
    let AgentResponse::PublishInfo(info) = fx.call(AgentRequest::PublishInfo { agent: "pub".into(), remote: None })
    else {
        panic!("not publish info")
    };
    assert_eq!(info.remote.as_deref(), Some("origin"));
    assert_eq!(info.remotes, ["origin"]);
    assert!(info.remote_url.ends_with("remote.git"), "{}", info.remote_url);
    assert_eq!((info.branch.as_str(), info.base.as_str()), ("agent/pub", "main"));
    assert_eq!((info.uncommitted, info.ahead, info.pushed, info.gh), (1, 0, false, true));

    // A pull request needs the branch on the remote first.
    let AgentResponse::Error(e) =
        fx.call(AgentRequest::OpenPullRequest { agent: "pub".into(), remote: "origin".into() })
    else {
        panic!("a pull request before the push")
    };
    assert!(e.contains("push the branch first"), "{e}");

    // The push commits the work like Accept does and sets the upstream.
    let AgentResponse::Pushed(pushed) = fx.call(AgentRequest::Push { agent: "pub".into(), remote: "origin".into() })
    else {
        panic!("not pushed")
    };
    assert_eq!((pushed.remote.as_str(), pushed.branch.as_str(), pushed.committed_files), ("origin", "agent/pub", 1));
    assert_eq!(git(&bare, &["rev-parse", "--short=8", "refs/heads/agent/pub"]), pushed.commit);
    assert_eq!(git(&bare, &["log", "--format=%s", "-1", "agent/pub"]), "Work of agent pub");
    assert!(git(&bare, &["show", "agent/pub:src/lib.rs"]).contains("11 }"));
    assert_eq!(git(&fx.repo, &["config", "branch.agent/pub.remote"]), "origin");
    // The user's branch is untouched.
    assert_eq!(std::fs::read_to_string(fx.repo.join("src/lib.rs")).unwrap(), "pub fn one() -> u32 { 1 }\n");

    let AgentResponse::PublishInfo(info) = fx.call(AgentRequest::PublishInfo { agent: "pub".into(), remote: None })
    else {
        panic!("not publish info")
    };
    assert_eq!((info.uncommitted, info.ahead, info.pushed), (0, 0, true));

    // gh gets the base, the head and the title of the one commit, in the agent's worktree.
    let AgentResponse::PullRequest(pr) =
        fx.call(AgentRequest::OpenPullRequest { agent: "pub".into(), remote: "origin".into() })
    else {
        panic!("no pull request")
    };
    assert_eq!(pr.url, "https://git.example/demo/pull/1");
    assert_eq!((pr.base.as_str(), pr.branch.as_str()), ("main", "agent/pub"));
    let log = std::fs::read_to_string(fx.root.join("worktrees/demo/fake-gh.log")).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert!(lines[0].ends_with("pub"), "{log}");
    assert_eq!(
        lines[1..],
        ["pr", "create", "--base", "main", "--head", "agent/pub", "--title", "Work of agent pub", "--body", ""]
    );
    let AgentResponse::Activity { lines, .. } = fx.call(AgentRequest::Activity { agent: "pub".into(), since: 0 })
    else {
        panic!("not activity")
    };
    assert!(lines.iter().any(|l| l.starts_with("pushed agent/pub to origin")), "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("https://git.example/demo/pull/1")), "{lines:?}");
}

#[test]
fn publishing_refuses_unknown_remotes_option_like_names_a_working_agent_and_a_node_without_gh() {
    if !have_git() {
        return;
    }
    let fx = Fixture::with_gh(Some(fx_missing()));
    let bare = bare_origin(&fx);

    // While the agent waits for an approval nothing is pushed.
    fx.start("busy", "edit src/lib.rs pub fn one() -> u32 { 11 }");
    let view = fx.wait("a pending request", |fx| fx.pending().into_iter().next());
    let AgentResponse::Error(e) = fx.call(AgentRequest::Push { agent: "busy".into(), remote: "origin".into() }) else {
        panic!("pushed a working agent")
    };
    assert!(e.contains("still working"), "{e}");
    fx.decide(&view, &fx.desktop, OptionKind::AllowOnce);
    fx.wait("the turn to end", |fx| (fx.snapshot("busy").status == AgentStatus::Idle).then_some(()));

    for remote in ["nope", "-x", "--upload-pack=touch x", "/tmp/elsewhere"] {
        let AgentResponse::Error(e) = fx.call(AgentRequest::Push { agent: "busy".into(), remote: remote.into() })
        else {
            panic!("pushed to {remote}")
        };
        assert!(e.contains("remote"), "{remote}: {e}");
        let AgentResponse::Error(_) =
            fx.call(AgentRequest::PublishInfo { agent: "busy".into(), remote: Some(remote.into()) })
        else {
            panic!("info for {remote}")
        };
    }
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&bare)
            .args(["rev-parse", "--verify", "--quiet", "refs/heads/agent/busy"])
            .output()
            .is_ok_and(|o| !o.status.success())
    );

    // No gh on the node: the dialog hides the action and the node refuses it.
    let AgentResponse::PublishInfo(info) = fx.call(AgentRequest::PublishInfo { agent: "busy".into(), remote: None })
    else {
        panic!("not publish info")
    };
    assert!(!info.gh);
    let AgentResponse::Pushed(_) = fx.call(AgentRequest::Push { agent: "busy".into(), remote: "origin".into() }) else {
        panic!("not pushed")
    };
    let AgentResponse::Error(e) =
        fx.call(AgentRequest::OpenPullRequest { agent: "busy".into(), remote: "origin".into() })
    else {
        panic!("a pull request without gh")
    };
    assert!(e.contains("`gh` is not installed"), "{e}");
}

fn fx_missing() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-such-gh")
}

#[test]
fn a_hanging_gh_or_push_is_stopped_after_the_timeout_and_the_review_lock_is_released() {
    if !have_git() {
        return;
    }
    let fx = Fixture::with_publish(Some(FAKE_GH.into()), Duration::from_secs(1));
    let bare = bare_origin(&fx);
    edited_and_idle(&fx, "slow");
    let AgentResponse::Pushed(_) = fx.call(AgentRequest::Push { agent: "slow".into(), remote: "origin".into() }) else {
        panic!("not pushed")
    };

    // gh never answers: stopped, with a readable error, and the node answers again at once.
    std::fs::write(fx.root.join("worktrees/demo/fake-gh.hang"), "").unwrap();
    let started = Instant::now();
    let AgentResponse::Error(e) =
        fx.call(AgentRequest::OpenPullRequest { agent: "slow".into(), remote: "origin".into() })
    else {
        panic!("a hanging gh answered")
    };
    assert!(e.contains("gh pr create did not finish in 1 s and was stopped"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
    let AgentResponse::Review(_) = fx.call(AgentRequest::Review { agent: "slow".into() }) else {
        panic!("the review lock was kept")
    };

    // A remote whose hook never ends: the push is stopped the same way.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hook = bare.join("hooks/pre-receive");
        std::fs::write(&hook, "#!/bin/sh\nsleep 60\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(fx.root.join("worktrees/demo/slow/src/lib.rs"), "pub fn one() -> u32 { 12 }\n").unwrap();
        let before = git(&bare, &["rev-parse", "refs/heads/agent/slow"]);
        let started = Instant::now();
        let AgentResponse::Error(e) = fx.call(AgentRequest::Push { agent: "slow".into(), remote: "origin".into() })
        else {
            panic!("a hanging push answered")
        };
        assert!(e.contains("git push to origin did not finish in 1 s and was stopped"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
        assert_eq!(git(&bare, &["rev-parse", "refs/heads/agent/slow"]), before);
        let AgentResponse::Review(_) = fx.call(AgentRequest::Review { agent: "slow".into() }) else {
            panic!("the review lock was kept")
        };
    }
    #[cfg(not(unix))]
    let _ = bare;
}

#[test]
fn a_device_switches_the_session_mode_and_accept_edits_skips_the_inbox_for_edits() {
    if !have_git() {
        return;
    }
    let fx = Fixture::with_fake_env(&[("TACO_FAKE_MODES", "claude")]);
    fx.start("modes", "");
    // The adapter starts in `auto`; Taco puts the session into Default and offers three modes.
    let snap = fx.snapshot("modes");
    assert_eq!(snap.modes, SessionMode::ALL);
    assert_eq!(snap.mode, Some(SessionMode::Default));

    let set = |mode| fx.call(AgentRequest::SetMode { agent: "modes".into(), mode });
    assert_eq!(set(SessionMode::AcceptEdits), AgentResponse::Done);
    assert_eq!(fx.snapshot("modes").mode, Some(SessionMode::AcceptEdits));

    // An edit inside the worktree goes through without a request; a command still asks.
    let prompt = |text: &str| fx.call(AgentRequest::Prompt { agent: "modes".into(), text: text.into() });
    assert_eq!(prompt("edit src/new.rs pub fn two() -> u32 { 2 }"), AgentResponse::Done);
    fx.wait("the edit's turn to end", |fx| (fx.snapshot("modes").status == AgentStatus::Idle).then_some(()));
    let worktree = fx.root.join("worktrees/demo/modes");
    assert_eq!(std::fs::read_to_string(worktree.join("src/new.rs")).unwrap(), "pub fn two() -> u32 { 2 }\n");
    let lines = activity_lines(&fx, "modes");
    assert!(lines.contains(&"mode: Accept edits".to_owned()), "{lines:?}");
    assert!(lines.contains(&"edit allowed by the session mode Accept edits".to_owned()), "{lines:?}");
    assert_eq!(prompt("run cargo test"), AgentResponse::Done);
    let view = fx.wait("the command waits for a person", |fx| fx.pending().into_iter().next());
    assert_eq!(view.kind, "execute");
    assert_eq!(fx.decide(&view, &fx.desktop, OptionKind::RejectOnce), AgentResponse::Decided(view.id));
    fx.wait("idle after the command", |fx| (fx.snapshot("modes").status == AgentStatus::Idle).then_some(()));

    // The chosen mode survives a stop and a resume.
    assert_eq!(set(SessionMode::Plan), AgentResponse::Done);
    assert_eq!(fx.call(AgentRequest::Stop { agent: "modes".into() }), AgentResponse::Done);
    let stopped = fx.snapshot("modes");
    assert_eq!((stopped.mode, stopped.modes.len()), (None, 0), "a stopped session offers no switch");
    assert!(matches!(set(SessionMode::Default), AgentResponse::Error(e) if e.contains("resume it first")));
    assert!(matches!(
        fx.call(AgentRequest::Resume { agent: "modes".into(), kind: None }),
        AgentResponse::Resumed { .. }
    ));
    assert_eq!(fx.snapshot("modes").mode, Some(SessionMode::Plan));
    assert_eq!(prompt("mode"), AgentResponse::Done);
    fx.wait("the agent says its mode", |fx| {
        activity_lines(fx, "modes").contains(&"agent: mode:plan".to_owned()).then_some(())
    });
}

#[test]
fn an_agent_without_modes_refuses_a_switch() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    fx.start("plain", "");
    let snap = fx.snapshot("plain");
    assert_eq!((snap.mode, snap.modes.len()), (None, 0));
    let answer = fx.call(AgentRequest::SetMode { agent: "plain".into(), mode: SessionMode::Plan });
    assert!(matches!(answer, AgentResponse::Error(ref e) if e.contains("does not offer")), "{answer:?}");
}

#[test]
fn a_turn_the_agent_starts_after_a_background_task_is_shown_and_ends() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    fx.start("bg", "background 300 the background build finished");
    // The prompted turn ends at once; the agent's own turn starts later, with no prompt.
    fx.wait("the session works on its own", |fx| {
        activity_lines(fx, "bg").contains(&"the agent started a turn on its own".to_owned()).then_some(())
    });
    fx.wait("the session works", |fx| (fx.snapshot("bg").status == AgentStatus::Working).then_some(()));
    let lines = fx.wait("the agent's turn ends", |fx| {
        let lines = activity_lines(fx, "bg");
        (fx.snapshot("bg").status == AgentStatus::Idle).then_some(lines)
    });
    let at = |line: &str| lines.iter().rposition(|l| l == line).unwrap_or_else(|| panic!("{line} in {lines:?}"));
    assert!(at("the agent started a turn on its own") < at("agent: the background build finished"), "{lines:?}");
    assert!(at("agent: the background build finished") < at("turn ended: EndTurn"), "{lines:?}");
    // A prompt after it is a normal turn.
    assert_eq!(fx.call(AgentRequest::Prompt { agent: "bg".into(), text: "say next".into() }), AgentResponse::Done);
    fx.wait("the reply", |fx| activity_lines(fx, "bg").contains(&"agent: next".to_owned()).then_some(()));
}

#[test]
fn the_sessions_of_a_repository_build_into_one_shared_cargo_target() {
    if !have_git() {
        return;
    }
    let fx = Fixture::new();
    let shared = taco_agents::host::cargo_target_dir(&fx.root.join("worktrees"), "demo");
    for name in ["first", "second"] {
        fx.start(name, "env CARGO_TARGET_DIR");
        let want = format!("agent: {}", shared.display());
        fx.wait("the agent says its target directory", |fx| activity_lines(fx, name).contains(&want).then_some(()));
    }
}

#[test]
fn resumed_session_without_saved_transcript_splits_replayed_replies_and_tracks_live_edits() {
    use serde_json::json;

    if !have_git() {
        return;
    }
    let mut fx = Fixture::new();
    fx.host.shutdown();

    let worktrees = fx.root.join("worktrees");
    let wt = taco_agents::WorktreeManager::new(&fx.repo, worktrees.join("demo")).create("replayed", "main").unwrap();
    let old_file = wt.path.join("README.md").to_string_lossy().into_owned();

    let replay_path = fx.root.join("replay.jsonl");
    let script_lines = [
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
                "sessionId": "sess-replay-42",
                "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "first prompt"}}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-replay-42",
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
                "sessionId": "sess-replay-42",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "first reply"}}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-replay-42",
                "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "second prompt"}}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-replay-42",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "second reply"}}
            }
        }),
        json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "sess-replay-42"}}),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-replay-42",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "ack"}}
            }
        }),
        json!({"jsonrpc": "2.0", "id": 3, "result": {"stopReason": "end_turn"}}),
    ];
    let script = script_lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
    std::fs::write(&replay_path, script).unwrap();

    let store = json!({
        "sessions": {
            "replayed": {
                "name": "replayed",
                "kind": "claude-like",
                "repo": "demo",
                "base": "main",
                "last_status": "stopped",
                "acp_session_id": "sess-replay-42",
                "activity": []
            }
        }
    });
    std::fs::write(worktrees.join("sessions.json"), serde_json::to_vec_pretty(&store).unwrap()).unwrap();

    let recovery = RecoveryKey::generate();
    let desktop = DeviceKey::generate();
    let group = GroupState::create(&recovery, &desktop, "desktop", 1).unwrap();
    fx.desktop = desktop;
    let mut loadable = taco_exec::Command::new(FAKE, &[]);
    loadable.env.push(("TACO_FAKE_REPLAY_FILE".into(), replay_path.to_string_lossy().into_owned()));
    let config = HostConfig::new("node-a", &worktrees, Arc::new(move || group.clone()))
        .repo("demo", &fx.repo)
        .kind("claude-like", loadable);
    let host = AgentHost::start(config);
    fx.connector = InProcess::new(vec![host.clone()]);
    fx.host = host;

    assert_eq!(fx.snapshot("replayed").status, AgentStatus::Stopped);
    assert!(activity_lines(&fx, "replayed").is_empty());

    assert_eq!(
        fx.call(AgentRequest::Resume { agent: "replayed".into(), kind: None }),
        AgentResponse::Resumed { loaded_conversation: true }
    );

    // Without sending any new prompt, both replayed replies appear on separate lines and the last
    // reply is already committed rather than stuck pending.
    let lines = fx.wait("replayed last reply", |fx| {
        let lines = activity_lines(fx, "replayed");
        lines.iter().any(|l| l.contains("second reply")).then_some(lines)
    });
    assert!(lines.contains(&"tool edit: edit README.md".to_owned()), "{lines:?}");
    assert!(lines.contains(&"tool done: edit README.md".to_owned()), "{lines:?}");
    assert!(lines.contains(&"agent: first reply".to_owned()), "{lines:?}");
    assert!(lines.contains(&"agent: second reply".to_owned()), "{lines:?}");
    assert!(fx.snapshot("replayed").changed_files.is_empty(), "{:?}", fx.snapshot("replayed").changed_files);

    // Consume the scripted prompt reply, then run a live edit turn and verify changed_files updates.
    assert_eq!(fx.call(AgentRequest::Prompt { agent: "replayed".into(), text: "say ack".into() }), AgentResponse::Done);
    fx.wait("ack turn idle", |fx| {
        (fx.snapshot("replayed").status == AgentStatus::Idle
            && activity_lines(fx, "replayed").contains(&"agent: ack".to_owned()))
        .then_some(())
    });

    assert_eq!(
        fx.call(AgentRequest::Prompt {
            agent: "replayed".into(),
            text: "edit src/live.rs pub fn live() -> u32 { 7 }".into(),
        }),
        AgentResponse::Done
    );
    let view = fx.wait("live edit approval", |fx| fx.pending().into_iter().next());
    assert_eq!(fx.snapshot("replayed").changed_files, ["src/live.rs"]);
    assert_eq!(fx.decide(&view, &fx.desktop, OptionKind::AllowOnce), AgentResponse::Decided(view.id));
    fx.wait("live edit turn idle", |fx| (fx.snapshot("replayed").status == AgentStatus::Idle).then_some(()));
    assert_eq!(fx.snapshot("replayed").changed_files, ["src/live.rs"]);
}

#[test]
fn replayed_history_preserves_thoughts_message_ids_and_handshake_mode() {
    use serde_json::json;

    if !have_git() {
        return;
    }
    let mut fx = Fixture::new();
    fx.host.shutdown();

    let worktrees = fx.root.join("worktrees");
    taco_agents::WorktreeManager::new(&fx.repo, worktrees.join("demo")).create("history-check", "main").unwrap();

    let replay_path = fx.root.join("history_mode.jsonl");
    let script_lines = [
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
                "sessionId": "sess-history-mode",
                "update": {"sessionUpdate": "current_mode_update", "currentModeId": "acceptEdits"}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-history-mode",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Answer: "},
                    "messageId": "m1"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-history-mode",
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {"type": "text", "text": "checking"}
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-history-mode",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "42."},
                    "messageId": "m1"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-history-mode",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Next: "},
                    "messageId": "m2"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-history-mode",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "bg-1",
                    "status": "in_progress"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-history-mode",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "ok."},
                    "messageId": "m2"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-history-mode",
                "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "more"}}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-history-mode",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "No id"}
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-history-mode",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "With id"},
                    "messageId": "m3"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": {
                "sessionId": "sess-history-mode",
                "modes": {
                    "currentModeId": "auto",
                    "availableModes": [
                        {"id": "auto", "name": "Auto"},
                        {"id": "default", "name": "Default"},
                        {"id": "acceptEdits", "name": "Accept Edits"},
                        {"id": "plan", "name": "Plan"}
                    ]
                }
            }
        }),
    ];
    let script = script_lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
    std::fs::write(&replay_path, script).unwrap();

    let store = json!({
        "sessions": {
            "history-check": {
                "name": "history-check",
                "kind": "claude-like",
                "repo": "demo",
                "base": "main",
                "last_status": "stopped",
                "acp_session_id": "sess-history-mode",
                "mode": "plan",
                "activity": []
            }
        }
    });
    std::fs::write(worktrees.join("sessions.json"), serde_json::to_vec_pretty(&store).unwrap()).unwrap();

    let recovery = RecoveryKey::generate();
    let desktop = DeviceKey::generate();
    let group = GroupState::create(&recovery, &desktop, "desktop", 1).unwrap();
    let mut loadable = taco_exec::Command::new(FAKE, &[]);
    loadable.env.push(("TACO_FAKE_REPLAY_FILE".into(), replay_path.to_string_lossy().into_owned()));
    let config = HostConfig::new("node-a", &worktrees, Arc::new(move || group.clone()))
        .repo("demo", &fx.repo)
        .kind("claude-like", loadable);
    let host = AgentHost::start(config);
    fx.connector = InProcess::new(vec![host.clone()]);
    fx.host = host;

    assert_eq!(
        fx.call(AgentRequest::Resume { agent: "history-check".into(), kind: None }),
        AgentResponse::Resumed { loaded_conversation: true }
    );

    let lines = fx.wait("history pumped", |fx| {
        let lines = activity_lines(fx, "history-check");
        lines.iter().any(|l| l.contains("With id")).then_some(lines)
    });
    assert_eq!(
        lines,
        vec![
            "resumed session on agent/history-check",
            "agent: Answer: 42.",
            "agent: Next: ok.",
            "agent: No id",
            "agent: With id",
        ]
    );
    assert_eq!(fx.snapshot("history-check").mode, Some(SessionMode::Plan));
}
