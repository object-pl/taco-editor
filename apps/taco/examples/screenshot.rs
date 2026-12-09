//! Renders the editor offscreen to a PNG:
//!
//! `cargo run -p taco-editor --example screenshot -- out.png folder [width height scale] [flags]`
//!
//! Flags: `theme=<id>` (one of the eight themes), `open=src/main.rs` (repeatable), `palette`, `files=query`, `search=text`, `menu=File`,
//! `panel=<id>` (repeatable on desktop, or the shown panel on a phone window narrower than 600 px such as `412 915 2.625 touch`; `menu=Menu` and `menu=Panels` open its two lists),
//! `dialog=pair|join|rename|leave`, `junit=path`, `git`, `demo` (fake group and agents data),
//! `present=highlights|marks|diff|diff-long|ui-approval|ui-actions|web-ask|web-panel` (with `demo`: queues fake agent presentation commands),
//! `submenu=<label>` (with `menu=`: opens a submenu item by its accessibility label),
//! `agent=<index|new|new-picker>` (select an agent chat, open the new-session form, or open its picker),
//! `terminal=command`, `problems`, `hc`, `touch`, `fold`, `type=text`, `nosidebar`, `frameless` (the
//! window without a system title bar, as on Windows), `maximized` (with `frameless`),
//! `corner=8` (with `frameless`: the radius of the rounded window corners, logical px),
//! `hover=View` (the pointer over a menu title after `menu=` opened another menu), `focus=File` (the focus on a menu title,
//! so its outline shows), `update` or `update=<version>` (shows the update notice under the top bar),
//! `add-folder=<path>` (repeatable: adds another root folder to the workspace),
//! `explorer-menu=<header|node_id>` (opens the Explorer header "..." menu or a row's context menu),
//! `file-dialog=new-file|delete|delete-permanent` (opens the New file or Delete confirmation dialog).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use taco_agents::{
    AgentRequest, AgentResponse, AgentSnapshot, AgentStatus, AgentsConnector, ElementKind, FileEditSpec,
    HighlightStyle, MarkTarget, NodeInfo, PRESENT_PROTOCOL_VERSION, PendingView, PresentCommand, PresentEnvelope,
    TextRange, Tokens, Tone, UiAction,
};
use taco_app::{
    AgentPicker, AgentsMsg, FileMsg, HostPaths, MenuKind, Msg, PaletteMode, Panel, TaskMsg, UiControlMsg, WebMsg,
    WorkspaceSpec, ids, new_app,
};
use taco_node::group::{AcceptView, DeviceView, GroupConnector, GroupView, RunningView};
use taco_platform::{
    Clipboard, FileWatcher, Insets, Platform, PlatformError, Pty, PtySpec, WebViewCommand, WebViewEvent, WebViewSync,
};
use taco_render::Renderer;
use taco_ui::{Button, Id, Keystroke, Modifiers, Role, TextInput, WindowChrome};

/// Wraps `DesktopPlatform` for offscreen screenshots so `Panel::Web` renders its `ask` card and
/// placeholder card even on Linux builds without LGPL WebKitGTK.
struct ShotPlatform {
    inner: taco_platform_desktop::DesktopPlatform,
    webview: bool,
    trash: bool,
}

impl Platform for ShotPlatform {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn clipboard(&mut self) -> &mut dyn Clipboard {
        self.inner.clipboard()
    }
    fn file_watcher(&mut self) -> Result<Box<dyn FileWatcher>, PlatformError> {
        self.inner.file_watcher()
    }
    fn can_pick_folder(&self) -> bool {
        true
    }
    fn has_trash(&self) -> bool {
        self.trash
    }
    fn has_pty(&self) -> bool {
        self.inner.has_pty()
    }
    fn spawn_pty(&mut self, spec: &PtySpec) -> Result<Box<dyn Pty>, PlatformError> {
        self.inner.spawn_pty(spec)
    }
    fn insets(&mut self, scale: f32) -> Insets {
        self.inner.insets(scale)
    }
    fn has_webview(&self) -> bool {
        self.webview || self.inner.has_webview()
    }
    fn webview_sync(&mut self, _state: WebViewSync) {}
    fn webview_command(&mut self, _cmd: WebViewCommand) -> Result<(), PlatformError> {
        Ok(())
    }
    fn webview_poll(&mut self) -> Vec<WebViewEvent> {
        Vec::new()
    }
    fn open_external_url(&mut self, _url: &str) -> Result<(), PlatformError> {
        Ok(())
    }
}
use taco_update::{Channel, CheckResult, Current, Download, Update, UpdateSource, Version};

struct ShotUpdate(String);

impl UpdateSource for ShotUpdate {
    fn current(&self) -> Option<Current> {
        Some(Current::new(Version::parse("0.1.0").expect("version")))
    }

    fn check(&self) -> Receiver<CheckResult> {
        let (tx, rx) = channel();
        let version = Version::parse(&self.0).expect("a release version");
        let _ = tx.send(Ok(Some(Update {
            version,
            channel: Channel::Preview,
            notes: "https://example.test/notes".into(),
            url: "https://example.test/taco".into(),
            sha256: "0".repeat(64),
            size: 1000,
        })));
        rx
    }

    fn download(&self, _: &Update) -> Download {
        let (_tx, rx) = channel();
        Download::new(rx, Arc::new(AtomicBool::new(false)))
    }
}

struct DemoGroup;

impl GroupConnector for DemoGroup {
    fn view(&self) -> GroupView {
        let accepts = |refused: &[&str]| {
            ["build", "test", "format", "agent", "lsp", "shell"]
                .into_iter()
                .map(|k| AcceptView { kind: k.into(), accepted: !refused.contains(&k), except: Vec::new() })
                .collect()
        };
        let mut alpha = DeviceView::named("alpha");
        alpha.id = "aaaa1111".into();
        alpha.this = true;
        alpha.online = true;
        alpha.form_factor = Some("laptop".into());
        alpha.accepts = accepts(&["agent"]);
        alpha.os = Some("linux".into());
        alpha.arch = Some("x86_64".into());
        alpha.cores = Some(8);
        alpha.memory_mb = Some(16 * 1024);
        alpha.power = Some("battery".into());
        alpha.warm_projects = vec!["demo".into()];
        alpha.language_servers = vec!["rust-analyzer for demo".into()];

        let mut beta = DeviceView::named("beta");
        beta.id = "bbbb2222".into();
        beta.online = true;
        beta.last_seen_secs = Some(0);
        beta.form_factor = Some("desktop".into());
        beta.accepts = accepts(&[]);
        beta.os = Some("linux".into());
        beta.arch = Some("x86_64".into());
        beta.cores = Some(32);
        beta.memory_mb = Some(64 * 1024);
        beta.power = Some("mains".into());
        beta.running_count = 1;
        beta.running =
            vec![RunningView { kind: "test".into(), project: "demo".into(), command: "cargo test".into(), seconds: 4 }];

        let mut slate = DeviceView::named("slate");
        slate.id = "cccc3333".into();
        slate.online = true;
        slate.idle = true;
        slate.last_seen_secs = Some(420);
        slate.form_factor = Some("tablet".into());
        slate.accepts = accepts(&["build", "test", "agent", "lsp", "shell"]);
        slate.cores = Some(8);
        slate.memory_mb = Some(8 * 1024);

        let mut vault = DeviceView::named("vault");
        vault.id = "dddd4444".into();
        vault.online = false;
        vault.last_seen_secs = Some(7200);
        vault.form_factor = Some("server".into());
        vault.accepts = accepts(&["shell"]);
        vault.cores = Some(16);
        vault.memory_mb = Some(32 * 1024);

        GroupView { group: "0123abcd".into(), devices: vec![alpha, beta, slate, vault], notes: Vec::new() }
    }
}

struct DemoAgents {
    present: Option<String>,
}

fn demo_present_envelopes(mode: &str) -> Vec<PresentEnvelope> {
    let env = |seq: u64, command: PresentCommand| PresentEnvelope { seq, agent: "fix-totals".into(), command };
    match mode {
        "highlights" => vec![
            env(
                1,
                PresentCommand::Highlight {
                    id: "hl-1".into(),
                    path: "src/main.rs".into(),
                    ranges: vec![TextRange::lines(6, 9)],
                    style: HighlightStyle::Background,
                    tone: Tone::Cue,
                    label: Some("accumulator loop".into()),
                },
            ),
            env(
                2,
                PresentCommand::Highlight {
                    id: "hl-2".into(),
                    path: "src/main.rs".into(),
                    ranges: vec![TextRange { start_line: 8, end_line: 8, start_column: Some(5), end_column: Some(22) }],
                    style: HighlightStyle::Underline,
                    tone: Tone::Warning,
                    label: Some("off-by-one bound".into()),
                },
            ),
            env(
                3,
                PresentCommand::Highlight {
                    id: "hl-3".into(),
                    path: "src/main.rs".into(),
                    ranges: vec![TextRange::lines(11, 11)],
                    style: HighlightStyle::Box,
                    tone: Tone::Note,
                    label: Some("returned total".into()),
                },
            ),
        ],
        "marks" => vec![
            env(
                1,
                PresentCommand::Mark {
                    id: "mk-1".into(),
                    target: MarkTarget::Range { path: "src/main.rs".into(), range: TextRange::lines(7, 10) },
                    tone: Tone::Warning,
                    label: Some("inclusive bound needed".into()),
                },
            ),
            env(
                2,
                PresentCommand::Mark {
                    id: "mk-2".into(),
                    target: MarkTarget::Element { kind: Some(ElementKind::Panel), name: "Explorer".into() },
                    tone: Tone::Cue,
                    label: Some("inspect tests/totals.rs".into()),
                },
            ),
            env(
                3,
                PresentCommand::Mark {
                    id: "mk-3".into(),
                    target: MarkTarget::Element { kind: Some(ElementKind::Panel), name: "Terminal".into() },
                    tone: Tone::Note,
                    label: Some("test runner output".into()),
                },
            ),
        ],
        "diff" => vec![env(
            1,
            PresentCommand::ShowDiff {
                id: "df-1".into(),
                path: "src/main.rs".into(),
                title: "src/main.rs (HEAD -> agent/fix-totals)".into(),
                old_text: Some(
                    concat!(
                        "/// Returns the sum of line totals from 1 through `limit`.\n",
                        "pub fn line_total(limit: u64) -> u64 {\n",
                        "    let mut total = 0;\n",
                        "    for n in 1..limit {\n",
                        "        total += n;\n",
                        "    }\n",
                        "    total\n",
                        "}\n",
                    )
                    .into(),
                ),
                new_text: Some(
                    concat!(
                        "/// Returns the sum of line totals from 1 through `limit` (inclusive).\n",
                        "pub fn line_total(limit: u64) -> u64 {\n",
                        "    let mut total = 0;\n",
                        "    for n in 1..=limit {\n",
                        "        total += n;\n",
                        "    }\n",
                        "    total\n",
                        "}\n",
                    )
                    .into(),
                ),
            },
        )],
        "diff-long" => vec![env(
            1,
            PresentCommand::ShowDiff {
                id: "df-long".into(),
                path: "docs/roadmap.md".into(),
                title: "docs/roadmap.md (long table row)".into(),
                old_text: Some(
                    concat!(
                        "# Release checklist\n\n",
                        "| ID | Feature | Scope and acceptance notes | Owner | Status |\n",
                        "| --- | --- | --- | --- | --- |\n",
                        "| UI-01 | Agent UI control | Generic MCP tools for UI state, palette commands, settings schema validation, and undoable editor file edits without pixel guessing | desktop-team | draft |\n",
                        "| UI-02 | Diff long lines | Wrap long lines with word-level inline highlights and changed-fragment previews in the Changes sidebar | ui-team | review |\n",
                    )
                    .into(),
                ),
                new_text: Some(
                    concat!(
                        "# Release checklist\n\n",
                        "| ID | Feature | Scope and acceptance notes | Owner | Status |\n",
                        "| --- | --- | --- | --- | --- |\n",
                        "| UI-01 | Agent UI control | Generic MCP tools for UI state, palette commands, settings schema validation, and undoable editor file edits without pixel guessing | desktop-team | published |\n",
                        "| UI-02 | Diff long lines | Wrap long lines with word-level inline highlights and changed-fragment previews in the Changes sidebar | ui-team | shipped |\n",
                    )
                    .into(),
                ),
            },
        )],
        "ui-approval" => vec![env(
            1,
            PresentCommand::UiAction {
                id: "u-1".into(),
                action: UiAction::RunCommand {
                    id: "panel.hide".into(),
                    args_json: Some(r#"{"panel":"terminal"}"#.into()),
                },
            },
        )],
        "ui-actions" => vec![
            env(
                1,
                PresentCommand::UiAction {
                    id: "u-1".into(),
                    action: UiAction::RunCommand {
                        id: "panel.hide".into(),
                        args_json: Some(r#"{"panel":"terminal"}"#.into()),
                    },
                },
            ),
            env(
                2,
                PresentCommand::UiAction {
                    id: "u-2".into(),
                    action: UiAction::EditFile {
                        path: "README.md".into(),
                        edits: vec![FileEditSpec {
                            range: None,
                            old_text: Some("# ".into()),
                            new_text: "# Taco ".into(),
                        }],
                    },
                },
            ),
            env(
                3,
                PresentCommand::UiAction {
                    id: "u-3".into(),
                    action: UiAction::RunCommand { id: "tab.pin".into(), args_json: None },
                },
            ),
        ],
        "web-ask" | "web-panel" => vec![env(
            1,
            PresentCommand::ProposeUrl {
                id: "p-1".into(),
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
                title: Some("Webview isolation & compositing walkthrough".into()),
                reason: Some("Explains child-window z-order, ephemeral profiles, and overlay pausing.".into()),
            },
        )],
        _ => Vec::new(),
    }
}

impl AgentsConnector for DemoAgents {
    fn nodes(&self) -> Vec<String> {
        vec!["beta".into(), "alpha".into()]
    }

    fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        Ok(match request {
            AgentRequest::Info => AgentResponse::Info(NodeInfo {
                node: node.to_owned(),
                repos: vec!["demo".into()],
                kinds: vec!["claude".into(), "codex".into()],
            }),
            AgentRequest::List if node == "beta" => AgentResponse::Agents(vec![
                AgentSnapshot {
                    name: "fix-totals".into(),
                    node: "beta".into(),
                    repo: "demo".into(),
                    branch: "agent/fix-totals".into(),
                    status: AgentStatus::WaitingForApproval,
                    task: Some("Fix off-by-one in line totals and add regression test".into()),
                    changed_files: vec!["src/main.rs".into(), "tests/totals.rs".into()],
                    tokens: Some(Tokens { spent: 14_200, context_used: Some(18_400), context_size: Some(128_000) }),
                    cost: None,
                    pending_approvals: 1,
                    version: 3,
                },
                AgentSnapshot {
                    name: "bench-parser".into(),
                    node: "beta".into(),
                    repo: "demo".into(),
                    branch: "agent/bench-parser".into(),
                    status: AgentStatus::Working,
                    task: Some("Profile tokeniser allocations on large files".into()),
                    changed_files: Vec::new(),
                    tokens: Some(Tokens { spent: 3_100, context_used: None, context_size: None }),
                    cost: None,
                    pending_approvals: 0,
                    version: 1,
                },
            ]),
            AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                name: "write-docs".into(),
                node: "alpha".into(),
                repo: "demo".into(),
                branch: "agent/write-docs".into(),
                status: AgentStatus::Idle,
                task: Some("Document public formatting helpers in src/util".into()),
                changed_files: vec!["src/util/mod.rs".into()],
                tokens: Some(Tokens { spent: 6_800, context_used: None, context_size: None }),
                cost: None,
                pending_approvals: 0,
                version: 2,
            }]),
            AgentRequest::Approvals if node == "beta" => {
                if matches!(self.present.as_deref(), Some("ui-approval" | "ui-actions")) {
                    AgentResponse::Approvals(Vec::new())
                } else {
                    AgentResponse::Approvals(vec![PendingView {
                        id: 1,
                        nonce: 1,
                        agent: "fix-totals".into(),
                        title: "cargo test -p demo".into(),
                        kind: "execute".into(),
                        paths: vec!["tests/totals.rs".into()],
                        outside_worktree: false,
                        options: Vec::new(),
                        edits: Vec::new(),
                        since: 12,
                    }])
                }
            }
            AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
            AgentRequest::Activity { agent, since } if agent == "fix-totals" => AgentResponse::Activity {
                lines: if *since >= 5 {
                    Vec::new()
                } else {
                    vec![
                        "you: Fix off-by-one in line totals and add regression test".into(),
                        "Read src/main.rs (lines 1..42)".into(),
                        "Edit src/main.rs (+4 -2)".into(),
                        "Edit tests/totals.rs (+12 -0)".into(),
                        "Fixed the loop bound in line_total() and added a regression test. Ready to run the test suite.".into(),
                    ]
                },
                next: 5,
            },
            AgentRequest::Activity { since, .. } => AgentResponse::Activity {
                lines: if *since >= 2 {
                    Vec::new()
                } else {
                    vec![
                        "Read src/util/mod.rs".into(),
                        "Added module and function docstrings in src/util/mod.rs".into(),
                    ]
                },
                next: 2,
            },
            AgentRequest::PresentSync { agent, since, .. } if node == "beta" && agent == "fix-totals" => {
                let commands = if *since == 0 {
                    self.present.as_deref().map(demo_present_envelopes).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let next = commands.last().map_or(*since, |e| e.seq);
                AgentResponse::PresentSync { version: PRESENT_PROTOCOL_VERSION, commands, next }
            }
            AgentRequest::PresentSync { since, .. } => {
                AgentResponse::PresentSync { version: PRESENT_PROTOCOL_VERSION, commands: Vec::new(), next: *since }
            }
            _ => AgentResponse::Done,
        })
    }

    fn place(&self, _repo: &str) -> Result<String, String> {
        Ok("beta".into())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = args.first().cloned().unwrap_or_else(|| "taco.png".into());
    let folder = args.get(1).cloned().unwrap_or_else(|| ".".into());
    let num = |i: usize, d: f32| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
    let (w, h, scale) = (num(2, 1280.0), num(3, 800.0), num(4, 1.0));
    let flag = |f: &str| args.iter().any(|a| a == f);
    let values = |key: &str| -> Vec<String> {
        args.iter().filter_map(|a| a.strip_prefix(&format!("{key}=")).map(str::to_owned)).collect()
    };

    let config = std::env::temp_dir().join(format!("taco-shot-config-{}", std::process::id()));
    std::fs::create_dir_all(&config).expect("a config folder");
    let mut machine_toml = String::from("auto_save = false\n");
    if let Some(theme) = values("theme").first() {
        machine_toml.push_str(&format!("theme = \"{theme}\"\n"));
    }
    machine_toml.push_str("[lsp]\nrust = \"off\"\n");
    std::fs::write(config.join("machine.toml"), machine_toml).expect("machine.toml");
    let host = HostPaths {
        group: Some(config.join("group.toml")),
        machine: Some(config.join("machine.toml")),
        identity: Some(config.join("identity")),
    };
    let spec = WorkspaceSpec::local(&folder).expect("a folder");
    let (mut ui, mut app) = new_app(flag("touch"), vec![spec], host);
    if let Some(version) =
        values("update").first().cloned().or_else(|| flag("update").then(|| "0.1.1-preview.20261206.46".into()))
    {
        app.set_update_source(Arc::new(ShotUpdate(version)));
    }
    let present = values("present").first().cloned();
    if flag("demo") {
        app.set_group_connector(Arc::new(DemoGroup));
        app.set_agents_connector(Arc::new(DemoAgents { present: present.clone() }));
    }
    let file_dialog = values("file-dialog").first().cloned();
    let mut platform = ShotPlatform {
        inner: taco_platform_desktop::DesktopPlatform::new(),
        webview: matches!(present.as_deref(), Some("web-ask" | "web-panel")),
        trash: file_dialog.as_deref() != Some("delete-permanent"),
    };
    ui.set_viewport(w, h, scale);
    let mut now = 0.0;
    macro_rules! frames {
        ($n:expr) => {
            for _ in 0..$n {
                now += 0.25;
                ui.set_time(now);
                app.service(&mut ui.cx, &mut platform);
                ui.frame(now, &mut |cx| app.view(cx));
            }
        };
    }
    if flag("frameless") || flag("maximized") {
        let corner_radius = values("corner").first().and_then(|v| v.parse().ok()).unwrap_or(0.0);
        ui.cx.set_chrome(WindowChrome { client_decorations: true, maximized: flag("maximized"), corner_radius });
        frames!(3);
    }
    frames!(4);
    if flag("demo") {
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(25));
            frames!(1);
        }
    }
    if flag("hc") {
        app.run_command(&mut ui.cx, "theme.toggle_contrast");
        frames!(3);
    }
    if flag("nosidebar") {
        app.run_command(&mut ui.cx, "view.sidebar");
    }
    for extra in values("add-folder") {
        app.handle(&mut ui.cx, Msg::AddFolder(std::path::PathBuf::from(extra)));
        frames!(4);
    }
    for path in values("open") {
        app.handle(&mut ui.cx, Msg::Open(path));
        frames!(4);
    }
    if flag("fold") {
        app.run_command(&mut ui.cx, "editor.fold");
        frames!(3);
    }
    if let Some(t) = values("type").first() {
        ui.text_input(&TextInput::Insert(t.clone()));
        frames!(3);
    }
    if let Some(q) = values("search").first() {
        app.run_command(&mut ui.cx, "search.open");
        frames!(3);
        let r = ui.rect_of(ids::search_input()).expect("the search field");
        ui.pointer_down(r.x + 10.0, r.y + 10.0, Button::Primary, Modifiers::NONE, false);
        ui.pointer_up(r.x + 10.0, r.y + 10.0, Button::Primary, Modifiers::NONE, false);
        frames!(2);
        ui.text_input(&TextInput::Insert(q.clone()));
        frames!(2);
        ui.key_down(&Keystroke::new("enter", Modifiers::NONE), None);
        frames!(4);
    }
    if flag("problems") {
        app.handle(&mut ui.cx, Msg::TogglePanel(Panel::Problems));
        frames!(3);
    }
    for id in values("panel") {
        if app.phone_mode() {
            app.handle(&mut ui.cx, Msg::PhonePanel(id.clone()));
            frames!(4);
            if id == "terminal" {
                std::thread::sleep(Duration::from_millis(600));
                frames!(4);
            }
        } else if let Some(p) = Panel::from_id(&id) {
            app.handle(&mut ui.cx, Msg::TogglePanel(p));
            frames!(4);
        }
        if flag("demo") {
            for _ in 0..8 {
                std::thread::sleep(Duration::from_millis(25));
                frames!(1);
            }
        }
    }
    if let Some(a) = values("agent").first() {
        match a.as_str() {
            "new" | "new-picker" => {
                app.handle(&mut ui.cx, Msg::Agents(AgentsMsg::ToggleCreate));
                frames!(4);
                if a == "new-picker" {
                    let anchor = ui.rect_of(Id::new("agent-kind")).unwrap_or_default();
                    app.handle(&mut ui.cx, Msg::Agents(AgentsMsg::OpenPicker(AgentPicker::Kind, anchor)));
                    frames!(4);
                }
            }
            other => {
                if let Ok(idx) = other.parse::<usize>() {
                    app.handle(&mut ui.cx, Msg::Agents(AgentsMsg::Select(idx)));
                    for _ in 0..8 {
                        std::thread::sleep(Duration::from_millis(25));
                        frames!(1);
                    }
                }
            }
        }
    }
    if flag("git") {
        app.run_command(&mut ui.cx, "git.changes");
        frames!(4);
    }
    if let Some(junit) = values("junit").first() {
        app.handle(&mut ui.cx, Msg::Tasks(TaskMsg::TestsRefresh));
        frames!(4);
        ui.set_focus(Some(Id::new("tests-junit")));
        frames!(2);
        ui.text_input(&TextInput::Insert(junit.clone()));
        frames!(2);
        app.handle(&mut ui.cx, Msg::Tasks(TaskMsg::TestsImport));
        frames!(4);
        app.handle(&mut ui.cx, Msg::Tasks(TaskMsg::TestsOpen("t:1".into())));
        frames!(3);
        if app.phone_mode() {
            app.handle(&mut ui.cx, Msg::PhonePanel("tests".into()));
            frames!(3);
        }
    }
    if let Some(cmd) = values("terminal").first() {
        app.handle(&mut ui.cx, Msg::TogglePanel(Panel::Terminal));
        frames!(3);
        std::thread::sleep(Duration::from_millis(800));
        frames!(2);
        ui.text_input(&TextInput::Insert(cmd.clone()));
        ui.key_down(&Keystroke::new("enter", Modifiers::NONE), None);
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(100));
            frames!(1);
        }
    }
    if let Some(q) = values("files").first() {
        app.handle(&mut ui.cx, Msg::PaletteOpen(PaletteMode::Files));
        frames!(3);
        ui.text_input(&TextInput::Insert(q.clone()));
        frames!(3);
    } else if flag("palette") {
        app.handle(&mut ui.cx, Msg::PaletteOpen(PaletteMode::Commands));
        frames!(3);
        ui.text_input(&TextInput::Insert("view".into()));
        frames!(3);
    }
    if let Some(d) = values("dialog").first() {
        let cmd = match d.as_str() {
            "join" => "device.join",
            "rename" => "device.rename",
            "leave" => "device.leave",
            _ => "device.pair",
        };
        app.run_command(&mut ui.cx, cmd);
        frames!(4);
    }
    if let Some(em) = values("explorer-menu").first() {
        if em == "header" {
            let anchor = ui.rect_of(ids::explorer_actions()).unwrap_or_default();
            app.handle(&mut ui.cx, Msg::Files(FileMsg::ShowHeaderMenu(anchor)));
        } else {
            let anchor = ui.rect_of(ids::tree().with(em)).unwrap_or_default();
            app.handle(
                &mut ui.cx,
                Msg::Files(FileMsg::ShowNodeMenu(
                    em.clone(),
                    taco_render::Rect::new(anchor.x + 24.0, anchor.bottom(), 1.0, 1.0),
                )),
            );
        }
        frames!(4);
    }
    if let Some(fd) = &file_dialog {
        match fd.as_str() {
            "new-file" => {
                app.run_command(&mut ui.cx, "file.new");
                frames!(4);
                ui.text_input(&TextInput::Insert("notes.md".into()));
                frames!(3);
            }
            "delete" | "delete-permanent" => {
                let target = values("delete-target").first().cloned().unwrap_or_else(|| "README.md".into());
                app.handle(&mut ui.cx, Msg::Files(FileMsg::OpenDelete(target)));
                frames!(4);
            }
            _ => {}
        }
    }
    if let Some(m) = values("menu").first() {
        let kind = match m.as_str() {
            "View" => MenuKind::View,
            "Go" => MenuKind::Go,
            "Settings" => MenuKind::Settings,
            "Menu" => MenuKind::Menu,
            "Panels" => MenuKind::Panels,
            _ => MenuKind::File,
        };
        // On the phone layout the burger and the panel button stand for the titles.
        let button = match kind {
            MenuKind::Menu => ids::phone_menu_button(),
            MenuKind::Panels => ids::phone_panel_button(),
            _ if app.phone_mode() => ids::phone_menu_button(),
            _ => ids::menu_button(kind.name()),
        };
        let anchor = ui.rect_of(button).expect("the menu button");
        app.handle(&mut ui.cx, Msg::ShowMenu(kind, anchor));
        frames!(4);
        if let Some(sub) = values("submenu").first() {
            let tree = ui.accessibility();
            if let Some(item) = tree.find(Role::MenuItem, sub)
                && let Some(bounds) = item.bounds()
            {
                let inv = 1.0 / f64::from(scale);
                let (cx, cy) =
                    (((bounds.x0 + bounds.x1) * 0.5 * inv) as f32, ((bounds.y0 + bounds.y1) * 0.5 * inv) as f32);
                ui.pointer_down(cx, cy, Button::Primary, Modifiers::NONE, false);
                ui.pointer_up(cx, cy, Button::Primary, Modifiers::NONE, false);
                frames!(4);
            }
        }
    }
    if let Some(m) = values("hover").first() {
        let r = ui.rect_of(ids::menu_button(m)).expect("the menu button");
        ui.pointer_move(r.x + r.w / 2.0, r.y + r.h / 2.0, Modifiers::NONE, false);
        frames!(4);
    }
    if let Some(m) = values("focus").first() {
        ui.set_focus(Some(ids::menu_button(m)));
        frames!(3);
    }
    if present.is_some() {
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(25));
            frames!(1);
        }
        if present.as_deref() == Some("ui-actions") {
            for uid in ["u-1", "u-2", "u-3"] {
                app.handle(
                    &mut ui.cx,
                    Msg::UiControl(UiControlMsg::AllowOnce {
                        node: "beta".into(),
                        agent: "fix-totals".into(),
                        id: uid.into(),
                    }),
                );
                frames!(3);
            }
            if app.phone_mode() {
                app.handle(&mut ui.cx, Msg::PhonePanel(Panel::Agents.id().to_owned()));
            }
            frames!(4);
        }
        if present.as_deref() == Some("diff-long") && app.phone_mode() {
            app.handle(&mut ui.cx, Msg::PhonePanel(Panel::Editor.id().to_owned()));
            frames!(4);
        }
        if present.as_deref() == Some("web-panel") {
            app.handle(
                &mut ui.cx,
                Msg::Web(WebMsg::OpenProposal { node: "beta".into(), agent: "fix-totals".into(), id: "p-1".into() }),
            );
            frames!(4);
            let scale = ui.cx.scale;
            app.sync_webview(&mut ui.cx, &mut platform, scale, false);
            frames!(2);
        }
    }
    let mut renderer = Renderer::headless().expect("a GPU adapter");
    let size = ((w * scale) as u32, (h * scale) as u32);
    let img = renderer.render_to_image(ui.scene(), size, scale, ui.clear_color()).expect("render");
    let file = std::fs::File::create(&out).expect("create the file");
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().expect("header").write_image_data(&img.pixels).expect("pixels");
    eprintln!("{} on {}, {} primitives, wrote {out}", ui.scene().primitive_count(), renderer.backend, size.0);
    let _ = std::fs::remove_dir_all(config);
}
