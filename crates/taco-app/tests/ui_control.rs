//! Headless UI tests for Phase 3 agent UI control (`docs/agent-present.md` §3) and the upgraded
//! long-line diff view (Finding #2).
//!
//! Uses the real `PresentHub` request-reply path over `AgentRequest::PresentSync` with a
//! background caller thread (matching the live MCP server) while the headless `App` pumps frames,
//! shows approval cards in the chat, executes commands/settings/file edits, and returns replies.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use taco_agents::{
    AgentRequest, AgentResponse, AgentSnapshot, AgentStatus, AgentsConnector, NodeInfo, PRESENT_PROTOCOL_VERSION,
    PresentHub,
};
use taco_app::{AgentUiControl, App, HostPaths, MenuKind, Msg, Panel, WorkspaceSpec, new_app};
use taco_platform::Platform;
use taco_platform::headless::HeadlessPlatform;
use taco_ui::{A11yTree, Button, Id, Modifiers, Role, Toggled, Ui};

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
                kinds: vec!["fake".into()],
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
                title: None,
            }]),
            AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
            AgentRequest::Activity { since, .. } => AgentResponse::Activity { lines: Vec::new(), next: *since },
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
    token: String,
    dir: TempDir,
    _host_dir: TempDir,
}

impl Harness {
    fn new(tag: &str, extra_machine_toml: &str) -> Self {
        let dir = TempDir::new(tag);
        dir.write("Cargo.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n");
        dir.write("src/main.rs", "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n");
        dir.write("README.md", "# Demo\n\nHello world.\n");

        let host_dir = TempDir::new(&format!("{tag}-host"));
        let machine = host_dir.0.join("machine.toml");
        let group = host_dir.0.join("group.toml");
        std::fs::write(&machine, format!("auto_save = false\n[lsp]\nrust = \"off\"\n{extra_machine_toml}")).unwrap();
        std::fs::write(&group, "").unwrap();
        let host = HostPaths { group: Some(group), machine: Some(machine), identity: None };

        let hub = Arc::new(PresentHub::with_action_timeout(Duration::from_secs(10)));
        let token = hub.register("helper", dir.0.clone(), dir.0.clone(), "agent/helper".into());
        let connector = Arc::new(FakeConnector { node: "desktop".into(), agent: "helper".into(), hub: hub.clone() });

        let specs = vec![WorkspaceSpec::local(&dir.0).unwrap()];
        let (mut ui, mut app) = new_app(false, specs, host);
        app.set_agents_connector(connector);
        ui.set_viewport(1280.0, 800.0, 1.0);

        let mut h = Harness {
            ui,
            app,
            now: 0.0,
            platform: Box::new(HeadlessPlatform::default()),
            hub,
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
    assert!(h.dir.0.join("src/notes.txt").exists());
    assert!(h.app.live().unwrap().buffer("src/notes.txt").is_some());

    let call = h.spawn_tool("taco_rename_path", json!({"from": "src/notes.txt", "to": "src/renamed.txt"}));
    let res = h.finish_tool(call).unwrap();
    assert_eq!(res["ok"], true);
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
