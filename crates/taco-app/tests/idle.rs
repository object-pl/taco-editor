//! What an idle window costs with a long agent chat open: how many frames it builds per second
//! and how long one frame takes. The loop below asks for a frame the way the desktop host does
//! (`needs_frame`, then `next_frame_at`), with the Agents panel showing a session of 200 entries
//! while another session of the group keeps working.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use taco_agents::{ActivityEntry, AgentRequest, AgentResponse, AgentSnapshot, AgentStatus, AgentsConnector, NodeInfo};
use taco_app::{App, HostPaths, WorkspaceSpec, new_app};
use taco_platform::Platform;
use taco_platform::headless::HeadlessPlatform;
use taco_ui::{Keystroke, Role, Ui};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("taco-idle-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn snapshot(name: &str, status: AgentStatus) -> AgentSnapshot {
    AgentSnapshot {
        name: name.into(),
        node: "alpha".into(),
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

/// 200 entries: prompts, tool lines and replies with Markdown and code blocks.
fn long_chat() -> Vec<ActivityEntry> {
    let mut out = Vec::new();
    let mut at = 1_796_000_000;
    while out.len() < 200 {
        let n = out.len();
        let lines = [
            format!("you: Step {n}: check the totals module and explain what changed"),
            format!("tool read: src/totals_{n}.rs"),
            format!("tool done: src/totals_{n}.rs"),
            format!("agent: The **loop** in `sum_{n}` skips the last item; the fix is in [totals](src/totals.rs). {}", "The function walks the slice by index and stops one short, so the total misses the last value and every report built on it is low by that amount. ".repeat(6)),
            "agent: ```rust".to_owned(),
            format!("agent: fn sum_{n}(items: &[u32]) -> u32 {{ items.iter().sum() }}"),
            "agent: ```".to_owned(),
            "agent: - first point of the list with some words in it to wrap the line once or twice".to_owned(),
            "turn ended: EndTurn".to_owned(),
        ];
        for text in lines {
            at += 1;
            out.push(ActivityEntry { at, text });
        }
    }
    out.truncate(200);
    out
}

struct LongChat {
    log: Vec<ActivityEntry>,
}

impl AgentsConnector for LongChat {
    fn nodes(&self) -> Vec<String> {
        vec!["alpha".into()]
    }

    fn call(&self, _node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        Ok(match request {
            AgentRequest::Info => AgentResponse::Info(NodeInfo {
                node: "alpha".into(),
                repos: vec!["demo".into()],
                kinds: vec!["claude".into()],
            }),
            AgentRequest::List => AgentResponse::Agents(vec![
                snapshot("a-long-chat", AgentStatus::Idle),
                snapshot("b-long-test", AgentStatus::Working),
            ]),
            AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
            AgentRequest::ActivityLog { agent, since } if agent == "a-long-chat" => {
                let skip = (*since as usize).min(self.log.len());
                AgentResponse::ActivityLog { entries: self.log[skip..].to_vec(), next: self.log.len() as u64 }
            }
            AgentRequest::ActivityLog { since, .. } => AgentResponse::ActivityLog { entries: Vec::new(), next: *since },
            _ => AgentResponse::Done,
        })
    }

    fn place(&self, _repo: &str) -> Result<String, String> {
        Ok("alpha".into())
    }
}

struct Window {
    ui: Ui,
    app: App,
    platform: Box<dyn Platform>,
    start: Instant,
    _dirs: (TempDir, TempDir),
}

#[derive(Debug, Default)]
struct Spent {
    frames: u32,
    building: Duration,
    accessibility: Duration,
    wall: Duration,
}

impl Spent {
    fn per_second(&self) -> f64 {
        f64::from(self.frames) / self.wall.as_secs_f64()
    }

    fn busy(&self) -> f64 {
        (self.building + self.accessibility).as_secs_f64() / self.wall.as_secs_f64()
    }
}

impl Window {
    fn new() -> Window {
        Window::with(Arc::new(LongChat { log: long_chat() }), true)
    }

    fn with(connector: Arc<dyn AgentsConnector>, open_agents: bool) -> Window {
        let project = TempDir::new("project");
        std::fs::write(project.0.join("README.md"), "# Demo\n").unwrap();
        let config = TempDir::new("config");
        std::fs::write(config.0.join("machine.toml"), "auto_save = false\n[lsp]\nrust = \"off\"\n").unwrap();
        let host = HostPaths { group: None, machine: Some(config.0.join("machine.toml")), identity: None };
        let (mut ui, mut app) = new_app(false, vec![WorkspaceSpec::local(&project.0).unwrap()], host);
        ui.set_viewport(1280.0, 800.0, 1.0);
        app.set_agents_connector(connector);
        let mut w = Window {
            ui,
            app,
            platform: Box::new(HeadlessPlatform::default()),
            start: Instant::now(),
            _dirs: (project, config),
        };
        w.frame();
        if open_agents {
            w.ui.key_down(&Keystroke::parse("ctrl-shift-a").unwrap(), None);
        }
        w
    }

    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    /// One frame as the desktop host draws it: services, build, layout, paint, accessibility.
    fn frame(&mut self) -> (Duration, Duration) {
        let now = self.now();
        self.ui.set_time(now);
        let t = Instant::now();
        self.app.service(&mut self.ui.cx, &mut *self.platform);
        let app = &mut self.app;
        self.ui.frame(now, &mut |cx| app.view(cx));
        let building = t.elapsed();
        let t = Instant::now();
        let _ = self.ui.accessibility_update();
        (building, t.elapsed())
    }

    /// Runs the window for `secs` of wall time, drawing only when the UI asks.
    fn idle(&mut self, secs: f64) -> Spent {
        let mut spent = Spent::default();
        let started = Instant::now();
        while started.elapsed().as_secs_f64() < secs {
            let now = self.now();
            self.ui.set_time(now);
            if self.ui.needs_frame() || self.ui.next_frame_at().is_some_and(|t| t <= now) {
                let (b, a) = self.frame();
                spent.frames += 1;
                spent.building += b;
                spent.accessibility += a;
                continue;
            }
            let wait = self.ui.next_frame_at().map_or(0.05, |t| (t - now).clamp(0.001, 0.05));
            std::thread::sleep(Duration::from_secs_f64(wait));
        }
        spent.wall = started.elapsed();
        spent
    }

    fn chat_loaded(&self) -> bool {
        self.ui
            .accessibility()
            .find(Role::Group, "Chat with a-long-chat")
            .and_then(|n| n.value().map(str::to_owned))
            .is_some_and(|v| v.contains("Step 198") || v.contains("first point"))
    }
}

fn report(what: &str, spent: &Spent) {
    eprintln!(
        "{what}: {} frames in {:.1} s ({:.1}/s), build+paint {:.1} ms/frame, accessibility {:.1} ms/frame, UI thread busy {:.0}%",
        spent.frames,
        spent.wall.as_secs_f64(),
        spent.per_second(),
        spent.building.as_secs_f64() * 1000.0 / f64::from(spent.frames.max(1)),
        spent.accessibility.as_secs_f64() * 1000.0 / f64::from(spent.frames.max(1)),
        spent.busy() * 100.0
    );
}

fn loaded_window() -> Window {
    let mut w = Window::new();
    let t = Instant::now();
    while !w.chat_loaded() {
        assert!(t.elapsed() < Duration::from_secs(20), "the chat did not load");
        w.idle(0.1);
    }
    w
}

/// Before the fix an open terminal asked for a frame every 30 ms and every frame rebuilt the
/// whole chat: 24 frames a second and a UI thread busy all the time in a debug build.
#[test]
fn an_idle_window_with_a_long_chat_and_a_quiet_terminal_draws_a_few_frames_a_second() {
    let mut w = loaded_window();
    w.ui.key_down(&Keystroke::parse("ctrl-j").unwrap(), None);
    w.idle(1.5);
    let terminal = w.ui.accessibility().find(Role::Button, "Terminal").and_then(|n| n.toggled());
    assert_eq!(terminal, Some(taco_ui::Toggled::True), "the terminal is open");
    let spent = w.idle(3.0);
    report("idle with a terminal", &spent);
    assert!(spent.per_second() < 6.0, "{spent:?}");
}

#[test]
fn an_idle_window_with_a_long_chat_draws_a_few_frames_a_second() {
    let mut w = loaded_window();
    w.idle(1.0);
    let spent = w.idle(3.0);
    report("idle", &spent);
    // The file watcher, the themes folder and the agents poll share one look a second.
    assert!(spent.per_second() < 2.0, "{spent:?}");
}

#[test]
#[ignore = "a measurement; run with --ignored --nocapture"]
fn measure_an_idle_window_with_a_long_agent_chat() {
    let mut w = loaded_window();
    w.idle(1.0);
    let terminal = std::env::var("TACO_IDLE_TERMINAL").is_ok();
    if terminal {
        w.ui.key_down(&Keystroke::parse("ctrl-j").unwrap(), None);
        w.idle(0.5);
        eprintln!(
            "terminal open: {}",
            w.ui.accessibility().find(Role::Button, "Terminal").and_then(|n| n.toggled())
                == Some(taco_ui::Toggled::True)
        );
        // Quiet for longer than the busy spell after the last output.
        w.idle(1.5);
    }
    if std::env::var("TACO_IDLE_HIDE_CHAT").is_ok() {
        w.ui.key_down(&Keystroke::parse("ctrl-shift-a").unwrap(), None);
        w.idle(0.5);
        eprintln!("chat hidden: {}", w.ui.accessibility().find(Role::Group, "Chat with a-long-chat").is_none());
    }
    let focus = std::env::var("TACO_IDLE_FOCUS_PROMPT").is_ok();
    if focus {
        w.ui.set_focus(Some(taco_ui::Id::new("agent-prompt")));
        w.idle(0.5);
    }
    let spent = w.idle(5.0);
    eprintln!("prompt focused: {focus}, terminal: {terminal}");
    report("idle 5 s", &spent);
}

/// A node with two idle sessions that counts how often it is asked for the list.
#[derive(Default)]
struct QuietNode {
    lists: std::sync::atomic::AtomicUsize,
}

impl AgentsConnector for QuietNode {
    fn nodes(&self) -> Vec<String> {
        vec!["alpha".into()]
    }

    fn call(&self, _node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        Ok(match request {
            AgentRequest::Info => AgentResponse::Info(NodeInfo {
                node: "alpha".into(),
                repos: vec!["demo".into()],
                kinds: vec!["claude".into()],
            }),
            AgentRequest::List => {
                self.lists.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                AgentResponse::Agents(vec![snapshot("one", AgentStatus::Idle), snapshot("two", AgentStatus::Stopped)])
            }
            AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
            AgentRequest::ActivityLog { since, .. } => AgentResponse::ActivityLog { entries: Vec::new(), next: *since },
            AgentRequest::PresentSync { version, since, .. } => {
                AgentResponse::PresentSync { version: *version, commands: Vec::new(), next: *since }
            }
            _ => AgentResponse::Done,
        })
    }

    fn place(&self, _repo: &str) -> Result<String, String> {
        Ok("alpha".into())
    }
}

/// With the Agents panel closed and no session at work the nodes are asked every two seconds,
/// not every second: each poll is a frame here and a `List` (a `git status` per session) there.
/// Opening the panel asks at once and goes back to once a second.
#[test]
fn a_closed_agents_panel_with_quiet_sessions_polls_every_two_seconds() {
    let node = Arc::new(QuietNode::default());
    let mut w = Window::with(node.clone(), false);
    w.idle(1.0);
    let lists = || node.lists.load(std::sync::atomic::Ordering::Relaxed);
    let before = lists();
    let spent = w.idle(6.0);
    let closed = lists() - before;
    report("agents panel closed", &spent);
    assert!((2..=4).contains(&closed), "{closed} lists in 6 s with the panel closed");

    w.ui.key_down(&Keystroke::parse("ctrl-shift-a").unwrap(), None);
    let before = lists();
    w.idle(0.3);
    assert!(lists() > before, "opening the panel asks the node at once");
    let before = lists();
    w.idle(4.0);
    let open = lists() - before;
    assert!(open >= 3, "{open} lists in 4 s with the panel open");
}
