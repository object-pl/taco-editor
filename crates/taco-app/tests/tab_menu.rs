//! Headless UI tests for the editor tab context menu, pinned tabs, bulk close flows
//! (with pinned and dirty tabs), pin persistence in session state, command palette entries,
//! keyboard Shift+F10, and touch long-press.

use std::path::PathBuf;

use taco_app::{App, HostPaths, Msg, TabMsg, WorkspaceSpec, ids, new_app};
use taco_platform::headless::HeadlessPlatform;
use taco_render::Primitive;
use taco_ui::{A11yTree, Button, Id, Keystroke, Modifiers, Role, TextInput, Touch, TouchPhase, Ui};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-tab-menu-{tag}-{}-{n}-{k}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn write_str(&self, path: &str, contents: &str) {
        let full = self.0.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, contents).unwrap();
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.0.join(path)).unwrap().replace("\r\n", "\n")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn project(tag: &str) -> TempDir {
    let d = TempDir::new(tag);
    d.write_str("Cargo.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n");
    d.write_str("README.md", "# Demo\n\nA small project.\n");
    d.write_str("src/main.rs", "fn main() {\n    println!(\"hello\");\n}\n");
    d.write_str("src/lib.rs", "pub fn answer() -> u32 {\n    42\n}\n");
    d.write_str("src/util/mod.rs", "pub fn helper() -> u32 {\n    7\n}\n");
    d
}

fn host_in(tag: &str) -> (HostPaths, TempDir) {
    let d = TempDir::new(tag);
    let machine = d.0.join("machine.toml");
    std::fs::write(&machine, "auto_save = false\n[lsp]\nrust = \"off\"\n").unwrap();
    (HostPaths { group: None, machine: Some(machine), identity: None }, d)
}

struct Harness {
    ui: Ui,
    app: App,
    now: f64,
    platform: HeadlessPlatform,
}

impl Harness {
    fn build(dir: &TempDir, host: HostPaths, size: (f32, f32), touch: bool) -> Harness {
        let (mut ui, app) = new_app(touch, vec![WorkspaceSpec::local(&dir.0).unwrap()], host);
        ui.set_viewport(size.0, size.1, 1.0);
        let mut h = Harness { ui, app, now: 0.0, platform: HeadlessPlatform::default() };
        h.frames(4);
        h
    }

    fn desktop(dir: &TempDir, host: HostPaths) -> Harness {
        Harness::build(dir, host, (1280.0, 800.0), false)
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.now += 0.05;
            self.ui.set_time(self.now);
            self.app.service(&mut self.ui.cx, &mut self.platform);
            let app = &mut self.app;
            self.ui.frame(self.now, &mut |cx| app.view(cx));
        }
    }

    fn advance(&mut self, dt: f64) {
        self.now += dt;
        self.ui.set_time(self.now);
        self.app.service(&mut self.ui.cx, &mut self.platform);
        let app = &mut self.app;
        self.ui.frame(self.now, &mut |cx| app.view(cx));
    }

    fn tree(&self) -> A11yTree {
        self.ui.accessibility()
    }

    fn tab_labels(&self) -> Vec<String> {
        self.tree().by_role(Role::Tab).iter().filter_map(|n| n.label().map(str::to_owned)).collect()
    }

    fn tab_id(&self, pane: &str, path: &str) -> Id {
        ids::tabs_in(pane).with("strip").with(path)
    }

    fn open(&mut self, path: &str) {
        self.app.handle(&mut self.ui.cx, Msg::Open(path.to_owned()));
        self.frames(4);
    }

    /// Whether the last frame drew the focus outline around the element.
    fn has_outline(&self, id: Id) -> bool {
        let (at, focus) = (self.ui.rect_of(id).expect("the element is shown"), self.ui.cx.theme.focus);
        self.ui
            .scene()
            .primitives()
            .any(|p| matches!(p, Primitive::Border { rect, color, .. } if rect == &at && color == &focus))
    }

    fn right_click(&mut self, id: Id) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", self.tree().dump()));
        self.ui.pointer_down(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Secondary, Modifiers::NONE, false);
        self.ui.pointer_up(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Secondary, Modifiers::NONE, false);
        self.frames(4);
    }

    fn click_accessible(&mut self, role: Role, label: &str) {
        let t = self.tree();
        let node = t.expect(role, label);
        let b = node.bounds().unwrap_or_else(|| panic!("no bounds for {role:?} {label:?}\n{}", t.dump()));
        let (x, y) = (((b.x0 + b.x1) * 0.5) as f32, ((b.y0 + b.y1) * 0.5) as f32);
        self.ui.pointer_down(x, y, Button::Primary, Modifiers::NONE, false);
        self.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
        self.frames(4);
    }

    fn key(&mut self, keys: &str) {
        self.ui.key_down(&Keystroke::parse(keys).unwrap(), None);
        self.frames(4);
    }

    fn type_text(&mut self, s: &str) {
        self.ui.text_input(&TextInput::Insert(s.into()));
        self.frames(4);
    }

    fn run_palette(&mut self, query: &str) {
        self.key("ctrl-shift-p");
        self.type_text(query);
        self.key("enter");
    }

    fn assert_a11y_clean(&self) {
        let t = self.tree();
        t.validate().unwrap_or_else(|e| panic!("a11y tree invalid: {e}\n{}", t.dump()));
        assert!(t.audit().is_empty(), "a11y audit failed: {:?}\n{}", t.audit(), t.dump());
        assert!(self.ui.audit_accessibility().is_empty(), "{:?}", self.ui.audit_accessibility());
    }
}

#[test]
fn right_click_menu_lists_all_entries_in_order_and_acts_on_clicked_tab() {
    let dir = project("order");
    let (host, _host_dir) = host_in("order-host");
    let mut h = Harness::desktop(&dir, host);

    h.open("Cargo.toml");
    h.open("README.md");
    h.open("src/main.rs");
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("src/main.rs"));

    // Right-clicking an inactive tab opens the menu for THAT tab without switching active tab.
    h.right_click(h.tab_id("editor", "README.md"));
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("src/main.rs"));

    let t = h.tree();
    // The items of this menu, not the titles of the menu bar, which are menu items as well.
    let items: Vec<String> = t
        .expect(Role::Menu, "Tab actions")
        .children()
        .iter()
        .filter(|n| n.role() == Role::MenuItem)
        .filter_map(|n| n.label().map(str::to_owned))
        .collect();
    assert_eq!(
        items,
        [
            "Close",
            "Close others",
            "Close to the right",
            "Close saved",
            "Close all",
            "Pin tab",
            "Copy path",
            "Copy relative path",
            "Reveal in Explorer",
            "Split right",
        ]
    );
    let tab_node = t.expect(Role::Tab, "README.md");
    assert!(tab_node.has_popup());
    assert_eq!(tab_node.is_expanded(), Some(true));
    h.assert_a11y_clean();

    // Choosing Close closes README.md (clicked), keeping main.rs (active) open and active.
    h.click_accessible(Role::MenuItem, "Close");
    assert_eq!(h.tab_labels(), ["Cargo.toml", "main.rs"]);
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("src/main.rs"));
    h.assert_a11y_clean();
}

#[test]
fn pin_and_unpin_tab_keeps_pinned_first_and_replaces_close_with_pin_button() {
    let dir = project("pin");
    let (host, _host_dir) = host_in("pin-host");
    let mut h = Harness::desktop(&dir, host);

    h.open("Cargo.toml");
    h.open("README.md");
    h.open("src/main.rs");
    assert_eq!(h.tab_labels(), ["Cargo.toml", "README.md", "main.rs"]);

    // Pin inactive README.md via right-click: moves to first position, active stays main.rs.
    h.right_click(h.tab_id("editor", "README.md"));
    h.click_accessible(Role::MenuItem, "Pin tab");
    assert_eq!(h.tab_labels(), ["README.md", "Cargo.toml", "main.rs"]);
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("src/main.rs"));
    assert!(h.app.is_tab_pinned("editor", "README.md"));

    // Pinned tab shows Unpin button instead of Close button.
    let t = h.tree();
    t.expect(Role::Button, "Unpin README.md");
    assert!(t.find(Role::Button, "Close README.md").is_none());
    t.expect(Role::Button, "Close Cargo.toml");
    h.assert_a11y_clean();

    // Pin a second tab (src/main.rs): joins the pinned section after README.md.
    h.right_click(h.tab_id("editor", "src/main.rs"));
    h.click_accessible(Role::MenuItem, "Pin tab");
    assert_eq!(h.tab_labels(), ["README.md", "main.rs", "Cargo.toml"]);

    // Right-clicking a pinned tab offers "Unpin tab" instead of "Pin tab".
    h.right_click(h.tab_id("editor", "README.md"));
    let t = h.tree();
    t.expect(Role::MenuItem, "Unpin tab");
    assert!(t.find(Role::MenuItem, "Pin tab").is_none());
    h.click_accessible(Role::MenuItem, "Unpin tab");
    assert!(!h.app.is_tab_pinned("editor", "README.md"));
    assert_eq!(h.tab_labels(), ["main.rs", "README.md", "Cargo.toml"]);
    h.tree().expect(Role::Button, "Close README.md");

    // Clicking the pin button directly on a pinned tab also unpins it.
    h.click_accessible(Role::Button, "Unpin main.rs");
    assert!(!h.app.is_tab_pinned("editor", "src/main.rs"));
    h.tree().expect(Role::Button, "Close main.rs");
    h.assert_a11y_clean();
}

#[test]
fn close_others_to_right_saved_and_all_keep_pinned_tabs_open() {
    let dir = project("bulk");
    let (host, _host_dir) = host_in("bulk-host");
    let mut h = Harness::desktop(&dir, host);

    // 1. Close to the right keeps pinned tabs open and closes only unpinned tabs to the right.
    h.open("Cargo.toml");
    h.open("README.md");
    h.open("src/main.rs");
    h.open("src/lib.rs");
    h.app.handle(&mut h.ui.cx, Msg::Tabs(TabMsg::Pin { pane: "editor".into(), tab: "Cargo.toml".into() }));
    h.frames(3);
    // Order: [Cargo.toml (pinned), README.md, main.rs, lib.rs]
    h.right_click(h.tab_id("editor", "README.md"));
    h.click_accessible(Role::MenuItem, "Close to the right");
    assert_eq!(h.tab_labels(), ["Cargo.toml", "README.md"]);

    // 2. Close to the right from a pinned tab also keeps later pinned tabs open.
    h.open("src/main.rs");
    h.open("src/lib.rs");
    h.app.handle(&mut h.ui.cx, Msg::Tabs(TabMsg::Pin { pane: "editor".into(), tab: "README.md".into() }));
    h.frames(3);
    // Order: [Cargo.toml (pinned), README.md (pinned), main.rs, lib.rs]
    h.right_click(h.tab_id("editor", "Cargo.toml"));
    h.click_accessible(Role::MenuItem, "Close to the right");
    assert_eq!(h.tab_labels(), ["Cargo.toml", "README.md"]);

    // 3. Close others on an inactive unpinned tab keeps pinned tabs + clicked tab.
    h.open("src/main.rs");
    h.open("src/lib.rs");
    h.open("src/util/mod.rs");
    // Order: [Cargo.toml (pinned), README.md (pinned), main.rs, lib.rs, mod.rs (active)]
    h.right_click(h.tab_id("editor", "src/lib.rs"));
    h.click_accessible(Role::MenuItem, "Close others");
    assert_eq!(h.tab_labels(), ["Cargo.toml", "README.md", "lib.rs"]);

    // 4. Close saved keeps pinned tabs (even clean) and dirty unpinned tabs open, closes clean unpinned tabs.
    h.open("src/main.rs");
    h.type_text("// dirty\n");
    // lib.rs is clean & unpinned; main.rs is dirty & unpinned; Cargo.toml & README.md are clean & pinned.
    h.right_click(h.tab_id("editor", "src/main.rs"));
    h.click_accessible(Role::MenuItem, "Close saved");
    assert_eq!(h.tab_labels(), ["Cargo.toml", "README.md", "main.rs"]);

    // 5. Close all closes remaining unpinned tabs (save main.rs first so it's clean) and keeps pinned tabs.
    h.key("ctrl-s");
    h.right_click(h.tab_id("editor", "src/main.rs"));
    h.click_accessible(Role::MenuItem, "Close all");
    assert_eq!(h.tab_labels(), ["Cargo.toml", "README.md"]);
    h.assert_a11y_clean();
}

#[test]
fn bulk_close_with_dirty_tabs_prompts_once_and_never_loses_edits() {
    let dir = project("dirty");
    let (host, _host_dir) = host_in("dirty-host");
    let mut h = Harness::desktop(&dir, host);

    h.open("Cargo.toml");
    h.app.handle(&mut h.ui.cx, Msg::Tabs(TabMsg::Pin { pane: "editor".into(), tab: "Cargo.toml".into() }));
    h.frames(3);
    h.open("README.md");
    h.type_text("DRAFT1 ");
    h.open("src/main.rs");
    h.type_text("// DRAFT2\n");
    h.open("src/lib.rs");
    assert_eq!(h.app.dirty_count(&h.ui.cx), 2);

    // Trigger Close all: one modal dialog appears listing both dirty files.
    h.right_click(h.tab_id("editor", "src/lib.rs"));
    h.click_accessible(Role::MenuItem, "Close all");
    assert!(h.app.close_confirm_open());
    let t = h.tree();
    t.expect(Role::Dialog, "Save changes?");
    t.expect(Role::Button, "Save and close");
    t.expect(Role::Button, "Discard changes");
    t.expect(Role::Button, "Cancel");
    h.assert_a11y_clean();

    // Cancel keeps all 4 tabs and both edits intact.
    h.click_accessible(Role::Button, "Cancel");
    assert!(!h.app.close_confirm_open());
    assert_eq!(h.tab_labels(), ["Cargo.toml", "README.md", "main.rs", "lib.rs"]);
    assert_eq!(h.app.dirty_count(&h.ui.cx), 2);

    // Save and close writes both dirty files to disk, closes all unpinned tabs, keeps pinned Cargo.toml.
    h.right_click(h.tab_id("editor", "src/lib.rs"));
    h.click_accessible(Role::MenuItem, "Close all");
    h.click_accessible(Role::Button, "Save and close");
    assert!(!h.app.close_confirm_open());
    assert_eq!(h.tab_labels(), ["Cargo.toml"]);
    assert_eq!(h.app.dirty_count(&h.ui.cx), 0);
    assert!(dir.read("README.md").starts_with("DRAFT1 "));
    assert!(dir.read("src/main.rs").starts_with("// DRAFT2\n"));

    // Discard changes drops unsaved edits without touching disk and keeps pinned Cargo.toml.
    h.open("README.md");
    h.type_text("DISCARD_ME ");
    h.open("src/lib.rs");
    h.type_text("// DISCARD_ME\n");
    assert_eq!(h.app.dirty_count(&h.ui.cx), 2);
    h.right_click(h.tab_id("editor", "README.md"));
    h.click_accessible(Role::MenuItem, "Close all");
    h.tree().expect(Role::Dialog, "Save changes?");
    h.click_accessible(Role::Button, "Discard changes");
    assert_eq!(h.tab_labels(), ["Cargo.toml"]);
    assert_eq!(h.app.dirty_count(&h.ui.cx), 0);
    assert!(!dir.read("README.md").contains("DISCARD_ME"));
    assert!(!dir.read("src/lib.rs").contains("DISCARD_ME"));
    h.assert_a11y_clean();
}

#[test]
fn bulk_close_in_split_pane_does_not_prompt_when_dirty_file_is_open_elsewhere() {
    let dir = project("split-dirty");
    let (host, _host_dir) = host_in("split-dirty-host");
    let mut h = Harness::desktop(&dir, host);

    h.open("src/main.rs");
    h.app.run_command(&mut h.ui.cx, "view.split_right");
    h.frames(4);
    // Edit src/main.rs (buffer is shared between editor and editor-2).
    h.type_text("// shared edit\n");
    assert_eq!(h.app.dirty_count(&h.ui.cx), 1);

    // Close all in editor-2: no edits are lost because editor still holds src/main.rs.
    h.right_click(h.tab_id("editor-2", "src/main.rs"));
    h.click_accessible(Role::MenuItem, "Close all");
    assert!(!h.app.close_confirm_open());
    assert_eq!(h.app.dirty_count(&h.ui.cx), 1);
    assert_eq!(h.tab_labels(), ["main.rs"]);
}

#[test]
fn copy_path_relative_path_reveal_in_explorer_and_split_right_act_on_clicked_tab() {
    let dir = project("actions");
    let (host, _host_dir) = host_in("actions-host");
    let mut h = Harness::desktop(&dir, host);

    h.open("README.md");
    h.open("src/util/mod.rs");
    h.open("src/main.rs");
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("src/main.rs"));

    // Copy path on inactive tab src/util/mod.rs.
    h.right_click(h.tab_id("editor", "src/util/mod.rs"));
    h.click_accessible(Role::MenuItem, "Copy path");
    assert_eq!(h.ui.cx.clipboard(), dir.0.join("src/util/mod.rs").display().to_string());

    // Copy relative path on inactive tab src/util/mod.rs.
    h.right_click(h.tab_id("editor", "src/util/mod.rs"));
    h.click_accessible(Role::MenuItem, "Copy relative path");
    assert_eq!(h.ui.cx.clipboard(), "src/util/mod.rs");

    // Hide Explorer, then Reveal in Explorer on inactive nested tab src/util/mod.rs.
    h.app.run_command(&mut h.ui.cx, "view.sidebar");
    h.frames(3);
    assert!(h.tree().find(Role::Tree, "Project files").is_none());
    h.right_click(h.tab_id("editor", "src/util/mod.rs"));
    h.click_accessible(Role::MenuItem, "Reveal in Explorer");
    let t = h.tree();
    t.expect(Role::Tree, "Project files");
    let item = t.expect(Role::TreeItem, "mod.rs");
    assert_eq!(item.is_selected(), Some(true));

    // Split right on inactive tab README.md opens README.md in Editor 2.
    h.right_click(h.tab_id("editor", "README.md"));
    h.click_accessible(Role::MenuItem, "Split right");
    let t = h.tree();
    t.expect(Role::TabList, "Open files in Editor 2");
    assert_eq!(h.app.active_pane_id(), Some("editor-2"));
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("README.md"));
    h.assert_a11y_clean();
}

#[test]
fn pinned_state_persists_and_restores_through_session_ui_state() {
    let dir = project("persist");
    let (host, _host_dir) = host_in("persist-host");
    let mut h = Harness::desktop(&dir, host.clone());

    h.open("Cargo.toml");
    h.open("README.md");
    h.open("src/main.rs");
    // Pin README.md and Cargo.toml in editor.
    h.right_click(h.tab_id("editor", "README.md"));
    h.click_accessible(Role::MenuItem, "Pin tab");
    h.right_click(h.tab_id("editor", "Cargo.toml"));
    h.click_accessible(Role::MenuItem, "Pin tab");
    // Split right and pin src/main.rs in editor-2.
    h.app.run_command(&mut h.ui.cx, "view.split_right");
    h.frames(4);
    h.right_click(h.tab_id("editor-2", "src/main.rs"));
    h.click_accessible(Role::MenuItem, "Pin tab");

    // Capture session UI state and round-trip through JSON (as session snapshots do).
    let saved = h.app.ui_state(&h.ui.cx);
    let json = serde_json::to_vec(&saved).unwrap();
    let restored_ui: taco_session::UiState = serde_json::from_slice(&json).unwrap();
    assert!(restored_ui.tabs.iter().find(|t| t.path == "README.md").unwrap().pinned);
    assert!(restored_ui.tabs.iter().find(|t| t.path == "Cargo.toml").unwrap().pinned);

    // Restore into a brand-new application instance.
    let (host2, _host_dir2) = host_in("persist-host-2");
    let mut h2 = Harness::desktop(&dir, host2);
    let count = h2.app.apply_ui_state(&mut h2.ui.cx, &restored_ui);
    h2.frames(4);
    assert_eq!(count, 3);
    assert!(h2.app.is_tab_pinned("editor", "README.md"));
    assert!(h2.app.is_tab_pinned("editor", "Cargo.toml"));
    assert!(!h2.app.is_tab_pinned("editor", "src/main.rs"));
    assert!(h2.app.is_tab_pinned("editor-2", "src/main.rs"));

    // Pinned tabs appear first in the restored strip with their pin buttons.
    let t = h2.tree();
    t.expect(Role::Button, "Unpin README.md");
    t.expect(Role::Button, "Unpin Cargo.toml");
    t.expect(Role::Button, "Close main.rs");
    h2.assert_a11y_clean();

    // Legacy single-pane session without `layout.editors` still restores `UiTab::pinned`.
    let legacy = taco_session::UiState {
        tabs: vec![
            taco_session::UiTab { path: "README.md".into(), pinned: true, ..Default::default() },
            taco_session::UiTab { path: "Cargo.toml".into(), pinned: false, ..Default::default() },
        ],
        active_tab: Some(1),
        layout: serde_json::json!({}),
    };
    let (host3, _host_dir3) = host_in("persist-host-3");
    let mut h3 = Harness::desktop(&dir, host3);
    h3.app.apply_ui_state(&mut h3.ui.cx, &legacy);
    h3.frames(4);
    assert!(h3.app.is_tab_pinned("editor", "README.md"));
    assert!(!h3.app.is_tab_pinned("editor", "Cargo.toml"));
}

#[test]
fn command_palette_exposes_and_runs_all_tab_commands_on_active_tab() {
    let dir = project("palette");
    let (host, _host_dir) = host_in("palette-host");
    let mut h = Harness::desktop(&dir, host);

    h.open("Cargo.toml");
    h.open("README.md");
    h.open("src/main.rs");
    h.open("src/lib.rs");

    // Pin active tab (src/lib.rs) via palette.
    h.run_palette("View: Pin tab");
    assert!(h.app.is_tab_pinned("editor", "src/lib.rs"));
    assert_eq!(h.tab_labels(), ["lib.rs", "Cargo.toml", "README.md", "main.rs"]);

    // Copy path and Copy relative path on active tab (src/lib.rs).
    h.run_palette("File: Copy path");
    assert_eq!(h.ui.cx.clipboard(), dir.0.join("src/lib.rs").display().to_string());
    h.run_palette("File: Copy relative path");
    assert_eq!(h.ui.cx.clipboard(), "src/lib.rs");

    // Reveal in Explorer on active tab (src/lib.rs).
    h.run_palette("File: Reveal in Explorer");
    assert_eq!(h.tree().expect(Role::TreeItem, "lib.rs").is_selected(), Some(true));

    // Switch active tab to README.md, then Close to the right (closes main.rs).
    h.open("README.md");
    h.run_palette("View: Close to the right");
    assert_eq!(h.tab_labels(), ["lib.rs", "Cargo.toml", "README.md"]);

    // Close others keeps pinned lib.rs and active README.md, closes Cargo.toml.
    h.run_palette("View: Close others");
    assert_eq!(h.tab_labels(), ["lib.rs", "README.md"]);

    // Edit README.md, open Cargo.toml, then Close saved closes Cargo.toml and keeps pinned lib.rs + dirty README.md.
    h.type_text("unsaved ");
    h.open("Cargo.toml");
    h.run_palette("View: Close saved");
    assert_eq!(h.tab_labels(), ["lib.rs", "README.md"]);

    // Unpin lib.rs via palette.
    h.open("src/lib.rs");
    h.run_palette("View: Unpin tab");
    assert!(!h.app.is_tab_pinned("editor", "src/lib.rs"));

    // Save README.md, then Close all closes all tabs.
    h.open("README.md");
    h.key("ctrl-s");
    h.run_palette("View: Close all");
    assert!(h.tab_labels().is_empty());
}

#[test]
fn the_tab_strip_shows_the_focus_after_a_key_and_not_after_a_click() {
    let dir = project("strip-focus");
    let (host, _host_dir) = host_in("strip-focus");
    let mut h = Harness::desktop(&dir, host);
    h.open("Cargo.toml");
    h.open("README.md");
    let strip = ids::tabs_in("editor").with("strip");

    // A click leaves the focus on the strip, without an outline.
    h.click_accessible(Role::Tab, "Cargo.toml");
    assert_eq!(h.ui.focused(), Some(strip));
    assert!(!h.has_outline(strip), "no outline after a click");

    // An arrow key opens the next tab, and the outline says where the keys go.
    h.key("right");
    assert_eq!(h.ui.focused(), Some(strip));
    assert!(h.has_outline(strip), "an outline after a key");

    // The outline goes with the focus.
    h.key("tab");
    assert_ne!(h.ui.focused(), Some(strip));
    assert!(!h.has_outline(strip), "no outline without the focus");
}

#[test]
fn keyboard_shift_f10_and_touch_long_press_open_tab_context_menu() {
    let dir = project("input-modes");
    let (host, _host_dir) = host_in("input-modes-desktop");
    let mut h = Harness::desktop(&dir, host);

    h.open("Cargo.toml");
    h.open("README.md");
    // Focus the tab list and press Shift+F10.
    h.ui.set_focus(Some(ids::tabs_in("editor").with("strip")));
    h.frames(2);
    h.key("shift-f10");
    h.tree().expect(Role::Menu, "Tab actions");
    h.click_accessible(Role::MenuItem, "Pin tab");
    assert!(h.app.is_tab_pinned("editor", "README.md"));
    h.assert_a11y_clean();

    // Phone/touch: long-press on an inactive tab opens its context menu and fits within 412 px.
    let (phone_host, _phone_host_dir) = host_in("input-modes-phone");
    let mut phone = Harness::build(&dir, phone_host, (412.0, 915.0), true);
    phone.open("Cargo.toml");
    phone.open("README.md");
    let tab_rect = phone.ui.rect_of(phone.tab_id("editor", "Cargo.toml")).expect("Cargo.toml tab");
    let (x, y) = (tab_rect.x + tab_rect.w / 2.0, tab_rect.y + tab_rect.h / 2.0);
    phone.ui.touch(Touch { id: 1, phase: TouchPhase::Start, x, y });
    phone.advance(0.6);
    phone.ui.touch(Touch { id: 1, phase: TouchPhase::End, x, y });
    phone.frames(3);

    phone.tree().expect(Role::Menu, "Tab actions");
    let menu_rect = phone.ui.rect_of(ids::tab_menu()).expect("tab menu rect");
    assert!(menu_rect.x >= 0.0 && menu_rect.right() <= 412.0, "menu must fit phone width: {menu_rect:?}");
    // Acts on long-pressed inactive Cargo.toml, not active README.md.
    phone.click_accessible(Role::MenuItem, "Pin tab");
    assert!(phone.app.is_tab_pinned("editor", "Cargo.toml"));
    assert!(!phone.app.is_tab_pinned("editor", "README.md"));
    phone.assert_a11y_clean();
}
