//! Headless UI tests for the redesigned Agents panel:
//! - list shows each agent's machine, status and waiting badge;
//! - selecting an agent opens its chat with folded tool calls and compact header actions;
//! - approval requests render inline in the chat and Allow sends a signed decision;
//! - New session offers Model and Machine dropdown pickers and starts with sensible defaults;
//! - narrow and phone layouts navigate list -> chat -> back.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use taco_agents::model::{OptionKind, PermissionOption};
use taco_agents::{
    AgentRequest, AgentResponse, AgentSnapshot, AgentStatus, AgentsConnector, NodeInfo, PendingView, StartSpec,
};
use taco_app::identity::GroupDir;
use taco_app::{App, HostPaths, Msg, Panel, WorkspaceSpec, new_app};
use taco_platform::Platform;
use taco_platform::headless::HeadlessPlatform;
use taco_ui::{A11yTree, Button, Id, Keystroke, Modifiers, Role, TextInput, Ui};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-agents-ui-{tag}-{}-{n}-{k}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn write(&self, path: &str, contents: &str) {
        let full = self.0.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, contents).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn project(tag: &str) -> TempDir {
    let d = TempDir::new(tag);
    d.write("Cargo.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n");
    d.write("README.md", "# Demo\n");
    d.write("src/main.rs", "fn main() {}\n");
    d
}

struct Harness {
    ui: Ui,
    app: App,
    now: f64,
    platform: Box<dyn Platform>,
    _config: TempDir,
}

impl Harness {
    fn new(folder: &Path, size: (f32, f32), touch: bool, with_identity: bool) -> Harness {
        let config = TempDir::new("host");
        config.write("machine.toml", "auto_save = false\n[lsp]\nrust = \"off\"\n");
        let identity = with_identity.then(|| {
            let dir = config.0.join("identity");
            GroupDir::new(&dir).create_group("tablet").expect("init device identity");
            dir
        });
        let host = HostPaths { group: None, machine: Some(config.0.join("machine.toml")), identity };
        let specs = vec![WorkspaceSpec::local(folder).unwrap()];
        let (mut ui, app) = new_app(touch, specs, host);
        ui.set_viewport(size.0, size.1, 1.0);
        let mut h = Harness { ui, app, now: 0.0, platform: Box::new(HeadlessPlatform::default()), _config: config };
        h.frames(4);
        h
    }

    fn desktop(dir: &TempDir) -> Harness {
        Harness::new(&dir.0, (1280.0, 800.0), false, true)
    }

    fn phone(dir: &TempDir) -> Harness {
        Harness::new(&dir.0, (412.0, 915.0), true, true)
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.now += 0.05;
            self.ui.set_time(self.now);
            self.app.service(&mut self.ui.cx, &mut *self.platform);
            let app = &mut self.app;
            self.ui.frame(self.now, &mut |cx| app.view(cx));
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Harness) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}\n{}", self.tree().dump());
            std::thread::sleep(Duration::from_millis(20));
            self.frames(1);
        }
    }

    fn tree(&self) -> A11yTree {
        self.ui.accessibility()
    }

    fn click(&mut self, id: Id) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", self.tree().dump()));
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        self.ui.pointer_down(x, y, Button::Primary, Modifiers::NONE, false);
        self.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
        self.frames(4);
    }

    fn tap(&mut self, id: Id) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", self.tree().dump()));
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        self.ui.pointer_down(x, y, Button::Primary, Modifiers::NONE, true);
        self.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, true);
        self.frames(4);
    }

    fn key(&mut self, spec: &str) {
        self.ui.key_down(&Keystroke::parse(spec).unwrap(), None);
        self.frames(3);
    }

    fn type_text(&mut self, s: &str) {
        self.ui.text_input(&TextInput::Insert(s.to_owned()));
        self.frames(2);
    }

    fn assert_a11y_clean(&self) {
        let missing = self.ui.audit_accessibility();
        assert!(missing.is_empty(), "accessibility audit failed: {missing:?}");
    }
}

#[derive(Default)]
struct Recorded {
    started: Vec<(String, StartSpec)>,
    decided: Vec<(String, Vec<u8>)>,
    prompted: Vec<(String, String, String)>,
}

struct FakeCluster {
    recorded: Arc<Mutex<Recorded>>,
    pending_cleared: Arc<Mutex<bool>>,
}

impl FakeCluster {
    fn new() -> (Arc<Self>, Arc<Mutex<Recorded>>) {
        let recorded = Arc::new(Mutex::new(Recorded::default()));
        let c = Arc::new(FakeCluster { recorded: recorded.clone(), pending_cleared: Arc::new(Mutex::new(false)) });
        (c, recorded)
    }
}

impl AgentsConnector for FakeCluster {
    fn nodes(&self) -> Vec<String> {
        vec!["beta".into(), "alpha".into()]
    }

    fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        Ok(match request {
            AgentRequest::Info if node == "beta" => AgentResponse::Info(NodeInfo {
                node: "beta".into(),
                repos: vec!["demo".into(), "tools".into()],
                kinds: vec!["claude".into(), "codex".into()],
            }),
            AgentRequest::Info => AgentResponse::Info(NodeInfo {
                node: "alpha".into(),
                repos: vec!["docs".into()],
                kinds: vec!["claude".into()],
            }),
            AgentRequest::List if node == "beta" => {
                let cleared = *self.pending_cleared.lock().unwrap();
                AgentResponse::Agents(vec![
                    AgentSnapshot {
                        name: "fix-totals".into(),
                        node: "beta".into(),
                        repo: "demo".into(),
                        branch: "agent/fix-totals".into(),
                        status: if cleared { AgentStatus::Working } else { AgentStatus::WaitingForApproval },
                        task: Some("Fix off-by-one in totals".into()),
                        changed_files: vec!["src/main.rs".into()],
                        tokens: None,
                        cost: None,
                        pending_approvals: usize::from(!cleared),
                        version: 2,
                        present_connected: false,
                        title: None,
                        kind: Some("claude".into()),
                        mode: None,
                        modes: Vec::new(),
                    },
                    AgentSnapshot {
                        name: "bench-parser".into(),
                        node: "beta".into(),
                        repo: "demo".into(),
                        branch: "agent/bench-parser".into(),
                        status: AgentStatus::Working,
                        task: Some("Profile parser allocations".into()),
                        changed_files: Vec::new(),
                        tokens: None,
                        cost: None,
                        pending_approvals: 0,
                        version: 1,
                        present_connected: false,
                        title: None,
                        kind: Some("codex".into()),
                        mode: None,
                        modes: Vec::new(),
                    },
                ])
            }
            AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                name: "write-docs".into(),
                node: "alpha".into(),
                repo: "docs".into(),
                branch: "agent/write-docs".into(),
                status: AgentStatus::Idle,
                task: Some("Document formatting helpers".into()),
                changed_files: vec!["README.md".into()],
                tokens: None,
                cost: None,
                pending_approvals: 0,
                version: 1,
                present_connected: false,
                title: None,
                kind: Some("claude".into()),
                mode: None,
                modes: Vec::new(),
            }]),
            AgentRequest::Approvals if node == "beta" => {
                if *self.pending_cleared.lock().unwrap() {
                    AgentResponse::Approvals(Vec::new())
                } else {
                    AgentResponse::Approvals(vec![PendingView {
                        id: 7,
                        nonce: 42,
                        agent: "fix-totals".into(),
                        title: "cargo test -p demo".into(),
                        kind: "execute".into(),
                        paths: vec!["tests/totals.rs".into()],
                        outside_worktree: false,
                        options: vec![
                            PermissionOption {
                                id: "allow-once".into(),
                                name: "Allow once".into(),
                                kind: OptionKind::AllowOnce,
                            },
                            PermissionOption {
                                id: "reject-once".into(),
                                name: "Reject".into(),
                                kind: OptionKind::RejectOnce,
                            },
                        ],
                        edits: Vec::new(),
                        since: 10,
                    }])
                }
            }
            AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
            AgentRequest::Activity { agent, since } if agent == "fix-totals" => AgentResponse::Activity {
                lines: if *since >= 3 {
                    Vec::new()
                } else {
                    vec![
                        "you: Fix off-by-one in totals".into(),
                        "tool read: src/main.rs".into(),
                        "I found the loop bug and updated src/main.rs.".into(),
                    ]
                },
                next: 3,
            },
            AgentRequest::Activity { agent, since } if agent == "write-docs" => AgentResponse::Activity {
                lines: if *since >= 2 {
                    Vec::new()
                } else {
                    vec!["tool read: README.md".into(), "Added documentation for formatting helpers.".into()]
                },
                next: 2,
            },
            AgentRequest::Activity { since, .. } => AgentResponse::Activity { lines: Vec::new(), next: *since },
            AgentRequest::Start(spec) => {
                self.recorded.lock().unwrap().started.push((node.to_owned(), spec.clone()));
                AgentResponse::Done
            }
            AgentRequest::Decide { signed } => {
                *self.pending_cleared.lock().unwrap() = true;
                self.recorded.lock().unwrap().decided.push((node.to_owned(), signed.clone()));
                AgentResponse::Decided(7)
            }
            AgentRequest::Prompt { agent, text } => {
                self.recorded.lock().unwrap().prompted.push((node.to_owned(), agent.clone(), text.clone()));
                AgentResponse::Done
            }
            _ => AgentResponse::Done,
        })
    }

    fn place(&self, _repo: &str) -> Result<String, String> {
        Ok("beta".into())
    }
}

#[test]
fn list_shows_machine_status_and_waiting_badge_for_each_agent() {
    let dir = project("list-machine");
    let mut h = Harness::desktop(&dir);
    let (cluster, _) = FakeCluster::new();
    h.app.set_agents_connector(cluster);
    h.click(Id::new("rail").with("agent-sessions"));

    h.until("three sessions across beta and alpha", |h| h.tree().by_role(Role::ListBoxOption).len() == 3);
    let tree = h.tree();
    assert!(tree.find(Role::Region, "Agent sessions").is_some(), "{}", tree.dump());
    let list_node = tree.find(Role::ListBox, "Agent sessions").expect("Agent sessions list");
    assert_eq!(list_node.size_of_set(), Some(3));
    let opts = tree.by_role(Role::ListBoxOption);
    let labels: Vec<String> = opts.iter().filter_map(|o| o.label().map(str::to_owned)).collect();
    assert!(
        labels[0].contains("fix-totals on beta")
            && labels[0].contains("waiting for approval")
            && labels[0].contains("waits for you"),
        "{labels:?}"
    );
    assert!(labels[1].contains("bench-parser on beta") && labels[1].contains("running"), "{labels:?}");
    assert!(labels[2].contains("write-docs on alpha") && labels[2].contains("done"), "{labels:?}");
    assert_eq!(opts[0].position_in_set(), Some(1));
    assert_eq!(opts[1].position_in_set(), Some(2));
    assert_eq!(opts[2].position_in_set(), Some(3));

    // Keyboard navigation moves selection across the sessions list.
    h.ui.set_focus(Some(Id::new("agents-list")));
    h.frames(2);
    h.key("down");
    assert_eq!(h.tree().by_role(Role::ListBoxOption)[1].is_selected(), Some(true));
    h.key("end");
    assert_eq!(h.tree().by_role(Role::ListBoxOption)[2].is_selected(), Some(true));
    h.key("home");
    assert_eq!(h.tree().by_role(Role::ListBoxOption)[0].is_selected(), Some(true));
    h.assert_a11y_clean();
}

#[test]
fn selecting_an_agent_opens_its_chat_and_sends_prompts() {
    let dir = project("select-chat");
    let mut h = Harness::desktop(&dir);
    let (cluster, recorded) = FakeCluster::new();
    h.app.set_agents_connector(cluster);
    h.click(Id::new("rail").with("agent-sessions"));
    h.key("ctrl-shift-a");

    h.until("agents list loaded", |h| h.tree().by_role(Role::ListBoxOption).len() == 3);
    // Initially shows the first agent's chat and its session dropdown.
    assert!(h.tree().find(Role::Group, "Chat with fix-totals").is_some(), "{}", h.tree().dump());
    assert!(h.tree().find(Role::Button, "Session: fix-totals on beta").is_some(), "{}", h.tree().dump());

    // Selecting the third row (write-docs on alpha) in Agent sessions updates Agents chat and dropdown.
    h.click(Id::new("agents-list").with(2usize));
    h.until("write-docs chat opened with activity", |h| {
        h.tree()
            .find(Role::Group, "Chat with write-docs")
            .and_then(|n| n.value().map(str::to_owned))
            .is_some_and(|v| v.contains("Added documentation"))
    });
    assert!(h.tree().find(Role::Button, "Session: write-docs on alpha").is_some());
    assert_eq!(h.tree().by_role(Role::ListBoxOption)[2].is_selected(), Some(true));

    // Selecting a session via the Agents panel session dropdown updates both Agents and Agent sessions.
    h.click(Id::new("agent-session-picker"));
    assert!(h.tree().find(Role::Menu, "Session").is_some(), "{}", h.tree().dump());
    let menu_sessions: Vec<String> =
        h.tree().by_role(Role::MenuItemCheckBox).iter().filter_map(|i| i.label().map(str::to_owned)).collect();
    assert_eq!(menu_sessions, ["fix-totals on beta", "bench-parser on beta", "write-docs on alpha"]);
    assert!(h.tree().find(Role::MenuItem, "New session...").is_some());
    h.key("down");
    h.key("enter");
    assert!(h.tree().find(Role::Button, "Session: bench-parser on beta").is_some(), "{}", h.tree().dump());
    assert_eq!(h.tree().by_role(Role::ListBoxOption)[1].is_selected(), Some(true));

    // Switch back to write-docs via the sessions list and send a prompt.
    h.click(Id::new("agents-list").with(2usize));
    h.until("write-docs chat active", |h| h.tree().find(Role::Group, "Chat with write-docs").is_some());
    assert!(h.tree().find(Role::Button, "Review changes").is_some());
    assert!(h.tree().find(Role::Button, "Stop agent").is_some());

    h.click(Id::new("agent-prompt"));
    h.type_text("Add examples");
    h.click(Id::new("agent-send"));
    h.until("prompt delivered to alpha", |_| !recorded.lock().unwrap().prompted.is_empty());
    let prompted = recorded.lock().unwrap().prompted.clone();
    assert_eq!(prompted, vec![("alpha".to_owned(), "write-docs".to_owned(), "Add examples".to_owned())]);
    h.assert_a11y_clean();
}

#[test]
fn approval_request_shows_inline_and_allow_sends_signed_decision() {
    let dir = project("inline-approval");
    let mut h = Harness::desktop(&dir);
    let (cluster, recorded) = FakeCluster::new();
    h.app.set_agents_connector(cluster);
    h.key("ctrl-shift-a");

    h.until("inline approval inside chat", |h| {
        h.tree().find(Role::Group, "Chat with fix-totals").is_some()
            && h.tree()
                .by_role(Role::Group)
                .iter()
                .any(|n| n.label().is_some_and(|l| l.starts_with("Approval request: fix-totals asks cargo test")))
    });
    assert!(h.tree().find(Role::Button, "Allow once").is_some());
    assert!(h.tree().find(Role::Button, "Reject").is_some());

    h.click(Id::new("req-allow").with(7u64));
    h.until("signed decision delivered", |_| !recorded.lock().unwrap().decided.is_empty());
    let decided = recorded.lock().unwrap().decided.clone();
    assert_eq!(decided.len(), 1);
    assert_eq!(decided[0].0, "beta");
    assert!(!decided[0].1.is_empty(), "decision bytes must be signed");
    // Approval card clears from the chat, and the Agents panel header shows a concise summary
    // ("allowed: run a shell command") rather than the raw shell command text.
    // The decision can reach the agent before the next frame clears the card.
    h.until("approval card cleared", |h| h.tree().find(Role::Button, "Allow once").is_none());
    h.until("header status shows concise allowed summary", |h| {
        h.tree().by_role(Role::Status).into_iter().any(|n| {
            n.label().is_some_and(|l| l.starts_with("Agent status"))
                && n.value() == Some("allowed: run a shell command")
        })
    });
    let tree = h.tree();
    let header_status = tree
        .by_role(Role::Status)
        .into_iter()
        .find(|n| n.label().is_some_and(|l| l.starts_with("Agent status")))
        .and_then(|n| n.value())
        .unwrap_or_default();
    assert!(!header_status.contains("cargo test"), "header must not leak raw shell command: {header_status}");
    h.assert_a11y_clean();
}

#[test]
fn new_session_offers_model_and_machine_pickers_and_starts_with_defaults() {
    let dir = project("new-session");
    let mut h = Harness::desktop(&dir);
    let (cluster, recorded) = FakeCluster::new();
    h.app.set_agents_connector(cluster);
    h.click(Id::new("rail").with("agent-sessions"));

    h.until("agents loaded", |h| h.tree().by_role(Role::ListBoxOption).len() == 3);
    h.click(Id::new("agent-new"));

    // Only Model and Machine pickers + Prompt box are shown; Repository and Session name stay behind More.
    assert!(h.tree().find(Role::Button, "Model: claude").is_some(), "{}", h.tree().dump());
    assert!(h.tree().find(Role::Button, "Machine: Auto").is_some(), "{}", h.tree().dump());
    assert!(h.tree().find(Role::TextInput, "Prompt").is_some(), "{}", h.tree().dump());
    assert!(h.tree().find(Role::TextInput, "Session name").is_none(), "name should be behind More");
    assert!(
        h.tree().by_role(Role::Button).iter().all(|b| !b.label().unwrap_or("").starts_with("Repository:")),
        "repository should be behind More"
    );

    // Model picker opens a dropdown menu (not a cycle button) and lets us pick "codex".
    h.click(Id::new("agent-kind"));
    assert!(h.tree().find(Role::Menu, "Model").is_some(), "{}", h.tree().dump());
    let items: Vec<String> =
        h.tree().by_role(Role::MenuItemCheckBox).iter().filter_map(|i| i.label().map(str::to_owned)).collect();
    assert_eq!(items, ["claude", "codex"]);
    h.key("down");
    h.key("enter");
    assert!(h.tree().find(Role::Button, "Model: codex").is_some(), "{}", h.tree().dump());

    // Machine picker lists Auto + every node and lets us choose "beta".
    h.click(Id::new("agent-node"));
    assert!(h.tree().find(Role::Menu, "Machine").is_some(), "{}", h.tree().dump());
    let nodes: Vec<String> =
        h.tree().by_role(Role::MenuItemCheckBox).iter().filter_map(|i| i.label().map(str::to_owned)).collect();
    assert_eq!(nodes, ["Auto", "beta", "alpha"]);
    h.key("down");
    h.key("enter");
    assert!(h.tree().find(Role::Button, "Machine: beta").is_some(), "{}", h.tree().dump());

    // Expanding More reveals Repository picker and optional Session name input.
    h.click(Id::new("agent-more"));
    assert!(h.tree().find(Role::Button, "Repository: demo").is_some(), "{}", h.tree().dump());
    assert!(h.tree().find(Role::TextInput, "Session name").is_some(), "{}", h.tree().dump());
    h.assert_a11y_clean();

    // Collapse More again and start with defaults (default repo "demo", auto-derived name).
    h.click(Id::new("agent-more"));
    h.click(Id::new("agent-new-prompt"));
    h.type_text("Fix the parser");
    h.click(Id::new("agent-start"));

    h.until("start request sent", |_| !recorded.lock().unwrap().started.is_empty());
    let started = recorded.lock().unwrap().started.clone();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].0, "beta");
    assert_eq!(
        started[0].1,
        StartSpec {
            name: "fix-the-parser".into(),
            kind: "codex".into(),
            repo: "demo".into(),
            base: String::new(),
            task: "Fix the parser".into(),
            title: Some("Fix the parser".into()),
        }
    );
    h.assert_a11y_clean();
}

#[test]
fn phone_and_narrow_layouts_use_sessions_panel_and_dropdown() {
    // 1. Phone portrait layout (412x915 touch): Agent sessions is its own panel; tapping a session
    //    switches to Agents chat, where the session dropdown switches sessions or starts a new one.
    let dir = project("narrow-phone");
    let mut h = Harness::phone(&dir);
    let (cluster, _) = FakeCluster::new();
    h.app.set_agents_connector(cluster);
    h.app.handle(&mut h.ui.cx, Msg::PhonePanel(Panel::AgentSessions.id().to_owned()));
    h.frames(4);

    h.until("phone sessions list loaded", |h| h.tree().by_role(Role::ListBoxOption).len() == 3);
    assert!(h.tree().find(Role::Group, "Chat with fix-totals").is_none());
    h.assert_a11y_clean();

    // Tapping a session opens the Agents panel with its chat and session dropdown.
    h.tap(Id::new("agents-list").with(0usize));
    assert_eq!(h.app.phone_panel(), Panel::Agents.id());
    assert!(h.tree().find(Role::Group, "Chat with fix-totals").is_some(), "{}", h.tree().dump());
    assert!(h.tree().find(Role::Button, "Session: fix-totals on beta").is_some());
    assert!(h.tree().find(Role::Button, "Allow once").is_some());
    h.assert_a11y_clean();

    // Switching sessions from the dropdown on phone works directly without leaving Agents.
    h.tap(Id::new("agent-session-picker"));
    assert!(h.tree().find(Role::Menu, "Session").is_some(), "{}", h.tree().dump());
    h.tap(Id::new("agents-picker-menu").with(2usize));
    assert!(h.tree().find(Role::Group, "Chat with write-docs").is_some(), "{}", h.tree().dump());
    assert!(h.tree().find(Role::Button, "Session: write-docs on alpha").is_some());
    h.assert_a11y_clean();

    // Choosing "New session..." from the dropdown opens the new-session composer.
    h.tap(Id::new("agent-session-picker"));
    h.tap(Id::new("agents-picker-menu").with(4usize));
    assert!(h.tree().find(Role::TextInput, "Prompt").is_some(), "{}", h.tree().dump());
    h.assert_a11y_clean();

    // 2. Narrow non-phone window (700x700): Agents shows chat + session dropdown directly.
    let dir2 = project("narrow-dock");
    let mut d = Harness::new(&dir2.0, (700.0, 700.0), false, true);
    let (cluster2, _) = FakeCluster::new();
    d.app.set_agents_connector(cluster2);
    d.key("ctrl-shift-a");
    d.until("narrow agents chat loaded", |h| h.tree().find(Role::Group, "Chat with fix-totals").is_some());
    assert!(d.tree().find(Role::Button, "Session: fix-totals on beta").is_some());
    d.assert_a11y_clean();
}

#[test]
fn start_session_before_first_poll_starts_when_nodes_arrive_and_keeps_agent_status() {
    use std::sync::Condvar;

    struct SlowNode {
        gate: Arc<(Mutex<bool>, Condvar)>,
        started: Arc<Mutex<Vec<(String, StartSpec)>>>,
    }

    impl AgentsConnector for SlowNode {
        fn nodes(&self) -> Vec<String> {
            vec!["desktop".into()]
        }

        fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            let (lock, cv) = &*self.gate;
            let mut ready = lock.lock().unwrap();
            while !*ready {
                ready = cv.wait(ready).unwrap();
            }
            drop(ready);
            Ok(match request {
                AgentRequest::Info => AgentResponse::Info(NodeInfo {
                    node: node.to_owned(),
                    repos: vec!["demo".into()],
                    kinds: vec!["claude".into()],
                }),
                AgentRequest::List => AgentResponse::Agents(
                    self.started
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(n, s)| AgentSnapshot {
                            name: s.name.clone(),
                            node: n.clone(),
                            repo: s.repo.clone(),
                            branch: format!("agent/{}", s.name),
                            status: AgentStatus::Idle,
                            task: Some(s.task.clone()),
                            changed_files: Vec::new(),
                            tokens: None,
                            cost: None,
                            pending_approvals: 0,
                            version: 1,
                            present_connected: false,
                            title: s.title.clone(),
                            kind: Some(s.kind.clone()),
                            mode: None,
                            modes: Vec::new(),
                        })
                        .collect(),
                ),
                AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
                AgentRequest::Activity { since, .. } => AgentResponse::Activity { lines: Vec::new(), next: *since },
                AgentRequest::Start(spec) => {
                    self.started.lock().unwrap().push((node.to_owned(), spec.clone()));
                    AgentResponse::Done
                }
                _ => AgentResponse::Done,
            })
        }

        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("desktop".into())
        }
    }

    let dir = project("early-start");
    let mut h = Harness::desktop(&dir);
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let started = Arc::new(Mutex::new(Vec::new()));
    h.app.set_agents_connector(Arc::new(SlowNode { gate: gate.clone(), started: started.clone() }));
    h.key("ctrl-shift-a");

    // Prompt and Start session are present immediately before the first poll finishes.
    assert!(h.tree().find(Role::TextInput, "Prompt").is_some(), "{}", h.tree().dump());
    assert!(h.tree().find(Role::Button, "Start session").is_some(), "{}", h.tree().dump());

    h.click(Id::new("agent-new-prompt"));
    h.type_text("say hello");
    h.click(Id::new("agent-start"));
    assert!(started.lock().unwrap().is_empty(), "node has not answered yet");

    // Once the node answers, the queued start runs automatically.
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    h.until("session started and selected", |h| {
        h.tree().find(Role::Button, "Session: say hello (agent/say-hello) on desktop").is_some()
    });
    h.click(Id::new("rail").with("agent-sessions"));
    h.until("session listed in Agent sessions", |h| {
        h.tree()
            .by_role(Role::ListBoxOption)
            .iter()
            .any(|o| o.label().is_some_and(|l| l.contains("say hello (agent/say-hello) on desktop")))
    });

    // Even if an unrelated workspace message replaces the top-bar Status, Agent status keeps the outcome.
    h.app.slots[0].status.push("rust-analyzer could not start: the server closed the connection (-32803)");
    h.frames(2);
    assert!(
        h.tree()
            .find(Role::Status, "Status")
            .and_then(|n| n.value())
            .is_some_and(|v| v.contains("rust-analyzer could not start")),
        "top-bar status should hold the unrelated workspace message: {}",
        h.tree().dump()
    );
    assert!(
        h.tree()
            .by_role(Role::Status)
            .iter()
            .any(|n| n.value().is_some_and(|v| v.contains("started say hello on desktop"))),
        "{}",
        h.tree().dump()
    );
    h.assert_a11y_clean();
}

#[test]
fn focused_session_row_outline_is_inset_and_unclipped_on_all_four_sides() {
    let dir = project("row-outline");
    let mut h = Harness::desktop(&dir);
    let (cluster, _) = FakeCluster::new();
    h.app.set_agents_connector(cluster);
    h.click(Id::new("rail").with("agent-sessions"));
    h.until("sessions loaded", |h| h.tree().by_role(Role::ListBoxOption).len() == 3);

    h.ui.set_focus(Some(Id::new("agents-list")));
    h.frames(3);

    let panel_rect = h.ui.rect_of(Panel::AgentSessions.element()).expect("Agent sessions panel rect");
    let vp_rect = h.ui.rect_of(Id::new("agents-list").with("rows")).expect("rows viewport rect");
    let row_rect = h.ui.rect_of(Id::new("agents-list").with(0usize)).expect("first session row rect");

    // Row is inset horizontally (clearing the panel's 1 px border and clipping viewport) and vertically.
    assert!(row_rect.x >= vp_rect.x + 2.0, "left edge clipped: row={row_rect:?} vp={vp_rect:?}");
    assert!(row_rect.right() <= vp_rect.right() - 2.0, "right edge clipped: row={row_rect:?} vp={vp_rect:?}");
    assert!(row_rect.y >= vp_rect.y + 2.0, "top edge clipped: row={row_rect:?} vp={vp_rect:?}");
    assert!(row_rect.x >= panel_rect.x + 2.0, "left edge overlaps panel border: row={row_rect:?} panel={panel_rect:?}");
    assert!(
        row_rect.right() <= panel_rect.right() - 2.0,
        "right edge overlaps panel border: row={row_rect:?} panel={panel_rect:?}"
    );
    assert!(row_rect.bottom() <= panel_rect.bottom() - 2.0);
    h.assert_a11y_clean();
}

#[test]
fn chat_transcript_text_can_be_selected_and_copied_including_code_blocks_plans_tools_and_errors() {
    struct TranscriptCluster;
    impl AgentsConnector for TranscriptCluster {
        fn nodes(&self) -> Vec<String> {
            vec!["beta".into()]
        }
        fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            Ok(match request {
                AgentRequest::Info => AgentResponse::Info(NodeInfo {
                    node: node.to_owned(),
                    repos: vec!["demo".into()],
                    kinds: vec!["claude".into()],
                }),
                AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                    name: "coder".into(),
                    node: node.to_owned(),
                    repo: "demo".into(),
                    branch: "agent/coder".into(),
                    status: AgentStatus::Idle,
                    task: Some("Explain the loop fix".into()),
                    changed_files: Vec::new(),
                    tokens: None,
                    cost: None,
                    pending_approvals: 0,
                    version: 1,
                    present_connected: false,
                    title: None,
                    kind: Some("claude".into()),
                    mode: None,
                    modes: Vec::new(),
                }]),
                AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
                AgentRequest::Activity { since, .. } => AgentResponse::Activity {
                    lines: if *since >= 10 {
                        Vec::new()
                    } else {
                        vec![
                            "you: Explain the loop fix".into(),
                            "plan [completed]: Inspect line_total".into(),
                            "plan [in_progress]: Add regression test".into(),
                            "tool done: cargo test -p demo".into(),
                            "Updated the bound in line_total:".into(),
                            "```rust".into(),
                            "pub fn line_total(limit: u64) -> u64 {".into(),
                            "    (1..=limit).sum()".into(),
                            "}".into(),
                            "```".into(),
                            "error: temporary check warning".into(),
                        ]
                    },
                    next: 10,
                },
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("beta".into())
        }
    }

    let dir = project("chat-copy");
    let mut h = Harness::desktop(&dir);
    h.app.set_agents_connector(Arc::new(TranscriptCluster));
    h.key("ctrl-shift-a");
    h.until("transcript loaded", |h| {
        h.tree().by_role(Role::TextInput).iter().any(|n| n.value().is_some_and(|v| v.contains("Updated the bound")))
    });

    // 1. Scroll to the top of the chat and copy the entire user message via its Copy message button.
    let vp = h.ui.rect_of(Id::new("agent-chat-viewport")).expect("chat viewport");
    h.ui.scroll(vp.x + vp.w / 2.0, vp.y + vp.h / 2.0, 0.0, -1000.0);
    h.frames(4);
    h.click(Id::new("chat-copy-msg").with(0usize));
    assert_eq!(h.ui.cx.clipboard(), "Explain the loop fix");

    // 2. Plan and tool output at the top of the chat are selectable and copyable via Ctrl+A + Ctrl+C.
    for (id, expected) in [
        (Id::new("chat-plan").with(1usize), "[completed]: Inspect line_total\n[in_progress]: Add regression test"),
        (Id::new("chat-tool").with(2usize), "cargo test -p demo"),
    ] {
        h.click(id);
        h.key("ctrl-a");
        h.key("ctrl-c");
        assert_eq!(h.ui.cx.clipboard(), expected, "failed for {id:?}");
    }

    // 3. Scroll back to the bottom for the agent message, code block, and error.
    h.ui.scroll(vp.x + vp.w / 2.0, vp.y + vp.h / 2.0, 0.0, 1000.0);
    h.frames(4);

    // Copy code block via its dedicated "Copy" button (preserves indentation).
    h.click(Id::new("chat-copy-code").with(3usize).with(1usize));
    assert_eq!(h.ui.cx.clipboard(), "pub fn line_total(limit: u64) -> u64 {\n    (1..=limit).sum()\n}");

    // 4. Select all in the agent prose via Ctrl+A and copy via Ctrl+C; typing does not modify read-only text.
    let prose_id = Id::new("chat-msg").with(3usize).with(0usize);
    h.click(prose_id);
    h.type_text("MUTATION");
    h.key("ctrl-a");
    h.key("ctrl-c");
    assert_eq!(h.ui.cx.clipboard(), "Updated the bound in line_total:");

    // 5. Drag-select a substring with the mouse and copy via right-click context menu "Copy".
    let r = h.ui.rect_of(prose_id).expect("prose rect");
    h.ui.pointer_down(r.x + 2.0, r.y + 6.0, Button::Primary, Modifiers::NONE, false);
    h.ui.pointer_move(r.x + 52.0, r.y + 6.0, Modifiers::NONE, false);
    h.ui.pointer_up(r.x + 52.0, r.y + 6.0, Button::Primary, Modifiers::NONE, false);
    h.frames(3);
    h.ui.pointer_down(r.x + 20.0, r.y + 6.0, Button::Secondary, Modifiers::NONE, false);
    h.ui.pointer_up(r.x + 20.0, r.y + 6.0, Button::Secondary, Modifiers::NONE, false);
    h.frames(3);
    assert!(h.tree().find(Role::Menu, "Message actions").is_some(), "{}", h.tree().dump());
    h.click(Id::new("agent-chat-menu").with(0usize)); // "Copy"
    let copied_slice = h.ui.cx.clipboard().to_owned();
    assert!(!copied_slice.is_empty() && copied_slice.starts_with("Upd"), "copied slice: {copied_slice:?}");

    // 6. Right-click context menu "Copy message" copies the full message (prose + fenced code).
    h.ui.pointer_down(r.x + 20.0, r.y + 6.0, Button::Secondary, Modifiers::NONE, false);
    h.ui.pointer_up(r.x + 20.0, r.y + 6.0, Button::Secondary, Modifiers::NONE, false);
    h.frames(3);
    h.click(Id::new("agent-chat-menu").with(1usize)); // "Copy message"
    assert!(h.ui.cx.clipboard().contains("Updated the bound in line_total:"));
    assert!(h.ui.cx.clipboard().contains("(1..=limit).sum()"));

    // 7. Error line is selectable and copyable via Ctrl+A + Ctrl+C.
    h.click(Id::new("chat-sys").with(4usize));
    h.key("ctrl-a");
    h.key("ctrl-c");
    assert_eq!(h.ui.cx.clipboard(), "Error: temporary check warning");

    h.assert_a11y_clean();
}

#[test]
fn blocked_taco_present_mcp_shows_a_notice_with_docs_link_instead_of_an_error() {
    struct BlockedMcpCluster;
    impl AgentsConnector for BlockedMcpCluster {
        fn nodes(&self) -> Vec<String> {
            vec!["beta".into()]
        }
        fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            Ok(match request {
                AgentRequest::Info => AgentResponse::Info(NodeInfo {
                    node: node.to_owned(),
                    repos: vec!["demo".into()],
                    kinds: vec!["claude".into()],
                }),
                AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                    name: "managed-claude".into(),
                    node: node.to_owned(),
                    repo: "demo".into(),
                    branch: "agent/managed-claude".into(),
                    status: AgentStatus::Idle,
                    task: Some("Check README".into()),
                    changed_files: Vec::new(),
                    tokens: None,
                    cost: None,
                    pending_approvals: 0,
                    version: 1,
                    present_connected: false,
                    title: None,
                    kind: Some("claude".into()),
                    mode: None,
                    modes: Vec::new(),
                }]),
                AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
                AgentRequest::Activity { since, .. } => AgentResponse::Activity {
                    lines: if *since >= 3 {
                        Vec::new()
                    } else {
                        vec![
                            "error: Session s-1 starts without MCP server taco-present: Your organization's managed settings (disableSideloadFlags) let Claude Code use MCP servers only from sources that your administrator approved.".into(),
                            "you: Check README".into(),
                            "README looks complete.".into(),
                        ]
                    },
                    next: 3,
                },
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("beta".into())
        }
    }

    let dir = project("present-mcp-notice");
    let platform = HeadlessPlatform::default().with_webview();
    let webviews = platform.webviews.clone();
    let config = TempDir::new("host-mcp");
    config.write("machine.toml", "auto_save = false\n[lsp]\nrust = \"off\"\n");
    let host = HostPaths { group: None, machine: Some(config.0.join("machine.toml")), identity: None };
    let specs = vec![WorkspaceSpec::local(&dir.0).unwrap()];
    let (mut ui, app) = new_app(false, specs, host);
    ui.set_viewport(1280.0, 800.0, 1.0);
    let mut h = Harness { ui, app, now: 0.0, platform: Box::new(platform), _config: config };
    h.frames(4);
    h.app.set_agents_connector(Arc::new(BlockedMcpCluster));
    h.key("ctrl-shift-a");

    h.until("blocked taco-present notice shown", |h| {
        h.tree()
            .by_role(Role::TextInput)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.starts_with("Editor tools notice")))
    });
    // Shown as an informational notice, NOT as an Agent error.
    let tree = h.tree();
    assert!(
        !tree.by_role(Role::TextInput).iter().any(|n| n.label().is_some_and(|l| l.starts_with("Agent error"))),
        "{}",
        tree.dump()
    );
    let link = tree
        .find(Role::Link, "Editor tools when the organization blocks client MCP servers (docs/agents.md)")
        .expect("docs link");
    assert!(link.bounds().is_some());

    // Clicking the link opens the new docs/agents.md section URL externally.
    h.click(Id::new("chat-present-mcp-docs").with(0usize));
    assert_eq!(*webviews.external_urls.borrow(), vec![taco_app::PRESENT_MCP_DOCS_URL.to_owned()]);
    h.assert_a11y_clean();
}

#[test]
fn blocked_taco_present_mcp_notice_is_hidden_when_user_scope_server_is_connected() {
    struct UserScopeMcpCluster;
    impl AgentsConnector for UserScopeMcpCluster {
        fn nodes(&self) -> Vec<String> {
            vec!["beta".into()]
        }
        fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            Ok(match request {
                AgentRequest::Info => AgentResponse::Info(NodeInfo {
                    node: node.to_owned(),
                    repos: vec!["demo".into()],
                    kinds: vec!["claude".into()],
                }),
                AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                    name: "managed-claude".into(),
                    node: node.to_owned(),
                    repo: "demo".into(),
                    branch: "agent/managed-claude".into(),
                    status: AgentStatus::Idle,
                    task: Some("Check README".into()),
                    changed_files: Vec::new(),
                    tokens: None,
                    cost: None,
                    pending_approvals: 0,
                    version: 1,
                    present_connected: true,
                    title: None,
                    kind: Some("claude".into()),
                    mode: None,
                    modes: Vec::new(),
                }]),
                AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
                AgentRequest::Activity { since, .. } => AgentResponse::Activity {
                    lines: if *since >= 3 {
                        Vec::new()
                    } else {
                        vec![
                            "error: Session s-1 starts without MCP server taco-present: Your organization's managed settings (disableSideloadFlags) let Claude Code use MCP servers only from sources that your administrator approved.".into(),
                            "you: Check README".into(),
                            "README looks complete.".into(),
                        ]
                    },
                    next: 3,
                },
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("beta".into())
        }
    }

    let dir = project("present-mcp-connected");
    let mut h = Harness::desktop(&dir);
    h.app.set_agents_connector(Arc::new(UserScopeMcpCluster));
    h.key("ctrl-shift-a");

    h.until("chat message loaded", |h| {
        h.tree()
            .by_role(Role::TextInput)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.starts_with("Message from claude")))
    });
    let tree = h.tree();
    assert!(
        !tree.by_role(Role::TextInput).iter().any(|n| n.label().is_some_and(|l| l.starts_with("Editor tools notice"))),
        "{}",
        tree.dump()
    );
    assert!(
        !tree.by_role(Role::TextInput).iter().any(|n| n.label().is_some_and(|l| l.starts_with("Agent error"))),
        "{}",
        tree.dump()
    );
    h.assert_a11y_clean();
}

#[test]
fn polish_prompt_transliterates_slug_keeps_polish_title_strips_agent_prefix_and_hides_tool_ids() {
    struct PolishCluster {
        started: Mutex<Vec<StartSpec>>,
    }
    impl AgentsConnector for PolishCluster {
        fn nodes(&self) -> Vec<String> {
            vec!["mz1".into()]
        }
        fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            Ok(match request {
                AgentRequest::Info => AgentResponse::Info(NodeInfo {
                    node: node.to_owned(),
                    repos: vec!["demo".into()],
                    kinds: vec!["claude".into()],
                }),
                AgentRequest::Start(spec) => {
                    self.started.lock().unwrap().push(spec.clone());
                    AgentResponse::Done
                }
                AgentRequest::List => AgentResponse::Agents(
                    self.started
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|s| AgentSnapshot {
                            name: s.name.clone(),
                            node: node.to_owned(),
                            repo: s.repo.clone(),
                            branch: format!("agent/{}", s.name),
                            status: AgentStatus::Idle,
                            task: Some(s.task.clone()),
                            changed_files: Vec::new(),
                            tokens: None,
                            cost: None,
                            pending_approvals: 0,
                            version: 1,
                            present_connected: false,
                            title: s.title.clone(),
                            kind: Some(s.kind.clone()),
                            mode: None,
                            modes: Vec::new(),
                        })
                        .collect(),
                ),
                AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
                AgentRequest::Activity { since, .. } => AgentResponse::Activity {
                    lines: if *since >= 4 {
                        Vec::new()
                    } else {
                        vec![
                            "you: cześć, krótko w Rust".into(),
                            "tool read: Read src/lib.rs".into(),
                            "tool done: toolu_01LdAbCdEfGhIjKl".into(),
                            "agent: Cześć! Zażółć gęślą jaźń.".into(),
                        ]
                    },
                    next: 4,
                },
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("mz1".into())
        }
    }

    let cluster = Arc::new(PolishCluster { started: Mutex::new(Vec::new()) });
    let dir = project("polish-session");
    let mut h = Harness::desktop(&dir);
    h.app.set_agents_connector(cluster.clone());
    h.click(Id::new("rail").with("agent-sessions"));
    h.key("ctrl-shift-a");
    h.until("new session prompt ready", |h| h.ui.rect_of(Id::new("agent-new-prompt")).is_some());

    h.click(Id::new("agent-new-prompt"));
    h.type_text("cześć, krótko w Rust");
    h.click(Id::new("agent-start"));

    h.until("polish session listed", |h| h.tree().by_role(Role::ListBoxOption).len() == 1);
    {
        let started = cluster.started.lock().unwrap();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].name, "czesc-krotko-w-rust");
        assert_eq!(started[0].title.as_deref(), Some("cześć, krótko w Rust"));
    }

    // Status line keeps Polish letters instead of a mangled slug.
    h.until("started status uses polish title", |h| {
        h.tree()
            .by_role(Role::Status)
            .iter()
            .any(|n| n.value().is_some_and(|v| v.contains("started cześć, krótko w Rust on mz1")))
    });

    // Session row and dropdown keep the Polish title, while message authors use the agent kind ("claude").
    h.until("agent reply rendered", |h| {
        h.tree()
            .by_role(Role::TextInput)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.starts_with("Message from claude")))
    });
    let tree = h.tree();
    let row = tree.by_role(Role::ListBoxOption)[0].label().unwrap_or_default();
    assert!(row.contains("cześć, krótko w Rust") && row.contains("agent/czesc-krotko-w-rust"), "{row}");

    // Visual chat message drops the literal "agent: " prefix while keeping agent kind in the a11y label.
    let reply = tree
        .by_role(Role::TextInput)
        .into_iter()
        .find(|n| n.label().is_some_and(|l| l.starts_with("Message from claude")))
        .expect("agent message");
    let reply_text = reply.text().unwrap_or_default();
    assert_eq!(reply_text, "Cześć! Zażółć gęślą jaźń.");

    // Chat group a11y value does not speak raw toolu_ ids or "agent: " prefixes.
    let chat_group = tree.find(Role::Group, "Chat with cześć, krótko w Rust").expect("chat group");
    let spoken = chat_group.value().unwrap_or_default();
    assert!(!spoken.contains("toolu_01Ld"), "{spoken}");
    assert!(!spoken.contains("agent: "), "{spoken}");
    assert!(spoken.contains("Read src/lib.rs"), "{spoken}");
    assert!(spoken.contains("Cześć! Zażółć gęślą jaźń."), "{spoken}");

    // Dropdown also shows the Polish title.
    h.click(Id::new("agent-session-picker"));
    assert!(
        h.tree().find(Role::MenuItemCheckBox, "cześć, krótko w Rust (agent/czesc-krotko-w-rust) on mz1").is_some(),
        "{}",
        h.tree().dump()
    );
    h.assert_a11y_clean();
}

#[test]
fn chat_messages_show_local_times_today_and_earlier_days_with_hover_focus_full_timestamp() {
    use taco_agents::ActivityEntry;

    // Fixed clock: 2026-12-09 15:30:45 +01:00 (1796826645 UTC).
    let now_utc = 1_796_826_645_u64;
    let yesterday_utc = now_utc - (16 * 3600 + 15 * 60); // 2026-12-08 23:15:45 +01:00
    let earlier_today_utc = now_utc - (3 * 3600 + 10 * 60 + 20); // 2026-12-09 12:20:25 +01:00

    struct TimedCluster {
        yesterday_utc: u64,
        earlier_today_utc: u64,
    }
    impl AgentsConnector for TimedCluster {
        fn nodes(&self) -> Vec<String> {
            vec!["beta".into()]
        }
        fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            Ok(match request {
                AgentRequest::Info => AgentResponse::Info(NodeInfo {
                    node: node.to_owned(),
                    repos: vec!["demo".into()],
                    kinds: vec!["claude".into()],
                }),
                AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                    name: "clock-test".into(),
                    node: node.to_owned(),
                    repo: "demo".into(),
                    branch: "agent/clock-test".into(),
                    status: AgentStatus::Idle,
                    task: Some("Check timestamps".into()),
                    changed_files: Vec::new(),
                    tokens: None,
                    cost: None,
                    pending_approvals: 0,
                    version: 1,
                    present_connected: false,
                    title: None,
                    kind: Some("claude".into()),
                    mode: None,
                    modes: Vec::new(),
                }]),
                AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
                AgentRequest::ActivityLog { since, .. } => AgentResponse::ActivityLog {
                    entries: if *since >= 6 {
                        Vec::new()
                    } else {
                        vec![
                            // Start notice and user prompt share the same timestamp (as AgentHost logs).
                            ActivityEntry {
                                at: self.yesterday_utc,
                                text: "started on agent/clock-test in demo".into(),
                            },
                            ActivityEntry { at: self.yesterday_utc, text: "you: Check timestamps".into() },
                            ActivityEntry { at: self.earlier_today_utc, text: "Read src/main.rs".into() },
                            ActivityEntry { at: self.earlier_today_utc + 30, text: "agent: All set.".into() },
                            // Turn-ended notice shares the assistant message timestamp.
                            ActivityEntry { at: self.earlier_today_utc + 30, text: "turn ended: EndTurn".into() },
                            // Entry with at=0 falls back to device arrival time (now_utc = 15:30:45).
                            ActivityEntry { at: 0, text: "stopped".into() },
                        ]
                    },
                    next: 6,
                },
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("beta".into())
        }
    }

    let dir = project("chat-timestamps");
    let mut h = Harness::desktop(&dir);
    h.app.set_chat_clock(Arc::new(move || now_utc), Some(3600));
    h.app.set_agents_connector(Arc::new(TimedCluster { yesterday_utc, earlier_today_utc }));
    h.key("ctrl-shift-a");

    h.until("timed chat loaded", |h| h.tree().find(Role::Label, "Sent at 2026-12-08 23:15:45").is_some());
    let tree = h.tree();

    // Exactly one "Sent at <time>" label per chat message (User + Assistant), not duplicated by
    // adjacent system notices or tool output rows.
    let sent_at_labels: Vec<(&str, Option<&str>)> = tree
        .by_role(Role::Label)
        .into_iter()
        .filter_map(|n| n.label().filter(|l| l.starts_with("Sent at ")).map(|l| (l, n.value())))
        .collect();
    assert_eq!(
        sent_at_labels,
        vec![("Sent at 2026-12-08 23:15:45", Some("2026-12-08 23:15")), ("Sent at 2026-12-09 12:20:55", Some("12:20"))],
        "expected exactly one Sent at label per chat message:\n{}",
        tree.dump()
    );
    // Message and notice accessibility labels still include the full date and time (including arrival fallback).
    assert!(tree.find(Role::TextInput, "User message, 2026-12-08 23:15:45").is_some());
    assert!(tree.find(Role::TextInput, "Tool output, 2026-12-09 12:20:25").is_some());
    assert!(tree.find(Role::TextInput, "Message from claude, 2026-12-09 12:20:55").is_some());
    assert!(tree.find(Role::TextInput, "Session notice, 2026-12-09 15:30:45").is_some());

    // Focusing a message's timestamp badge expands it to the full date and time.
    h.ui.set_focus(Some(Id::new("chat-time").with(3usize)));
    h.frames(2);
    assert_eq!(
        h.tree().find(Role::Label, "Sent at 2026-12-09 12:20:55").and_then(|n| n.value()),
        Some("2026-12-09 12:20:55")
    );
    h.assert_a11y_clean();
}

#[test]
fn delete_session_dialog_handles_finished_running_unmerged_branch_and_delete_all_finished() {
    use taco_agents::{DeleteInfo, Deleted};

    struct DeletableCluster {
        sessions: Mutex<Vec<AgentSnapshot>>,
        deleted: Mutex<Vec<(String, String, bool)>>,
    }
    impl AgentsConnector for DeletableCluster {
        fn nodes(&self) -> Vec<String> {
            vec!["beta".into(), "alpha".into()]
        }
        fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            Ok(match request {
                AgentRequest::Info => AgentResponse::Info(NodeInfo {
                    node: node.to_owned(),
                    repos: vec!["demo".into()],
                    kinds: vec!["claude".into()],
                }),
                AgentRequest::List => AgentResponse::Agents(
                    self.sessions.lock().unwrap().iter().filter(|s| s.node == node).cloned().collect(),
                ),
                AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
                AgentRequest::Activity { since, .. } => AgentResponse::Activity { lines: Vec::new(), next: *since },
                AgentRequest::DeleteInfo { agent } => {
                    let s = self
                        .sessions
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|s| s.node == node && s.name == *agent)
                        .cloned()
                        .ok_or_else(|| "missing".to_owned())?;
                    AgentResponse::DeleteInfo(DeleteInfo {
                        agent: s.name.clone(),
                        branch: s.branch.clone(),
                        base: "main".into(),
                        unmerged_commits: usize::from(s.name == "write-docs" || s.name == "bench-parser"),
                        running: matches!(
                            s.status,
                            AgentStatus::Starting | AgentStatus::Working | AgentStatus::WaitingForApproval
                        ),
                    })
                }
                AgentRequest::Delete { agent, delete_branch } => {
                    let mut sessions = self.sessions.lock().unwrap();
                    let branch = sessions
                        .iter()
                        .find(|s| s.node == node && s.name == *agent)
                        .map(|s| s.branch.clone())
                        .unwrap_or_else(|| format!("agent/{agent}"));
                    sessions.retain(|s| !(s.node == node && s.name == *agent));
                    self.deleted.lock().unwrap().push((node.to_owned(), agent.clone(), *delete_branch));
                    let branch_deleted = *delete_branch || agent == "old-stopped";
                    AgentResponse::Deleted(Deleted { agent: agent.clone(), branch, branch_deleted })
                }
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("beta".into())
        }
    }

    let snap = |name: &str, node: &str, status: AgentStatus| AgentSnapshot {
        name: name.into(),
        node: node.into(),
        repo: "demo".into(),
        branch: format!("agent/{name}"),
        status,
        task: None,
        changed_files: Vec::new(),
        tokens: None,
        cost: None,
        pending_approvals: 0,
        version: 1,
        present_connected: false,
        title: None,
        kind: Some("claude".into()),
        mode: None,
        modes: Vec::new(),
    };
    let cluster = Arc::new(DeletableCluster {
        sessions: Mutex::new(vec![
            snap("bench-parser", "beta", AgentStatus::Working),
            snap("old-stopped", "beta", AgentStatus::Stopped),
            snap("write-docs", "alpha", AgentStatus::Idle),
        ]),
        deleted: Mutex::new(Vec::new()),
    });

    let dir = project("delete-sessions");
    let mut h = Harness::desktop(&dir);
    h.app.set_agents_connector(cluster.clone());
    h.click(Id::new("rail").with("agent-sessions"));
    h.key("ctrl-shift-a");
    h.until("all three sessions listed", |h| h.tree().by_role(Role::ListBoxOption).len() == 3);

    // 1. Right-click finished session row ("write-docs", index 2) -> "Delete session..."
    let r = h.ui.rect_of(Id::new("agents-list").with(2usize)).expect("write-docs row");
    h.ui.pointer_down(r.x + 20.0, r.y + r.h * 0.5, Button::Secondary, Modifiers::NONE, false);
    h.ui.pointer_up(r.x + 20.0, r.y + r.h * 0.5, Button::Secondary, Modifiers::NONE, false);
    h.frames(3);
    let b = h.tree().find(Role::MenuItem, "Delete session...").expect("Delete session menu item").bounds().unwrap();
    h.ui.pointer_down((b.x0 + b.x1) as f32 * 0.5, (b.y0 + b.y1) as f32 * 0.5, Button::Primary, Modifiers::NONE, false);
    h.ui.pointer_up((b.x0 + b.x1) as f32 * 0.5, (b.y0 + b.y1) as f32 * 0.5, Button::Primary, Modifiers::NONE, false);
    h.frames(4);

    h.until("delete dialog shows unmerged branch warning", |h| {
        h.tree().find(Role::Dialog, "Delete session").is_some()
            && h.tree().find(Role::CheckBox, "Also delete branch").is_some()
    });
    // Checkbox starts unchecked by default; confirming keeps the unmerged branch.
    assert_eq!(h.tree().find(Role::CheckBox, "Also delete branch").unwrap().toggled(), Some(accesskit::Toggled::False));
    h.click(Id::new("agent-delete-confirm"));
    h.until("write-docs removed from list", |h| h.tree().by_role(Role::ListBoxOption).len() == 2);
    assert_eq!(*cluster.deleted.lock().unwrap(), vec![("alpha".into(), "write-docs".into(), false)]);

    // 2. Chat header "Session actions" on running session ("bench-parser") offers "Stop and delete...".
    h.click(Id::new("agents-list").with(0usize));
    h.click(Id::new("agent-chat-actions"));
    let b = h.tree().find(Role::MenuItem, "Stop and delete...").expect("Stop and delete menu item").bounds().unwrap();
    h.ui.pointer_down((b.x0 + b.x1) as f32 * 0.5, (b.y0 + b.y1) as f32 * 0.5, Button::Primary, Modifiers::NONE, false);
    h.ui.pointer_up((b.x0 + b.x1) as f32 * 0.5, (b.y0 + b.y1) as f32 * 0.5, Button::Primary, Modifiers::NONE, false);
    h.frames(4);
    h.until("stop and delete dialog open", |h| h.tree().find(Role::Dialog, "Stop and delete session").is_some());
    // The one-session dialog says what it does in the tree as well.
    let labels: Vec<String> =
        h.tree().by_role(Role::Label).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert!(labels.iter().any(|l| l.starts_with("This session is still running.")), "{labels:?}");
    assert!(labels.iter().any(|l| l == "The agent's worktree inside the agents worktree folder will be removed."));
    // Opt into "Also delete branch" and confirm.
    h.click(Id::new("agent-delete-branch-toggle"));
    assert_eq!(h.tree().find(Role::CheckBox, "Also delete branch").unwrap().toggled(), Some(accesskit::Toggled::True));
    h.click(Id::new("agent-delete-confirm"));
    h.until("bench-parser removed from list", |h| h.tree().by_role(Role::ListBoxOption).len() == 1);
    assert_eq!(cluster.deleted.lock().unwrap().last(), Some(&("beta".into(), "bench-parser".into(), true)));

    // 3. "Agent sessions actions" -> "Delete all finished sessions..." deletes remaining finished session.
    let closes_before = h.tree().by_role(Role::Button).iter().filter(|n| n.label() == Some("Close")).count();
    h.click(Id::new("agent-sessions-actions"));
    let b = h
        .tree()
        .find(Role::MenuItem, "Delete all finished sessions...")
        .expect("Delete all finished sessions menu item")
        .bounds()
        .unwrap();
    h.ui.pointer_down((b.x0 + b.x1) as f32 * 0.5, (b.y0 + b.y1) as f32 * 0.5, Button::Primary, Modifiers::NONE, false);
    h.ui.pointer_up((b.x0 + b.x1) as f32 * 0.5, (b.y0 + b.y1) as f32 * 0.5, Button::Primary, Modifiers::NONE, false);
    h.frames(3);
    assert!(h.tree().find(Role::Dialog, "Delete finished sessions").is_some());
    // What the dialog says is in the tree, not only its buttons: the question, each session, and what
    // happens to the worktrees and the branches. One "Close", the header's, beside "Cancel".
    let tree = h.tree();
    let labels: Vec<String> = tree.by_role(Role::Label).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert!(labels.iter().any(|l| l == "Delete 1 finished session?"), "{labels:?}");
    assert!(labels.iter().any(|l| l.contains("old-stopped") && l.ends_with("on beta")), "{labels:?}");
    assert!(labels.iter().any(|l| l.starts_with("Their worktrees inside the agents worktree folder")), "{labels:?}");
    let in_dialog = |name: &str| tree.by_role(Role::Button).iter().filter(|n| n.label() == Some(name)).count();
    assert_eq!((in_dialog("Close"), in_dialog("Cancel")), (closes_before + 1, 1), "{}", tree.dump());
    h.assert_a11y_clean();
    h.click(Id::new("agent-delete-confirm"));
    h.until("all sessions gone", |h| h.tree().by_role(Role::ListBoxOption).is_empty());
    assert_eq!(cluster.deleted.lock().unwrap().last(), Some(&("beta".into(), "old-stopped".into(), false)));
    h.assert_a11y_clean();
}

#[test]
fn stopped_restored_session_offers_review_delete_and_resume() {
    use taco_agents::ActivityEntry;

    struct ResumableCluster {
        status: Mutex<AgentStatus>,
        log: Mutex<Vec<ActivityEntry>>,
        resumed: Mutex<Vec<(String, String)>>,
    }
    impl AgentsConnector for ResumableCluster {
        fn nodes(&self) -> Vec<String> {
            vec!["beta".into()]
        }
        fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            Ok(match request {
                AgentRequest::Info => AgentResponse::Info(NodeInfo {
                    node: node.to_owned(),
                    repos: vec!["demo".into()],
                    kinds: vec!["claude".into()],
                }),
                AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                    name: "fix-totals".into(),
                    node: node.to_owned(),
                    repo: "demo".into(),
                    branch: "agent/fix-totals".into(),
                    status: self.status.lock().unwrap().clone(),
                    task: Some("Fix totals".into()),
                    changed_files: vec!["src/lib.rs".into()],
                    tokens: None,
                    cost: None,
                    pending_approvals: 0,
                    version: 1,
                    present_connected: false,
                    title: Some("Fix totals after restart".into()),
                    kind: Some("claude".into()),
                    mode: None,
                    modes: Vec::new(),
                }]),
                AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
                AgentRequest::ActivityLog { since, .. } => {
                    let all = self.log.lock().unwrap();
                    let skip = (*since as usize).min(all.len());
                    AgentResponse::ActivityLog { entries: all[skip..].to_vec(), next: all.len() as u64 }
                }
                AgentRequest::Resume { agent, .. } => {
                    self.resumed.lock().unwrap().push((node.to_owned(), agent.clone()));
                    *self.status.lock().unwrap() = AgentStatus::Idle;
                    self.log
                        .lock()
                        .unwrap()
                        .push(ActivityEntry { at: 1_796_826_700, text: format!("resumed session on agent/{agent}") });
                    AgentResponse::Resumed { loaded_conversation: true }
                }
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("beta".into())
        }
    }

    let cluster = Arc::new(ResumableCluster {
        status: Mutex::new(AgentStatus::Stopped),
        log: Mutex::new(vec![
            ActivityEntry { at: 1_796_826_500, text: "you: Fix totals".into() },
            ActivityEntry { at: 1_796_826_520, text: "agent: Updated src/lib.rs.".into() },
        ]),
        resumed: Mutex::new(Vec::new()),
    });

    let dir = project("resume-stopped");
    let mut h = Harness::desktop(&dir);
    h.app.set_agents_connector(cluster.clone());
    h.click(Id::new("rail").with("agent-sessions"));
    h.key("ctrl-shift-a");

    h.until("stopped session shown with Resume button", |h| {
        h.tree().find(Role::Button, "Resume").is_some() && h.tree().find(Role::Button, "Review changes").is_some()
    });
    let tree = h.tree();
    assert!(
        tree.by_role(Role::ListBoxOption)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.contains("Fix totals after restart") && l.contains("stopped"))),
        "{}",
        tree.dump()
    );
    assert!(tree.find(Role::Button, "Stop agent").is_none(), "stopped session hides Stop button");
    h.assert_a11y_clean();

    // Chat header menu also offers Resume session and Delete session.
    h.click(Id::new("agent-chat-actions"));
    assert!(h.tree().find(Role::MenuItem, "Resume session").is_some());
    assert!(h.tree().find(Role::MenuItem, "Delete session...").is_some());
    h.key("escape");

    // Clicking Resume sends AgentRequest::Resume and restores the prompt input once Idle.
    h.click(Id::new("agent-resume"));
    h.until("session resumed to idle with prompt bar", |h| {
        h.tree().find(Role::TextInput, "Prompt for the selected agent").is_some()
    });
    assert_eq!(*cluster.resumed.lock().unwrap(), vec![("beta".into(), "fix-totals".into())]);
    h.assert_a11y_clean();
}

#[test]
fn version_mismatch_and_older_device_errors_render_clearly() {
    struct FailingCluster {
        node: String,
        err: String,
    }
    impl AgentsConnector for FailingCluster {
        fn nodes(&self) -> Vec<String> {
            vec![self.node.clone()]
        }
        fn call(&self, _node: &str, _request: &AgentRequest) -> Result<AgentResponse, String> {
            Err(self.err.clone())
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Err(self.err.clone())
        }
    }

    let local_msg =
        "The Taco node on this machine is version 0.1.0 (protocol 1), the editor is 0.2.0 (protocol 2); restart Taco";
    let dir = project("version-mismatch-ui");
    let mut h = Harness::desktop(&dir);
    h.app.set_agents_connector(Arc::new(FailingCluster { node: "this machine".into(), err: local_msg.into() }));
    h.click(Id::new("rail").with("agent-sessions"));
    h.key("ctrl-shift-a");
    h.until("local version mismatch shown", |h| h.tree().find(Role::Label, local_msg).is_some());
    assert!(
        !h.tree().by_role(Role::Label).iter().any(|n| n.label().is_some_and(|l| l.contains("A node did not answer"))),
        "mismatch message should not be wrapped in generic prefix: {}",
        h.tree().dump()
    );
    h.assert_a11y_clean();

    let remote_msg = "device beta runs an older Taco (update Taco on beta)";
    h.app.set_agents_connector(Arc::new(FailingCluster { node: "beta".into(), err: remote_msg.into() }));
    h.until("remote older-device error shown", |h| h.tree().find(Role::Label, remote_msg).is_some());
    h.assert_a11y_clean();
}

#[test]
fn restarted_node_marks_session_stopped_immediately_and_shows_first_reply_after_resume() {
    use std::sync::atomic::{AtomicU8, Ordering};
    use taco_agents::ActivityEntry;

    // Phase 0: running (Idle) before restart
    // Phase 1: node restarted -> host has session Stopped (version=0), Prompt returns "is stopped; resume it first"
    // Phase 2: resumed (Idle, version=1) -> first prompt emits blocked MCP notice + reply
    struct RestartingCluster {
        phase: AtomicU8,
        log: Mutex<Vec<ActivityEntry>>,
    }
    impl AgentsConnector for RestartingCluster {
        fn nodes(&self) -> Vec<String> {
            vec!["beta".into()]
        }
        fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            let phase = self.phase.load(Ordering::SeqCst);
            Ok(match request {
                AgentRequest::Info => AgentResponse::Info(NodeInfo {
                    node: node.to_owned(),
                    repos: vec!["demo".into()],
                    kinds: vec!["claude".into()],
                }),
                AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                    name: "banan".into(),
                    node: node.to_owned(),
                    repo: "demo".into(),
                    branch: "agent/banan".into(),
                    status: if phase == 1 { AgentStatus::Stopped } else { AgentStatus::Idle },
                    task: Some("Napisz banan".into()),
                    changed_files: Vec::new(),
                    tokens: None,
                    cost: None,
                    pending_approvals: 0,
                    version: if phase == 1 { 0 } else { 2 },
                    present_connected: true,
                    title: Some("Banan".into()),
                    kind: Some("claude".into()),
                    mode: None,
                    modes: Vec::new(),
                }]),
                AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
                AgentRequest::ActivityLog { since, .. } => {
                    let all = self.log.lock().unwrap();
                    let skip = (*since as usize).min(all.len());
                    AgentResponse::ActivityLog { entries: all[skip..].to_vec(), next: all.len() as u64 }
                }
                AgentRequest::Prompt { agent, text } => {
                    if phase == 1 {
                        return Ok(AgentResponse::Error(format!("{agent} is stopped; resume it first")));
                    }
                    let mut log = self.log.lock().unwrap();
                    log.push(ActivityEntry { at: 1_796_826_700, text: format!("you: {text}") });
                    log.push(ActivityEntry {
                        at: 1_796_826_701,
                        text: "agent: Session s-1 starts without MCP server taco-present: Your organization's managed settings (disableSideloadFlags) let Claude Code use MCP servers only from sources that your administrator approved.".into(),
                    });
                    log.push(ActivityEntry { at: 1_796_826_702, text: "agent: Napisałem słowo „banan”.".into() });
                    log.push(ActivityEntry { at: 1_796_826_702, text: "turn ended: EndTurn".into() });
                    AgentResponse::Done
                }
                AgentRequest::Resume { agent, .. } => {
                    self.phase.store(2, Ordering::SeqCst);
                    self.log
                        .lock()
                        .unwrap()
                        .push(ActivityEntry { at: 1_796_826_690, text: format!("resumed session on agent/{agent}") });
                    AgentResponse::Resumed { loaded_conversation: true }
                }
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("beta".into())
        }
    }

    let cluster = Arc::new(RestartingCluster {
        phase: AtomicU8::new(0),
        log: Mutex::new(vec![
            ActivityEntry { at: 1_796_826_500, text: "you: Napisz banan".into() },
            ActivityEntry { at: 1_796_826_510, text: "agent: banan".into() },
            ActivityEntry { at: 1_796_826_510, text: "turn ended: EndTurn".into() },
        ]),
    });

    let dir = project("restart-immediate-stopped");
    let mut h = Harness::desktop(&dir);
    h.app.set_agents_connector(cluster.clone());
    h.key("ctrl-shift-a");
    h.until("initial prompt bar ready", |h| h.tree().find(Role::TextInput, "Prompt for the selected agent").is_some());

    // Simulate node restart right before user hits Send: Prompt answers "is stopped; resume it first"
    // and the UI must immediately mark the session Stopped and show Resume without waiting for slow polls.
    cluster.phase.store(1, Ordering::SeqCst);
    h.click(Id::new("agent-prompt"));
    h.type_text("co napisałeś?");
    h.key("enter");
    h.until("Resume button appears immediately after stopped prompt answer", |h| {
        h.tree().find(Role::Button, "Resume").is_some()
    });
    h.assert_a11y_clean();

    // Resume and send the first prompt after Resume: reply must appear even when present_connected hides MCP notice.
    h.click(Id::new("agent-resume"));
    h.until("prompt bar restored after Resume", |h| {
        h.tree().find(Role::TextInput, "Prompt for the selected agent").is_some()
    });
    h.click(Id::new("agent-prompt"));
    h.type_text("co napisałeś?");
    h.key("enter");
    h.until("first reply after Resume shown in chat", |h| {
        h.tree().by_role(Role::TextInput).iter().any(|n| n.text().as_deref() == Some("Napisałem słowo „banan”."))
    });
    h.assert_a11y_clean();
}

#[test]
fn claude_resume_capture_shows_full_reply_and_mcp_notice_in_chat_and_on_disk() {
    use std::process::Command;
    use taco_agents::{AgentHost, HostConfig, InProcess};
    use taco_identity::{DeviceKey, GroupState, RecoveryKey};

    if !Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success()) {
        return;
    }

    // Locate or build `taco-fake-acp-agent` in the same Cargo target profile directory.
    let bin_name = if cfg!(windows) { "taco-fake-acp-agent.exe" } else { "taco-fake-acp-agent" };
    let exe = std::env::current_exe().unwrap();
    let profile_dir = exe
        .ancestors()
        .find(|p| p.join(".fingerprint").is_dir() || p.file_name().is_some_and(|n| n == "debug" || n == "release"))
        .expect("target profile directory")
        .to_owned();
    let fake_bin = profile_dir.join(bin_name);
    if !fake_bin.is_file() {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let status = Command::new(cargo)
            .args(["build", "-q", "-p", "taco-agents", "--bin", "taco-fake-acp-agent"])
            .env("CARGO_TARGET_DIR", profile_dir.parent().unwrap())
            .status()
            .expect("build taco-fake-acp-agent");
        assert!(status.success(), "building taco-fake-acp-agent failed");
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("taco-agents/tests/fixtures/claude_resume_capture.jsonl");
    assert!(fixture.is_file(), "missing fixture: {}", fixture.display());

    for (post_load_at, chunk_ms, after_mcp_ms) in [("load", "20", "0"), ("prompt", "250", "1100")] {
        let root = TempDir::new(&format!("claude-capture-ui-{post_load_at}"));
        let repo = root.0.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "# Demo\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "initial"]);

        let group_fn = {
            let recovery = RecoveryKey::generate();
            let desktop = DeviceKey::generate();
            let group = GroupState::create(&recovery, &desktop, "desktop", 1).unwrap();
            Arc::new(move || group.clone())
        };
        let worktrees = root.0.join("worktrees");
        let make_host = |worktrees: PathBuf, repo: PathBuf, group: Arc<dyn Fn() -> GroupState + Send + Sync>| {
            let mut cmd = taco_exec::Command::new(fake_bin.to_string_lossy().as_ref(), &[]);
            cmd.env.push(("TACO_FAKE_REPLAY_FILE".into(), fixture.to_string_lossy().into_owned()));
            cmd.env.push(("TACO_FAKE_SESSION_ID".into(), "5307459b-064f-42b4-a50d-5d2a810fe3e6".into()));
            cmd.env.push(("TACO_FAKE_REPLAY_POST_LOAD_AT".into(), post_load_at.into()));
            cmd.env.push(("TACO_FAKE_REPLAY_CHUNK_MS".into(), chunk_ms.into()));
            cmd.env.push(("TACO_FAKE_REPLAY_AFTER_MCP_MS".into(), after_mcp_ms.into()));
            let config = HostConfig::new("node-a", worktrees, group).repo("demo", repo).kind("claude", cmd);
            AgentHost::start(config)
        };

        struct Swappable(Mutex<Arc<dyn AgentsConnector>>);
        impl AgentsConnector for Swappable {
            fn nodes(&self) -> Vec<String> {
                self.0.lock().unwrap().nodes()
            }
            fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
                self.0.lock().unwrap().call(node, request)
            }
            fn place(&self, repo: &str) -> Result<String, String> {
                self.0.lock().unwrap().place(repo)
            }
        }

        let host1 = make_host(worktrees.clone(), repo.clone(), group_fn.clone());
        assert_eq!(
            host1.handle(AgentRequest::Start(StartSpec {
                name: "owoce".into(),
                kind: "claude".into(),
                repo: "demo".into(),
                base: String::new(),
                task: "say śliwka".into(),
                title: Some("Owoce".into()),
            })),
            AgentResponse::Done
        );
        let start_wait = Instant::now();
        loop {
            if let AgentResponse::Agents(list) = host1.handle(AgentRequest::List)
                && list.iter().any(|a| a.name == "owoce" && a.status == AgentStatus::Idle)
            {
                break;
            }
            assert!(start_wait.elapsed() < Duration::from_secs(10), "initial turn timed out");
            std::thread::sleep(Duration::from_millis(20));
        }

        let conn = Arc::new(Swappable(Mutex::new(Arc::new(InProcess::new(vec![host1.clone()])))));
        let mut h = Harness::desktop(&root);
        h.app.set_agents_connector(conn.clone());
        h.key("ctrl-shift-a");
        h.until("initial reply visible before restart", |h| {
            h.tree().by_role(Role::TextInput).iter().any(|n| n.text().as_deref() == Some("śliwka"))
        });

        // Restart the host while the editor stays open.
        host1.shutdown();
        drop(host1);
        let host2 = make_host(worktrees.clone(), repo.clone(), group_fn);
        *conn.0.lock().unwrap() = Arc::new(InProcess::new(vec![host2.clone()]));

        h.until("restored stopped session shows Resume button", |h| h.tree().find(Role::Button, "Resume").is_some());

        // Click Resume, wait for prompt bar, and send the prompt from the capture.
        h.click(Id::new("agent-resume"));
        h.until("prompt bar ready after Resume", |h| {
            h.tree().find(Role::TextInput, "Prompt for the selected agent").is_some()
        });
        h.click(Id::new("agent-prompt"));
        h.type_text("Jakie owoce padły wcześniej w tej rozmowie? Odpowiedz jednym zdaniem.");
        h.key("enter");

        let expected_reply = "W tej rozmowie padły trzy owoce: banan, gruszka i śliwka.";
        h.until(&format!("multi-chunk reply after Resume appears in chat ({post_load_at})"), |h| {
            h.tree().by_role(Role::TextInput).iter().any(|n| n.text().as_deref() == Some(expected_reply))
        });
        let tree = h.tree();
        assert!(
            tree.by_role(Role::TextInput).iter().any(|n| {
                n.text().is_some_and(|t| t.contains("Editor tools (taco-present) blocked by organization policy"))
            }),
            "expected MCP notice in chat ({post_load_at}):\n{}",
            tree.dump()
        );
        h.assert_a11y_clean();

        let persisted = std::fs::read_to_string(worktrees.join("sessions.json")).unwrap();
        assert!(persisted.contains(expected_reply), "sessions.json missing reply ({post_load_at}): {persisted}");
        host2.shutdown();
    }
}

#[test]
fn restarting_node_skips_redundant_calls_and_shows_resume_promptly() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use taco_agents::ActivityEntry;

    use std::sync::atomic::AtomicBool;

    // 0 = live Idle, 1 = offline (Info fails), 2 = restarted Stopped (version 0).
    let phase = Arc::new(AtomicUsize::new(0));
    let offline_extra_calls = Arc::new(AtomicUsize::new(0));
    let restarted_polls = Arc::new(AtomicUsize::new(0));

    /// The phase is read per call, so a poll that was already past its `Info` when the node went
    /// offline makes its next calls in phase 1. Only the calls after a failed `Info` are the ones
    /// a poll must skip; counting by the phase alone made the test depend on the scheduler.
    struct FlappingNode {
        phase: Arc<AtomicUsize>,
        offline_extra_calls: Arc<AtomicUsize>,
        restarted_polls: Arc<AtomicUsize>,
        info_failed: AtomicBool,
    }

    impl AgentsConnector for FlappingNode {
        fn nodes(&self) -> Vec<String> {
            vec!["alpha".into()]
        }
        fn call(&self, _node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            let p = self.phase.load(Ordering::SeqCst);
            let info = matches!(request, AgentRequest::Info);
            if info {
                self.info_failed.store(p == 1, Ordering::SeqCst);
                if p == 2 {
                    self.restarted_polls.fetch_add(1, Ordering::SeqCst);
                }
            }
            if p == 1 {
                if !info && self.info_failed.load(Ordering::SeqCst) {
                    self.offline_extra_calls.fetch_add(1, Ordering::SeqCst);
                }
                return Err("the link to the node was lost: connection refused".into());
            }
            Ok(match request {
                AgentRequest::Info => AgentResponse::Info(NodeInfo {
                    node: "alpha".into(),
                    repos: vec!["demo".into()],
                    kinds: vec!["claude".into()],
                }),
                AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                    name: "owoce".into(),
                    node: "alpha".into(),
                    repo: "demo".into(),
                    branch: "agent/owoce".into(),
                    status: if p == 0 { AgentStatus::Idle } else { AgentStatus::Stopped },
                    task: None,
                    changed_files: Vec::new(),
                    tokens: None,
                    cost: None,
                    pending_approvals: 0,
                    version: if p == 0 { 5 } else { 0 },
                    present_connected: false,
                    title: Some("Owoce".into()),
                    kind: Some("claude".into()),
                    mode: None,
                    modes: Vec::new(),
                }]),
                AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
                AgentRequest::ActivityLog { since, .. } => {
                    let entries = [
                        ActivityEntry { at: 1_796_826_500, text: "you: Napisz śliwka".into() },
                        ActivityEntry { at: 1_796_826_501, text: "agent: śliwka".into() },
                    ];
                    let skip = (*since as usize).min(entries.len());
                    AgentResponse::ActivityLog { entries: entries[skip..].to_vec(), next: entries.len() as u64 }
                }
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("alpha".into())
        }
    }

    let dir = TempDir::new("restart-fast-recovery");
    let mut h = Harness::desktop(&dir);
    h.app.set_agents_connector(Arc::new(FlappingNode {
        phase: phase.clone(),
        offline_extra_calls: offline_extra_calls.clone(),
        restarted_polls: restarted_polls.clone(),
        info_failed: AtomicBool::new(false),
    }));
    h.key("ctrl-shift-a");
    h.until("initial live session prompt bar", |h| {
        h.tree().find(Role::TextInput, "Prompt for the selected agent").is_some()
    });

    // Simulate node going offline: poll must not issue ActivityLog/Activity/PresentSync to the dead node.
    phase.store(1, Ordering::SeqCst);
    h.until("offline error observed", |h| {
        h.tree().by_role(Role::Label).iter().any(|n| n.label().is_some_and(|l| l.contains("connection refused")))
            || h.tree().find(Role::TextInput, "Prompt for the selected agent").is_none()
    });
    assert_eq!(
        offline_extra_calls.load(Ordering::SeqCst),
        0,
        "poll must skip ActivityLog/Activity/PresentSync when Info fails on a restarting node"
    );

    // Bring the node back with the restored Stopped session. "Promptly" is measured in the
    // panel's own time and in polls, not on the wall clock of a busy CI machine: the first poll
    // that reaches the node shows Resume, at the reconnect interval and not after a back-off.
    let recovered = h.now;
    phase.store(2, Ordering::SeqCst);
    h.until("Resume appears promptly after node reconnects", |h| h.tree().find(Role::Button, "Resume").is_some());
    let polls = restarted_polls.load(Ordering::SeqCst);
    assert!(polls <= 2, "Resume needed {polls} polls of the restarted node");
    assert!(h.now - recovered < 3.0, "Resume took {:.2} s of panel time after reconnect", h.now - recovered);
    h.assert_a11y_clean();
}

/// Two nodes whose session lists change while a session is selected: `beta` gains a session
/// that sorts above the selected one, and `alpha` misses polls for a while: all of them, or only
/// the session list (on a busy machine `Info` can come back and `List` time out).
struct ShiftingCluster {
    extra_on_beta: Arc<std::sync::atomic::AtomicBool>,
    alpha_down: Arc<std::sync::atomic::AtomicBool>,
    alpha_list_fails: Arc<std::sync::atomic::AtomicBool>,
}

fn snapshot(name: &str, node: &str, status: AgentStatus) -> AgentSnapshot {
    AgentSnapshot {
        name: name.into(),
        node: node.into(),
        repo: "demo".into(),
        branch: format!("agent/{name}"),
        status,
        task: Some(format!("Task of {name}")),
        changed_files: Vec::new(),
        tokens: None,
        cost: None,
        pending_approvals: 0,
        version: 1,
        present_connected: false,
        title: None,
        kind: Some("claude".into()),
        mode: None,
        modes: Vec::new(),
    }
}

impl AgentsConnector for ShiftingCluster {
    fn nodes(&self) -> Vec<String> {
        vec!["beta".into(), "alpha".into()]
    }

    fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        use std::sync::atomic::Ordering;
        if node == "alpha" && self.alpha_down.load(Ordering::SeqCst) {
            return Err("the link to the node was lost: timed out".into());
        }
        if node == "alpha" && matches!(request, AgentRequest::List) && self.alpha_list_fails.load(Ordering::SeqCst) {
            return Err("the node did not answer in time".into());
        }
        Ok(match request {
            AgentRequest::Info => AgentResponse::Info(NodeInfo {
                node: node.into(),
                repos: vec!["demo".into()],
                kinds: vec!["claude".into()],
            }),
            AgentRequest::List if node == "beta" => {
                let mut list = vec![snapshot("bench-parser", "beta", AgentStatus::Working)];
                if self.extra_on_beta.load(Ordering::SeqCst) {
                    list.insert(0, snapshot("audit-deps", "beta", AgentStatus::Working));
                }
                AgentResponse::Agents(list)
            }
            AgentRequest::List => AgentResponse::Agents(vec![
                snapshot("long-test", "alpha", AgentStatus::Working),
                snapshot("write-docs", "alpha", AgentStatus::Idle),
            ]),
            AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
            AgentRequest::ActivityLog { since, .. } => AgentResponse::ActivityLog { entries: Vec::new(), next: *since },
            // A node from before prompt queueing refuses a prompt during a turn.
            AgentRequest::Prompt { .. } => AgentResponse::Error("a prompt is already running".into()),
            _ => AgentResponse::Done,
        })
    }

    fn place(&self, _repo: &str) -> Result<String, String> {
        Ok("beta".into())
    }
}

#[test]
fn the_selected_session_stays_selected_when_the_list_changes_or_a_node_misses_polls() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = project("sticky-selection");
    let mut h = Harness::desktop(&dir);
    let extra_on_beta = Arc::new(AtomicBool::new(false));
    let alpha_down = Arc::new(AtomicBool::new(false));
    h.app.set_agents_connector(Arc::new(ShiftingCluster {
        extra_on_beta: extra_on_beta.clone(),
        alpha_down: alpha_down.clone(),
        alpha_list_fails: Arc::new(AtomicBool::new(false)),
    }));
    h.click(Id::new("rail").with("agent-sessions"));
    h.key("ctrl-shift-a");
    h.until("three sessions listed", |h| h.tree().by_role(Role::ListBoxOption).len() == 3);

    // Choose long-test on alpha, the second row.
    h.click(Id::new("agents-list").with(1usize));
    h.until("long-test chat open", |h| h.tree().find(Role::Group, "Chat with long-test").is_some());

    // A new session on beta sorts above it: the rows shift by one, the chat stays.
    extra_on_beta.store(true, Ordering::SeqCst);
    h.until("four sessions listed", |h| h.tree().by_role(Role::ListBoxOption).len() == 4);
    h.frames(4);
    assert!(h.tree().find(Role::Group, "Chat with long-test").is_some(), "{}", h.tree().dump());
    assert_eq!(h.tree().by_role(Role::ListBoxOption)[2].is_selected(), Some(true));

    // alpha misses polls: no other session takes the chat, and the panel says why.
    alpha_down.store(true, Ordering::SeqCst);
    h.until("alpha's sessions gone from the list", |h| h.tree().by_role(Role::ListBoxOption).len() == 2);
    h.frames(4);
    let tree = h.tree();
    assert!(tree.find(Role::Group, "Chat with audit-deps").is_none(), "{}", tree.dump());
    assert!(tree.find(Role::Group, "Chat with bench-parser").is_none(), "{}", tree.dump());
    assert!(
        tree.by_role(Role::Label)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.contains("long-test on alpha is out of reach"))),
        "{}",
        tree.dump()
    );
    assert!(tree.find(Role::TextInput, "Prompt for the selected agent").is_none(), "{}", tree.dump());

    // alpha answers again: the same session is selected, not the first row.
    alpha_down.store(false, Ordering::SeqCst);
    h.until("long-test chat back", |h| h.tree().find(Role::Group, "Chat with long-test").is_some());
    assert_eq!(h.tree().by_role(Role::ListBoxOption)[2].is_selected(), Some(true));
    h.assert_a11y_clean();
}

/// The second way the selection jumped: on a loaded machine the node answered `Info` and timed
/// out on `List`. The poll took that for a node without sessions, forgot the chosen session as
/// deleted and chose the first row.
#[test]
fn the_selected_session_stays_selected_when_only_the_session_list_times_out() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = project("sticky-selection-list-timeout");
    let mut h = Harness::desktop(&dir);
    let alpha_list_fails = Arc::new(AtomicBool::new(false));
    h.app.set_agents_connector(Arc::new(ShiftingCluster {
        extra_on_beta: Arc::new(AtomicBool::new(false)),
        alpha_down: Arc::new(AtomicBool::new(false)),
        alpha_list_fails: alpha_list_fails.clone(),
    }));
    h.click(Id::new("rail").with("agent-sessions"));
    h.key("ctrl-shift-a");
    h.until("three sessions listed", |h| h.tree().by_role(Role::ListBoxOption).len() == 3);
    h.click(Id::new("agents-list").with(1usize));
    h.until("long-test chat open", |h| h.tree().find(Role::Group, "Chat with long-test").is_some());

    alpha_list_fails.store(true, Ordering::SeqCst);
    h.until("alpha's sessions gone from the list", |h| h.tree().by_role(Role::ListBoxOption).len() == 1);
    // A few more polls while the list keeps timing out.
    h.until("long-test shown as out of reach", |h| {
        h.tree()
            .by_role(Role::Label)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.contains("long-test on alpha is out of reach")))
    });
    h.frames(8);
    let tree = h.tree();
    assert!(tree.find(Role::Group, "Chat with bench-parser").is_none(), "{}", tree.dump());
    assert_eq!(tree.by_role(Role::ListBoxOption)[0].is_selected(), Some(false), "{}", tree.dump());

    alpha_list_fails.store(false, Ordering::SeqCst);
    h.until("long-test chat back", |h| h.tree().find(Role::Group, "Chat with long-test").is_some());
    assert_eq!(h.tree().by_role(Role::ListBoxOption)[1].is_selected(), Some(true));
    h.assert_a11y_clean();
}

#[test]
fn a_prompt_refused_by_an_older_node_goes_back_into_the_field() {
    use std::sync::atomic::AtomicBool;
    let dir = project("refused-prompt");
    let mut h = Harness::desktop(&dir);
    h.app.set_agents_connector(Arc::new(ShiftingCluster {
        extra_on_beta: Arc::new(AtomicBool::new(false)),
        alpha_down: Arc::new(AtomicBool::new(false)),
        alpha_list_fails: Arc::new(AtomicBool::new(false)),
    }));
    h.key("ctrl-shift-a");
    h.until("bench-parser chat open", |h| h.tree().find(Role::Group, "Chat with bench-parser").is_some());
    h.click(Id::new("agent-prompt"));
    h.type_text("Run the benchmarks again");
    h.key("enter");
    h.until("the refused text is back in the field", |h| {
        h.tree()
            .find(Role::TextInput, "Prompt for the selected agent")
            .and_then(|n| n.text())
            .is_some_and(|t| t == "Run the benchmarks again")
    });
    let error = h.tree().find(Role::TextInput, "Agent error").and_then(|n| n.text());
    assert!(error.as_deref().is_some_and(|e| e.contains("stays in the field")), "{error:?}");
}

/// `taco-fake-acp-agent` from the same target directory, built when missing.
fn fake_acp_agent() -> PathBuf {
    let bin_name = if cfg!(windows) { "taco-fake-acp-agent.exe" } else { "taco-fake-acp-agent" };
    let exe = std::env::current_exe().unwrap();
    let profile_dir = exe
        .ancestors()
        .find(|p| p.join(".fingerprint").is_dir() || p.file_name().is_some_and(|n| n == "debug" || n == "release"))
        .expect("target profile directory")
        .to_owned();
    let fake_bin = profile_dir.join(bin_name);
    if !fake_bin.is_file() {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let status = std::process::Command::new(cargo)
            .args(["build", "-q", "-p", "taco-agents", "--bin", "taco-fake-acp-agent"])
            .env("CARGO_TARGET_DIR", profile_dir.parent().unwrap())
            .status()
            .expect("build taco-fake-acp-agent");
        assert!(status.success(), "building taco-fake-acp-agent failed");
    }
    fake_bin
}

fn have_git() -> bool {
    std::process::Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success())
}

/// A node in this process that runs the scripted agent in a fresh repository, in the group of
/// the harness's own device, so the device's signed decisions count. The session `live` starts
/// with `task`.
fn live_host(h: &Harness, root: &TempDir, task: &str) -> Arc<taco_agents::AgentHost> {
    live_host_with_env(h, root, task, &[])
}

/// [`live_host`] whose scripted agent gets `env` in its environment.
fn live_host_with_env(h: &Harness, root: &TempDir, task: &str, env: &[(&str, &str)]) -> Arc<taco_agents::AgentHost> {
    use taco_agents::{AgentHost, HostConfig};
    let repo = root.0.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [&["init", "-q", "-b", "main"][..], &["add", "."], &["commit", "-q", "-m", "initial"]] {
        if args[0] == "add" {
            std::fs::write(repo.join("README.md"), "# Demo\n").unwrap();
        }
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
    let identity = GroupDir::new(h._config.0.join("identity")).load().expect("the harness device has a group");
    let state = identity.state();
    let group = Arc::new(move || state.read().unwrap().clone());
    let mut fake = taco_exec::Command::new(fake_acp_agent().to_string_lossy().as_ref(), &[]);
    fake.env = env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    let config = HostConfig::new("node-a", root.0.join("worktrees"), group).repo("demo", &repo).kind("fake", fake);
    let host = AgentHost::start(config);
    let answer = host.handle(AgentRequest::Start(StartSpec {
        name: "live".into(),
        kind: "fake".into(),
        repo: "demo".into(),
        base: String::new(),
        task: task.into(),
        title: None,
    }));
    assert_eq!(answer, AgentResponse::Done);
    host
}

fn chat_has(h: &Harness, text: &str) -> bool {
    h.tree().by_role(Role::TextInput).iter().any(|n| n.text().is_some_and(|t| t.contains(text)))
}

#[test]
fn a_prompt_written_during_a_turn_waits_in_the_chat_and_is_sent_after_the_turn() {
    if !have_git() {
        return;
    }
    let dir = project("queued-prompt");
    let mut h = Harness::desktop(&dir);
    let root = TempDir::new("queued-prompt-node");
    let host = live_host(&h, &root, "wait");
    h.app.set_agents_connector(Arc::new(taco_agents::InProcess::new(vec![host.clone()])));
    h.key("ctrl-shift-a");
    h.until("the running session's chat", |h| h.tree().find(Role::Button, "Cancel turn").is_some());

    h.click(Id::new("agent-prompt"));
    h.type_text("say po kolei");
    h.key("enter");
    h.until("the message waits in the chat", |h| chat_has(h, "Waits for the turn to end: say po kolei"));
    let field = h.tree().find(Role::TextInput, "Prompt for the selected agent").and_then(|n| n.text());
    assert_eq!(field.as_deref(), Some(""), "the field is free for the next message");
    assert!(h.tree().find(Role::TextInput, "Agent error").is_none(), "{}", h.tree().dump());

    // The turn ends; the waiting message goes to the agent and the agent answers it.
    h.click(Id::new("agent-cancel"));
    h.until("the agent's reply", |h| {
        h.tree().by_role(Role::TextInput).iter().any(|n| n.text().as_deref() == Some("po kolei"))
    });
    host.shutdown();
}

#[test]
fn the_chat_header_shows_the_session_mode_and_switches_it() {
    if !have_git() {
        return;
    }
    let dir = project("session-mode");
    let mut h = Harness::desktop(&dir);
    let root = TempDir::new("session-mode-node");
    let host = live_host_with_env(&h, &root, "", &[("TACO_FAKE_MODES", "claude")]);
    h.app.set_agents_connector(Arc::new(taco_agents::InProcess::new(vec![host.clone()])));
    h.key("ctrl-shift-a");
    h.until("the mode in the chat header", |h| h.tree().find(Role::Button, "Session mode: Default").is_some());

    h.click(Id::new("agent-mode"));
    assert!(h.tree().find(Role::Menu, "Session mode").is_some(), "{}", h.tree().dump());
    let items: Vec<String> =
        h.tree().by_role(Role::MenuItemCheckBox).iter().filter_map(|i| i.label().map(str::to_owned)).collect();
    assert_eq!(items, ["Default", "Accept edits", "Plan"], "no bypassPermissions or auto");
    h.assert_a11y_clean();
    h.key("down");
    h.key("enter");
    h.until("the new mode in the header", |h| h.tree().find(Role::Button, "Session mode: Accept edits").is_some());
    let AgentResponse::Agents(list) = host.handle(AgentRequest::List) else { panic!("not a list") };
    assert_eq!(list[0].mode, Some(taco_agents::model::SessionMode::AcceptEdits));

    // A stopped session has no mode switch.
    host.handle(AgentRequest::Stop { agent: "live".into() });
    h.until("the stopped session", |h| h.tree().find(Role::Button, "Resume").is_some());
    assert!(h.tree().by_role(Role::Button).iter().all(|b| !b.label().unwrap_or("").starts_with("Session mode")));
    host.shutdown();
}

#[test]
fn reject_with_reason_sends_the_reason_to_the_agent() {
    if !have_git() {
        return;
    }
    let dir = project("reject-reason");
    let mut h = Harness::desktop(&dir);
    let root = TempDir::new("reject-reason-node");
    let host = live_host(&h, &root, "run cargo test --workspace");
    h.app.set_agents_connector(Arc::new(taco_agents::InProcess::new(vec![host.clone()])));
    h.key("ctrl-shift-a");
    h.until("the request card", |h| h.tree().find(Role::Button, "Reject with reason...").is_some());
    let AgentResponse::Approvals(pending) = host.handle(AgentRequest::Approvals) else { panic!("not approvals") };
    let id = pending[0].id;

    // The field opens in the card with the focus in it; Back closes it again.
    h.click(Id::new("req-reject-why").with(id));
    assert!(h.tree().find(Role::TextInput, "Reason for rejecting, sent to the agent").is_some(), "{}", h.tree().dump());
    assert_eq!(h.ui.focused(), Some(Id::new("req-reason").with(id)));
    h.key("escape");
    assert!(h.tree().find(Role::TextInput, "Reason for rejecting, sent to the agent").is_none());
    assert_eq!(h.ui.focused(), Some(Id::new("req-reject-why").with(id)));

    h.click(Id::new("req-reject-why").with(id));
    h.type_text("the full suite takes an hour; run cargo test -p demo");
    h.key("enter");
    h.until("the reason in the chat as a message to the agent", |h| {
        chat_has(h, "I rejected your request \"run cargo test --workspace\". Reason: the full suite takes an hour")
    });
    assert!(h.tree().find(Role::Button, "Allow once").is_none(), "the request is answered");
    let AgentResponse::ActivityLog { entries, .. } =
        host.handle(AgentRequest::ActivityLog { agent: "live".into(), since: 0 })
    else {
        panic!("not an activity log")
    };
    let lines: Vec<&str> = entries.iter().map(|e| e.text.as_str()).collect();
    let answered = lines.iter().position(|l| l.starts_with("approval answered by device")).expect("answered");
    let reason = lines.iter().position(|l| l.starts_with("you: I rejected your request")).expect("reason sent");
    assert!(answered < reason, "{lines:?}");
    host.shutdown();
}

#[test]
fn a_file_the_agent_opens_does_not_take_the_keys_typed_in_the_agents_panel() {
    use taco_agents::PresentCommand;
    use taco_app::ids;
    let dir = project("typing-focus");
    let mut h = Harness::desktop(&dir);
    h.click(ids::tree().with("README.md"));
    let (cluster, _) = FakeCluster::new();
    h.app.set_agents_connector(cluster);
    h.key("ctrl-shift-a");
    h.until("the chat with its prompt field", |h| h.tree().find(Role::Button, "Allow once").is_some());
    let readme = |h: &Harness| h.tree().find(Role::MultilineTextInput, "README.md").and_then(|n| n.text());
    let open_readme = |h: &mut Harness| {
        let command = PresentCommand::OpenFile { path: "README.md".into(), line: 1, column: 1 };
        h.app.apply_present_command(&mut h.ui.cx, "beta", "fix-totals", command);
        h.frames(4);
    };

    // The focus on a button of the panel: the agent shows README.md, a typed key does not edit it.
    h.ui.set_focus(Some(Id::new("agent-review")));
    h.frames(2);
    open_readme(&mut h);
    assert_eq!(h.ui.focused(), Some(Id::new("agent-review")));
    h.ui.key_down(&Keystroke::parse("a").unwrap(), Some("a"));
    h.type_text("bc");
    assert_eq!(readme(&h).as_deref(), Some("# Demo\n"));

    // The focus in the prompt field: the words go on into the field around the agent's command.
    h.click(Id::new("agent-prompt"));
    h.type_text("Check ");
    open_readme(&mut h);
    h.type_text("the totals");
    assert_eq!(readme(&h).as_deref(), Some("# Demo\n"));
    let prompt = h.tree().find(Role::TextInput, "Prompt for the selected agent").and_then(|n| n.text());
    assert_eq!(prompt.as_deref(), Some("Check the totals"));
    assert!(h.tree().find(Role::Tab, "README.md").is_some(), "the file is still shown");
}

/// Push branch and Open pull request in the review: each asks in a dialog that names the remote
/// and the branch, Cancel sends nothing, and the pull request's URL becomes a page card that
/// opens in the Web panel only when the person asks.
#[test]
fn review_pushes_and_opens_a_pull_request_only_after_the_dialog_confirms() {
    use taco_agents::publish::{PublishInfo, PullRequest, Pushed};
    use taco_agents::review::{ChangeKind, ReviewFile, ReviewSummary, Sides};

    #[derive(Default)]
    struct PublishingNode {
        pushed: Mutex<Vec<(String, String, String)>>,
        pull_requests: Mutex<Vec<(String, String, String)>>,
    }
    impl PublishingNode {
        fn info(&self, agent: &str) -> PublishInfo {
            let pushed = !self.pushed.lock().unwrap().is_empty();
            PublishInfo {
                agent: agent.to_owned(),
                remote: Some("origin".into()),
                remote_url: "/srv/git/demo.git".into(),
                remotes: vec!["origin".into()],
                branch: format!("agent/{agent}"),
                base: "main".into(),
                ahead: if pushed { 0 } else { 1 },
                uncommitted: if pushed { 0 } else { 2 },
                pushed,
                gh: true,
            }
        }
    }
    impl AgentsConnector for PublishingNode {
        fn nodes(&self) -> Vec<String> {
            vec!["beta".into()]
        }
        fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            Ok(match request {
                AgentRequest::Info => AgentResponse::Info(NodeInfo {
                    node: node.to_owned(),
                    repos: vec!["demo".into()],
                    kinds: vec!["claude".into()],
                }),
                AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                    name: "fix-totals".into(),
                    node: node.to_owned(),
                    repo: "demo".into(),
                    branch: "agent/fix-totals".into(),
                    status: AgentStatus::Idle,
                    task: Some("Fix totals".into()),
                    changed_files: vec!["src/lib.rs".into()],
                    tokens: None,
                    cost: None,
                    pending_approvals: 0,
                    version: 1,
                    present_connected: false,
                    title: None,
                    kind: Some("claude".into()),
                    mode: None,
                    modes: Vec::new(),
                }]),
                AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
                AgentRequest::Review { .. } => AgentResponse::Review(ReviewSummary {
                    into: "main".into(),
                    base: "0123abcd".into(),
                    branch: "agent/fix-totals".into(),
                    files: vec![ReviewFile { path: "src/lib.rs".into(), kind: ChangeKind::Modified }],
                }),
                AgentRequest::ReviewFile { .. } => {
                    AgentResponse::File(Sides { old: Some("a\n".into()), new: Some("b\n".into()) })
                }
                AgentRequest::PublishInfo { agent, remote } => {
                    assert!(remote.as_deref().is_none_or(|r| r == "origin"), "{remote:?}");
                    AgentResponse::PublishInfo(self.info(agent))
                }
                AgentRequest::Push { agent, remote } => {
                    self.pushed.lock().unwrap().push((node.to_owned(), agent.clone(), remote.clone()));
                    AgentResponse::Pushed(Pushed {
                        remote: remote.clone(),
                        branch: format!("agent/{agent}"),
                        commit: "89abcdef".into(),
                        committed_files: 2,
                    })
                }
                AgentRequest::OpenPullRequest { agent, remote } => {
                    self.pull_requests.lock().unwrap().push((node.to_owned(), agent.clone(), remote.clone()));
                    AgentResponse::PullRequest(PullRequest {
                        url: "https://git.example/demo/pull/7".into(),
                        base: "main".into(),
                        branch: format!("agent/{agent}"),
                    })
                }
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("beta".into())
        }
    }

    let label = |h: &Harness, s: &str| h.tree().find(Role::Label, s).is_some();
    let node = Arc::new(PublishingNode::default());
    let dir = project("publish");
    let mut h = Harness::desktop(&dir);
    h.platform = Box::new(HeadlessPlatform::default().with_webview());
    h.app.set_agents_connector(node.clone());
    h.click(Id::new("rail").with("agent-sessions"));
    h.until("the session", |h| h.tree().by_role(Role::ListBoxOption).len() == 1);
    h.click(Id::new("agents-list").with(0usize));
    h.until("Review changes", |h| h.tree().find(Role::Button, "Review changes").is_some());
    h.click(Id::new("agent-review"));
    h.until("the publish buttons", |h| {
        h.tree().find(Role::Button, "Push branch").is_some()
            && h.tree().find(Role::Button, "Open pull request").is_some()
    });

    // Before the push the pull request dialog only says why it cannot go yet.
    h.click(Id::new("review-open-pr"));
    h.until("the pull request dialog", |h| {
        label(
            h,
            "gh pr create on beta opens a pull request from agent/fix-totals into main on origin. The title and the description come from the branch's commits.",
        )
    });
    assert!(label(&h, "agent/fix-totals has 2 uncommitted files that are not pushed. Push the branch first."));
    assert!(h.tree().find(Role::Button, "Create pull request").is_none(), "{}", h.tree().dump());
    h.click(Id::new("agent-publish-cancel"));

    // The push dialog names the node, the remote and the branch, and the files it commits first.
    h.click(Id::new("review-push"));
    h.until("the push dialog", |h| h.tree().find(Role::Button, "Push to origin").is_some());
    let tree = h.tree();
    assert!(tree.find(Role::Dialog, "Push branch").is_some(), "{}", tree.dump());
    assert!(label(&h, "agent/fix-totals on beta"));
    assert!(label(&h, "Remote origin: /srv/git/demo.git"));
    assert!(label(
        &h,
        "2 uncommitted files will be committed first on agent/fix-totals as \"Work of agent fix-totals\"."
    ));
    assert!(label(&h, "git push -u origin agent/fix-totals sends 2 commits and sets origin as the branch's upstream."));

    // Cancel sends nothing.
    h.click(Id::new("agent-publish-cancel"));
    assert!(h.tree().find(Role::Dialog, "Push branch").is_none());
    h.frames(10);
    assert!(node.pushed.lock().unwrap().is_empty());

    // Confirming pushes on the node that hosts the session.
    h.click(Id::new("review-push"));
    h.until("the push dialog", |h| h.tree().find(Role::Button, "Push to origin").is_some());
    h.click(Id::new("agent-publish-confirm"));
    h.until("the push", |_| !node.pushed.lock().unwrap().is_empty());
    assert_eq!(*node.pushed.lock().unwrap(), [("beta".to_owned(), "fix-totals".to_owned(), "origin".to_owned())]);

    // Now the pull request can go; it is created only after the confirmation.
    h.click(Id::new("review-open-pr"));
    h.until("the confirm button", |h| h.tree().find(Role::Button, "Create pull request").is_some());
    assert!(node.pull_requests.lock().unwrap().is_empty());
    h.click(Id::new("agent-publish-confirm"));
    h.until("View pull request", |h| h.tree().find(Role::Button, "View pull request").is_some());
    assert_eq!(
        *node.pull_requests.lock().unwrap(),
        [("beta".to_owned(), "fix-totals".to_owned(), "origin".to_owned())]
    );

    // The URL is offered, not opened.
    let proposals = h.app.web_proposals();
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0].url, "https://git.example/demo/pull/7");
    assert!(!proposals[0].opened);
    assert_eq!(h.app.web_current_url(), None);
    h.click(Id::new("review-view-pr"));
    assert_eq!(h.app.web_current_url(), Some("https://git.example/demo/pull/7"));
}

/// Clicks the middle of a node's accessibility bounds, the way `taco-automation` does.
fn click_a11y(h: &mut Harness, role: Role, label: &str) {
    let tree = h.tree();
    let node = tree.find(role, label).unwrap_or_else(|| panic!("no {role:?} {label:?}\n{}", tree.dump()));
    let b = node.bounds().unwrap_or_else(|| panic!("{role:?} {label:?} has no bounds"));
    let (x, y) = (((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32);
    drop(tree);
    h.ui.pointer_move(x, y, Modifiers::NONE, false);
    h.ui.pointer_down(x, y, Button::Primary, Modifiers::NONE, false);
    h.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
    h.frames(4);
}

/// One node with sessions whose titles are cut to the same "..." text.
struct TwinTitles;

const TWIN_TITLE: &str = "Second round of fixes for the report generator, read the notes and...";

impl AgentsConnector for TwinTitles {
    fn nodes(&self) -> Vec<String> {
        vec!["beta".into()]
    }

    fn call(&self, _node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        let session = |name: &str, title: Option<&str>| AgentSnapshot {
            name: name.into(),
            node: "beta".into(),
            repo: "demo".into(),
            branch: format!("agent/{name}"),
            status: AgentStatus::Idle,
            task: Some("Fix the report".into()),
            changed_files: Vec::new(),
            tokens: None,
            cost: None,
            pending_approvals: 0,
            version: 1,
            present_connected: false,
            title: title.map(str::to_owned),
            kind: Some("claude".into()),
            mode: None,
            modes: Vec::new(),
        };
        Ok(match request {
            AgentRequest::Info => AgentResponse::Info(NodeInfo {
                node: "beta".into(),
                repos: vec!["demo".into()],
                kinds: vec!["claude".into()],
            }),
            AgentRequest::List => AgentResponse::Agents(vec![
                session("round-one", Some(TWIN_TITLE)),
                session("round-two", Some(TWIN_TITLE)),
                session("docs", None),
            ]),
            AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
            AgentRequest::Activity { since, .. } => AgentResponse::Activity { lines: Vec::new(), next: *since },
            _ => AgentResponse::Done,
        })
    }

    fn place(&self, _repo: &str) -> Result<String, String> {
        Ok("beta".into())
    }
}

/// What an automation does: find the session button and the menu items by role and label, click
/// the middle of their bounds, then delete the session it picked. The Agents panel is docked, not
/// maximized, and two sessions share a title cut to "...".
#[test]
fn an_automation_picks_a_session_from_the_menu_and_the_delete_dialog_names_it() {
    let dir = project("twin-titles");
    let mut h = Harness::new(&dir.0, (700.0, 700.0), false, true);
    h.app.set_agents_connector(Arc::new(TwinTitles));
    h.key("ctrl-shift-a");
    let one = format!("Session: {TWIN_TITLE} (agent/round-one) on beta");
    let two = format!("Session: {TWIN_TITLE} (agent/round-two) on beta");
    h.until("the first session's chat", |h| h.tree().find(Role::Button, &one).is_some());

    // The button stays inside the header: it does not run under the buttons next to it, so the
    // middle of its bounds is on it.
    let tree = h.tree();
    let bounds = |role: Role, label: &str| tree.find(role, label).and_then(|n| n.bounds()).expect(label);
    let picker = bounds(Role::Button, &one);
    for next in ["Review changes", "Stop agent", "Session actions"] {
        assert!(picker.x1 <= bounds(Role::Button, next).x0, "{one} {picker:?} runs under {next}");
    }
    drop(tree);

    // Every session has its own label in the menu, the same words as on the button.
    click_a11y(&mut h, Role::Button, &one);
    let items: Vec<String> =
        h.tree().by_role(Role::MenuItemCheckBox).iter().filter_map(|i| i.label().map(str::to_owned)).collect();
    assert_eq!(
        items,
        [
            format!("{TWIN_TITLE} (agent/round-one) on beta"),
            format!("{TWIN_TITLE} (agent/round-two) on beta"),
            "docs on beta".to_owned()
        ]
    );
    click_a11y(&mut h, Role::MenuItemCheckBox, &items[1]);
    assert!(h.tree().find(Role::Menu, "Session").is_none(), "{}", h.tree().dump());
    assert!(h.tree().find(Role::Button, &two).is_some(), "{}", h.tree().dump());

    // Delete session acts on the session picked, and its dialog says which one that is.
    click_a11y(&mut h, Role::Button, "Session actions");
    click_a11y(&mut h, Role::MenuItem, "Delete session...");
    let tree = h.tree();
    assert!(tree.find(Role::Dialog, "Delete session").is_some(), "{}", tree.dump());
    let which = tree.find(Role::Label, "Session to delete").expect("the session in the dialog");
    assert_eq!(
        which.value(),
        Some(format!("{TWIN_TITLE}: session round-two on beta, branch agent/round-two").as_str())
    );
    drop(tree);
    click_a11y(&mut h, Role::Button, "Cancel");

    // A session that left the list in the meantime is not stood in for by another row.
    h.app.handle(
        &mut h.ui.cx,
        Msg::Agents(taco_app::AgentsMsg::SelectSession { node: "beta".into(), agent: "gone".into() }),
    );
    h.frames(2);
    assert!(h.tree().find(Role::Button, &two).is_some(), "{}", h.tree().dump());
    h.assert_a11y_clean();
}

/// One working Claude session with a long title, a long branch, the session modes and the
/// presentation tools: every part of the chat header that takes room.
struct LongSession;

const LONG_TITLE: &str = "Fifth round of fixes in the editor. Read the notes, the agent rules a...";
const LONG_NAME: &str = "fifth-round-of-fixes-in-the-editor";

impl AgentsConnector for LongSession {
    fn nodes(&self) -> Vec<String> {
        vec!["laptop2".into()]
    }

    fn call(&self, _node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        Ok(match request {
            AgentRequest::Info => AgentResponse::Info(NodeInfo {
                node: "laptop2".into(),
                repos: vec!["demo".into()],
                kinds: vec!["claude".into()],
            }),
            AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                name: LONG_NAME.into(),
                node: "laptop2".into(),
                repo: "demo".into(),
                branch: format!("agent/{LONG_NAME}"),
                status: AgentStatus::Working,
                task: Some("Fix the editor".into()),
                changed_files: vec!["src/lib.rs".into()],
                tokens: None,
                cost: None,
                pending_approvals: 0,
                version: 1,
                present_connected: true,
                title: Some(LONG_TITLE.into()),
                kind: Some("claude".into()),
                mode: Some(taco_agents::model::SessionMode::AcceptEdits),
                modes: vec![
                    taco_agents::model::SessionMode::Default,
                    taco_agents::model::SessionMode::AcceptEdits,
                    taco_agents::model::SessionMode::Plan,
                ],
            }]),
            AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
            AgentRequest::Activity { since, .. } => AgentResponse::Activity { lines: Vec::new(), next: *since },
            _ => AgentResponse::Done,
        })
    }

    fn place(&self, _repo: &str) -> Result<String, String> {
        Ok("laptop2".into())
    }
}

/// A session with a long title and branch in a docked Agents panel from about 430 px wide (the
/// header's short form) to over 1000 px (its long form): the session button keeps a usable width,
/// ends before the buttons on its right and inside the panel, and a click in the middle of its
/// bounds, as an automation clicks, opens the session menu.
#[test]
fn a_long_session_title_in_a_narrow_panel_keeps_the_session_button_clickable() {
    for width in [600.0, 680.0, 760.0, 900.0, 1280.0] {
        let dir = project("long-title");
        let mut h = Harness::new(&dir.0, (width, 700.0), false, true);
        h.app.set_agents_connector(Arc::new(LongSession));
        h.key("ctrl-shift-a");
        let label = format!("Session: {LONG_TITLE} (agent/{LONG_NAME}) on laptop2");
        h.until("the session's chat", |h| h.tree().find(Role::Button, &label).is_some());

        let tree = h.tree();
        let picker = tree.find(Role::Button, &label).and_then(|n| n.bounds()).expect("the button's bounds");
        let next = tree
            .by_role(Role::Button)
            .iter()
            .filter_map(|n| n.bounds().filter(|r| r.y0 == picker.y0 && r.x0 > picker.x0).map(|r| (r.x0, n.label())))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(x, l)| (x, l.unwrap_or_default().to_owned()))
            .expect("the header's buttons");
        let panel = h.ui.rect_of(Panel::Agents.element()).expect("the Agents panel");
        assert!(picker.x1 - picker.x0 >= 160.0, "{width}: the button is {:.0} px wide", picker.x1 - picker.x0);
        assert!(
            picker.x1 <= next.0,
            "{width}: the button ends at {:.0}, under {:?} at {:.0}",
            picker.x1,
            next.1,
            next.0
        );
        assert!(picker.x1 <= (panel.x + panel.w) as f64, "{width}: the button runs out of the panel");
        drop(tree);

        click_a11y(&mut h, Role::Button, &label);
        let tree = h.tree();
        assert!(tree.find(Role::Menu, "Session").is_some(), "{width}: no menu\n{}", tree.dump());
        assert!(tree.find(Role::MenuItem, "New session...").is_some(), "{width}\n{}", tree.dump());
        drop(tree);
        h.key("escape");
        h.assert_a11y_clean();
    }
}

/// The status next to the session button is the whole word, a short one or a dot, never a word cut
/// at the edge of the header ("ru" for "running"). Its label for screen readers is the whole word.
#[test]
fn the_status_in_a_narrow_chat_header_is_shortened_and_never_cut() {
    let mut forms = Vec::new();
    for width in [480.0, 520.0, 560.0, 600.0, 640.0, 680.0, 760.0, 1280.0] {
        let dir = project("status-narrow");
        let mut h = Harness::new(&dir.0, (width, 700.0), false, true);
        h.app.set_agents_connector(Arc::new(LongSession));
        h.key("ctrl-shift-a");
        let label = format!("Session: {LONG_TITLE} (agent/{LONG_NAME}) on laptop2");
        h.until("the session's chat", |h| h.tree().find(Role::Button, &label).is_some());
        h.frames(4);

        let style = h.ui.cx.theme.small_mono();
        let full = h.ui.cx.text.shape("running", &style, None).width as f64;
        let short = h.ui.cx.text.shape("run", &style, None).width as f64;
        let tree = h.tree();
        let status = tree.find(Role::Label, "running").unwrap_or_else(|| panic!("{width}: no status\n{}", tree.dump()));
        let r = status.bounds().expect("the status's bounds");
        let w = r.x1 - r.x0;
        // Layout rounds to whole pixels.
        let shown = [(full, "the word"), (short, "the short word"), (6.0, "the dot")]
            .into_iter()
            .find(|(f, _)| (w - f).abs() <= 1.0)
            .map(|(_, what)| what);
        assert!(
            shown.is_some(),
            "{width}: the status is {w:.1} px wide, not the word ({full:.1}), run ({short:.1}) or the dot"
        );
        let group = h.ui.rect_of(Id::new("agent-chat-header-left")).expect("the header's group");
        assert!(r.x1 <= f64::from(group.x + group.w) + 0.5, "{width}: the status runs past the header's group");
        if width >= 1280.0 {
            assert_eq!(shown, Some("the word"), "{width}: a wide panel has room for the word");
        }
        forms.push((width, shown, h.app.phone_mode()));
    }
    assert!(forms.iter().any(|(_, s, _)| *s != Some("the word")), "no narrow header shortened the status: {forms:?}");
}
