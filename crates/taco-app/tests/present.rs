//! Headless UI tests for agent presentation (`docs/agent-present.md`):
//! a fake `AgentsConnector` backed by `PresentHub` delivers presentation commands over the real
//! polling path (`AgentRequest::PresentSync`), and assertions check the accessibility tree, editor
//! state, decoration edit tracking, off-screen chips, follow toggle, and dismiss action.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use taco_agents::{
    AgentRequest, AgentResponse, AgentSnapshot, AgentStatus, AgentsConnector, NodeInfo, PRESENT_PROTOCOL_VERSION,
    PresentHub,
};
use taco_app::{App, HostPaths, Panel, WorkspaceSpec, new_app};
use taco_platform::Platform;
use taco_platform::headless::HeadlessPlatform;
use taco_ui::{A11yTree, Button, Id, Modifiers, Role, TextInput, Toggled, Ui};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-present-ui-{tag}-{}-{k}", std::process::id()));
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

fn demo_project(tag: &str) -> TempDir {
    let d = TempDir::new(tag);
    d.write("Cargo.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n");
    let mut main_rs = String::from("fn main() {\n    let total = sum(10);\n    println!(\"{total}\");\n}\n\n");
    main_rs.push_str(
        "fn sum(n: u32) -> u32 {\n    let mut acc = 0;\n    for i in 0..n {\n        acc += i;\n    }\n    acc\n}\n",
    );
    for i in 13..=80 {
        main_rs.push_str(&format!("// filler line {i}\n"));
    }
    d.write("src/main.rs", &main_rs);
    d.write("src/helper.rs", "pub fn double(x: u32) -> u32 {\n    x * 2\n}\n");
    d
}

fn quiet_host() -> HostPaths {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("taco-present-host-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let machine = dir.join("machine.toml");
    std::fs::write(&machine, "auto_save = false\n[lsp]\nrust = \"off\"\n").unwrap();
    HostPaths { group: None, machine: Some(machine), identity: None }
}

/// Fake connector backed by the real node-side `PresentHub`.
struct FakePresentConnector {
    node: String,
    agent: String,
    hub: Arc<PresentHub>,
}

impl AgentsConnector for FakePresentConnector {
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
                status: AgentStatus::Idle,
                task: Some("Walk through src/main.rs".into()),
                changed_files: vec!["src/main.rs".into()],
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
    _dir: TempDir,
    /// The session's worktree: a copy of the project whose `src/main.rs` the agent changed.
    worktree: TempDir,
}

impl Harness {
    fn new(tag: &str) -> Self {
        Self::with_viewport(tag, (1280.0, 800.0), false)
    }

    fn phone(tag: &str) -> Self {
        Self::with_viewport(tag, (412.0, 915.0), true)
    }

    fn with_viewport(tag: &str, size: (f32, f32), touch: bool) -> Self {
        let dir = demo_project(tag);
        let worktree = demo_project(&format!("{tag}-worktree"));
        let session_main = std::fs::read_to_string(worktree.0.join("src/main.rs")).unwrap();
        worktree.write("src/main.rs", &format!("// changed in the session\n{session_main}"));
        let hub = Arc::new(PresentHub::new());
        let token = hub.register("guide", dir.0.clone(), worktree.0.clone(), "agent/guide".into());
        let connector =
            Arc::new(FakePresentConnector { node: "desktop".into(), agent: "guide".into(), hub: hub.clone() });
        let specs = vec![WorkspaceSpec::local(&dir.0).unwrap()];
        let (mut ui, mut app) = new_app(touch, specs, quiet_host());
        app.set_agents_connector(connector);
        ui.set_viewport(size.0, size.1, 1.0);
        let mut h = Harness {
            ui,
            app,
            now: 0.0,
            platform: Box::new(HeadlessPlatform::default()),
            hub,
            token,
            _dir: dir,
            worktree,
        };
        h.frames(2);
        if touch && size.0 < 600.0 {
            h.app.handle(&mut h.ui.cx, taco_app::Msg::PhonePanel(Panel::Agents.id().to_owned()));
        } else {
            h.app.handle(&mut h.ui.cx, taco_app::Msg::TogglePanel(Panel::Agents));
        }
        h.pump_polls();
        h
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.now += 0.25;
            self.ui.set_time(self.now);
            self.app.service(&mut self.ui.cx, &mut *self.platform);
            let app = &mut self.app;
            self.ui.frame(self.now, &mut |cx| app.view(cx));
        }
    }

    /// Advances UI clock and waits briefly for background poll threads to deliver updates.
    fn pump_polls(&mut self) {
        for _ in 0..8 {
            self.now += 0.35;
            self.ui.set_time(self.now);
            self.app.service(&mut self.ui.cx, &mut *self.platform);
            let app = &mut self.app;
            self.ui.frame(self.now, &mut |cx| app.view(cx));
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn call_tool(&self, name: &str, args: serde_json::Value) -> Result<serde_json::Value, String> {
        self.hub.call_tool(&self.token, name, &args)
    }

    /// The absolute path of `rel` in the editor's workspace, as the device reports its root: the
    /// way an agent names a workspace file rather than its own worktree's.
    fn ws(&self, rel: &str) -> String {
        let root = self.app.ui_snapshot(&self.ui.cx).workspace_root.expect("a workspace is open");
        format!("{root}/{rel}")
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
fn open_file_reveals_position_and_moves_cursor() {
    let mut h = Harness::new("open-cursor");
    let res = h.call_tool("taco_open_file", json!({"path": h.ws("src/main.rs"), "line": 7, "column": 5})).unwrap();
    assert_eq!(res["path"], "src/main.rs");
    h.pump_polls();

    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("src/main.rs"));
    let ui = h.app.ui_snapshot(&h.ui.cx);
    let editor = ui.editors.iter().find(|e| e.active_file.as_deref() == Some("src/main.rs")).unwrap();
    assert_eq!(editor.cursor, Some((7, 5)));

    // Calling taco_ui_state after sync reports the live open file and cursor back to the agent.
    let state = h.call_tool("taco_ui_state", json!({})).unwrap();
    assert_eq!(state["connected"], true);
    assert_eq!(state["ui"]["active_file"], "src/main.rs");
    assert_eq!(state["ui"]["editors"][0]["cursor"], json!([7, 5]));
}

/// The editor's view of `path`: scroll top, height, and the top and bottom of a 1-based line.
fn view_of(h: &Harness, path: &str, line: usize) -> (f64, f64, f64, f64) {
    let editor = h.app.live().unwrap().buffer(path).expect("open buffer").editor;
    h.ui.cx.read(&editor, |e| {
        let top = e.view.line_top(line - 1);
        (e.view.scroll_top(), e.view.height as f64, top, top + e.view.line_height(line - 1) as f64)
    })
}

#[test]
fn an_opened_line_lands_in_the_top_third_and_a_highlighted_range_from_it_is_shown_whole() {
    let mut h = Harness::new("reveal-third");
    let long: String = (1..=400).map(|i| format!("// line {i}\n")).collect();
    h._dir.write("src/long.rs", &long);
    let path = h.ws("src/long.rs");

    // A line far below the window goes to its top third, not to its bottom edge.
    h.call_tool("taco_open_file", json!({"path": path, "line": 200})).unwrap();
    h.pump_polls();
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("src/long.rs"));
    let (scroll, height, top, _) = view_of(&h, "src/long.rs", 200);
    let editor_rect = h.ui.rect_of(taco_app::ids::editor("src/long.rs")).expect("the tab's text area is laid out");
    assert_eq!(height, editor_rect.h as f64, "the view has the tab's own size");
    let y = top - scroll;
    assert!(y > 0.0 && y <= height / 3.0, "line 200 at {y} px of a {height} px window");
    let rows = (height / (top / 199.0)) as usize;

    // A highlight from that line down, longer than the two thirds under it, is shown whole.
    let end = 200 + rows * 4 / 5;
    h.call_tool(
        "taco_highlight",
        json!({"path": path, "ranges": [{"start_line": 200, "end_line": end}], "style": "box", "tone": "note"}),
    )
    .unwrap();
    h.pump_polls();
    let (scroll, height, top, _) = view_of(&h, "src/long.rs", 200);
    let (_, _, _, bottom) = view_of(&h, "src/long.rs", end);
    assert!(top >= scroll && bottom <= scroll + height, "lines 200..={end} in {scroll}..{}", scroll + height);

    // A line on screen already does not move the view.
    h.call_tool("taco_open_file", json!({"path": path, "line": 205})).unwrap();
    h.pump_polls();
    assert_eq!(view_of(&h, "src/long.rs", 205).0, scroll);

    // A line above the window goes to the top third as well.
    h.call_tool("taco_open_file", json!({"path": path, "line": 40})).unwrap();
    h.pump_polls();
    let (scroll, height, top, _) = view_of(&h, "src/long.rs", 40);
    let y = top - scroll;
    assert!(y > 0.0 && y <= height / 3.0, "line 40 at {y} px of a {height} px window");

    // A range taller than the window starts at its top.
    h.call_tool(
        "taco_highlight",
        json!({"path": path, "ranges": [{"start_line": 40, "end_line": 40 + rows * 2}], "style": "box", "tone": "note"}),
    )
    .unwrap();
    h.pump_polls();
    let (scroll, _, top, _) = view_of(&h, "src/long.rs", 40);
    assert_eq!(scroll, top);

    // A highlight that does not start on the caret's line leaves the view where it is.
    h.call_tool(
        "taco_highlight",
        json!({"path": path, "ranges": [{"start_line": 300, "end_line": 310}], "style": "box", "tone": "note"}),
    )
    .unwrap();
    h.pump_polls();
    assert_eq!(view_of(&h, "src/long.rs", 40).0, scroll);
}

#[test]
fn a_worktree_path_opens_the_sessions_version_in_a_marked_read_only_tab() {
    let mut h = Harness::new("session-file");
    let res = h.call_tool("taco_open_file", json!({"path": "src/main.rs", "line": 2, "column": 5})).unwrap();
    assert_eq!(res["scope"], "session");
    h.pump_polls();

    // The tab holds the session's text, not the workspace's, and its name says whose it is.
    let id = taco_app::session_tab_id("desktop", "guide", "src/main.rs");
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some(id.as_str()));
    let editor = h.app.live().unwrap().buffer(&id).expect("the session's tab").editor;
    let text = h.ui.cx.read(&editor, |e| e.doc.text());
    assert!(text.starts_with("// changed in the session\n"), "{text}");
    assert!(h.app.live().unwrap().buffer("src/main.rs").is_none(), "the workspace's file stays closed");
    let tree = h.tree();
    assert!(
        tree.by_role(Role::Tab).iter().any(|n| n.label().is_some_and(|l| l.starts_with("main.rs (session guide)"))),
        "{}",
        tree.dump()
    );
    assert!(tree.audit().is_empty(), "{:?}", tree.audit());
    let ui = h.app.ui_snapshot(&h.ui.cx);
    let tab = ui.editor_groups.iter().flat_map(|g| &g.tabs).find(|t| t.path == id).expect("tab in the UI state");
    assert_eq!(tab.kind, "session_file");
    let editor_view = ui.editors.iter().find(|e| e.active_file.as_deref() == Some(id.as_str())).unwrap();
    assert_eq!(editor_view.cursor, Some((2, 5)));

    // A highlight on the worktree path lands in that tab.
    let hl = h
        .call_tool(
            "taco_highlight",
            json!({"path": "src/main.rs", "ranges": [{"start_line": 1}], "style": "box", "tone": "note", "label": "new line"}),
        )
        .unwrap();
    h.pump_polls();
    assert_eq!(h.app.present_highlight_char_ranges(&h.ui.cx, hl["ids"][0].as_str().unwrap()).len(), 1);

    // The person cannot change or save it: the change reaches the workspace through the review.
    h.ui.set_focus(Some(taco_app::ids::editor(&id)));
    h.frames(1);
    h.ui.text_input(&TextInput::Insert("typed ".into()));
    h.frames(2);
    assert_eq!(h.ui.cx.read(&editor, |e| e.doc.text()), text);
    h.app.run_command(&mut h.ui.cx, "file.save");
    h.frames(2);
    assert!(!h.worktree.0.join("session:guide@desktop").exists() && !h._dir.0.join("session:guide@desktop").exists());

    // Opening it again after the agent changed the file shows the new text in the same tab.
    h.worktree.write("src/main.rs", "fn main() {}\n");
    h.call_tool("taco_open_file", json!({"path": "src/main.rs"})).unwrap();
    h.pump_polls();
    assert_eq!(h.ui.cx.read(&editor, |e| e.doc.text()), "fn main() {}\n");

    // Paths outside the worktree and the workspace are refused.
    for outside in ["../other/src/main.rs", "/etc/hostname"] {
        let err = h.call_tool("taco_open_file", json!({"path": outside})).unwrap_err();
        assert!(err.contains("outside the session's worktree"), "{outside}: {err}");
    }
}

#[test]
fn highlight_anchors_as_decoration_moves_with_edits_and_clears() {
    let mut h = Harness::new("highlight");
    h.call_tool("taco_open_file", json!({"path": h.ws("src/main.rs"), "line": 1, "column": 1})).unwrap();
    let res = h
        .call_tool(
            "taco_highlight",
            json!({
                "path": h.ws("src/main.rs"),
                "ranges": [{"start_line": 2, "end_line": 2, "start_column": 5, "end_column": 14}],
                "style": "underline",
                "tone": "warning",
                "label": "check total"
            }),
        )
        .unwrap();
    let hid = res["ids"][0].as_str().unwrap().to_owned();
    h.pump_polls();

    let before = h.app.present_highlight_char_ranges(&h.ui.cx, &hid);
    assert_eq!(before.len(), 1);
    assert!(!h.app.is_present_off_screen(&hid));

    // Accessible note is present in the accessibility tree and passes audit.
    let tree = h.tree();
    assert!(
        tree.by_role(Role::Note)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.contains("guide") && l.contains("check total"))),
        "highlight note missing:\n{}",
        tree.dump()
    );
    assert!(tree.audit().is_empty(), "{:?}", tree.audit());

    // Typing at the top of the file shifts the anchored decoration range forward. The agent's
    // open left the keyboard where it was, so the person moves it into the editor first.
    h.ui.set_focus(Some(taco_app::ids::editor("src/main.rs")));
    h.frames(1);
    h.ui.text_input(&TextInput::Insert("/* header */\n".into()));
    h.frames(3);
    let after = h.app.present_highlight_char_ranges(&h.ui.cx, &hid);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].start, before[0].start + "/* header */\n".len());
    assert_eq!(after[0].end, before[0].end + "/* header */\n".len());

    // Clearing removes the highlight and its accessible note.
    h.call_tool("taco_clear", json!({"id": hid})).unwrap();
    h.pump_polls();
    assert!(h.app.present_highlight_char_ranges(&h.ui.cx, &hid).is_empty());
    assert!(
        !h.tree().by_role(Role::Note).iter().any(|n| n.label().is_some_and(|l| l.contains("check total"))),
        "cleared highlight still present"
    );
}

#[test]
fn mark_on_element_and_text_range_and_element_not_found() {
    let mut h = Harness::new("marks");
    h.call_tool("taco_open_file", json!({"path": h.ws("src/main.rs"), "line": 6, "column": 1})).unwrap();
    h.pump_polls();

    // Unknown element name returns an error listing valid element names.
    let err = h.call_tool("taco_mark", json!({"target": {"type": "element", "name": "MissingWidget"}})).unwrap_err();
    assert!(err.contains("Explorer"), "error should list valid panels: {err}");
    assert!(err.contains("src/main.rs"), "error should list open tab: {err}");

    // Pixel coordinates are rejected.
    let px_err = h.call_tool("taco_mark", json!({"target": {"x": 10, "y": 20}})).unwrap_err();
    assert!(px_err.to_ascii_lowercase().contains("pixel"), "{px_err}");

    // Mark a named panel and a text range.
    let m_panel = h
        .call_tool(
            "taco_mark",
            json!({"target": {"type": "element", "kind": "panel", "name": "Explorer"}, "label": "Project tree"}),
        )
        .unwrap();
    let m_range = h
        .call_tool(
            "taco_mark",
            json!({
                "target": {"type": "range", "path": h.ws("src/main.rs"), "start_line": 6, "end_line": 9},
                "tone": "note",
                "label": "loop range"
            }),
        )
        .unwrap();
    let panel_id = m_panel["ids"][0].as_str().unwrap().to_owned();
    let range_id = m_range["ids"][0].as_str().unwrap().to_owned();
    h.pump_polls();

    assert!(!h.app.is_present_off_screen(&panel_id));
    assert!(!h.app.is_present_off_screen(&range_id));

    let tree = h.tree();
    let notes: Vec<String> = tree.by_role(Role::Note).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert!(
        notes.iter().any(|l| l.contains("guide") && l.contains("Project tree") && l.contains("Explorer")),
        "{notes:?}"
    );
    assert!(
        notes.iter().any(|l| l.contains("guide") && l.contains("loop range") && l.contains("src/main.rs")),
        "{notes:?}"
    );
    assert!(tree.audit().is_empty(), "{:?}", tree.audit());

    // Dismiss marks clears both in one click.
    h.click(Id::new("agent-present-dismiss"));
    let tree = h.tree();
    assert!(
        !tree.by_role(Role::Note).iter().any(|n| n.label().is_some_and(|l| l.contains("Agent mark by guide"))),
        "dismiss should clear all marks:\n{}",
        tree.dump()
    );
}

#[test]
fn off_screen_targets_hide_overlay_and_show_off_screen_chip() {
    let mut h = Harness::new("off-screen");
    h.call_tool("taco_open_file", json!({"path": "src/main.rs", "line": 1, "column": 1})).unwrap();
    h.pump_polls();

    // Mark a hidden panel (Terminal is closed by default) and a far-down line (line 75 is scrolled out of view).
    let m_panel = h
        .call_tool(
            "taco_mark",
            json!({"target": {"type": "element", "kind": "panel", "name": "Terminal"}, "label": "check output"}),
        )
        .unwrap();
    let m_far = h
        .call_tool(
            "taco_mark",
            json!({
                "target": {"type": "range", "path": "src/main.rs", "start_line": 75, "end_line": 76},
                "label": "bottom note"
            }),
        )
        .unwrap();
    let p_id = m_panel["ids"][0].as_str().unwrap().to_owned();
    let f_id = m_far["ids"][0].as_str().unwrap().to_owned();
    h.pump_polls();

    assert!(h.app.is_present_off_screen(&p_id));
    assert!(h.app.is_present_off_screen(&f_id));

    let tree = h.tree();
    // Neither off-screen mark has a visible overlay Note.
    assert!(
        !tree
            .by_role(Role::Note)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.contains("check output") || l.contains("bottom note"))),
        "off-screen marks must not render overlay notes"
    );
    // Both show an "off screen" chip in the agent's chat/marks strip.
    let buttons: Vec<String> = tree.by_role(Role::Button).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert!(buttons.iter().any(|l| l.contains("check output") && l.contains("off screen")), "{buttons:?}");
    assert!(buttons.iter().any(|l| l.contains("bottom note") && l.contains("off screen")), "{buttons:?}");
    assert!(tree.audit().is_empty(), "{:?}", tree.audit());

    // Opening Terminal brings the panel mark back on screen automatically.
    h.app.handle(&mut h.ui.cx, taco_app::Msg::TogglePanel(Panel::Terminal));
    h.frames(4);
    assert!(!h.app.is_present_off_screen(&p_id));
    assert!(
        h.tree().by_role(Role::Note).iter().any(|n| n.label().is_some_and(|l| l.contains("check output"))),
        "panel mark should reappear once Terminal is opened"
    );
}

#[test]
fn show_diff_opens_read_only_diff_and_follow_toggle_gates_delivery() {
    let mut h = Harness::new("diff-follow");

    // Open a diff via taco_show_diff.
    let diff = h
        .call_tool(
            "taco_show_diff",
            json!({
                "path": "src/main.rs",
                "old_text": "for i in 0..n {\n",
                "new_text": "for i in 0..=n {\n"
            }),
        )
        .unwrap();
    let did = diff["ids"][0].as_str().unwrap().to_owned();
    h.pump_polls();

    let tree = h.tree();
    assert!(
        tree.by_role(Role::Region).iter().any(|n| n.label().is_some_and(|l| l.contains("Diff by guide"))),
        "agent diff region missing:\n{}",
        tree.dump()
    );
    assert!(tree.find(Role::Button, "Close diff").is_some());
    assert!(tree.audit().is_empty(), "{:?}", tree.audit());

    // Clear removes the diff view.
    h.call_tool("taco_clear", json!({"id": did})).unwrap();
    h.pump_polls();
    assert!(h.tree().find(Role::Button, "Close diff").is_none());

    // Toggle "Follow agent" off: new commands are not applied while unfollowed.
    let tree = h.tree();
    let follow_btn = tree.find(Role::Button, "Follow agent").expect("Follow agent toggle");
    assert_eq!(follow_btn.toggled(), Some(Toggled::True));
    h.click(Id::new("agent-present-follow"));
    let tree = h.tree();
    let follow_btn = tree.find(Role::Button, "Follow agent").expect("Follow agent toggle");
    assert_eq!(follow_btn.toggled(), Some(Toggled::False));

    h.call_tool("taco_open_file", json!({"path": h.ws("src/helper.rs"), "line": 1, "column": 1})).unwrap();
    h.pump_polls();
    assert_ne!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("src/helper.rs"));
}

#[test]
fn phone_portrait_chat_shows_marks_off_screen_chips_and_dismisses() {
    let mut h = Harness::phone("phone-marks");
    // Phone Agents panel shows the selected session's chat directly with the session dropdown.
    assert!(h.tree().find(Role::Group, "Chat with guide").is_some(), "{}", h.tree().dump());
    assert!(h.tree().find(Role::Button, "Session: guide on desktop").is_some());
    assert_eq!(h.tree().find(Role::Button, "Follow agent").and_then(|n| n.toggled()), Some(Toggled::True));

    let m_range = h
        .call_tool(
            "taco_mark",
            json!({
                "target": {"type": "range", "path": "src/main.rs", "start_line": 6, "end_line": 9},
                "tone": "warning",
                "label": "check loop bound"
            }),
        )
        .unwrap();
    let m_panel = h
        .call_tool(
            "taco_mark",
            json!({"target": {"type": "element", "kind": "panel", "name": "Explorer"}, "label": "project files"}),
        )
        .unwrap();
    let range_id = m_range["ids"][0].as_str().unwrap().to_owned();
    let panel_id = m_panel["ids"][0].as_str().unwrap().to_owned();
    h.pump_polls();

    // On phone while viewing the Agents panel, Editor and Explorer are off screen.
    assert!(h.app.is_present_off_screen(&range_id));
    assert!(h.app.is_present_off_screen(&panel_id));
    let tree = h.tree();
    assert!(tree.find(Role::Button, "Dismiss marks").is_some());
    let buttons: Vec<String> = tree.by_role(Role::Button).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert!(buttons.iter().any(|l| l.contains("check loop bound") && l.contains("off screen")), "{buttons:?}");
    assert!(buttons.iter().any(|l| l.contains("project files") && l.contains("off screen")), "{buttons:?}");
    assert!(tree.audit().is_empty(), "{:?}", tree.audit());

    // Dismissing marks clears the strip and hides Dismiss marks.
    h.click(Id::new("agent-present-dismiss"));
    assert!(h.tree().find(Role::Button, "Dismiss marks").is_none());
    assert!(h.tree().audit().is_empty(), "{:?}", h.tree().audit());
}
