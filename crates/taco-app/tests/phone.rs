//! The phone layout, driven with synthetic events and read through the accessibility tree: a narrow
//! window has a burger, a panel button and one panel; a swipe or the panel button changes the panel.
//! No window and no GPU, no phone: the swipes are touches on the edge strips of the panel.

use std::path::{Path, PathBuf};

use taco_app::{App, HostPaths, Panel, SWIPE_DISTANCE, SWIPE_EDGE, WorkspaceSpec, ids, new_app};
use taco_platform::Platform;
use taco_platform::headless::HeadlessPlatform;
use taco_ui::{A11yTree, Button, Id, Modifiers, Role, Toggled, Touch, TouchPhase, Ui};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-phone-{tag}-{}-{n}-{k}", std::process::id()));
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
    d.write("README.md", "# Demo\n\nA small project.\n");
    d.write("src/main.rs", "fn main() {\n    println!(\"hello\");\n}\n");
    d
}

/// Host settings with the language server off and a folder of its own for the layout file.
fn quiet_host() -> HostPaths {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("taco-phone-host-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let machine = dir.join("machine.toml");
    std::fs::write(&machine, "auto_save = false\n[lsp]\nrust = \"off\"\n").unwrap();
    HostPaths { group: None, machine: Some(machine), identity: None }
}

struct Harness {
    ui: Ui,
    app: App,
    now: f64,
    platform: Box<dyn Platform>,
}

impl Harness {
    /// A window of `size` logical px, a touch screen when `touch`.
    fn sized(folder: &Path, size: (f32, f32), touch: bool) -> Harness {
        let specs = vec![WorkspaceSpec::local(folder).unwrap()];
        let (mut ui, app) = new_app(touch, specs, quiet_host());
        ui.set_viewport(size.0, size.1, 1.0);
        let mut h = Harness { ui, app, now: 0.0, platform: Box::new(HeadlessPlatform::default()) };
        h.frames(4);
        h
    }

    /// A phone in portrait, as the Android host gives it.
    fn phone(dir: &TempDir) -> Harness {
        Harness::sized(&dir.0, (412.0, 915.0), true)
    }

    fn resize(&mut self, w: f32, h: f32) {
        self.ui.set_viewport(w, h, 1.0);
        self.frames(4);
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

    /// A tap of a finger on an element, the way a touch screen gives it.
    fn tap(&mut self, id: Id) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", self.tree().dump()));
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        self.ui.touch(Touch { id: 1, phase: TouchPhase::Start, x, y });
        self.ui.touch(Touch { id: 1, phase: TouchPhase::End, x, y });
        self.frames(4);
    }

    /// The row of the item `label` in the open menu.
    fn row(&self, label: &str) -> Id {
        let t = self.tree();
        let item = t
            .find(Role::MenuItem, label)
            .or_else(|| t.find(Role::MenuItemCheckBox, label))
            .unwrap_or_else(|| panic!("no menu item {label}\n{}", t.dump()));
        ids::menu().with(item.position_in_set().expect("a position in the menu") - 1)
    }

    /// A finger from (x, y) to (x + dx, y + dy) in steps of 8 px.
    fn drag(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        self.ui.touch(Touch { id: 1, phase: TouchPhase::Start, x, y });
        self.frames(1);
        let steps = (dx.abs().max(dy.abs()) / 8.0).ceil().max(1.0) as usize;
        for i in 1..=steps {
            let f = i as f32 / steps as f32;
            self.ui.touch(Touch { id: 1, phase: TouchPhase::Move, x: x + dx * f, y: y + dy * f });
            self.frames(1);
        }
        self.ui.touch(Touch { id: 1, phase: TouchPhase::End, x: x + dx, y: y + dy });
        self.frames(4);
    }

    /// A swipe to the next (`-1.0`: the finger moves left) or previous panel from the edge strip.
    fn swipe(&mut self, to_next: bool) {
        let w = 412.0;
        let (x, dx) = if to_next {
            (w - SWIPE_EDGE / 2.0, -(SWIPE_DISTANCE + 24.0))
        } else {
            (SWIPE_EDGE / 2.0, SWIPE_DISTANCE + 24.0)
        };
        self.drag(x, 500.0, dx, 6.0);
    }

    /// The label of the panel button: "Panel: Explorer".
    fn panel_label(&self) -> String {
        let t = self.tree();
        let b = t
            .by_role(Role::Button)
            .into_iter()
            .find(|b| b.label().is_some_and(|l| l.starts_with("Panel: ")))
            .unwrap_or_else(|| panic!("no panel button\n{}", t.dump()));
        b.label().unwrap().to_owned()
    }

    /// The titles of the panel regions on the screen.
    fn regions(&self) -> Vec<String> {
        let titles: Vec<&str> = Panel::ALL.iter().map(|p| p.title()).collect();
        self.tree()
            .by_role(Role::Region)
            .iter()
            .filter_map(|n| n.label().map(str::to_owned))
            .filter(|l| titles.contains(&l.as_str()))
            .collect()
    }
}

#[test]
fn a_phone_window_has_a_burger_and_a_panel_button_and_no_rail_or_menu_titles() {
    let dir = project("shape");
    let h = Harness::phone(&dir);
    let t = h.tree();
    t.validate().unwrap_or_else(|e| panic!("{e}\n{}", t.dump()));
    assert!(h.app.phone_mode());
    t.expect(Role::Button, "Menu");
    assert_eq!(h.panel_label(), "Panel: Explorer");
    assert!(t.find(Role::Toolbar, "Views").is_none(), "{}", t.dump());
    for title in ["File", "View", "Go", "Settings", "Terminal", "Problems"] {
        assert!(t.find(Role::Button, title).is_none(), "{title}\n{}", t.dump());
    }
    // The swipe strips are no part of the accessibility tree: the panel button is the way without the gesture.
    assert!(
        h.ui.rect_of(ids::phone_swipe_edge(false)).is_some() && h.ui.rect_of(ids::phone_swipe_edge(true)).is_some()
    );
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn a_desktop_or_tablet_window_keeps_the_rail_and_the_menu_titles() {
    let dir = project("desktop");
    for size in [(1280.0, 800.0), (800.0, 1280.0), (1280.0, 700.0)] {
        let h = Harness::sized(&dir.0, size, false);
        let t = h.tree();
        assert!(!h.app.phone_mode(), "{size:?}");
        t.expect(Role::Toolbar, "Views");
        t.expect(Role::MenuBar, "Menu bar");
        t.expect(Role::MenuItem, "File");
        assert!(t.find(Role::Button, "Menu").is_none(), "{size:?}");
    }
}

#[test]
fn the_window_decides_not_the_platform_and_the_keyboard_does_not_make_a_tablet_a_phone() {
    let dir = project("rule");
    // A touch screen with a window of a tablet is no phone.
    let mut h = Harness::sized(&dir.0, (1280.0, 800.0), true);
    assert!(!h.app.phone_mode());
    // The soft keyboard takes half of the height: 1280 x 400 is the same tablet.
    h.resize(1280.0, 400.0);
    assert!(!h.app.phone_mode());
    // A desktop window dragged narrow is a phone, with a mouse.
    let mut h = Harness::sized(&dir.0, (1280.0, 800.0), false);
    h.resize(500.0, 800.0);
    assert!(h.app.phone_mode());
    // A phone turned sideways.
    h.resize(915.0, 412.0);
    assert!(h.app.phone_mode());
    // Wide again: the desktop layout, with the panels where they were.
    h.resize(1280.0, 800.0);
    assert!(!h.app.phone_mode());
    let t = h.tree();
    t.expect(Role::Toolbar, "Views");
    assert_eq!(t.expect(Role::Button, "Explorer").toggled(), Some(Toggled::True));
    assert_eq!(t.expect(Role::Button, "Editor").toggled(), Some(Toggled::True));
}

#[test]
fn one_panel_fills_the_window_and_a_file_opens_in_the_editor_panel() {
    let dir = project("one");
    let mut h = Harness::phone(&dir);
    assert_eq!(h.regions(), ["Explorer"]);
    let bar = h.ui.rect_of(Id::new("top-bar")).unwrap();
    let card = h.ui.rect_of(Panel::Explorer.element()).unwrap();
    assert!(card.y >= bar.y + bar.h, "{card:?} under {bar:?}");
    assert!(card.w >= 412.0 - 12.0 && card.h >= 915.0 - bar.h - 12.0, "{card:?}");
    // Touching a file in the tree opens it, and the editor, with its tabs, is the panel.
    h.tap(ids::tree().with("src"));
    h.tap(ids::tree().with("src/main.rs"));
    assert_eq!(h.regions(), ["Editor"]);
    assert_eq!(h.panel_label(), "Panel: Editor");
    let t = h.tree();
    t.expect(Role::Tab, "main.rs");
    t.expect(Role::MultilineTextInput, "src/main.rs");
    assert!(t.find(Role::Tree, "Project files").is_none());
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn the_panel_button_lists_the_panels_and_a_choice_switches() {
    let dir = project("list");
    let mut h = Harness::phone(&dir);
    h.tap(ids::phone_panel_button());
    let t = h.tree();
    t.validate().unwrap_or_else(|e| panic!("{e}\n{}", t.dump()));
    t.expect(Role::Menu, "Panels");
    assert_eq!(t.expect(Role::Button, "Panel: Explorer").is_expanded(), Some(true));
    // Every panel is an item, in the order of the rail; the one on the screen is checked.
    let titles: Vec<&str> = Panel::ALL.iter().map(|p| p.title()).collect();
    let labels: Vec<String> =
        t.by_role(Role::MenuItemCheckBox).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert_eq!(labels.len(), titles.len(), "{labels:?}");
    for (label, title) in labels.iter().zip(&titles) {
        assert!(label.starts_with(title), "{label} for {title}");
    }
    assert_eq!(t.expect(Role::MenuItemCheckBox, "Explorer").toggled(), Some(Toggled::True));
    assert_eq!(t.expect(Role::MenuItemCheckBox, "Problems").toggled(), Some(Toggled::False));
    // Choosing one shows it alone and closes the list.
    let problems = h.row("Problems");
    h.tap(problems);
    assert!(h.tree().by_role(Role::Menu).is_empty(), "{}", h.tree().dump());
    assert_eq!(h.regions(), ["Problems"]);
    assert_eq!(h.panel_label(), "Panel: Problems");
    // And a jump back, over the panels between.
    h.tap(ids::phone_panel_button());
    let explorer = h.row("Explorer");
    h.tap(explorer);
    assert_eq!(h.regions(), ["Explorer"]);
}

#[test]
fn a_swipe_from_an_edge_goes_to_the_next_or_previous_panel_and_stops_at_the_ends() {
    let dir = project("swipe");
    let mut h = Harness::phone(&dir);
    // At the first panel a swipe to the previous one stays.
    h.swipe(false);
    assert_eq!(h.panel_label(), "Panel: Explorer");
    // Left goes through the panels in the order of the rail, from either edge.
    let order: Vec<&str> = Panel::ALL.iter().map(|p| p.title()).collect();
    for title in &order[1..] {
        h.swipe(true);
        assert_eq!(h.panel_label(), format!("Panel: {title}"), "{}", h.tree().dump());
        assert_eq!(h.regions().len(), 1, "{:?}", h.regions());
    }
    // At the last one it stays.
    h.swipe(true);
    assert_eq!(h.panel_label(), format!("Panel: {}", order.last().unwrap()));
    // Right goes back one at a time.
    h.swipe(false);
    assert_eq!(h.panel_label(), format!("Panel: {}", order[order.len() - 2]));
    for _ in 0..order.len() {
        h.swipe(false);
    }
    assert_eq!(h.panel_label(), "Panel: Explorer");
}

#[test]
fn a_gesture_in_the_middle_of_a_panel_or_a_vertical_one_is_no_swipe() {
    let dir = project("noswipe");
    let mut h = Harness::phone(&dir);
    // Sideways in the middle of the panel: the explorer's own business.
    h.drag(206.0, 500.0, -150.0, 0.0);
    assert_eq!(h.panel_label(), "Panel: Explorer");
    // From the strip but mostly down: a scroll.
    h.drag(412.0 - SWIPE_EDGE / 2.0, 300.0, -60.0, 200.0);
    assert_eq!(h.panel_label(), "Panel: Explorer");
    // From the strip but short.
    h.drag(412.0 - SWIPE_EDGE / 2.0, 300.0, -(SWIPE_DISTANCE - 20.0), 0.0);
    assert_eq!(h.panel_label(), "Panel: Explorer");
}

#[test]
fn the_burger_opens_the_same_menus_as_the_titles_of_the_desktop() {
    let dir = project("burger");
    let mut desktop = Harness::sized(&dir.0, (1280.0, 800.0), false);
    let mut h = Harness::phone(&dir);
    h.tap(ids::phone_menu_button());
    let t = h.tree();
    t.validate().unwrap_or_else(|e| panic!("{e}\n{}", t.dump()));
    t.expect(Role::Menu, "Menu");
    for name in ["File", "View", "Go", "Settings"] {
        t.expect(Role::MenuItem, name);
    }
    for name in ["File", "View", "Go", "Settings"] {
        desktop.click(ids::menu_button(name));
        // The items of the open menu; the titles of the desktop's menu bar are menu items too.
        let want: Vec<String> = desktop
            .tree()
            .expect(Role::Menu, name)
            .children()
            .iter()
            .filter(|n| n.role() == Role::MenuItem)
            .filter_map(|n| n.label().map(str::to_owned))
            .collect();
        desktop.key("escape");
        // Back under the burger when a menu has been chosen: the list, then the menu.
        if h.tree().find(Role::Menu, "Menu").is_none() {
            h.tap(ids::phone_menu_button());
        }
        let row = h.row(name);
        h.tap(row);
        h.tree().expect(Role::Menu, name);
        let got: Vec<String> =
            h.tree().by_role(Role::MenuItem).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
        assert_eq!(got, want, "{name}");
        // Escape closes it.
        h.key("escape");
        assert!(h.tree().by_role(Role::Menu).is_empty(), "{name}\n{}", h.tree().dump());
    }
}

#[test]
fn a_command_of_a_menu_runs_from_the_burger() {
    let dir = project("burger-run");
    let mut h = Harness::phone(&dir);
    h.tap(ids::phone_menu_button());
    let row = h.row("Go");
    h.tap(row);
    // "Show all commands" opens the palette over the panel.
    let go = h.row("Show all commands");
    h.tap(go);
    h.tree().expect(Role::Dialog, "Command palette");
}

impl Harness {
    fn key(&mut self, keys: &str) {
        self.ui.key_down(&taco_ui::Keystroke::parse(keys).unwrap(), None);
        self.frames(4);
    }
}

// ---- the edges of the rules ----

#[test]
fn the_bar_is_40_px_and_the_app_knows_the_panel_on_the_screen() {
    let dir = project("bar");
    let h = Harness::phone(&dir);
    assert_eq!(h.ui.rect_of(Id::new("top-bar")).unwrap().h, 40.0);
    assert_eq!(h.app.phone_panel(), "explorer");
    assert!(h.app.panel_open(&h.ui.cx, Panel::Explorer));
    assert!(!h.app.panel_open(&h.ui.cx, Panel::Terminal));
}

#[test]
fn a_change_of_height_alone_keeps_the_height_the_window_had() {
    let dir = project("halfpx");
    let mut h = Harness::sized(&dir.0, (1280.0, 800.0), false);
    // The height of the window at this width is kept: 300 px high is the desktop with a keyboard up.
    h.resize(1280.0, 300.0);
    assert!(!h.app.phone_mode());
    // A change of a whole px is a new window: its height counts.
    h.resize(1282.0, 300.0);
    assert!(h.app.phone_mode());
}

#[test]
fn an_unknown_panel_changes_nothing() {
    let dir = project("unknown");
    let mut h = Harness::phone(&dir);
    h.app.handle(&mut h.ui.cx, taco_app::Msg::PhonePanel("nonsense".into()));
    h.frames(3);
    assert_eq!(h.app.phone_panel(), "explorer");
    h.app.handle(&mut h.ui.cx, taco_app::Msg::PhonePanel("problems".into()));
    h.frames(3);
    assert_eq!(h.app.phone_panel(), "problems");
}

#[test]
fn an_editor_made_by_splitting_is_a_panel_after_the_editor() {
    let dir = project("split");
    let mut h = Harness::phone(&dir);
    h.app.handle(&mut h.ui.cx, taco_app::Msg::Open("src/main.rs".into()));
    h.frames(3);
    h.app.run_command(&mut h.ui.cx, "view.split_right");
    h.frames(4);
    h.tap(ids::phone_panel_button());
    let labels: Vec<String> =
        h.tree().by_role(Role::MenuItemCheckBox).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    let at = labels.iter().position(|l| l == "Editor").expect("Editor");
    assert_eq!(labels.get(at + 1).map(String::as_str), Some("Editor 2"), "{labels:?}");
    let row = h.row("Editor 2");
    h.tap(row);
    assert_eq!(h.panel_label(), "Panel: Editor 2");
}

#[test]
fn on_a_touch_screen_a_panel_change_leaves_the_soft_keyboard_down_and_otherwise_takes_the_focus() {
    for touch in [true, false] {
        let dir = project(&format!("focus-{touch}"));
        let mut h = Harness::sized(&dir.0, (412.0, 915.0), touch);
        h.app.handle(&mut h.ui.cx, taco_app::Msg::Open("src/main.rs".into()));
        h.frames(3);
        h.app.handle(&mut h.ui.cx, taco_app::Msg::PhonePanel("explorer".into()));
        h.frames(3);
        h.app.handle(&mut h.ui.cx, taco_app::Msg::PhonePanel("editor".into()));
        h.frames(6);
        let focused = h.tree().find(Role::MultilineTextInput, "src/main.rs").is_some_and(|n| n.is_focused());
        assert_eq!(focused, !touch, "touch {touch}\n{}", h.tree().dump());
    }
}

#[test]
fn going_to_the_terminal_starts_it_and_escape_stays_there() {
    let dir = project("term");
    let mut h = Harness::sized(&dir.0, (412.0, 915.0), false);
    h.app.handle(&mut h.ui.cx, taco_app::Msg::PhonePanel("terminal".into()));
    h.frames(10);
    assert!(h.app.live().is_some_and(|l| l.terminal.is_some()));
    h.key("escape");
    assert_eq!(h.panel_label(), "Panel: Terminal");
}

#[test]
fn escape_in_the_explorer_ends_a_search_and_in_another_panel_goes_back_to_the_file() {
    let dir = project("escape");
    let mut h = Harness::sized(&dir.0, (412.0, 915.0), false);
    h.app.handle(&mut h.ui.cx, taco_app::Msg::Open("src/main.rs".into()));
    h.frames(3);
    h.app.handle(&mut h.ui.cx, taco_app::Msg::PhonePanel("explorer".into()));
    h.frames(3);
    h.key("ctrl-shift-f");
    h.key("escape");
    assert_eq!(h.panel_label(), "Panel: Explorer");
    h.app.handle(&mut h.ui.cx, taco_app::Msg::PhonePanel("tasks".into()));
    h.frames(4);
    h.key("escape");
    assert_eq!(h.panel_label(), "Panel: Editor", "{}", h.tree().dump());
}

#[test]
fn a_split_editor_has_a_close_button_on_the_phone() {
    let dir = project("split-close");
    let mut h = Harness::phone(&dir);
    h.app.handle(&mut h.ui.cx, taco_app::Msg::Open("src/main.rs".into()));
    h.frames(3);
    h.app.run_command(&mut h.ui.cx, "view.split_right");
    h.frames(4);
    assert_eq!(h.panel_label(), "Panel: Editor 2");
    h.tap(Id::new("editor-close").with("editor-2"));
    assert_eq!(h.panel_label(), "Panel: Editor");
}

#[test]
fn dialogs_and_the_palette_fit_inside_portrait_and_landscape_phone_windows() {
    for (w, h_px) in [(412.0, 915.0), (915.0, 412.0)] {
        let dir = project(&format!("fit-{w}x{h_px}"));
        let mut host = quiet_host();
        host.identity = Some(dir.0.join("identity"));
        let specs = vec![WorkspaceSpec::local(&dir.0).unwrap()];
        let (mut ui, app) = new_app(true, specs, host);
        ui.set_viewport(w, h_px, 1.0);
        let mut h = Harness { ui, app, now: 0.0, platform: Box::new(HeadlessPlatform::default()) };
        h.frames(4);

        h.app.run_command(&mut h.ui.cx, "palette.open");
        h.frames(4);
        let r = h.ui.rect_of(ids::palette()).expect("palette");
        assert!(r.x >= 0.0 && r.right() <= w && r.y >= 0.0 && r.bottom() <= h_px, "{r:?} in {w}x{h_px}");
        h.key("escape");
        h.app.run_command(&mut h.ui.cx, "device.join");
        h.frames(4);
        let d = h.ui.rect_of(Id::new("session-dialog")).expect("join dialog");
        assert!(d.x >= 0.0 && d.right() <= w && d.y >= 0.0 && d.bottom() <= h_px, "{d:?} in {w}x{h_px}");
        assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
    }
}

#[test]
fn the_group_badge_on_the_phone_bar_jumps_to_the_group_panel() {
    struct TwoDevices;
    impl taco_node::group::GroupConnector for TwoDevices {
        fn view(&self) -> taco_node::group::GroupView {
            let mut a = taco_node::group::DeviceView::named("alpha");
            a.id = "aaaa1111".into();
            a.this = true;
            a.online = true;
            let mut b = taco_node::group::DeviceView::named("beta");
            b.id = "bbbb2222".into();
            taco_node::group::GroupView { group: "demo".into(), devices: vec![a, b], notes: Vec::new() }
        }
    }

    let dir = project("phone-badge");
    let mut h = Harness::phone(&dir);
    h.app.set_group_connector(std::sync::Arc::new(TwoDevices));
    h.frames(4);
    h.tap(Id::new("top-group"));
    assert_eq!(h.panel_label(), "Panel: Group");
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn approval_request_buttons_fit_inside_a_portrait_phone_window() {
    use taco_agents::model::EditPreview;
    use taco_agents::{
        AgentRequest, AgentResponse, AgentSnapshot, AgentStatus, AgentsConnector, NodeInfo, PendingView,
    };

    struct OneApproval;
    impl AgentsConnector for OneApproval {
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
                    node: "beta".into(),
                    repo: "demo".into(),
                    branch: "agent/fix-totals".into(),
                    status: AgentStatus::WaitingForApproval,
                    task: Some("Fix totals".into()),
                    changed_files: vec!["tests/totals.rs".into()],
                    tokens: None,
                    cost: None,
                    pending_approvals: 1,
                    version: 1,
                    present_connected: false,
                    title: None,
                    kind: Some("claude".into()),
                    mode: None,
                    modes: Vec::new(),
                }]),
                AgentRequest::Approvals => AgentResponse::Approvals(vec![PendingView {
                    id: 1,
                    nonce: 1,
                    agent: "fix-totals".into(),
                    title: "cargo test -p demo".into(),
                    kind: "execute".into(),
                    paths: vec!["tests/totals.rs".into()],
                    outside_worktree: false,
                    options: Vec::new(),
                    edits: vec![EditPreview::new("tests/totals.rs", Some("a\n"), "b\n")],
                    since: 1,
                }]),
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("beta".into())
        }
    }

    let dir = project("phone-approvals");
    let mut h = Harness::phone(&dir);
    h.app.set_agents_connector(std::sync::Arc::new(OneApproval));
    for _ in 0..8 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        h.frames(1);
    }
    h.tap(Id::new("top-approvals"));
    assert_eq!(h.panel_label(), "Panel: Agents");
    for btn in ["req-diff", "req-allow", "req-reject"] {
        let r = h.ui.rect_of(Id::new(btn).with(1u64)).expect(btn);
        assert!(r.x >= 0.0 && r.right() <= 412.0, "{btn} out of bounds: {r:?}");
    }
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn the_delete_session_dialog_is_centred_in_a_phone_window_like_the_other_dialogs() {
    use taco_agents::{AgentRequest, AgentResponse, AgentSnapshot, AgentStatus, AgentsConnector, NodeInfo};

    struct OneFinished;
    impl AgentsConnector for OneFinished {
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
                    node: "beta".into(),
                    repo: "demo".into(),
                    branch: "agent/fix-totals-in-the-monthly-report-of-the-demo-project".into(),
                    status: AgentStatus::Stopped,
                    task: Some("Fix totals".into()),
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
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("beta".into())
        }
    }

    for (w, h_px) in [(412.0, 915.0), (915.0, 412.0)] {
        let dir = project(&format!("delete-centred-{w}x{h_px}"));
        let mut h = Harness::sized(&dir.0, (w, h_px), true);
        h.app.set_agents_connector(std::sync::Arc::new(OneFinished));
        h.app.handle(&mut h.ui.cx, taco_app::Msg::PhonePanel("agents".into()));
        for _ in 0..8 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            h.frames(1);
        }
        for msg in [
            taco_app::AgentsMsg::RequestDelete { node: "beta".into(), agent: "fix-totals".into() },
            taco_app::AgentsMsg::RequestDeleteAllFinished,
        ] {
            h.app.handle(&mut h.ui.cx, taco_app::Msg::Agents(msg));
            h.frames(4);
            let d = h.ui.rect_of(Id::new("agent-delete-dialog")).expect("delete dialog");
            assert!(d.x >= 0.0 && d.right() <= w && d.y >= 0.0 && d.bottom() <= h_px, "{d:?} in {w}x{h_px}");
            assert!(((d.x + d.w / 2.0) - w / 2.0).abs() <= 1.0, "horizontally: {d:?} in {w}x{h_px}");
            assert!(((d.y + d.h / 2.0) - h_px / 2.0).abs() <= 1.0, "vertically: {d:?} in {w}x{h_px}");
            h.app.handle(&mut h.ui.cx, taco_app::Msg::Agents(taco_app::AgentsMsg::CancelDelete));
            h.frames(2);
        }
    }
}
