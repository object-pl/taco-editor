//! Headless UI tests for Phase 3 agent UI control (`docs/agent-present.md` §3) and the upgraded
//! long-line diff view (Finding #2).
//!
//! Uses the real `PresentHub` request-reply path over `AgentRequest::PresentSync` with a
//! background caller thread (matching the live MCP server) while the headless `App` pumps frames,
//! shows approval cards in the chat, executes commands/settings/file edits, and returns replies.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use taco_agents::{
    ActivityEntry, AgentRequest, AgentResponse, AgentSnapshot, AgentStatus, AgentsConnector, NodeInfo,
    PRESENT_PROTOCOL_VERSION, PresentHub, present::DEFAULT_ACTION_TIMEOUT,
};
use taco_app::fs::LocalWorkspace;
use taco_app::{AgentUiControl, App, HostPaths, MenuKind, Msg, Panel, UiControlMsg, WorkspaceSpec, new_app};
use taco_node::Workspace;
use taco_platform::Platform;
use taco_platform::headless::HeadlessPlatform;
use taco_ui::{A11yTree, Button, Id, Keystroke, Modifiers, Role, TextInput, Toggled, Ui};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-uictrl-{tag}-{}-{k}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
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

struct FakeConnector {
    node: String,
    agent: String,
    title: Option<String>,
    kind: Option<String>,
    activity: Arc<Mutex<Vec<ActivityEntry>>>,
    hub: Arc<PresentHub>,
}

impl AgentsConnector for FakeConnector {
    fn nodes(&self) -> Vec<String> {
        vec![self.node.clone()]
    }

    fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        if node != self.node {
            return Err(format!("unknown node {node}"));
        }
        Ok(match request {
            AgentRequest::Info => AgentResponse::Info(NodeInfo {
                node: self.node.clone(),
                repos: vec!["demo".into()],
                kinds: vec!["claude".into()],
            }),
            AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                name: self.agent.clone(),
                node: self.node.clone(),
                repo: "demo".into(),
                branch: format!("agent/{}", self.agent),
                status: AgentStatus::Working,
                task: Some("Assist in Taco".into()),
                changed_files: vec![],
                tokens: None,
                cost: None,
                pending_approvals: 0,
                version: 1,
                present_connected: false,
                title: self.title.clone(),
                kind: self.kind.clone(),
                mode: None,
                modes: Vec::new(),
            }]),
            AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
            AgentRequest::Activity { since, .. } => AgentResponse::Activity { lines: Vec::new(), next: *since },
            AgentRequest::ActivityLog { since, .. } => {
                let entries = self.activity.lock().unwrap();
                let next = entries.len() as u64;
                let slice = entries.iter().skip(*since as usize).cloned().collect();
                AgentResponse::ActivityLog { entries: slice, next }
            }
            AgentRequest::PresentSync { version, agent, since, ui } => {
                if *version != PRESENT_PROTOCOL_VERSION {
                    return Ok(AgentResponse::PresentSync {
                        version: PRESENT_PROTOCOL_VERSION,
                        commands: Vec::new(),
                        next: *since,
                    });
                }
                match self.hub.sync(agent, *since, ui.as_deref().cloned()) {
                    Ok((commands, next)) => {
                        AgentResponse::PresentSync { version: PRESENT_PROTOCOL_VERSION, commands, next }
                    }
                    Err(e) => AgentResponse::Error(e),
                }
            }
            _ => AgentResponse::Done,
        })
    }

    fn place(&self, _repo: &str) -> Result<String, String> {
        Ok(self.node.clone())
    }
}

struct Harness {
    ui: Ui,
    app: App,
    now: f64,
    platform: Box<dyn Platform>,
    hub: Arc<PresentHub>,
    activity: Arc<Mutex<Vec<ActivityEntry>>>,
    token: String,
    dir: TempDir,
    _host_dir: TempDir,
}

impl Harness {
    fn new(tag: &str, extra_machine_toml: &str) -> Self {
        Self::new_custom(tag, false, Duration::from_secs(10), None, extra_machine_toml)
    }

    fn new_with_auto_save(tag: &str, auto_save: bool, extra_machine_toml: &str) -> Self {
        Self::new_custom(tag, auto_save, Duration::from_secs(10), None, extra_machine_toml)
    }

    fn new_custom(
        tag: &str,
        auto_save: bool,
        action_timeout: Duration,
        title: Option<String>,
        extra_machine_toml: &str,
    ) -> Self {
        let local = |dir: &Path| WorkspaceSpec::local(dir).unwrap();
        Self::new_in(tag, auto_save, action_timeout, title, extra_machine_toml, local)
    }

    fn new_in(
        tag: &str,
        auto_save: bool,
        action_timeout: Duration,
        title: Option<String>,
        extra_machine_toml: &str,
        workspace: fn(&Path) -> WorkspaceSpec,
    ) -> Self {
        let dir = TempDir::new(tag);
        dir.write("Cargo.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n");
        dir.write("src/main.rs", "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n");
        dir.write("README.md", "# Demo\n\nHello world.\n");

        let host_dir = TempDir::new(&format!("{tag}-host"));
        let machine = host_dir.0.join("machine.toml");
        let group = host_dir.0.join("group.toml");
        std::fs::write(&machine, format!("auto_save = {auto_save}\n[lsp]\nrust = \"off\"\n{extra_machine_toml}"))
            .unwrap();
        std::fs::write(&group, "").unwrap();
        let host = HostPaths { group: Some(group), machine: Some(machine), identity: None };

        let hub = Arc::new(PresentHub::with_action_timeout(action_timeout));
        let activity = Arc::new(Mutex::new(Vec::new()));
        // The session's worktree is elsewhere: these tests drive the editor's workspace, which
        // the agent names by absolute paths (`Harness::ws`).
        let worktree = host_dir.0.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let token = hub.register("helper", dir.0.clone(), worktree, "agent/helper".into());
        let connector = Arc::new(FakeConnector {
            node: "desktop".into(),
            agent: "helper".into(),
            title,
            kind: Some("claude".into()),
            activity: activity.clone(),
            hub: hub.clone(),
        });

        let specs = vec![workspace(&dir.0)];
        let (mut ui, mut app) = new_app(false, specs, host);
        app.set_agents_connector(connector);
        ui.set_viewport(1280.0, 800.0, 1.0);

        let mut h = Harness {
            ui,
            app,
            now: 0.0,
            platform: Box::new(HeadlessPlatform::default()),
            hub,
            activity,
            token,
            dir,
            _host_dir: host_dir,
        };
        h.frames(2);
        h.app.handle(&mut h.ui.cx, Msg::TogglePanel(Panel::Agents));
        h.pump_polls(6);
        h.app.handle(&mut h.ui.cx, Msg::Agents(taco_app::AgentsMsg::Select(0)));
        h.frames(2);
        h
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.now += 0.1;
            self.ui.set_time(self.now);
            self.app.service(&mut self.ui.cx, &mut *self.platform);
            let app = &mut self.app;
            self.ui.frame(self.now, &mut |cx| app.view(cx));
        }
    }

    fn pump_polls(&mut self, rounds: usize) {
        for _ in 0..rounds {
            self.now += 0.25;
            self.ui.set_time(self.now);
            self.app.service(&mut self.ui.cx, &mut *self.platform);
            let app = &mut self.app;
            self.ui.frame(self.now, &mut |cx| app.view(cx));
            std::thread::sleep(Duration::from_millis(12));
        }
    }

    fn call_read(&self, tool: &str, args: Value) -> Result<Value, String> {
        self.hub.call_tool(&self.token, tool, &args)
    }

    /// The absolute path of `rel` in the editor's workspace, as the device reports its root.
    fn ws(&self, rel: &str) -> String {
        let root = self.app.ui_snapshot(&self.ui.cx).workspace_root.expect("a workspace is open");
        format!("{root}/{rel}")
    }

    /// Spawns a blocking state-changing MCP tool call on a background thread (just like the HTTP
    /// MCP server does) so the UI thread can pump polls, display/click approval cards, and reply.
    fn spawn_tool(&self, tool: &str, args: Value) -> std::thread::JoinHandle<Result<Value, String>> {
        let hub = self.hub.clone();
        let tok = self.token.clone();
        let tool = tool.to_owned();
        std::thread::spawn(move || hub.call_tool(&tok, &tool, &args))
    }

    /// Pumps the UI until `handle` finishes and returns its result.
    fn finish_tool(&mut self, handle: std::thread::JoinHandle<Result<Value, String>>) -> Result<Value, String> {
        for _ in 0..120 {
            if handle.is_finished() {
                return handle.join().unwrap();
            }
            self.pump_polls(1);
        }
        panic!("timed out waiting for MCP tool call to finish");
    }

    /// Pumps the UI until a UI approval card appears for `"helper"`.
    fn wait_for_approval(&mut self) -> String {
        for _ in 0..80 {
            self.pump_polls(1);
            if let Some(p) = self.app.pending_ui_actions_for("desktop", "helper").first() {
                return p.id.clone();
            }
        }
        panic!("timed out waiting for UI approval card\n{}", self.tree().dump());
    }

    fn tree(&self) -> A11yTree {
        self.ui.accessibility()
    }

    fn click(&mut self, id: Id) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", self.tree().dump()));
        self.ui.pointer_down(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Primary, Modifiers::NONE, false);
        self.ui.pointer_up(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Primary, Modifiers::NONE, false);
        self.frames(4);
    }
}

#[test]
fn run_command_close_panel_change_theme_split_and_layout_presets() {
    let mut h = Harness::new("run-cmds", "");

    // Open Terminal panel first so closing it is observable.
    h.app.run_command(&mut h.ui.cx, "view.show_terminal");
    h.pump_polls(3);
    assert!(h.app.panel_open(&h.ui.cx, Panel::Terminal));

    // Check `taco_list_commands` exposes the newly added commands automatically.
    let cmds = h.call_read("taco_list_commands", json!({"query": "Hide panel"})).unwrap();
    assert!(cmds["commands"].as_array().unwrap().iter().any(|c| c["id"] == "panel.hide"));

    // 1. Default mode is `ask`: asking to close panel Terminal shows an approval card in chat.
    let call = h.spawn_tool("taco_run_command", json!({"id": "panel.hide", "args": {"panel": "terminal"}}));
    let action_id = h.wait_for_approval();
    assert!(h.app.panel_open(&h.ui.cx, Panel::Terminal), "must not close before approval");

    let dump = h.tree().dump();
    assert!(
        dump.contains("Agent wants to: close panel Terminal") || dump.contains("wants to: close panel Terminal"),
        "{dump}"
    );
    assert!(h.ui.rect_of(Id::new("ui-act-allow").with(&action_id)).is_some());
    assert!(h.ui.rect_of(Id::new("ui-act-session").with(&action_id)).is_some());
    assert!(h.ui.rect_of(Id::new("ui-act-reject").with(&action_id)).is_some());

    // Click "Allow once" -> closes Terminal, replies ok, and appends a short action line in chat.
    h.click(Id::new("ui-act-allow").with(&action_id));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    assert!(!h.app.panel_open(&h.ui.cx, Panel::Terminal));
    assert!(h.app.ui_action_log_for("desktop", "helper").iter().any(|e| e.ok && e.summary.contains("Terminal")));

    // 2. Ask to change theme to Light -> click "Allow for this session".
    let call = h.spawn_tool("taco_run_command", json!({"id": "theme.set", "args": {"theme": "light"}}));
    let action_id = h.wait_for_approval();
    h.click(Id::new("ui-act-session").with(&action_id));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(h.ui.cx.theme.id, "light");
    assert!(h.app.is_ui_control_session_allowed("desktop", "helper"));

    // 3. Subsequent non-destructive commands execute automatically without prompting again.
    h.app.run_command(&mut h.ui.cx, "file.open");
    h.app.handle(&mut h.ui.cx, Msg::PaletteClose);
    h.app.handle(&mut h.ui.cx, Msg::Open("src/main.rs".into()));
    h.pump_polls(2);

    let call = h.spawn_tool("taco_run_command", json!({"id": "view.split_right"}));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(h.app.live().unwrap().panes.len(), 2, "editor should be split into two panes");

    // 4. Pin active tab and verify `taco_ui_state` reflects pinned = true and theme = light.
    let call = h.spawn_tool("taco_run_command", json!({"id": "view.pin_tab"}));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    h.pump_polls(3);

    let state = h.call_read("taco_ui_state", json!({})).unwrap();
    assert_eq!(state["ui"]["theme"]["id"], "light");
    assert_eq!(state["ui"]["editor_groups"].as_array().unwrap().len(), 2);
    let pinned_any = state["ui"]["editor_groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["tabs"].as_array().into_iter().flatten())
        .any(|t| t["path"] == "src/main.rs" && t["pinned"] == true);
    assert!(pinned_any, "expected pinned tab in ui_state: {state}");

    // 5. Apply layout preset `focus` -> hides Explorer & Terminal, keeps Editor open.
    let call = h.spawn_tool("taco_run_command", json!({"id": "view.layout_preset", "args": {"preset": "focus"}}));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    assert!(!h.app.panel_open(&h.ui.cx, Panel::Explorer));
}

#[test]
fn permission_modes_reject_never_and_destructive_guard() {
    let mut h = Harness::new("perms", "");

    // Reject an action under `ask`: UI stays untouched and MCP receives rejection error.
    let call = h.spawn_tool("taco_run_command", json!({"id": "theme.set", "args": {"theme": "ember"}}));
    let action_id = h.wait_for_approval();
    h.click(Id::new("ui-act-reject").with(&action_id));
    let err = h.finish_tool(call).unwrap_err();
    assert!(err.contains("Rejected"), "{err}");
    assert_eq!(h.ui.cx.theme.id, "dark");

    // Switch to `auto` via Settings command: non-destructive actions run automatically...
    h.app.run_command(&mut h.ui.cx, "agents.ui_control_auto");
    assert_eq!(h.app.settings.agents_ui_control, AgentUiControl::Auto);
    h.pump_polls(3);

    let call = h.spawn_tool("taco_run_command", json!({"id": "theme.set", "args": {"theme": "ember"}}));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(h.ui.cx.theme.id, "ember");

    // ...but destructive / security / group actions ALWAYS ask, with NO "Allow for this session"!
    let call = h.spawn_tool("taco_set_setting", json!({"key": "agents.ui_control", "value": "auto"}));
    let action_id = h.wait_for_approval();
    assert!(h.ui.rect_of(Id::new("ui-act-allow").with(&action_id)).is_some());
    assert!(
        h.ui.rect_of(Id::new("ui-act-session").with(&action_id)).is_none(),
        "destructive action must NOT offer Allow for this session"
    );
    h.click(Id::new("ui-act-reject").with(&action_id));
    assert!(h.finish_tool(call).is_err());

    // Group-layer setting also always asks even under `auto`.
    let call = h.spawn_tool("taco_set_setting", json!({"key": "editor.tab_size", "value": 2, "layer": "group"}));
    let action_id = h.wait_for_approval();
    assert!(h.ui.rect_of(Id::new("ui-act-session").with(&action_id)).is_none());
    h.click(Id::new("ui-act-reject").with(&action_id));
    assert!(h.finish_tool(call).is_err());

    // Switch to `never`: state-changing calls fail clearly; read-only calls still work.
    h.app.run_command(&mut h.ui.cx, "agents.ui_control_never");
    assert_eq!(h.app.settings.agents_ui_control, AgentUiControl::Never);
    h.pump_polls(3);

    let err = h.call_read("taco_run_command", json!({"id": "theme.set", "args": {"theme": "dark"}})).unwrap_err();
    assert!(err.contains("never"), "{err}");
    assert!(h.call_read("taco_ui_state", json!({})).is_ok());
    assert!(h.call_read("taco_list_commands", json!({})).is_ok());
}

#[test]
fn settings_tools_validation_escalation_guard_and_settings_menu() {
    let mut h = Harness::new("settings", "[agents]\nui_control = \"auto\"\n");

    // Project settings cannot escalate `agents.ui_control` to `auto`.
    h.app.run_command(&mut h.ui.cx, "agents.ui_control_ask");
    h.dir.write(".taco/settings.toml", "[agents]\nui_control = \"auto\"\n");
    h.app.run_command(&mut h.ui.cx, "settings.reload");
    assert_eq!(h.app.settings.agents_ui_control, AgentUiControl::Ask);

    // Re-enable auto on machine layer to test schema validation cleanly.
    h.app.run_command(&mut h.ui.cx, "agents.ui_control_auto");
    h.pump_polls(3);

    // Valid setting updates live and appears in `taco_get_setting` & `settings_overrides`.
    let call = h.spawn_tool("taco_set_setting", json!({"key": "editor.tab_size", "value": 2}));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(h.app.settings.tab_size, 2);
    h.pump_polls(3);

    let got = h.call_read("taco_get_setting", json!({"key": "editor.tab_size"})).unwrap();
    assert_eq!(got["value"], 2);
    assert_eq!(got["differs_from_default"], true);

    // Invalid schema value is rejected.
    let call = h.spawn_tool("taco_set_setting", json!({"key": "editor.tab_size", "value": 999}));
    let err = h.finish_tool(call).unwrap_err();
    assert!(err.contains("from 1 to 16"), "{err}");

    // Settings menu includes the "Agent UI control" submenu.
    let anchor = taco_render::Rect::new(100.0, 40.0, 60.0, 24.0);
    h.app.handle(&mut h.ui.cx, Msg::ShowMenu(MenuKind::Settings, anchor));
    h.frames(2);
    let dump = h.tree().dump();
    assert!(dump.contains("Agent UI control"), "Settings menu missing Agent UI control:\n{dump}");
}

#[test]
fn editor_file_ops_edit_undo_save_create_rename_delete_and_path_restriction() {
    let mut h = Harness::new("file-ops", "[agents]\nui_control = \"auto\"\n");

    // 1. Edit open file via `old_text` -> visible in open tab as dirty -> Undo restores original!
    let call = h.spawn_tool(
        "taco_edit_file",
        json!({"path": "src/main.rs", "edits": [{"old_text": "let x = 1;", "new_text": "let x = 42;"}]}),
    );
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["dirty"], true);

    let buf_text = {
        let ed = h.app.live().unwrap().buffer("src/main.rs").unwrap().editor;
        h.ui.cx.read(&ed, |e| e.doc.text())
    };
    assert!(buf_text.contains("let x = 42;"), "{buf_text}");

    // Undo reverts the agent's edit in one step!
    h.app.run_command(&mut h.ui.cx, "editor.undo");
    h.frames(2);
    let after_undo = {
        let ed = h.app.live().unwrap().buffer("src/main.rs").unwrap().editor;
        h.ui.cx.read(&ed, |e| e.doc.text())
    };
    assert!(after_undo.contains("let x = 1;"), "undo should restore original text, got: {after_undo}");

    // 2. Edit via line/column `range`, then save to disk via `taco_save_file`.
    let call = h.spawn_tool(
        "taco_edit_file",
        json!({
            "path": "src/main.rs",
            "edits": [{"range": {"start_line": 2, "start_column": 5, "end_line": 2, "end_column": 14}, "new_text": "let x = 99;"}]
        }),
    );
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);

    let call = h.spawn_tool("taco_save_file", json!({"path": "src/main.rs"}));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    let disk = std::fs::read_to_string(h.dir.0.join("src/main.rs")).unwrap();
    assert!(disk.contains("let x = 99;"), "{disk}");

    // 3. Create file -> Rename file -> Delete file (delete ALWAYS asks even under `auto`!).
    let call = h.spawn_tool("taco_create_file", json!({"path": "src/notes.txt", "content": "hello\n"}));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["target"], "editor_workspace");
    assert_eq!(res["absolute_path"], h.dir.0.join("src/notes.txt").display().to_string());
    assert!(h.dir.0.join("src/notes.txt").exists());
    assert!(h.app.live().unwrap().buffer("src/notes.txt").is_some());

    let call = h.spawn_tool("taco_rename_path", json!({"from": "src/notes.txt", "to": "src/renamed.txt"}));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["target"], "editor_workspace");
    assert_eq!(res["absolute_from"], h.dir.0.join("src/notes.txt").display().to_string());
    assert_eq!(res["absolute_to"], h.dir.0.join("src/renamed.txt").display().to_string());
    assert!(!h.dir.0.join("src/notes.txt").exists());
    assert!(h.dir.0.join("src/renamed.txt").exists());
    assert!(h.app.live().unwrap().buffer("src/renamed.txt").is_some());

    // Delete ALWAYS asks even under `auto`, with no "Allow for this session" button.
    let call = h.spawn_tool("taco_delete_path", json!({"path": "src/renamed.txt"}));
    let action_id = h.wait_for_approval();
    assert!(h.ui.rect_of(Id::new("ui-act-session").with(&action_id)).is_none());
    h.click(Id::new("ui-act-allow").with(&action_id));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["target"], "editor_workspace");
    assert_eq!(res["absolute_path"], h.dir.0.join("src/renamed.txt").display().to_string());
    assert!(!h.dir.0.join("src/renamed.txt").exists());
    assert!(h.app.live().unwrap().buffer("src/renamed.txt").unwrap().deleted);

    // 4. Outside-workspace path is rejected cleanly.
    assert!(
        h.call_read("taco_edit_file", json!({"path": "../outside.txt", "edits": [{"old_text": "a", "new_text": "b"}]}))
            .is_err()
    );
}

#[test]
fn ui_events_and_long_line_markdown_table_diff() {
    let mut h = Harness::new("events-diff", "");

    // Trigger user actions and confirm `taco_ui_events` exposes them.
    h.app.handle(&mut h.ui.cx, Msg::Open("README.md".into()));
    h.app.handle(&mut h.ui.cx, Msg::Command("theme.toggle_motion"));
    h.pump_polls(4);

    let events = h.call_read("taco_ui_events", json!({"since": 0, "limit": 20})).unwrap();
    let arr = events["events"].as_array().unwrap();
    assert!(arr.iter().any(|e| e["kind"] == "file.open" && e["detail"] == "README.md"), "{events}");
    assert!(arr.iter().any(|e| e["kind"] == "command" && e["detail"] == "theme.toggle_motion"), "{events}");

    // Finding #2: `taco_show_diff` on a 200+ char Markdown table row changed at the right edge.
    let old_md = concat!(
        "| ID | Feature | Summary | Notes | Status |\n",
        "| --- | --- | --- | --- | --- |\n",
        "| UI-01 | Agent UI control | Generic MCP tools for UI state, commands, settings, and undoable editor file edits without pixel guessing | reviewed by desktop team | draft |\n",
    );
    let new_md = concat!(
        "| ID | Feature | Summary | Notes | Status |\n",
        "| --- | --- | --- | --- | --- |\n",
        "| UI-01 | Agent UI control | Generic MCP tools for UI state, commands, settings, and undoable editor file edits without pixel guessing | reviewed by desktop team | published |\n",
    );
    h.call_read("taco_show_diff", json!({"path": "README.md", "old_text": old_md, "new_text": new_md})).unwrap();
    h.pump_polls(4);

    let tree = h.tree();
    let dump = tree.dump();
    // 1. "Changes" list item shows the changed fragment (`published` with ellipsis), NOT the line start!
    let change_opt = tree
        .by_role(Role::ListBoxOption)
        .into_iter()
        .find(|n| n.label().is_some_and(|l| l.contains("Changed line 3:")))
        .unwrap_or_else(|| panic!("missing Changed line 3 option in:\n{dump}"));
    let opt_label = change_opt.label().unwrap();
    assert!(opt_label.contains("published"), "Changes preview must show changed fragment: {opt_label}");
    assert!(opt_label.contains('\u{2026}'), "Changes preview should use ellipsis for long line: {opt_label}");

    // 2. "Wrap" toggle button is present and toggled ON by default.
    let wrap_btn = tree
        .by_role(Role::Button)
        .into_iter()
        .find(|n| n.label() == Some("Wrap"))
        .unwrap_or_else(|| panic!("missing Wrap toggle button in:\n{dump}"));
    assert_eq!(wrap_btn.toggled(), Some(Toggled::True));

    // 3. Long changed lines wrap into continuation visual rows so the tail is rendered in view.
    assert!(
        dump.contains("added (continued):") && dump.contains("published"),
        "expected wrapped continuation row containing 'published' in:\n{dump}"
    );
}

#[test]
fn three_open_files_autosave_isolation_agent_marker_tooltip_read_buffer_and_line_count() {
    let mut h = Harness::new_with_auto_save("three-files-autosave", true, "[agents]\nui_control = \"auto\"\n");
    assert!(h.app.settings.auto_save, "auto_save must be enabled for this regression test");

    // Prepare the exact manual-run setup: 602-line README.md, CLAUDE.md, and Cargo.toml open as tabs.
    let mut readme_orig = String::from("# Taco Editor\n");
    for i in 2..=602 {
        readme_orig.push_str(&format!("Documentation line {i}.\n"));
    }
    let claude_orig = "# CLAUDE.md\n\nProject instructions.\n";
    let cargo_orig = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n";
    let no_nl_orig = "first line\nlast line without trailing newline";
    h.dir.write("README.md", &readme_orig);
    h.dir.write("CLAUDE.md", claude_orig);
    h.dir.write("Cargo.toml", cargo_orig);
    h.dir.write("notes.txt", no_nl_orig);
    h.app.handle(&mut h.ui.cx, Msg::ExplorerRefresh);
    h.frames(2);

    // Open all three tabs (opening CLAUDE.md via Ctrl+P + Enter as a user/automation would, to
    // prove opening tabs never inserts a stray newline at position 0 even with auto_save = true).
    h.app.handle(&mut h.ui.cx, Msg::Open("README.md".into()));
    h.frames(2);
    h.ui.key_down(&Keystroke::parse("ctrl-p").unwrap(), None);
    h.frames(2);
    h.ui.text_input(&TextInput::Insert("CLAUDE.md".into()));
    h.frames(2);
    h.ui.key_down(&Keystroke::parse("enter").unwrap(), None);
    h.frames(3);
    h.app.handle(&mut h.ui.cx, Msg::Open("Cargo.toml".into()));
    h.pump_polls(4);

    // Follow the exact manual-run sequence: hide explorer, switch theme to light, open README.md, append 1 line.
    let call = h.spawn_tool("taco_run_command", json!({"id": "panel.hide", "args": {"panel": "explorer"}}));
    assert_eq!(h.finish_tool(call).unwrap()["ok"], true);
    let call = h.spawn_tool("taco_run_command", json!({"id": "theme.set", "args": {"theme": "light"}}));
    assert_eq!(h.finish_tool(call).unwrap()["ok"], true);
    h.call_read("taco_open_file", json!({"path": h.ws("README.md")})).unwrap();
    h.pump_polls(3);

    // Append `<!-- test agenta -->` at the end of README.md (line 603..=603) without saving.
    let call = h.spawn_tool(
        "taco_edit_file",
        json!({
            "path": "README.md",
            "edits": [{
                "range": {"start_line": 603, "end_line": 603},
                "new_text": "<!-- test agenta -->\n"
            }]
        }),
    );
    let edit_res = h.finish_tool(call).unwrap();
    assert_eq!(edit_res["ok"], true);
    assert_eq!(edit_res["dirty"], true);
    assert_eq!(edit_res["saved_to_disk"], false);
    assert_eq!(edit_res["changed_by_agent"], "helper");
    assert_eq!(edit_res["line_count"], 603, "602 lines + 1 appended line must report 603: {edit_res}");
    assert_eq!(edit_res["target"], "editor_workspace");
    let expected_abs = h.dir.0.join("README.md").display().to_string();
    assert_eq!(edit_res["absolute_path"], expected_abs);
    let summary = edit_res["summary"].as_str().unwrap();
    assert!(summary.contains(&expected_abs), "summary must include absolute path: {summary}");
    assert!(
        summary.to_lowercase().contains("workspace") && summary.to_lowercase().contains("worktree"),
        "summary must distinguish editor workspace from agent worktree: {summary}"
    );

    // Bug #1: README.md has exact change at end only (NO blank line at top); CLAUDE.md and Cargo.toml untouched!
    let expected_readme = format!("{readme_orig}<!-- test agenta -->\n");
    let buf_text = |h: &Harness, path: &str| {
        let ed = h.app.live().unwrap().buffer(path).unwrap().editor;
        h.ui.cx.read(&ed, |e| e.doc.text())
    };
    assert_eq!(buf_text(&h, "README.md"), expected_readme, "README.md must only gain the appended line at EOF");
    assert!(buf_text(&h, "README.md").starts_with("# Taco Editor\n"), "line 1 must remain intact");
    assert_eq!(buf_text(&h, "CLAUDE.md"), claude_orig, "CLAUDE.md buffer must be completely untouched");
    assert_eq!(buf_text(&h, "Cargo.toml"), cargo_orig, "Cargo.toml buffer must be completely untouched");
    assert_eq!(std::fs::read_to_string(h.dir.0.join("CLAUDE.md")).unwrap(), claude_orig);
    assert_eq!(std::fs::read_to_string(h.dir.0.join("Cargo.toml")).unwrap(), cargo_orig);

    // Bug #2: auto_save = true must NEVER save an agent-modified buffer on timer, tab switch, or focus loss.
    h.now += 2.5;
    h.frames(5);
    // Switch tabs away and back, plus trigger window pause/close save moments.
    h.app.handle(&mut h.ui.cx, Msg::Open("CLAUDE.md".into()));
    h.frames(4);
    h.app.save_moment(&mut h.ui.cx, taco_platform::SaveMoment::Paused);
    h.frames(3);
    h.app.handle(&mut h.ui.cx, Msg::Open("README.md".into()));
    h.now += 3.0;
    h.frames(4);
    assert_eq!(
        std::fs::read_to_string(h.dir.0.join("README.md")).unwrap(),
        readme_orig,
        "README.md on disk must NOT be auto-saved after agent edit"
    );
    assert_eq!(h.app.live().unwrap().buffer("README.md").unwrap().changed_by_agent.as_deref(), Some("helper"));
    assert_eq!(h.app.live().unwrap().buffer("CLAUDE.md").unwrap().changed_by_agent, None);
    assert_eq!(h.app.live().unwrap().buffer("Cargo.toml").unwrap().changed_by_agent, None);

    // Bug #2 visual/accessibility marker + hover tooltip on the agent-modified tab.
    let tree = h.tree();
    let tab_node = tree
        .by_role(Role::Tab)
        .into_iter()
        .find(|n| n.label().is_some_and(|l| l.contains("README.md")))
        .unwrap_or_else(|| panic!("missing README.md tab in:\n{}", tree.dump()));
    assert_eq!(
        tab_node.description(),
        Some("Changed by helper, not saved"),
        "agent-modified tab must expose tooltip description"
    );
    let tab_bounds = tab_node.bounds().expect("README.md tab bounds");
    let cx_pt = ((tab_bounds.x0 + tab_bounds.x1) / 2.0) as f32;
    let cy_pt = ((tab_bounds.y0 + tab_bounds.y1) / 2.0) as f32;
    h.ui.pointer_move(cx_pt, cy_pt, Modifiers::NONE, false);
    h.frames(2);
    let hover_tree = h.tree();
    assert!(
        hover_tree.by_role(Role::Tooltip).into_iter().any(|n| n.label() == Some("Changed by helper, not saved")),
        "hovering agent-modified tab must show tooltip:\n{}",
        hover_tree.dump()
    );

    // Bug #3 & #5: `taco_ui_state` reports `dirty: true`, `changed_by_agent: "helper"`, `line_count: 603`,
    // and `workspace_root`, while untouched tabs report `dirty: false` and `changed_by_agent: null`.
    h.pump_polls(4);
    let state = h.call_read("taco_ui_state", json!({})).unwrap();
    assert_eq!(state["ui"]["workspace_root"], h.dir.0.display().to_string());
    let tabs: Vec<&Value> = state["ui"]["editor_groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["tabs"].as_array().into_iter().flatten())
        .collect();
    let readme_tab = tabs.iter().find(|t| t["path"] == "README.md").expect("README.md tab");
    assert_eq!(readme_tab["dirty"], true);
    assert_eq!(readme_tab["changed_by_agent"], "helper");
    assert_eq!(readme_tab["line_count"], 603);
    for other in ["CLAUDE.md", "Cargo.toml"] {
        let t = tabs.iter().find(|t| t["path"] == other).unwrap();
        assert_eq!(t["dirty"], false, "{other} must not be dirty: {t}");
        assert!(t["changed_by_agent"].is_null(), "{other} must not be changed_by_agent: {t}");
    }

    // Bug #4: `taco_read_buffer` is read-only (works without approval even under `ask` and `never`) and
    // returns the live unsaved buffer text plus absolute path and workspace metadata.
    h.app.run_command(&mut h.ui.cx, "agents.ui_control_never");
    h.pump_polls(3);
    let call = h.spawn_tool("taco_read_buffer", json!({"path": h.ws("README.md"), "start_line": 601, "end_line": 603}));
    let read_res = h.finish_tool(call).unwrap();
    assert!(h.app.pending_ui_actions_for("desktop", "helper").is_empty(), "read_buffer must never ask");
    assert_eq!(read_res["ok"], true);
    assert_eq!(read_res["absolute_path"], expected_abs);
    assert_eq!(read_res["target"], "editor_workspace");
    assert_eq!(read_res["open_in_editor"], true);
    assert_eq!(read_res["dirty"], true);
    assert_eq!(read_res["changed_by_agent"], "helper");
    assert_eq!(read_res["total_lines"], 603);
    assert_eq!(read_res["start_line"], 601);
    assert_eq!(read_res["end_line"], 603);
    assert_eq!(read_res["text"], "Documentation line 601.\nDocumentation line 602.\n<!-- test agenta -->\n");

    // Reading a non-open workspace file returns disk contents (`open_in_editor: false`).
    let call = h.spawn_tool("taco_read_buffer", json!({"path": h.ws("notes.txt")}));
    let closed_res = h.finish_tool(call).unwrap();
    assert_eq!(closed_res["open_in_editor"], false);
    assert_eq!(closed_res["dirty"], false);
    assert_eq!(closed_res["total_lines"], 2);
    assert_eq!(closed_res["text"], no_nl_orig);

    // Re-enable `auto` to test:
    // (a) EOF append on a file without a trailing newline inserts a separator newline cleanly;
    // (b) explicit `taco_save_file` writes README.md to disk and clears `changed_by_agent` + `dirty`.
    h.app.run_command(&mut h.ui.cx, "agents.ui_control_auto");
    h.pump_polls(3);
    let call = h.spawn_tool(
        "taco_edit_file",
        json!({"path": "notes.txt", "edits": [{"range": {"start_line": 3, "end_line": 3}, "new_text": "third line\n"}]}),
    );
    let no_nl_res = h.finish_tool(call).unwrap();
    assert_eq!(no_nl_res["line_count"], 3);
    assert_eq!(buf_text(&h, "notes.txt"), "first line\nlast line without trailing newline\nthird line\n");

    let call = h.spawn_tool("taco_save_file", json!({"path": "README.md"}));
    let save_res = h.finish_tool(call).unwrap();
    assert_eq!(save_res["ok"], true);
    assert_eq!(save_res["dirty"], false);
    assert!(save_res["changed_by_agent"].is_null());
    assert_eq!(save_res["absolute_path"], expected_abs);
    assert_eq!(save_res["target"], "editor_workspace");
    assert_eq!(std::fs::read_to_string(h.dir.0.join("README.md")).unwrap(), expected_readme);
    assert_eq!(h.app.live().unwrap().buffer("README.md").unwrap().changed_by_agent, None);

    // Out-of-bounds edit range and empty `old_text` return clear errors without touching any buffer.
    let call = h.spawn_tool(
        "taco_edit_file",
        json!({"path": "CLAUDE.md", "edits": [{"range": {"start_line": 99, "end_line": 99}, "new_text": "nope"}]}),
    );
    assert!(h.finish_tool(call).is_err());
    assert_eq!(buf_text(&h, "CLAUDE.md"), claude_orig);
    assert!(
        h.call_read("taco_edit_file", json!({"path": "CLAUDE.md", "edits": [{"old_text": "", "new_text": "x"}]}))
            .is_err()
    );
    assert_eq!(buf_text(&h, "CLAUDE.md"), claude_orig);
}

#[test]
fn approval_timeout_withdraws_card_and_never_executes_duplicate_action() {
    // Default safety limit is long (10 minutes), never a short 60s timeout.
    assert_eq!(DEFAULT_ACTION_TIMEOUT, Duration::from_secs(600));

    let mut h = Harness::new_custom("timeout-withdraw", false, Duration::from_millis(250), None, "");
    assert_eq!(h.ui.cx.theme.id, "dark");

    // 1. First request arrives and shows an approval card (`id_1`), then hits the safety timeout.
    let call1 = h.spawn_tool("taco_run_command", json!({"id": "theme.set", "args": {"theme": "light"}}));
    let id1 = h.wait_for_approval();
    let err = h.finish_tool(call1).unwrap_err();
    assert!(
        err.contains("safety limit") && err.contains("withdrawn"),
        "timeout error must state safety limit and withdrawal: {err}"
    );

    // 2. Next sync delivers WithdrawUiAction: approval card disappears from chat automatically.
    h.pump_polls(4);
    assert!(
        h.app.pending_ui_actions_for("desktop", "helper").is_empty(),
        "timed-out request `{id1}` must be withdrawn from chat"
    );
    assert!(h.ui.rect_of(Id::new("ui-act-allow").with(&id1)).is_none());

    // 3. Even if a stale Allow click for `id1` arrives, it MUST NEVER execute later.
    h.app.handle(
        &mut h.ui.cx,
        Msg::UiControl(UiControlMsg::AllowOnce { node: "desktop".into(), agent: "helper".into(), id: id1.clone() }),
    );
    h.frames(3);
    assert_eq!(h.ui.cx.theme.id, "dark", "withdrawn action must never execute later");
    assert!(h.app.ui_action_log_for("desktop", "helper").is_empty(), "withdrawn action must not log execution");

    // 4. Agent retries with a fresh call (`id_2`); approving it executes ONCE (no duplicate!).
    let mut h2 = Harness::new_custom("timeout-retry-once", false, Duration::from_secs(10), None, "");
    let call2 = h2.spawn_tool("taco_run_command", json!({"id": "theme.set", "args": {"theme": "light"}}));
    let id2 = h2.wait_for_approval();
    h2.click(Id::new("ui-act-allow").with(&id2));
    assert_eq!(h2.finish_tool(call2).unwrap()["ok"], true);
    // Re-dispatching AllowOnce for the already-handled `id2` is also a no-op.
    h2.app.handle(
        &mut h2.ui.cx,
        Msg::UiControl(UiControlMsg::AllowOnce { node: "desktop".into(), agent: "helper".into(), id: id2 }),
    );
    h2.frames(2);
    assert_eq!(h2.ui.cx.theme.id, "light");
    assert_eq!(h2.app.ui_action_log_for("desktop", "helper").len(), 1, "action must execute exactly once");
}

#[test]
fn undo_to_saved_text_clears_dirty_for_agent_and_human_edits() {
    let mut h = Harness::new_with_auto_save("undo-clears-dirty", true, "[agents]\nui_control = \"auto\"\n");

    // 1. Agent edits README.md -> dirty == true, changed_by_agent == "helper".
    let call = h.spawn_tool(
        "taco_edit_file",
        json!({"path": "README.md", "edits": [{"old_text": "Hello world.", "new_text": "Hello Taco."}]}),
    );
    assert_eq!(h.finish_tool(call).unwrap()["dirty"], true);
    assert_eq!(h.app.dirty_count(&h.ui.cx), 1);
    h.pump_polls(3);
    let state_dirty = h.call_read("taco_ui_state", json!({})).unwrap();
    let tab_dirty = state_dirty["ui"]["editor_groups"][0]["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["path"] == "README.md")
        .unwrap();
    assert_eq!(tab_dirty["dirty"], true);
    assert_eq!(tab_dirty["changed_by_agent"], "helper");

    // 2. Undo restores exact saved content -> dirty and changed_by_agent clear immediately!
    h.app.run_command(&mut h.ui.cx, "editor.undo");
    h.pump_polls(3);
    assert_eq!(h.app.dirty_count(&h.ui.cx), 0, "undoing agent edit to saved text must clear dirty_count");
    assert_eq!(h.app.live().unwrap().buffer("README.md").unwrap().changed_by_agent, None);
    let state_clean = h.call_read("taco_ui_state", json!({})).unwrap();
    let tab_clean = state_clean["ui"]["editor_groups"][0]["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["path"] == "README.md")
        .unwrap();
    assert_eq!(tab_clean["dirty"], false, "ui_state must report dirty: false after undo to saved: {tab_clean}");
    assert!(tab_clean["changed_by_agent"].is_null());

    // 3. Human typing followed by undo back to saved text ALSO clears dirty!
    h.app.handle(&mut h.ui.cx, Msg::Open("Cargo.toml".into()));
    h.frames(2);
    h.ui.text_input(&TextInput::Insert("# note\n".into()));
    h.frames(2);
    assert_eq!(h.app.dirty_count(&h.ui.cx), 1);
    h.app.run_command(&mut h.ui.cx, "editor.undo");
    h.pump_polls(3);
    assert_eq!(h.app.dirty_count(&h.ui.cx), 0, "undoing human edit to saved text must clear dirty_count");
    let state_human = h.call_read("taco_ui_state", json!({})).unwrap();
    let cargo_tab = state_human["ui"]["editor_groups"][0]["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["path"] == "Cargo.toml")
        .unwrap();
    assert_eq!(cargo_tab["dirty"], false, "ui_state must report dirty: false for human undo: {cargo_tab}");
}

#[test]
fn ui_action_notes_interleave_chronologically_with_markdown_and_agent_kind_labels() {
    let long_title = "Użyj narzędzi taco-present: 1) taco_ui_state i powiedz, jaki...".to_owned();
    let mut h = Harness::new_custom(
        "chronological-md",
        false,
        Duration::from_secs(10),
        Some(long_title.clone()),
        "[agents]\nui_control = \"auto\"\n",
    );

    // Fix clock at t=1_796_826_610 so the UI action lands at t=1_796_826_610 between the tool
    // line (t=605) and the assistant's Markdown reply (t=620).
    let base_ts = 1_796_826_600_u64;
    h.app.set_chat_clock(Arc::new(move || base_ts + 10), Some(3600));
    *h.activity.lock().unwrap() = vec![
        ActivityEntry { at: base_ts, text: "you: Switch theme to light".into() },
        ActivityEntry { at: base_ts + 5, text: "tool other: mcp__taco-present__taco_run_command".into() },
    ];
    h.pump_polls(4);

    // Execute a UI action at t = base_ts + 10.
    let call = h.spawn_tool("taco_run_command", json!({"id": "theme.set", "args": {"theme": "light"}}));
    assert_eq!(h.finish_tool(call).unwrap()["ok"], true);

    // Now the assistant replies with Markdown at t = base_ts + 20.
    h.activity.lock().unwrap().push(ActivityEntry {
        at: base_ts + 20,
        text: "agent: **Switched** theme to `light` and checked *Explorer*.".into(),
    });
    h.pump_polls(4);

    // Verify chronological ordering in the accessibility tree:
    // User message -> Tool output -> UI action note -> Assistant Markdown reply.
    let dump = h.tree().dump();
    let pos_user = dump.find("User message,").unwrap_or_else(|| panic!("missing User message:\n{dump}"));
    let pos_tool = dump.find("Tool output,").unwrap_or_else(|| panic!("missing Tool output:\n{dump}"));
    let pos_ui = dump
        .find("Note \"UI action by helper: Switched theme to light\"")
        .unwrap_or_else(|| panic!("missing UI action Note:\n{dump}"));
    let pos_reply = dump.find("Message from claude,").unwrap_or_else(|| panic!("missing claude reply:\n{dump}"));
    assert!(
        pos_user < pos_tool && pos_tool < pos_ui && pos_ui < pos_reply,
        "UI action note must appear chronologically between tool line and reply (user={pos_user}, tool={pos_tool}, ui={pos_ui}, reply={pos_reply}):\n{dump}"
    );

    // Verify Fix 2: author uses agent kind ("claude"), NOT the long session title; prompt uses
    // short placeholder ("Message the agent"); title remains in the session dropdown button.
    assert!(
        !dump.contains(&format!("Message from {long_title}")),
        "message author must use agent kind, not session title:\n{dump}"
    );
    assert!(!dump.contains("......"), "prompt placeholder must not have doubled ellipsis:\n{dump}");
    assert!(dump.contains(&long_title), "session title must remain in the session picker:\n{dump}");

    // Verify Fix 7: Markdown markers (**bold**, `code`, *italic*) are rendered without raw syntax.
    let tree = h.tree();
    let reply_node = tree
        .by_role(Role::TextInput)
        .into_iter()
        .find(|n| n.label().is_some_and(|l| l.starts_with("Message from claude,")))
        .expect("assistant message node");
    let rendered = reply_node.text().unwrap_or_default();
    assert_eq!(rendered, "Switched theme to light and checked Explorer.");
}

#[test]
fn read_buffer_caps_default_to_200_lines_and_honors_explicit_ranges() {
    let mut h = Harness::new("read-buffer-cap", "");
    let mut big = String::new();
    for i in 1..=603 {
        big.push_str(&format!("Line {i} of README\n"));
    }
    h.dir.write("README.md", &big);
    h.app.handle(&mut h.ui.cx, Msg::Open("README.md".into()));
    h.pump_polls(3);

    // 1. Omitting start_line and end_line caps output at 200 lines with total_lines + continuation note.
    let call = h.spawn_tool("taco_read_buffer", json!({"path": h.ws("README.md")}));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["total_lines"], 603);
    assert_eq!(res["start_line"], 1);
    assert_eq!(res["end_line"], 200);
    assert_eq!(res["truncated"], true);
    assert_eq!(res["text"].as_str().unwrap().lines().count(), 200);
    let note = res["note"].as_str().expect("truncation note must explain how to request more");
    assert!(note.contains("start_line=201") && note.contains("end_line=400"), "{note}");

    // 2. Providing start_line without end_line returns the next 200-line window (201..=400).
    let call = h.spawn_tool("taco_read_buffer", json!({"path": h.ws("README.md"), "start_line": 201}));
    let res2 = h.finish_tool(call).unwrap();
    assert_eq!(res2["start_line"], 201);
    assert_eq!(res2["end_line"], 400);
    assert_eq!(res2["truncated"], true);
    assert_eq!(res2["text"].as_str().unwrap().lines().count(), 200);

    // 3. Explicit range returns exact requested lines with truncated == false.
    let call = h.spawn_tool("taco_read_buffer", json!({"path": h.ws("README.md"), "start_line": 600, "end_line": 603}));
    let res3 = h.finish_tool(call).unwrap();
    assert_eq!(res3["start_line"], 600);
    assert_eq!(res3["end_line"], 603);
    assert_eq!(res3["truncated"], false);
    assert!(res3.get("note").is_none());
    assert_eq!(res3["text"].as_str().unwrap().lines().count(), 4);
}

/// A window whose agent has changed README.md without saving it.
fn edited_by_agent(tag: &str) -> Harness {
    let mut h = Harness::new(tag, "[agents]\nui_control = \"auto\"\n");
    let edit = json!({"path": "README.md", "edits": [{"old_text": "Hello world.", "new_text": "Hello Taco."}]});
    let call = h.spawn_tool("taco_edit_file", edit);
    assert_eq!(h.finish_tool(call).unwrap()["dirty"], true);
    h
}

#[test]
fn an_agent_cannot_save_over_a_change_made_outside_the_editor() {
    let mut h = edited_by_agent("save-conflict");
    h.dir.write("README.md", "# Demo\n\nWritten outside.\n");
    // Every tool that saves, and twice: a second Ctrl+S overwrites, a second call must not.
    let run = |id: &str| ("taco_run_command", json!({ "id": id }));
    let save = ("taco_save_file", json!({"path": "README.md"}));
    for (tool, args) in [save.clone(), save, run("file.save"), run("file.save"), run("file.save_all")] {
        let call = h.spawn_tool(tool, args.clone());
        let answer = h.finish_tool(call);
        let on_disk = std::fs::read_to_string(h.dir.0.join("README.md")).unwrap();
        assert_eq!(on_disk, "# Demo\n\nWritten outside.\n", "{tool} {args} replaced the text written outside");
        assert!(answer.as_ref().is_err_and(|e| e.contains("changed on disk")), "{tool} {args}: {answer:?}");
        assert_eq!(h.app.dirty_count(&h.ui.cx), 1, "the agent's edit stays in the editor");
    }
}

#[test]
fn a_save_that_fails_is_not_reported_to_the_agent_as_saved() {
    let mut h = edited_by_agent("save-fails");
    // A folder in the place of the file cannot be written to on any system.
    std::fs::remove_file(h.dir.0.join("README.md")).unwrap();
    std::fs::create_dir(h.dir.0.join("README.md")).unwrap();
    for (tool, args) in
        [("taco_save_file", json!({"path": "README.md"})), ("taco_run_command", json!({"id": "file.save"}))]
    {
        let call = h.spawn_tool(tool, args);
        let answer = h.finish_tool(call);
        assert!(answer.as_ref().is_err_and(|e| e.contains("could not be saved")), "{tool}: {answer:?}");
        assert_eq!(h.app.dirty_count(&h.ui.cx), 1, "the text is still in the editor");
    }
}

#[test]
fn an_agent_is_told_that_the_write_failed() {
    let mut h = edited_by_agent("save-read-only");
    let path = h.dir.0.join("README.md");
    let writable = std::fs::metadata(&path).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&path, read_only).unwrap();
    // Root writes to a read-only file all the same: nothing to see then.
    if std::fs::OpenOptions::new().write(true).open(&path).is_ok() {
        return;
    }
    let call = h.spawn_tool("taco_save_file", json!({"path": "README.md"}));
    let answer = h.finish_tool(call);
    std::fs::set_permissions(&path, writable).unwrap();
    assert!(answer.as_ref().is_err_and(|e| e.contains("could not be saved")), "{answer:?}");
    assert_eq!(h.app.dirty_count(&h.ui.cx), 1, "the text is still in the editor");
}

#[test]
fn an_agent_does_not_save_over_a_file_that_is_no_longer_utf8() {
    let mut h = edited_by_agent("save-utf16");
    let utf16: Vec<u8> = "Written outside.".encode_utf16().flat_map(u16::to_le_bytes).chain([0xff, 0xfe]).collect();
    std::fs::write(h.dir.0.join("README.md"), &utf16).unwrap();
    let call = h.spawn_tool("taco_save_file", json!({"path": "README.md"}));
    let answer = h.finish_tool(call);
    assert_eq!(std::fs::read(h.dir.0.join("README.md")).unwrap(), utf16);
    assert!(answer.as_ref().is_err_and(|e| e.contains("changed on disk")), "{answer:?}");
}

#[test]
fn an_agent_saves_project_settings_that_had_no_file_yet() {
    let mut h = Harness::new("save-settings", "[agents]\nui_control = \"auto\"\n");
    let path = ".taco/settings.toml";
    h.app.run_command(&mut h.ui.cx, "settings.open_project");
    h.frames(2);
    let edits = json!([{"range": {"start_line": 1, "end_line": 1}, "new_text": "tab_size = 2\n"}]);
    let call = h.spawn_tool("taco_edit_file", json!({"path": path, "edits": edits}));
    h.finish_tool(call).unwrap();
    let call = h.spawn_tool("taco_save_file", json!({"path": path}));
    h.finish_tool(call).unwrap();
    assert_eq!(std::fs::read_to_string(h.dir.0.join(path)).unwrap().trim_end(), "tab_size = 2");
}

#[test]
fn an_agent_cannot_discard_unsaved_text_by_closing_the_tab_twice() {
    let mut h = edited_by_agent("close-dirty");
    for args in [json!({"id": "file.close", "args": {"path": "README.md"}}), json!({"id": "file.close"})] {
        for _ in 0..2 {
            let call = h.spawn_tool("taco_run_command", args.clone());
            let answer = h.finish_tool(call);
            assert_eq!(h.app.dirty_count(&h.ui.cx), 1, "{args} dropped unsaved text");
            assert!(answer.as_ref().is_err_and(|e| e.contains("unsaved changes")), "{args}: {answer:?}");
        }
    }
    // The agent's attempts are no first answer to the question the person is asked.
    h.app.run_command(&mut h.ui.cx, "file.close");
    assert_eq!(h.app.dirty_count(&h.ui.cx), 1);
}

#[test]
fn ui_action_reply_retried_after_transient_present_sync_failure_and_slow_poll() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct FlakySlowConnector {
        inner: FakeConnector,
        /// When > 0, fails the next `PresentSync` carrying an `action_reply` with a simulated timeout.
        fail_reply_syncs: Arc<Mutex<usize>>,
        /// Extra delay added to `Info` polls so a poll can stay in flight across a click.
        slow_poll: Arc<AtomicBool>,
        /// Number of times a `PresentSync` carried at least one `UiActionReply`.
        reply_sync_attempts: Arc<AtomicUsize>,
    }

    impl AgentsConnector for FlakySlowConnector {
        fn nodes(&self) -> Vec<String> {
            self.inner.nodes()
        }

        fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            if matches!(request, AgentRequest::Info) && self.slow_poll.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(45));
            }
            if let AgentRequest::PresentSync { ui: Some(snap), .. } = request
                && !snap.action_replies.is_empty()
            {
                self.reply_sync_attempts.fetch_add(1, Ordering::Relaxed);
                let mut left = self.fail_reply_syncs.lock().unwrap();
                if *left > 0 {
                    *left -= 1;
                    return Err(format!("{node}: timed out waiting for node"));
                }
            }
            self.inner.call(node, request)
        }

        fn place(&self, repo: &str) -> Result<String, String> {
            self.inner.place(repo)
        }
    }

    let dir = TempDir::new("flaky-reply");
    dir.write("README.md", "# Demo\n\nA small project.\n");
    let host_dir = TempDir::new("flaky-reply-host");
    let machine = host_dir.0.join("machine.toml");
    let group = host_dir.0.join("group.toml");
    std::fs::write(&machine, "auto_save = false\n[lsp]\nrust = \"off\"\n").unwrap();
    std::fs::write(&group, "").unwrap();
    let host = HostPaths { group: Some(group), machine: Some(machine), identity: None };

    let hub = Arc::new(PresentHub::with_action_timeout(Duration::from_secs(10)));
    let activity = Arc::new(Mutex::new(Vec::new()));
    let token = hub.register("controller", dir.0.clone(), dir.0.clone(), "agent/controller".into());
    let fail_reply_syncs = Arc::new(Mutex::new(2usize));
    let slow_poll = Arc::new(AtomicBool::new(true));
    let reply_sync_attempts = Arc::new(AtomicUsize::new(0));
    let connector = Arc::new(FlakySlowConnector {
        inner: FakeConnector {
            node: "desktop".into(),
            agent: "controller".into(),
            title: None,
            kind: Some("claude".into()),
            activity: activity.clone(),
            hub: hub.clone(),
        },
        fail_reply_syncs: fail_reply_syncs.clone(),
        slow_poll: slow_poll.clone(),
        reply_sync_attempts: reply_sync_attempts.clone(),
    });

    let specs = vec![WorkspaceSpec::local(&dir.0).unwrap()];
    let (mut ui, mut app) = new_app(false, specs, host);
    app.set_agents_connector(connector);
    ui.set_viewport(1280.0, 800.0, 1.0);
    let mut platform = HeadlessPlatform::default();
    let mut now = 0.0;
    let mut tick = |app: &mut App, ui: &mut Ui, dt: f64, wait_ms: u64| {
        if wait_ms > 0 {
            std::thread::sleep(Duration::from_millis(wait_ms));
        }
        now += dt;
        ui.set_time(now);
        app.service(&mut ui.cx, &mut platform);
        ui.frame(now, &mut |cx| app.view(cx));
    };

    tick(&mut app, &mut ui, 0.1, 0);
    app.handle(&mut ui.cx, Msg::TogglePanel(Panel::Agents));
    for _ in 0..8 {
        tick(&mut app, &mut ui, 0.25, 25);
    }
    app.handle(&mut ui.cx, Msg::Agents(taco_app::AgentsMsg::Select(0)));
    for _ in 0..4 {
        tick(&mut app, &mut ui, 0.25, 25);
    }

    // Start `taco_edit_file` in the background (waiting for approval).
    let hub_bg = hub.clone();
    let tok_bg = token.clone();
    let call = std::thread::spawn(move || {
        hub_bg.call_tool(
            &tok_bg,
            "taco_edit_file",
            &json!({"path": "README.md", "edits": [{"old_text": "# Demo", "new_text": "# Agent Demo"}]}),
        )
    });

    // Pump until the approval card arrives.
    let mut action_id = None;
    for _ in 0..40 {
        tick(&mut app, &mut ui, 0.1, 25);
        if let Some(p) = app.pending_ui_actions_for("desktop", "controller").first() {
            action_id = Some(p.id.clone());
            break;
        }
    }
    let action_id = action_id.expect("approval card should appear");

    // Advance virtual time so a slow background poll starts right before clicking AllowSession.
    tick(&mut app, &mut ui, 1.0, 0);

    // Click "Allow for this session" while the slow poll is still in flight; the next two
    // PresentSync calls carrying the reply will also fail transiently with timeouts.
    app.handle(
        &mut ui.cx,
        Msg::UiControl(UiControlMsg::AllowSession {
            node: "desktop".into(),
            agent: "controller".into(),
            id: action_id,
        }),
    );

    // Keep pumping frames; the reply must be retried after both simulated PresentSync timeouts
    // and delivered cleanly without leaving the MCP call hanging.
    let mut done = false;
    for _ in 0..80 {
        tick(&mut app, &mut ui, 0.1, 25);
        if call.is_finished() {
            done = true;
            break;
        }
    }
    assert!(done, "MCP call hung despite pumping frames after transient PresentSync failures");
    let res = call.join().unwrap().expect("taco_edit_file should succeed after retry");
    assert_eq!(res["ok"], true);
    assert_eq!(res["dirty"], true);
    assert_eq!(*fail_reply_syncs.lock().unwrap(), 0, "both simulated failures must have been hit");
    assert!(
        reply_sync_attempts.load(Ordering::Relaxed) >= 3,
        "expected >= 3 attempts (2 failed + 1 delivered), got {}",
        reply_sync_attempts.load(Ordering::Relaxed)
    );

    // Once acknowledged, subsequent polls must NOT resend the delivered reply.
    slow_poll.store(false, Ordering::Relaxed);
    let attempts_after_ack = reply_sync_attempts.load(Ordering::Relaxed);
    for _ in 0..6 {
        tick(&mut app, &mut ui, 1.0, 20);
    }
    assert_eq!(
        reply_sync_attempts.load(Ordering::Relaxed),
        attempts_after_ack,
        "acknowledged reply must not be resent on subsequent polls"
    );
}

/// A remote workspace on a local folder that does not answer when Cargo.toml is read.
struct Remote(LocalWorkspace);

impl Workspace for Remote {
    fn list(&self, dir: &Path) -> std::io::Result<Vec<PathBuf>> {
        self.0.list(dir)
    }

    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        if path == Path::new("Cargo.toml") {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "the device does not answer"));
        }
        self.0.read(path)
    }

    fn write(&self, path: &Path, contents: &[u8]) -> std::io::Result<()> {
        self.0.write(path, contents)
    }
}

#[test]
fn an_agent_creates_no_file_where_a_remote_workspace_may_hold_one() {
    let remote =
        |dir: &Path| WorkspaceSpec::remote("laptop".into(), Rc::new(Remote(LocalWorkspace::open(dir).unwrap())));
    let machine = "[agents]\nui_control = \"auto\"\n";
    let mut h = Harness::new_in("create-remote", false, Duration::from_secs(10), None, machine, remote);
    for (path, reason) in
        [("README.md", "already exists"), ("src", "already exists"), ("Cargo.toml", "cannot check whether")]
    {
        let call = h.spawn_tool("taco_create_file", json!({"path": path, "content": "new"}));
        let answer = h.finish_tool(call);
        assert!(answer.as_ref().is_err_and(|e| e.contains(reason)), "{path}: {answer:?}");
    }
    let kept = std::fs::read_to_string(h.dir.0.join("Cargo.toml")).unwrap();
    assert!(kept.contains("demo"), "the file that could not be read lost its text");
    let call = h.spawn_tool("taco_create_file", json!({"path": "notes.md", "content": "new"}));
    h.finish_tool(call).unwrap();
    assert_eq!(std::fs::read_to_string(h.dir.0.join("notes.md")).unwrap(), "new");
}
