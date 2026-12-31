//! The application driven with synthetic events and checked through the accessibility tree: no
//! window and no GPU. What CI asserts for phase 4.

use std::path::{Path, PathBuf};
use std::time::Duration;

use taco_app::{App, Dialog, HostPaths, Panel, WorkspaceSpec, ids, new_app};
use taco_platform::Platform;
use taco_platform::headless::HeadlessPlatform;
use taco_ui::dock::DockSide;
use taco_ui::{
    A11yTree, Button, Id, Keystroke, Modifiers, Role, TextInput, Toggled, Touch, TouchPhase, Ui, WindowChrome,
    WindowRequest,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        // Two tests can read the same clock value on Windows; the counter keeps the names apart.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-ui-{tag}-{}-{n}-{k}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn write(&self, path: &str, contents: &str) {
        let full = self.0.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, contents).unwrap();
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.0.join(path)).unwrap()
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
    d.write("src/util/mod.rs", "pub fn answer() -> u32 {\n    42\n}\n");
    d.write("target/debug/junk.txt", "build output with hello");
    d
}

/// Host settings with the language server off: the demo project has a `Cargo.toml`, and a
/// rust-analyzer that happens to be installed would put its own messages in the status bar.
fn quiet_host() -> HostPaths {
    // One folder for each window: the layout of the panels is kept next to machine.toml, and a test
    // must not start with the layout another one left.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("taco-ui-host-{}-{n}", std::process::id()));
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
    fn with(folders: &[&Path], host: HostPaths) -> Harness {
        Harness::on(folders, host, Box::new(HeadlessPlatform::default()))
    }

    fn on(folders: &[&Path], host: HostPaths, platform: Box<dyn Platform>) -> Harness {
        Harness::build(folders, host, platform, false)
    }

    fn build(folders: &[&Path], host: HostPaths, platform: Box<dyn Platform>, touch: bool) -> Harness {
        let specs = folders.iter().map(|f| WorkspaceSpec::local(f).unwrap()).collect();
        let (mut ui, app) = new_app(touch, specs, host);
        ui.set_viewport(1280.0, 800.0, 1.0);
        let mut h = Harness { ui, app, now: 0.0, platform };
        h.frames(4);
        h
    }

    fn new(dir: &TempDir) -> Harness {
        Harness::with(&[&dir.0], quiet_host())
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
        self.ui.pointer_down(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Primary, Modifiers::NONE, false);
        self.ui.pointer_up(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Primary, Modifiers::NONE, false);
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

    /// Clicks down a path in the tree, opening folders on the way, and opens the file.
    fn open_from_tree(&mut self, path: &str) {
        let parts: Vec<&str> = path.split('/').collect();
        let mut so_far = String::new();
        for (i, part) in parts.iter().enumerate() {
            if !so_far.is_empty() {
                so_far.push('/');
            }
            so_far.push_str(part);
            let open = self
                .tree()
                .by_role(Role::TreeItem)
                .iter()
                .any(|n| n.label() == Some(part) && n.is_expanded() == Some(true));
            if i + 1 < parts.len() && open {
                continue;
            }
            self.click(ids::tree().with(&so_far));
        }
    }
}

#[test]
fn the_shell_is_in_the_accessibility_tree() {
    let dir = project("shell");
    let h = Harness::new(&dir);
    let t = h.tree();
    t.validate().unwrap_or_else(|e| panic!("{e}\n{}", t.dump()));
    for (role, label) in [
        (Role::Region, "Explorer"),
        (Role::Region, "Editor"),
        (Role::Tree, "Project files"),
        (Role::Toolbar, "Application bar"),
        (Role::Toolbar, "Views"),
        (Role::Button, "Explorer"),
        (Role::TextInput, "Search in files"),
        (Role::Button, "Terminal"),
        (Role::Button, "Problems"),
        // The menu titles are items of a menu bar, each with a popup (`widgets::menu_bar` of the kit).
        (Role::MenuBar, "Menu bar"),
        (Role::MenuItem, "File"),
        (Role::MenuItem, "View"),
        (Role::MenuItem, "Go"),
        (Role::MenuItem, "Settings"),
        (Role::Status, "Status"),
    ] {
        t.expect(role, label);
    }
    assert_eq!(t.expect(Role::Button, "Explorer").toggled(), Some(Toggled::True));
    assert_eq!(t.expect(Role::Button, "Terminal").toggled(), Some(Toggled::False));
    // The file tree skips what the exclude setting names, and lists folders first.
    let rows: Vec<String> = t.by_role(Role::TreeItem).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert_eq!(rows, ["src", "Cargo.toml", "README.md"], "{}", t.dump());
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn a_file_opens_from_the_tree_in_a_tab_with_an_editor() {
    let dir = project("open");
    let mut h = Harness::new(&dir);
    h.open_from_tree("src/main.rs");
    let t = h.tree();
    t.expect(Role::Tab, "main.rs");
    t.expect(Role::TabPanel, "main.rs");
    let editor = t.expect(Role::MultilineTextInput, "src/main.rs");
    assert!(editor.is_focused(), "{}", t.dump());
    assert_eq!(editor.caret_line().as_deref(), Some("fn main() {"));
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
    h.open_from_tree("README.md");
    assert_eq!(h.tree().by_role(Role::Tab).len(), 2);
    h.key("ctrl-pageup");
    assert_eq!(h.tree().expect(Role::Tab, "main.rs").is_selected(), Some(true));
}

#[test]
fn typing_marks_the_tab_unsaved_and_ctrl_s_writes_the_file() {
    let dir = project("save");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.type_text("Hi ");
    let t = h.tree();
    assert!(t.expect(Role::Status, "Status").value().unwrap().contains("1 unsaved"), "{}", t.dump());
    assert_eq!(dir.read("README.md"), "# Demo\n\nA small project.\n");
    h.key("ctrl-s");
    assert_eq!(dir.read("README.md"), "Hi # Demo\n\nA small project.\n");
    assert!(!h.tree().expect(Role::Status, "Status").value().unwrap().contains("unsaved"), "{}", h.tree().dump());
}

#[test]
fn closing_a_tab_with_unsaved_changes_asks_twice() {
    let dir = project("close");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.type_text("x");
    h.key("ctrl-w");
    assert_eq!(h.tree().by_role(Role::Tab).len(), 1, "the first close is refused");
    assert!(h.tree().expect(Role::Status, "Status").value().unwrap().contains("unsaved changes"));
    h.key("ctrl-w");
    assert!(h.tree().by_role(Role::Tab).is_empty());
    assert_eq!(dir.read("README.md"), "# Demo\n\nA small project.\n");
}

#[test]
fn a_refused_close_is_forgotten_when_the_file_is_saved_or_edited() {
    let dir = project("close-stale");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.type_text("one ");
    h.key("ctrl-w");
    h.key("ctrl-s");
    h.type_text("two ");
    h.key("ctrl-w");
    assert_eq!(h.tree().by_role(Role::Tab).len(), 1, "text typed after the save was dropped without a word");
    h.type_text("three ");
    h.key("ctrl-w");
    assert_eq!(h.tree().by_role(Role::Tab).len(), 1, "text typed after the warning was dropped without a word");
    // Nothing happened in between: the second close discards.
    h.key("ctrl-w");
    assert!(h.tree().by_role(Role::Tab).is_empty());
    assert!(dir.read("README.md").starts_with("one # Demo"));
}

#[test]
fn the_command_palette_filters_and_runs_a_command() {
    let dir = project("palette");
    let mut h = Harness::new(&dir);
    h.key("ctrl-shift-p");
    let t = h.tree();
    t.expect(Role::Dialog, "Command palette");
    assert!(t.expect(Role::TextInput, "Command palette").is_focused(), "{}", t.dump());
    assert!(t.by_role(Role::ListBoxOption).len() > 10);
    h.type_text("toggle term");
    let t = h.tree();
    let options = t.by_role(Role::ListBoxOption);
    assert!(options[0].label().unwrap().starts_with("View: Toggle terminal"), "{}", t.dump());
    h.key("enter");
    let t = h.tree();
    assert!(t.find(Role::Dialog, "Command palette").is_none(), "the palette closes");
    assert_eq!(t.expect(Role::Button, "Terminal").toggled(), Some(Toggled::True));
    t.expect(Role::Terminal, "Terminal");
}

#[test]
fn go_to_file_ranks_files_and_opens_the_choice() {
    let dir = project("goto");
    let mut h = Harness::new(&dir);
    h.key("ctrl-p");
    h.type_text("mod");
    let t = h.tree();
    t.expect(Role::Dialog, "Go to file");
    let first = t.by_role(Role::ListBoxOption)[0].label().unwrap().to_owned();
    assert!(first.starts_with("mod.rs"), "{first}");
    h.key("enter");
    h.tree().expect(Role::Tab, "mod.rs");
    h.tree().expect(Role::MultilineTextInput, "src/util/mod.rs");
}

#[test]
fn find_in_files_lists_hits_and_opens_one_at_its_line() {
    let dir = project("find");
    let mut h = Harness::new(&dir);
    h.key("ctrl-shift-f");
    h.tree().expect(Role::Region, "Explorer");
    assert!(h.tree().expect(Role::TextInput, "Search in files").is_focused());
    h.type_text("hello");
    h.key("enter");
    let t = h.tree();
    // `target` is excluded, so only src/main.rs matches.
    let options = t.by_role(Role::ListBoxOption);
    assert_eq!(options.len(), 1, "{}", t.dump());
    assert!(options[0].label().unwrap().contains("src/main.rs, line 2"), "{}", options[0].label().unwrap());
    // The results stand in for the tree while the search is on.
    assert!(t.by_role(Role::Tree).is_empty(), "{}", t.dump());
    h.click(ids::search_list().with(0));
    h.key("enter");
    let t = h.tree();
    t.expect(Role::Tab, "main.rs");
    let editor = t.expect(Role::MultilineTextInput, "src/main.rs");
    assert_eq!(editor.caret_line().as_deref(), Some("    println!(\"hello\");"), "{}", t.dump());
}

#[test]
fn escape_and_an_empty_field_bring_the_tree_back() {
    let dir = project("find-escape");
    let mut h = Harness::new(&dir);
    h.key("ctrl-shift-f");
    h.type_text("hello");
    h.key("enter");
    assert_eq!(h.tree().by_role(Role::ListBoxOption).len(), 1);
    assert!(h.tree().find(Role::Tree, "Project files").is_none());
    // Escape in the field ends the search and keeps the focus there.
    h.key("escape");
    let t = h.tree();
    t.expect(Role::Tree, "Project files");
    assert!(t.by_role(Role::ListBoxOption).is_empty());
    let field = t.expect(Role::TextInput, "Search in files");
    assert!(field.is_focused());
    assert_eq!(field.value(), Some(""));
    // Deleting the text does the same.
    h.type_text("hello");
    h.key("enter");
    assert!(h.tree().find(Role::Tree, "Project files").is_none());
    h.key("ctrl-a");
    h.key("delete");
    h.tree().expect(Role::Tree, "Project files");
    // Escape from the results list ends the search too and moves to the tree.
    h.type_text("hello");
    h.key("enter");
    h.key("down");
    h.key("escape");
    let t = h.tree();
    assert!(t.find(Role::Tree, "Project files").is_some(), "{}", t.dump());
    assert!(t.by_role(Role::ListBoxOption).is_empty());
    // With no search on, Escape in the field hands the focus to the open file.
    h.open_from_tree("README.md");
    h.key("ctrl-shift-f");
    h.key("escape");
    assert!(h.tree().expect(Role::MultilineTextInput, "README.md").is_focused());
}

#[test]
fn folding_a_block_hides_its_lines() {
    let dir = project("fold");
    let mut h = Harness::new(&dir);
    h.open_from_tree("src/main.rs");
    h.frames(3);
    h.key("ctrl-shift-[");
    let line = h.tree().expect(Role::MultilineTextInput, "src/main.rs").caret_line();
    assert_eq!(line.as_deref(), Some("fn main() {"));
    // The status line names the language the highlighter works in.
    assert!(h.tree().expect(Role::Status, "Status").value().unwrap().contains("Rust"));
    h.key("down");
    // With the body folded the next line down is the closing brace.
    let line = h.tree().expect(Role::MultilineTextInput, "src/main.rs").caret_line();
    assert_eq!(line.as_deref(), Some("}"), "{}", h.tree().dump());
}

#[test]
fn settings_layers_apply_in_order_and_commands_write_the_machine_layer() {
    let dir = project("settings");
    let config = TempDir::new("config");
    config.write("group.toml", "theme = \"dark\"\n[editor]\ntab_size = 2\n");
    config.write("machine.toml", "[editor]\ntab_size = 3\n");
    dir.write(".taco/settings.toml", "[editor]\ntab_size = 8\n");
    let host = HostPaths {
        group: Some(config.0.join("group.toml")),
        machine: Some(config.0.join("machine.toml")),
        identity: None,
    };
    let mut h = Harness::with(&[&dir.0], host);
    assert_eq!(h.app.settings.tab_size, 8, "project beats machine beats group");
    // The toggle writes the machine layer and the theme follows.
    h.key("ctrl-alt-h");
    assert!(h.ui.cx.theme.high_contrast);
    let machine = config.read("machine.toml");
    assert!(machine.contains("theme = \"contrast-night\"") && machine.contains("tab_size = 3"), "{machine}");
    // The project layer wins over a machine value for the same key.
    dir.write(".taco/settings.toml", "theme = \"dark\"\n");
    h.app.run_command(&mut h.ui.cx, "settings.reload");
    h.frames(3);
    assert!(!h.ui.cx.theme.high_contrast, "the project layer says dark");
    assert_eq!(h.app.layers.origin("theme"), Some(taco_app::settings::Layer::Project));
}

#[test]
fn a_settings_file_is_edited_in_a_tab_and_applied_on_save() {
    let dir = project("editsettings");
    let mut h = Harness::new(&dir);
    h.app.run_command(&mut h.ui.cx, "settings.open_project");
    h.frames(4);
    h.tree().expect(Role::Tab, "settings.toml");
    h.type_text("[editor]\ntab_size = 6\n");
    h.key("ctrl-s");
    assert_eq!(dir.read(".taco/settings.toml"), "[editor]\ntab_size = 6\n");
    assert_eq!(h.app.settings.tab_size, 6);
}

#[test]
fn an_inactive_workspace_keeps_only_its_status_stream() {
    let a = project("ws-a");
    let b = TempDir::new("ws-b");
    b.write("notes.md", "# Notes\n");
    let mut h = Harness::with(&[&a.0, &b.0], quiet_host());
    h.open_from_tree("src/main.rs");
    h.open_from_tree("README.md");
    let entities_with_two_buffers = h.ui.cx.live_entities();
    assert_eq!(h.app.live().unwrap().buffers.len(), 2);

    // Unsaved changes block the switch.
    h.type_text("x");
    h.key("ctrl-shift-p");
    h.type_text("switch work");
    h.key("enter");
    h.key("down");
    h.key("enter");
    assert_eq!(h.app.active, 0, "unsaved text keeps the workspace active");

    h.key("ctrl-s");
    h.key("ctrl-shift-p");
    h.type_text("switch work");
    h.key("enter");
    // The palette lists both workspaces; choose the second.
    let t = h.tree();
    assert_eq!(t.by_role(Role::ListBoxOption).len(), 2, "{}", t.dump());
    h.key("down");
    h.key("enter");
    assert_eq!(h.app.active, 1);
    let first = &h.app.slots[0];
    assert!(first.live.is_none(), "nothing but the status stream remains of the inactive workspace");
    assert!(first.status.len() >= 3, "{:?}", first.status.entries().map(|e| e.text.clone()).collect::<Vec<_>>());
    assert!(first.status.last().unwrap().starts_with("Deactivated"));
    assert!(h.ui.cx.live_entities() < entities_with_two_buffers, "the editors and widget states are gone");
    h.tree().expect(Role::TreeItem, "notes.md");
    assert!(h.tree().by_role(Role::Tab).is_empty());
}

#[test]
fn the_terminal_runs_a_program_on_the_local_pty() {
    let dir = project("terminal");
    let shell = if cfg!(windows) { "cmd.exe" } else { "sh" };
    dir.write(".taco/settings.toml", &format!("[terminal]\nshell = \"{shell}\"\n"));
    let platform = Box::new(taco_platform_desktop::DesktopPlatform::new());
    let mut h = Harness::on(&[&dir.0], quiet_host(), platform);
    h.key("ctrl-j");
    assert!(h.tree().expect(Role::Terminal, "Terminal").is_focused(), "{}", h.tree().dump());
    h.type_text("echo taco-pty-works");
    h.key("enter");
    let mut seen = false;
    for _ in 0..200 {
        std::thread::sleep(Duration::from_millis(50));
        h.frames(1);
        let value = h.tree().expect(Role::Terminal, "Terminal").value().unwrap_or("").to_owned();
        // The command line itself shows too; the output is a line that is only the word.
        if value.lines().any(|l| l.trim() == "taco-pty-works") {
            seen = true;
            break;
        }
    }
    assert!(seen, "{}", h.tree().expect(Role::Terminal, "Terminal").value().unwrap_or(""));
    h.key("ctrl-j");
    assert!(h.tree().find(Role::Terminal, "Terminal").is_none());
}

#[test]
fn every_command_is_reachable_from_the_palette() {
    let dir = project("allcommands");
    let mut h = Harness::new(&dir);
    h.key("ctrl-shift-p");
    // The list is virtualized: the set size says how many items there are.
    let results = h.tree().expect(Role::ListBox, "Results").size_of_set();
    assert_eq!(results, Some(taco_app::commands::COMMANDS.len().min(50)));
}

/// A harness on the real platform, so the file watcher is the system's.
fn on_disk(dir: &TempDir) -> Harness {
    Harness::on(&[&dir.0], quiet_host(), Box::new(taco_platform_desktop::DesktopPlatform::new()))
}

/// Runs frames until `done` holds; the watcher delivers from another thread.
fn wait_for(h: &mut Harness, what: &str, done: impl Fn(&Harness) -> bool) {
    for _ in 0..200 {
        if done(h) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
        h.frames(1);
    }
    panic!("timed out waiting for {what}\n{}", h.tree().dump());
}

fn first_line(h: &Harness, label: &str) -> String {
    h.tree().expect(Role::MultilineTextInput, label).caret_line().unwrap_or_default()
}

fn status(h: &Harness) -> String {
    h.tree().expect(Role::Status, "Status").value().unwrap_or("").to_owned()
}

#[test]
fn an_external_change_reloads_an_open_buffer_without_changes() {
    let dir = project("watch-reload");
    let mut h = on_disk(&dir);
    h.open_from_tree("README.md");
    assert_eq!(first_line(&h, "README.md"), "# Demo");
    dir.write("README.md", "# Changed outside\n");
    wait_for(&mut h, "the reload", |h| first_line(h, "README.md") == "# Changed outside");
    assert!(!h.tree().expect(Role::Status, "Status").value().unwrap().contains("unsaved"));
    assert!(h.tree().find(Role::Tab, "README.md").is_some(), "the tab is not marked");
}

#[test]
fn an_external_change_to_a_modified_buffer_is_a_conflict_not_an_overwrite() {
    let dir = project("watch-conflict");
    let mut h = on_disk(&dir);
    h.open_from_tree("README.md");
    h.type_text("mine ");
    dir.write("README.md", "# Theirs\n");
    wait_for(&mut h, "the conflict", |h| h.tree().find(Role::Tab, "README.md (changed on disk)").is_some());
    assert_eq!(first_line(&h, "README.md"), "mine # Demo", "the buffer keeps its text");
    assert_eq!(dir.read("README.md"), "# Theirs\n");
    // The first save is refused, the second overwrites.
    h.key("ctrl-s");
    assert_eq!(dir.read("README.md"), "# Theirs\n");
    assert!(status(&h).contains("save again"), "{}", status(&h));
    h.key("ctrl-s");
    assert_eq!(dir.read("README.md"), "mine # Demo\n\nA small project.\n");
    assert!(h.tree().find(Role::Tab, "README.md").is_some());
}

#[test]
fn a_refused_overwrite_does_not_count_for_a_later_change_on_disk() {
    let dir = project("watch-stale");
    let mut h = on_disk(&dir);
    let marked = |h: &Harness| h.tree().find(Role::Tab, "README.md (changed on disk)").is_some();
    h.open_from_tree("README.md");
    h.type_text("mine ");
    dir.write("README.md", "# Theirs\n");
    wait_for(&mut h, "the conflict", marked);
    h.key("ctrl-s");
    assert!(status(&h).contains("save again"), "{}", status(&h));
    // Another change outside, before the second save.
    dir.write("README.md", "# Theirs, later\n");
    h.key("ctrl-s");
    assert_eq!(dir.read("README.md"), "# Theirs, later\n", "a change nobody was told of was overwritten");
    // The person takes the text on disk instead, types on, and the file changes outside again.
    h.app.run_command(&mut h.ui.cx, "file.reload");
    h.frames(4);
    h.type_text("more ");
    dir.write("README.md", "# Theirs again\n");
    wait_for(&mut h, "the second conflict", marked);
    h.key("ctrl-s");
    assert_eq!(dir.read("README.md"), "# Theirs again\n", "the second change was overwritten without a word");
    h.key("ctrl-s");
    assert_eq!(dir.read("README.md"), "more # Theirs, later\n");
}

#[test]
fn reload_from_disk_takes_the_disk_text_and_clears_the_conflict() {
    let dir = project("watch-reload-cmd");
    let mut h = on_disk(&dir);
    h.open_from_tree("README.md");
    h.type_text("mine ");
    dir.write("README.md", "# Theirs\n");
    wait_for(&mut h, "the conflict", |h| h.tree().find(Role::Tab, "README.md (changed on disk)").is_some());
    h.key("ctrl-shift-p");
    h.type_text("reload from");
    h.key("enter");
    wait_for(&mut h, "the reload", |h| first_line(h, "README.md") == "# Theirs");
    assert!(h.tree().find(Role::Tab, "README.md").is_some());
}

#[test]
fn atomic_save_is_not_shown_as_deleted_and_external_atomic_save_reloads_open_file() {
    let dir = project("watch-atomic-save");
    let mut h = on_disk(&dir);
    h.open_from_tree("README.md");
    h.type_text("saved ");
    h.key("ctrl-s");
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(50));
        h.frames(1);
    }
    assert!(h.tree().find(Role::Tab, "README.md").is_some(), "own save must keep the tab clean: {}", h.tree().dump());
    assert!(!status(&h).contains("deleted"), "{}", status(&h));

    taco_fs::save(&dir.0.join("README.md"), b"# External atomic\n").unwrap();
    wait_for(&mut h, "reload from atomic rename", |h| first_line(h, "README.md") == "# External atomic");
    assert!(h.tree().find(Role::Tab, "README.md").is_some());
}

#[test]
fn files_created_and_removed_outside_show_up_in_the_tree() {
    let dir = project("watch-tree");
    let mut h = on_disk(&dir);
    assert!(h.tree().find(Role::TreeItem, "notes.md").is_none());
    dir.write("notes.md", "# Notes\n");
    wait_for(&mut h, "the new file", |h| h.tree().find(Role::TreeItem, "notes.md").is_some());
    std::fs::remove_file(dir.0.join("notes.md")).unwrap();
    wait_for(&mut h, "the removal", |h| h.tree().find(Role::TreeItem, "notes.md").is_none());
    // Build output is excluded: no rescan for it, and the tree does not change.
    dir.write("target/debug/more.txt", "x");
    h.frames(10);
    assert!(h.tree().find(Role::TreeItem, "target").is_none());
}

#[test]
fn the_terminal_is_a_platform_pty_sized_to_the_panel() {
    let dir = project("terminal-size");
    let mut h = Harness::new(&dir);
    h.key("ctrl-j");
    let live = h.app.live().expect("live");
    let session = live.terminal.as_ref().expect("a terminal").borrow();
    // The headless PTY echoes; the model follows the panel, not the 100x24 it started with.
    let (cols, rows) = (session.term.cols(), session.term.rows());
    assert!((cols, rows) != (100, 24), "{cols}x{rows}");
    assert!(cols > 20 && rows > 3);
}

#[test]
fn a_pause_is_a_status_event() {
    let dir = project("lifecycle");
    let mut h = Harness::new(&dir);
    h.app.lifecycle(taco_platform::Lifecycle::Paused);
    h.frames(2);
    assert!(status(&h).starts_with("Paused"), "{}", status(&h));
}

#[test]
fn the_explorer_is_the_side_view_at_the_start() {
    let dir = project("start-view");
    let h = Harness::new(&dir);
    let t = h.tree();
    assert_eq!(t.expect(Role::Button, "Explorer").toggled(), Some(Toggled::True), "{}", t.dump());
    t.expect(Role::Tree, "Project files");
    // Search is a field at the bottom of the explorer, not a view of its own.
    assert!(t.find(Role::Button, "Search").is_none(), "{}", t.dump());
    assert!(t.find(Role::Region, "Search").is_none(), "{}", t.dump());
    t.expect(Role::TextInput, "Search in files");
}

// ---- menu bar, window frame, editor keys ----

impl Harness {
    fn hover(&mut self, id: Id) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", self.tree().dump()));
        self.ui.pointer_move(r.x + r.w / 2.0, r.y + r.h / 2.0, Modifiers::NONE, false);
        self.frames(4);
    }

    fn open_menu(&self) -> Option<String> {
        self.tree().by_role(Role::Menu).first().and_then(|m| m.label().map(str::to_owned))
    }

    fn frameless(&mut self) {
        self.ui.cx.set_chrome(WindowChrome { client_decorations: true, maximized: false, corner_radius: 0.0 });
        self.frames(4);
    }
}

impl Harness {
    fn chrome(&mut self, maximized: bool, corner_radius: f32) {
        self.ui.cx.set_chrome(WindowChrome { client_decorations: true, maximized, corner_radius });
        self.frames(4);
    }

    /// The rectangles of the rounded quads of the last frame with their radii (top left, top right,
    /// bottom right, bottom left), the frames of the cards and the corner masks.
    fn rounded(&self) -> (Vec<(taco_render::Rect, [f32; 4])>, usize, usize) {
        use taco_render::Primitive;
        let (mut quads, mut borders, mut masks) = (Vec::new(), 0, 0);
        for p in self.ui.scene().primitives() {
            match p {
                Primitive::RoundedQuad { rect, radii, .. } => quads.push((*rect, *radii)),
                Primitive::RoundedBorder { .. } => borders += 1,
                Primitive::CornerMask { .. } => masks += 1,
                _ => {}
            }
        }
        (quads, borders, masks)
    }
}

#[test]
fn on_a_rounded_window_the_outermost_corners_of_the_cards_are_the_radius_less_2_and_the_rest_are_square() {
    let dir = project("corners");
    let mut h = Harness::new(&dir);
    // A window the system frames, or does not round: every corner is square.
    assert!(h.rounded().0.is_empty());
    h.chrome(false, 0.0);
    assert!(h.rounded().0.is_empty());
    // Windows 11 rounds the window by 8 px: 6 px on the outer corners of the cards that touch its corners.
    h.chrome(false, 8.0);
    let (quads, borders, masks) = h.rounded();
    let top = h.ui.rect_of(Id::new("top-bar")).unwrap();
    let rail = h.ui.rect_of(Id::new("rail")).unwrap();
    let editor = h.panel_rect(Panel::Editor);
    assert_eq!(quads.len(), 3, "{quads:?}");
    assert!(quads.contains(&(top, [6.0, 6.0, 0.0, 0.0])), "the top bar: top left and top right: {quads:?}");
    assert!(quads.contains(&(rail, [0.0, 0.0, 0.0, 6.0])), "the rail: bottom left: {quads:?}");
    assert!(quads.contains(&(editor, [0.0, 0.0, 6.0, 0.0])), "the card in the bottom right corner: {quads:?}");
    assert_eq!((borders, masks), (3, 3), "the frames follow the curve and the squared corners are masked");
    // The explorer is beside the rail, not in a corner of the window.
    let explorer = h.panel_rect(Panel::Explorer);
    assert!(quads.iter().all(|(r, _)| *r != explorer));
    // The small preference (4 px) gives 2 px.
    h.chrome(false, 4.0);
    assert!(h.rounded().0.iter().all(|(_, r)| r.iter().all(|v| *v == 0.0 || *v == 2.0)));
    assert_eq!(h.rounded().0.len(), 3);
    // Maximized: no rounding anywhere.
    h.chrome(true, 0.0);
    assert!(h.rounded().0.is_empty());
    h.chrome(true, 8.0);
    assert!(h.rounded().0.is_empty(), "a maximized window has square corners whatever it reports");
}

#[test]
fn the_rounded_corner_is_on_whichever_card_is_in_the_bottom_right_corner() {
    let dir = project("corners-move");
    let mut h = Harness::new(&dir);
    h.chrome(false, 8.0);
    h.click(Id::new("rail").with("terminal"));
    let (quads, _, _) = h.rounded();
    let terminal = h.panel_rect(Panel::Terminal);
    assert!(quads.contains(&(terminal, [0.0, 0.0, 6.0, 0.0])), "{quads:?}");
    assert!(quads.iter().all(|(r, _)| *r != h.panel_rect(Panel::Editor)), "the editor is above it now");
    // A maximized panel fills the corner.
    let g = h.grip(Panel::Editor);
    let (x, y) = (g.x + 4.0, g.y + 4.0);
    h.frames(12);
    h.press_at(x, y);
    h.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
    h.press_at(x, y);
    h.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
    h.frames(4);
    let editor = h.panel_rect(Panel::Editor);
    assert!(h.rounded().0.contains(&(editor, [0.0, 0.0, 6.0, 0.0])), "{:?}", h.rounded().0);
}

#[test]
fn a_menu_title_lies_inside_the_frame_of_the_top_bar_with_a_mouse_and_with_a_finger() {
    // Touch controls are 40 px; the bar has 38 px inside its 1 px frame. A title taller than that would have
    // its focus outline under the frame lines, and only the two vertical sides would show.
    for touch in [false, true] {
        let dir = project(&format!("menu-frame-{touch}"));
        let h = Harness::build(&[&dir.0], quiet_host(), Box::new(HeadlessPlatform::default()), touch);
        let bar = h.ui.rect_of(Id::new("top-bar")).expect("the top bar");
        for name in ["File", "View", "Go", "Settings"] {
            let r = h.ui.rect_of(ids::menu_button(name)).expect("a menu title");
            assert!(r.y >= bar.y + 1.0 && r.y + r.h <= bar.y + bar.h - 1.0, "{name} (touch {touch}): {r:?} in {bar:?}");
        }
    }
}

#[test]
fn hovering_another_menu_title_switches_the_open_menu() {
    let dir = project("menu-hover");
    let mut h = Harness::new(&dir);
    // Without an open menu, hovering a title opens nothing.
    h.hover(ids::menu_button("View"));
    assert_eq!(h.open_menu(), None);
    // A mouse goes to File before it clicks there, and so leaves View.
    h.hover(ids::menu_button("File"));
    h.click(ids::menu_button("File"));
    assert_eq!(h.open_menu().as_deref(), Some("File"));
    h.hover(ids::menu_button("View"));
    assert_eq!(h.open_menu().as_deref(), Some("View"), "{}", h.tree().dump());
    h.tree().expect(Role::MenuItem, "Reset layout");
    h.hover(ids::menu_button("Go"));
    assert_eq!(h.open_menu().as_deref(), Some("Go"));
    // Hovering the title of the open menu keeps it open.
    h.hover(ids::menu_button("Go"));
    assert_eq!(h.open_menu().as_deref(), Some("Go"));
    // A click on the open title closes it.
    h.click(ids::menu_button("Go"));
    assert_eq!(h.open_menu(), None, "{}", h.tree().dump());
}

#[test]
fn escape_closes_a_menu_and_left_and_right_move_between_menus() {
    let dir = project("menu-keys");
    let mut h = Harness::new(&dir);
    h.click(ids::menu_button("File"));
    h.key("arrowright");
    assert_eq!(h.open_menu().as_deref(), Some("View"));
    // The View menu starts with submenus, where Right opens the submenu; from its last item,
    // Reset layout, Right goes on to the next menu.
    let last = h.tree().expect(Role::MenuItem, "Reset layout").position_in_set().unwrap() - 1;
    for _ in 0..last {
        h.key("down");
    }
    h.key("arrowright");
    assert_eq!(h.open_menu().as_deref(), Some("Go"));
    h.key("arrowright");
    assert_eq!(h.open_menu().as_deref(), Some("Settings"));
    h.key("arrowright");
    assert_eq!(h.open_menu().as_deref(), Some("File"), "the menus wrap around");
    h.key("arrowleft");
    assert_eq!(h.open_menu().as_deref(), Some("Settings"));
    h.key("escape");
    assert_eq!(h.open_menu(), None);
}

impl Harness {
    /// A touch screen with the desktop layout: a tablet in landscape.
    fn tablet(dir: &TempDir) -> Harness {
        Harness::build(&[&dir.0], quiet_host(), Box::new(HeadlessPlatform::default()), true)
    }

    fn centre(&self, id: Id) -> (f32, f32) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", self.tree().dump()));
        (r.x + r.w / 2.0, r.y + r.h / 2.0)
    }

    fn finger(&mut self, phase: TouchPhase, (x, y): (f32, f32)) {
        self.ui.touch(Touch { id: 1, phase, x, y });
    }

    fn tap(&mut self, id: Id) {
        let at = self.centre(id);
        self.finger(TouchPhase::Start, at);
        self.finger(TouchPhase::End, at);
        self.frames(4);
    }
}

#[test]
fn on_a_touch_screen_a_tap_on_another_menu_title_opens_its_menu_at_once() {
    let dir = project("menu-tap");
    let mut h = Harness::tablet(&dir);
    h.tap(ids::menu_button("File"));
    assert_eq!(h.open_menu().as_deref(), Some("File"));
    // One tap: the press on the title is not a press outside the open menu, so it does not only close it.
    h.tap(ids::menu_button("View"));
    assert_eq!(h.open_menu().as_deref(), Some("View"), "{}", h.tree().dump());
    assert_eq!(h.tree().expect(Role::MenuItem, "View").is_expanded(), Some(true));
    h.tap(ids::menu_button("Settings"));
    assert_eq!(h.open_menu().as_deref(), Some("Settings"));
    // A tap on the title of the open menu closes it.
    h.tap(ids::menu_button("Settings"));
    assert_eq!(h.open_menu(), None, "{}", h.tree().dump());
}

#[test]
fn on_a_touch_screen_a_finger_slid_onto_another_menu_title_opens_its_menu() {
    let dir = project("menu-slide");
    let mut h = Harness::tablet(&dir);
    h.tap(ids::menu_button("File"));
    // Along the bar, from the open title to the next one.
    let (from, to) = (h.centre(ids::menu_button("File")), h.centre(ids::menu_button("Go")));
    h.finger(TouchPhase::Start, from);
    h.finger(TouchPhase::Move, ((from.0 + to.0) / 2.0, from.1));
    h.finger(TouchPhase::Move, to);
    h.frames(4);
    assert_eq!(h.open_menu().as_deref(), Some("Go"), "while the finger is down\n{}", h.tree().dump());
    h.finger(TouchPhase::End, to);
    h.frames(4);
    assert_eq!(h.open_menu().as_deref(), Some("Go"), "lifting the finger on the title keeps its menu");
    // Out of the open menu, from its first item up onto a title.
    let item = h.centre(ids::bar_menu().with(0));
    let to = h.centre(ids::menu_button("Settings"));
    h.finger(TouchPhase::Start, item);
    h.finger(TouchPhase::Move, (to.0, to.1 + 6.0));
    h.finger(TouchPhase::Move, to);
    h.frames(4);
    assert_eq!(h.open_menu().as_deref(), Some("Settings"), "{}", h.tree().dump());
    h.finger(TouchPhase::End, to);
    h.frames(4);
    assert_eq!(h.open_menu().as_deref(), Some("Settings"));
}

#[test]
fn closing_a_menu_of_the_bar_puts_the_focus_where_the_kit_says() {
    let dir = project("menu-focus");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    assert!(h.tree().expect(Role::MultilineTextInput, "README.md").is_focused());
    h.click(ids::menu_button("Go"));
    assert_eq!(h.ui.focused(), Some(ids::bar_menu()), "the menu has the keys");
    h.key("arrowleft");
    assert_eq!(h.open_menu().as_deref(), Some("View"));
    assert_eq!(h.ui.focused(), Some(ids::bar_menu()), "and keeps them on the next menu");
    // Escape leaves the focus on the title of the menu that was open.
    h.key("escape");
    assert_eq!(h.open_menu(), None);
    assert_eq!(h.ui.focused(), Some(ids::menu_button("View")));
    assert!(h.tree().audit().is_empty(), "{:?}", h.tree().audit());
    // A press outside gives the focus back to the file that had it before the menu opened.
    h.open_from_tree("README.md");
    assert!(h.tree().expect(Role::MultilineTextInput, "README.md").is_focused());
    h.click(ids::menu_button("File"));
    h.click(Id::new("status"));
    assert_eq!(h.open_menu(), None);
    assert!(h.tree().expect(Role::MultilineTextInput, "README.md").is_focused(), "{}", h.tree().dump());
}

#[test]
fn a_window_with_a_system_frame_has_no_window_buttons() {
    let dir = project("framed");
    let h = Harness::new(&dir);
    let t = h.tree();
    for label in ["Minimize", "Maximize", "Restore", "Close"] {
        assert!(t.find(Role::Button, label).is_none(), "{label}\n{}", t.dump());
    }
    t.expect(Role::Image, "Taco");
}

#[test]
fn the_top_bar_of_a_frameless_window_has_the_window_buttons_and_asks_the_window() {
    let dir = project("frameless");
    let mut h = Harness::new(&dir);
    h.frameless();
    let t = h.tree();
    t.validate().unwrap_or_else(|e| panic!("{e}\n{}", t.dump()));
    for label in ["Minimize", "Maximize", "Close"] {
        t.expect(Role::Button, label);
    }
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());

    h.click(Id::new("window").with("minimize"));
    assert_eq!(h.ui.cx.take_window_requests(), [WindowRequest::Minimize]);
    h.click(Id::new("window").with("maximize"));
    assert_eq!(h.ui.cx.take_window_requests(), [WindowRequest::ToggleMaximize]);
    h.click(Id::new("window").with("close"));
    assert_eq!(h.ui.cx.take_window_requests(), [WindowRequest::Close]);

    // Once the window is maximized the same button restores it.
    h.ui.cx.set_chrome(WindowChrome { client_decorations: true, maximized: true, corner_radius: 0.0 });
    h.frames(4);
    h.tree().expect(Role::Button, "Restore");
    assert!(h.tree().find(Role::Button, "Maximize").is_none());
}

#[test]
fn an_empty_part_of_the_top_bar_drags_the_window_and_a_double_click_maximizes() {
    let dir = project("drag");
    let mut h = Harness::new(&dir);
    h.frameless();
    let space = h.ui.rect_of(Id::new("top-drag").with("space")).expect("the empty part of the bar");
    let (x, y) = (space.x + space.w / 2.0, space.y + space.h / 2.0);
    h.ui.pointer_down(x, y, Button::Primary, Modifiers::NONE, false);
    h.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
    assert_eq!(h.ui.cx.take_window_requests(), [WindowRequest::Drag]);
    h.now += 0.1;
    h.ui.set_time(h.now);
    h.ui.pointer_down(x, y, Button::Primary, Modifiers::NONE, false);
    assert_eq!(h.ui.cx.take_window_requests(), [WindowRequest::ToggleMaximize]);
    h.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
    // The buttons of the bar are not drag areas.
    let (cx, cy) = {
        let r = h.ui.rect_of(Id::new("window").with("minimize")).unwrap();
        (r.x + r.w / 2.0, r.y + r.h / 2.0)
    };
    h.now += 1.0;
    h.ui.set_time(h.now);
    h.ui.pointer_down(cx, cy, Button::Primary, Modifiers::NONE, false);
    assert!(h.ui.cx.take_window_requests().is_empty());
}

#[test]
fn a_window_with_a_system_frame_ignores_drags_on_the_bar() {
    let dir = project("no-drag");
    let mut h = Harness::new(&dir);
    let space = h.ui.rect_of(Id::new("top-drag").with("space")).expect("the empty part of the bar");
    h.ui.pointer_down(space.x + 5.0, space.y + 5.0, Button::Primary, Modifiers::NONE, false);
    assert!(h.ui.cx.take_window_requests().is_empty());
}

/// The caret line and the selection (anchor and focus columns) of the open editor.
fn caret(h: &Harness) -> (String, (usize, usize)) {
    let t = h.tree();
    let editor = t.by_role(Role::MultilineTextInput).into_iter().next().expect("an editor");
    (editor.caret_line().unwrap_or_default(), editor.text_selection().unwrap_or((0, 0)))
}

#[test]
fn word_keys_delete_move_and_select_in_the_editor() {
    let dir = project("words");
    dir.write("words.txt", "alpha beta gamma\n");
    let mut h = Harness::new(&dir);
    h.open_from_tree("words.txt");
    h.key("ctrl-home");
    h.key("ctrl-delete");
    assert_eq!(caret(&h).0, " beta gamma", "Ctrl+Delete deletes the word to the right");
    h.key("ctrl-right");
    assert_eq!(caret(&h).1, (5, 5), "Ctrl+Right moves by a word");
    h.key("ctrl-backspace");
    assert_eq!(caret(&h).0, "  gamma", "Ctrl+Backspace deletes the word to the left");
    h.key("ctrl-shift-right");
    assert_eq!(caret(&h).1, (1, 7), "Ctrl+Shift+Right selects a word");
    h.key("ctrl-shift-left");
    assert_eq!(caret(&h).1, (1, 2));
    h.key("ctrl-left");
    assert_eq!(caret(&h).1, (0, 0));
    h.key("end");
    assert_eq!(caret(&h).1, (7, 7));
    h.key("home");
    assert_eq!(caret(&h).1, (2, 2), "Home goes to the first word before the line start");
    h.key("home");
    assert_eq!(caret(&h).1, (0, 0));
    h.key("ctrl-end");
    assert_eq!(caret(&h), (String::new(), (0, 0)), "Ctrl+End goes to the end of the text, the empty last line");
    h.key("ctrl-home");
    assert_eq!(caret(&h).0, "  gamma");
}

#[test]
fn shift_delete_ctrl_insert_and_shift_insert_are_cut_copy_and_paste() {
    let dir = project("old-clipboard");
    dir.write("clip.txt", "one two\n");
    let mut h = Harness::new(&dir);
    h.open_from_tree("clip.txt");
    h.key("ctrl-home");
    h.key("ctrl-shift-right");
    h.key("ctrl-insert");
    assert_eq!(h.ui.cx.clipboard(), "one");
    assert_eq!(caret(&h).0, "one two");
    h.key("shift-delete");
    assert_eq!(h.ui.cx.clipboard(), "one");
    assert_eq!(caret(&h).0, " two");
    h.key("end");
    h.key("shift-insert");
    assert_eq!(caret(&h).0, " twoone");
}

/// Six requests wait on one agent. All six appear inline in the agent's chat; the chat viewport
/// clips the overflow, and both the wheel and the Tab key bring clipped buttons into view.
struct SixRequests;

impl taco_agents::AgentsConnector for SixRequests {
    fn nodes(&self) -> Vec<String> {
        vec!["desk".to_owned()]
    }

    fn call(&self, _node: &str, request: &taco_agents::AgentRequest) -> Result<taco_agents::AgentResponse, String> {
        use taco_agents::{AgentRequest, AgentResponse, AgentSnapshot, AgentStatus, NodeInfo, PendingView};
        Ok(match request {
            AgentRequest::Info => AgentResponse::Info(NodeInfo {
                node: "desk".into(),
                repos: vec!["demo".into()],
                kinds: vec!["scripted".into()],
            }),
            AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                name: "scout".into(),
                node: "desk".into(),
                repo: "demo".into(),
                branch: "agent/scout".into(),
                status: AgentStatus::WaitingForApproval,
                task: Some("Run six commands".into()),
                changed_files: Vec::new(),
                tokens: None,
                cost: None,
                pending_approvals: 6,
                version: 1,
                present_connected: false,
                title: None,
                kind: Some("claude".into()),
                mode: None,
                modes: Vec::new(),
            }]),
            AgentRequest::Approvals => AgentResponse::Approvals(
                (1..=6u64)
                    .map(|id| PendingView {
                        id,
                        nonce: u128::from(id),
                        agent: "scout".into(),
                        title: format!("Run command {id}"),
                        kind: "execute".into(),
                        paths: Vec::new(),
                        outside_worktree: false,
                        options: Vec::new(),
                        edits: Vec::new(),
                        since: 0,
                    })
                    .collect(),
            ),
            _ => AgentResponse::Done,
        })
    }

    fn place(&self, _repo: &str) -> Result<String, String> {
        Ok("desk".to_owned())
    }
}

impl Harness {
    /// Frames until `done` holds, with real time between them for the worker threads.
    fn until(&mut self, what: &str, done: impl Fn(&Harness) -> bool) {
        let start = std::time::Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}\n{}", self.tree().dump());
            std::thread::sleep(Duration::from_millis(20));
            self.frames(1);
        }
    }
}

#[test]
fn six_requests_in_the_chat_scroll_and_follow_the_tab_key() {
    let dir = project("inbox");
    let mut h = Harness::new(&dir);
    h.app.set_agents_connector(std::sync::Arc::new(SixRequests));
    h.key("ctrl-shift-a");
    let rows = |h: &Harness| {
        h.tree()
            .by_role(Role::Group)
            .iter()
            .filter(|n| n.label().is_some_and(|l| l.starts_with("Approval request:")))
            .count()
    };
    h.until("six inline request cards", |h| rows(h) == 6);
    h.frames(3);
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());

    let allow = |n: u64| Id::new("req-allow").with(n);
    let rect = |h: &Harness, n: u64| h.ui.rect_of(allow(n)).unwrap_or_else(|| panic!("no button {n}"));
    let vp = h.ui.rect_of(Id::new("agent-chat-viewport")).expect("chat viewport");
    let inside = |h: &Harness, n: u64| {
        let r = rect(h, n);
        r.y >= vp.y - 1.0 && r.bottom() <= vp.bottom() + 1.0
    };
    // Chat starts pinned to the bottom, so the newest request (6) is visible while request 1 is scrolled off-top.
    assert!(inside(&h, 6), "latest request 6 is visible at bottom: {:?} in {:?}", rect(&h, 6), vp);
    assert!(!inside(&h, 1), "earliest request 1 is scrolled above viewport: {:?} in {:?}", rect(&h, 1), vp);

    // Wheel scrolling up reveals request 1; wheel scrolling down returns to request 6.
    h.ui.scroll(vp.x + vp.w / 2.0, vp.y + vp.h / 2.0, 0.0, -2000.0);
    h.frames(4);
    assert!(inside(&h, 1) && !inside(&h, 6), "scrolled up to the first request");
    h.ui.scroll(vp.x + vp.w / 2.0, vp.y + vp.h / 2.0, 0.0, 2000.0);
    h.frames(4);
    assert!(inside(&h, 6) && !inside(&h, 1), "scrolled back down to the last request");

    // Tab from the chat header stop button walks through all six inline Allow buttons and brings each into view.
    h.ui.scroll(vp.x + vp.w / 2.0, vp.y + vp.h / 2.0, 0.0, -2000.0);
    h.frames(4);
    h.ui.set_focus(Some(Id::new("agent-stop")));
    h.frames(2);
    let mut reached = Vec::new();
    // Each card has three buttons (Allow once, Reject, Reject with reason) after the header's.
    for _ in 0..24 {
        h.key("tab");
        h.frames(2);
        for n in 1..=6u64 {
            if h.ui.focused() == Some(allow(n)) {
                reached.push(n);
                assert!(inside(&h, n), "request {n} has focus and must be visible: {:?} in {:?}", rect(&h, n), vp);
            }
        }
    }
    assert_eq!(reached, [1, 2, 3, 4, 5, 6], "{}", h.tree().dump());
}

#[test]
fn theme_choose_theme_lists_the_eight_themes_and_applies_the_choice() {
    let dir = project("themes");
    let mut h = Harness::new(&dir);
    assert_eq!(h.ui.cx.theme.id, "dark", "Dark is the default");
    h.app.run_command(&mut h.ui.cx, "theme.choose");
    h.frames(2);
    let t = h.tree();
    t.expect(Role::Dialog, "Choose theme");
    let names: Vec<&str> = t.by_role(Role::ListBoxOption).iter().filter_map(|o| o.label()).collect();
    assert_eq!(names.len(), 8, "{names:?}");
    assert!(names[0].starts_with("Light") && names[1].starts_with("Dark, current"), "{names:?}");
    h.type_text("dune");
    h.key("enter");
    h.frames(3);
    assert_eq!(h.ui.cx.theme.id, "dune");
    assert!(!h.ui.cx.theme.dark);
}

#[test]
fn ctrl_alt_h_goes_to_the_matching_contrast_theme_and_back() {
    let dir = project("contrastpair");
    let mut h = Harness::new(&dir);
    h.app.run_command(&mut h.ui.cx, "theme.choose");
    h.frames(2);
    h.type_text("parch");
    h.key("enter");
    h.frames(3);
    assert_eq!(h.ui.cx.theme.id, "parchment");
    h.key("ctrl-alt-h");
    assert_eq!(h.ui.cx.theme.id, "contrast-day", "a light base goes to Contrast Day");
    h.key("ctrl-alt-h");
    assert_eq!(h.ui.cx.theme.id, "parchment", "and back to where it came from");
}

#[test]
fn every_gap_between_cards_is_4_px_and_a_splitter_is_that_gap() {
    let dir = project("gaps");
    let mut h = Harness::new(&dir);
    h.open_from_tree("Cargo.toml");
    h.key("ctrl-j");
    h.frames(4);
    let rect = |id: Id| h.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", h.tree().dump()));
    let (top, rail) = (rect(Id::new("top-bar")), rect(Id::new("rail")));
    let (side, editor, bottom) =
        (rect(Panel::Explorer.element()), rect(Panel::Editor.element()), rect(Panel::Terminal.element()));
    // A splitter is named after the node on its far side: the middle column, the terminal.
    let dock = Id::new("dock");
    let (divider_x, divider_y) =
        (rect(dock.with("splitter").with("middle")), rect(dock.with("splitter").with("terminal")));
    let eq = |a: f32, b: f32, what: &str| assert!((a - b).abs() < 0.01, "{what}: {a} is not {b}");
    // 4 px of padding around the window.
    eq(top.x, 4.0, "left padding");
    eq(top.y, 4.0, "top padding");
    eq(1280.0 - top.right(), 4.0, "right padding");
    eq(800.0 - bottom.bottom(), 4.0, "bottom padding");
    // 4 px between all cards.
    eq(rail.y - top.bottom(), 4.0, "top bar to rail");
    eq(side.x - rail.right(), 4.0, "rail to explorer");
    eq(editor.x - side.right(), 4.0, "explorer to editor");
    eq(bottom.y - editor.bottom(), 4.0, "editor to bottom panel");
    eq(editor.right(), top.right(), "the editor reaches the right padding");
    // A splitter is the gap itself.
    eq(divider_x.w, 4.0, "side splitter width");
    eq(divider_y.h, 4.0, "bottom splitter height");
    // The top bar, the rail and the panels are the sizes of the kit.
    eq(top.h, 40.0, "top bar");
    eq(rail.w, 42.0, "rail");
    let explorer_header = h.ui.rect_of(Panel::Explorer.element().with("header")).unwrap();
    eq(explorer_header.h, 32.0, "panel header");
}

#[test]
fn there_is_no_status_bar_and_the_caret_position_is_in_the_header_of_the_editor() {
    let dir = project("nostatusbar");
    let mut h = Harness::new(&dir);
    h.open_from_tree("Cargo.toml");
    let t = h.tree();
    // The status region is in the top bar; nothing lies below the cards.
    let bar = h.ui.rect_of(Id::new("top-bar")).unwrap();
    let status = h.ui.rect_of(Id::new("status")).unwrap();
    assert!(status.y >= bar.y && status.bottom() <= bar.bottom(), "the status is part of the top bar");
    let editor = h.ui.rect_of(Panel::Editor.element()).unwrap();
    assert_eq!(800.0 - editor.bottom(), 4.0, "the editor reaches the bottom padding: no bar under it");
    assert!(t.expect(Role::Status, "Status").value().unwrap().contains("Ln 1, Col 1"), "{}", t.dump());
}

// ---- submenus ----

impl Harness {
    /// The row id of the item `label` of the open menu (the first level).
    fn menu_row(&self, label: &str) -> Id {
        let t = self.tree();
        let item = t.expect(Role::MenuItem, label);
        // Rows are numbered by their index in the items; the View menu has a line (not an item) after its three
        // submenus, so the rows after it are one further than their position in the menu.
        let position = item.position_in_set().expect("a position in the menu") - 1;
        let view = t.find(Role::Menu, "View").is_some();
        ids::bar_menu().with(if view && position >= 3 { position + 1 } else { position })
    }

    fn move_to(&mut self, id: Id, frames: usize) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", self.tree().dump()));
        self.ui.pointer_move(r.x + r.w / 2.0, r.y + r.h / 2.0, Modifiers::NONE, false);
        self.frames(frames);
    }
}

#[test]
fn menus_name_actions_without_the_category_and_group_other_categories_in_submenus() {
    let dir = project("submenu-labels");
    let mut h = Harness::new(&dir);
    h.click(ids::menu_button("View"));
    let t = h.tree();
    // A command of the menu's own category is an item named by its action.
    t.expect(Role::MenuItem, "Reset layout");
    assert!(t.find(Role::MenuItem, "View: Reset layout").is_none());
    // The others are in submenus named after their category.
    for category in ["Panels", "Editor", "Theme"] {
        let item = t.expect(Role::MenuItem, category);
        assert!(item.has_popup(), "{category}");
        assert_eq!(item.is_expanded(), Some(false), "{category}");
    }
    // A category with one command is an item, not a submenu of one.
    assert!(t.find(Role::MenuItem, "Find in files").is_some_and(|i| !i.has_popup()), "{}", t.dump());
    assert!(t.find(Role::MenuItem, "Search").is_none(), "{}", t.dump());
    assert!(t.find(Role::MenuItem, "Toggle high contrast").is_none());
    assert!(t.find(Role::MenuItem, "Reset layout").is_some_and(|i| !i.has_popup()));
    // The shortcut of a command is on its item in the submenu, once it is open.
    h.click(h.menu_row("Theme"));
    let t = h.tree();
    assert_eq!(t.expect(Role::MenuItem, "Theme").is_expanded(), Some(true));
    t.expect(Role::Menu, "Theme");
    t.expect(Role::MenuItem, "Choose theme");
    // The palette keeps the whole title.
    h.key("escape");
    h.key("escape");
    h.key("ctrl-shift-p");
    h.type_text("find in files");
    let options =
        h.tree().by_role(Role::ListBoxOption).iter().filter_map(|o| o.label().map(str::to_owned)).collect::<Vec<_>>();
    assert!(options.iter().any(|o| o.starts_with("Search: Find in files")), "{options:?}");
}

#[test]
fn hovering_an_item_opens_its_submenu_after_a_delay_and_a_click_runs_an_item_of_it() {
    let dir = project("submenu-hover");
    let mut h = Harness::new(&dir);
    h.click(ids::menu_button("View"));
    let theme = h.menu_row("Theme");
    // One frame is 50 ms: not long enough.
    h.move_to(theme, 2);
    assert_eq!(h.tree().expect(Role::MenuItem, "Theme").is_expanded(), Some(false));
    h.frames(6);
    assert_eq!(h.tree().expect(Role::MenuItem, "Theme").is_expanded(), Some(true), "{}", h.tree().dump());
    let t = h.tree();
    t.validate().unwrap_or_else(|e| {
        panic!(
            "{e}
{}",
            t.dump()
        )
    });
    assert!(t.audit().is_empty(), "{:?}", t.audit());
    let sub = h.tree().expect(Role::MenuItem, "Choose theme").bounds().expect("bounds");
    // The submenu is to the right of the item.
    let parent = h.ui.rect_of(theme).unwrap();
    assert!(sub.x0 as f32 >= parent.x + parent.w - 1.0, "{sub:?} {parent:?}");
    // Going to another item of the menu that has no submenu closes it after the delay.
    h.move_to(h.menu_row("Reset layout"), 8);
    assert_eq!(h.tree().expect(Role::MenuItem, "Theme").is_expanded(), Some(false));
}

#[test]
fn a_pointer_that_crosses_other_items_on_its_way_to_a_submenu_does_not_close_it() {
    let dir = project("submenu-diagonal");
    let mut h = Harness::new(&dir);
    h.click(ids::menu_button("View"));
    let theme = h.menu_row("Theme");
    h.move_to(theme, 8);
    assert_eq!(h.tree().expect(Role::MenuItem, "Theme").is_expanded(), Some(true));
    // Down to the next item, which has no submenu, and at once into the submenu.
    let theme_pos = h.tree().expect(Role::MenuItem, "Theme").position_in_set().unwrap();
    // The row after Theme is the line; the one after that is Find in files.
    let other = ids::bar_menu().with(theme_pos + 1);
    h.move_to(other, 1);
    let sub_item = h.tree().expect(Role::MenuItem, "Choose theme").bounds().expect("bounds");
    h.ui.pointer_move(
        ((sub_item.x0 + sub_item.x1) / 2.0) as f32,
        ((sub_item.y0 + sub_item.y1) / 2.0) as f32,
        Modifiers::NONE,
        false,
    );
    h.frames(10);
    let t = h.tree();
    assert_eq!(t.expect(Role::MenuItem, "Theme").is_expanded(), Some(true), "{}", t.dump());
    t.expect(Role::MenuItem, "Choose theme");
    // A click in it runs the command: the theme palette opens with its field focused.
    h.ui.pointer_down(
        ((sub_item.x0 + sub_item.x1) / 2.0) as f32,
        ((sub_item.y0 + sub_item.y1) / 2.0) as f32,
        Button::Primary,
        Modifiers::NONE,
        false,
    );
    h.ui.pointer_up(
        ((sub_item.x0 + sub_item.x1) / 2.0) as f32,
        ((sub_item.y0 + sub_item.y1) / 2.0) as f32,
        Button::Primary,
        Modifiers::NONE,
        false,
    );
    h.frames(4);
    assert_eq!(h.open_menu(), None, "{}", h.tree().dump());
    assert!(h.tree().expect(Role::TextInput, "Choose theme").is_focused(), "{}", h.tree().dump());
}

#[test]
fn right_and_enter_open_a_submenu_and_left_and_escape_close_it() {
    let dir = project("submenu-keys");
    let mut h = Harness::new(&dir);
    h.click(ids::menu_button("View"));
    // Down to "Theme".
    let want = h.tree().expect(Role::MenuItem, "Theme").position_in_set().unwrap() - 1;
    for _ in 0..want {
        h.key("down");
    }
    h.key("right");
    let t = h.tree();
    assert_eq!(t.expect(Role::MenuItem, "Theme").is_expanded(), Some(true), "{}", t.dump());
    // The menu is still the View menu: Right did not go to the next menu.
    assert_eq!(h.open_menu().as_deref(), Some("View"));
    // Left closes the submenu and keeps the menu.
    h.key("left");
    assert_eq!(h.tree().expect(Role::MenuItem, "Theme").is_expanded(), Some(false));
    assert_eq!(h.open_menu().as_deref(), Some("View"));
    // Enter opens it again; Escape closes the submenu first and the menu second.
    h.key("enter");
    assert_eq!(h.tree().expect(Role::MenuItem, "Theme").is_expanded(), Some(true));
    h.key("escape");
    assert_eq!(h.tree().expect(Role::MenuItem, "Theme").is_expanded(), Some(false));
    assert_eq!(h.open_menu().as_deref(), Some("View"));
    h.key("escape");
    assert_eq!(h.open_menu(), None);
    // Open again, go into the submenu and run its item with Enter.
    h.click(ids::menu_button("View"));
    for _ in 0..want {
        h.key("down");
    }
    h.key("right");
    h.key("enter");
    assert_eq!(h.open_menu(), None, "{}", h.tree().dump());
    assert!(h.tree().expect(Role::TextInput, "Choose theme").is_focused(), "{}", h.tree().dump());
    // On an item without a submenu Right still goes to the next menu.
    h.key("escape");
    h.click(ids::menu_button("View"));
    let plain = h.tree().expect(Role::MenuItem, "Reset layout").position_in_set().unwrap() - 1;
    for _ in 0..plain {
        h.key("down");
    }
    h.key("right");
    assert_eq!(h.open_menu().as_deref(), Some("Go"));
}

#[test]
fn the_find_field_rests_dimmed_and_is_full_under_the_pointer_the_focus_and_text() {
    let dir = project("find-strength");
    let mut h = Harness::new(&dir);
    assert!(!h.app.search_field_is_full(&h.ui.cx), "dimmed at rest");
    h.hover(ids::search_input());
    assert!(h.app.search_field_is_full(&h.ui.cx), "full under the pointer");
    // The pointer leaves for the tree: dimmed again.
    h.hover(ids::tree());
    assert!(!h.app.search_field_is_full(&h.ui.cx), "dimmed after the pointer left");
    // The focus keeps it full.
    h.key("ctrl-shift-f");
    h.hover(ids::tree());
    assert!(h.app.search_field_is_full(&h.ui.cx), "full while it has the focus");
    // So does text in it, once the focus has gone.
    h.open_from_tree("README.md");
    h.key("ctrl-shift-f");
    h.type_text("hello");
    h.key("f6");
    assert!(!h.ui.cx.focus_within(ids::search_input()));
    h.hover(ids::tabs());
    assert!(h.app.search_field_is_full(&h.ui.cx), "full while it holds text");
}

// ---- panels and the dock ----

impl Harness {
    fn panel_rect(&self, p: Panel) -> taco_render::Rect {
        self.ui.rect_of(p.element()).unwrap_or_else(|| panic!("no panel {p:?}\n{}", self.tree().dump()))
    }

    fn has_panel(&self, p: Panel) -> bool {
        self.ui.rect_of(p.element()).is_some()
    }

    fn grip(&self, p: Panel) -> taco_render::Rect {
        self.ui.rect_of(p.element().with("header").with("grip-title")).expect("the title of the header")
    }

    fn press_at(&mut self, x: f32, y: f32) {
        self.ui.pointer_down(x, y, Button::Primary, Modifiers::NONE, false);
    }

    fn move_at(&mut self, x: f32, y: f32) {
        self.ui.pointer_move(x, y, Modifiers::NONE, false);
        self.frames(2);
    }

    fn release_at(&mut self, x: f32, y: f32) {
        self.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
        self.frames(4);
    }

    /// Drags the header of a panel into the band along an edge of the work area and drops it.
    fn drag_header_to_edge(&mut self, p: Panel, side: DockSide) {
        let area = self.ui.rect_of(Id::new("dock")).unwrap();
        let g = self.grip(p);
        let (x, y) = match side {
            DockSide::Left => (area.x + 10.0, area.y + area.h / 2.0),
            DockSide::Right => (area.right() - 10.0, area.y + area.h / 2.0),
            DockSide::Top => (area.x + area.w / 2.0, area.y + 10.0),
            DockSide::Bottom => (area.x + area.w / 2.0, area.bottom() - 10.0),
        };
        self.press_at(g.x + 4.0, g.y + 4.0);
        self.move_at(g.x + 60.0, g.y + 60.0);
        self.move_at(x, y);
        self.release_at(x, y);
    }
}

#[test]
fn the_rail_shows_and_hides_a_panel_and_a_hidden_panel_keeps_its_size() {
    let dir = project("rail-panels");
    let mut h = Harness::new(&dir);
    assert!(!h.has_panel(Panel::Terminal));
    let before = h.panel_rect(Panel::Explorer);
    h.click(Id::new("rail").with("terminal"));
    assert!(h.has_panel(Panel::Terminal));
    let t = h.tree();
    assert_eq!(t.expect(Role::Button, "Terminal").toggled(), Some(Toggled::True));
    // The explorer keeps its width while another panel comes and goes.
    assert_eq!(h.panel_rect(Panel::Explorer).w, before.w);
    // Size the explorer with the keyboard, hide it and show it again: the size comes back.
    h.click(Id::new("dock").with("splitter").with("middle"));
    for _ in 0..5 {
        h.key("right");
    }
    let wide = h.panel_rect(Panel::Explorer).w;
    assert!(wide > before.w + 30.0, "{wide} against {}", before.w);
    h.click(Id::new("rail").with("explorer"));
    assert!(!h.has_panel(Panel::Explorer));
    h.click(Id::new("rail").with("explorer"));
    assert!((h.panel_rect(Panel::Explorer).w - wide).abs() < 1.0, "the size is the one it had");
    // Hiding every panel leaves a note, not a blank window.
    for p in [Panel::Explorer, Panel::Editor, Panel::Terminal] {
        h.click(Id::new("rail").with(p.id()));
    }
    let t = h.tree();
    assert!(
        t.find(Role::Label, "All panels are hidden. Use the buttons on the left to show them.").is_some(),
        "{}",
        t.dump()
    );
}

#[test]
fn a_splitter_moves_with_the_keys_and_keeps_the_minimum() {
    let dir = project("splitter-keys");
    let mut h = Harness::new(&dir);
    // The middle column has one panel shown, so it stands in the tree under that panel id.
    let splitter = Id::new("dock").with("splitter").with("editor");
    h.click(splitter);
    let start = h.panel_rect(Panel::Explorer).w;
    h.key("right");
    assert!((h.panel_rect(Panel::Explorer).w - start - 8.0).abs() < 1.0, "8 px a key");
    h.key("shift-right");
    assert!((h.panel_rect(Panel::Explorer).w - start - 40.0).abs() < 1.0, "32 px with Shift");
    h.key("home");
    let least = h.panel_rect(Panel::Explorer).w;
    assert!((least - 160.0).abs() < 1.0, "Home goes to the minimum of 160 px, not to 0: {least}");
    h.key("end");
    let most = h.panel_rect(Panel::Editor).w;
    assert!((most - 160.0).abs() < 1.0, "End leaves the other panel its 160 px: {most}");
    assert!(h.tree().expect(Role::Splitter, "Resize panels").numeric_value().is_some());
}

#[test]
fn dragging_a_header_to_an_edge_band_docks_the_panel_there_and_escape_cancels() {
    let dir = project("drag-panel");
    let mut h = Harness::new(&dir);
    let area = h.ui.rect_of(Id::new("dock")).unwrap();
    let editor_before = h.panel_rect(Panel::Editor);
    // A press that moves less than 4 px is no drag.
    let g = h.grip(Panel::Explorer);
    h.press_at(g.x + 4.0, g.y + 4.0);
    h.move_at(g.x + 6.0, g.y + 5.0);
    h.release_at(g.x + 6.0, g.y + 5.0);
    assert_eq!(h.panel_rect(Panel::Editor), editor_before);
    // Escape in the middle of a drag cancels it.
    h.press_at(g.x + 4.0, g.y + 4.0);
    h.move_at(g.x + 200.0, g.y + 100.0);
    h.move_at(area.right() - 10.0, area.y + area.h / 2.0);
    h.key("escape");
    h.release_at(area.right() - 10.0, area.y + area.h / 2.0);
    assert_eq!(h.panel_rect(Panel::Editor), editor_before, "nothing moved");
    assert!(h.panel_rect(Panel::Explorer).x < h.panel_rect(Panel::Editor).x);
    // A drag to the band along the right edge docks it as a new column there.
    h.press_at(g.x + 4.0, g.y + 4.0);
    h.move_at(g.x + 200.0, g.y + 100.0);
    h.move_at(area.right() - 10.0, area.y + area.h / 2.0);
    h.release_at(area.right() - 10.0, area.y + area.h / 2.0);
    let (explorer, editor) = (h.panel_rect(Panel::Explorer), h.panel_rect(Panel::Editor));
    assert!(explorer.x > editor.x, "the explorer is at the right now: {explorer:?} {editor:?}");
    assert!((explorer.right() - area.right()).abs() < 1.0);
    // 25% of the weights of the others: about a fifth of the width.
    assert!(explorer.w > area.w * 0.15 && explorer.w < area.w * 0.3, "{}", explorer.w);
    // A drop on the lower zone of a panel puts the panel below it.
    let editor = h.panel_rect(Panel::Editor);
    let g = h.grip(Panel::Explorer);
    h.press_at(g.x + 4.0, g.y + 4.0);
    h.move_at(g.x - 100.0, g.y + 100.0);
    h.move_at(editor.x + editor.w / 2.0, editor.bottom() - editor.h * 0.1);
    h.release_at(editor.x + editor.w / 2.0, editor.bottom() - editor.h * 0.1);
    let (explorer, editor) = (h.panel_rect(Panel::Explorer), h.panel_rect(Panel::Editor));
    assert!(explorer.y > editor.y && (explorer.x - editor.x).abs() < 1.0, "below the editor: {explorer:?} {editor:?}");
}

#[test]
fn a_press_on_a_control_of_the_header_is_not_a_drag_and_the_menu_has_maximize_and_hide_only() {
    let dir = project("panel-menu");
    let mut h = Harness::new(&dir);
    let button = Id::new("dock").with("menu-button").with("explorer");
    let r = h.ui.rect_of(button).unwrap();
    // Pressing the "..." button and moving away does not start a drag.
    h.press_at(r.x + 4.0, r.y + 4.0);
    h.move_at(r.x + 200.0, r.y + 200.0);
    h.release_at(r.x + 200.0, r.y + 200.0);
    assert!(h.tree().find(Role::Menu, "Explorer panel menu").is_none(), "a release elsewhere is no click");
    assert!(h.panel_rect(Panel::Explorer).x < h.panel_rect(Panel::Editor).x, "nothing moved");
    // The menu lists maximize and hide; moving is the drag of the header, and splitting is the editor's.
    h.click(button);
    let t = h.tree();
    t.expect(Role::Menu, "Explorer panel menu");
    for label in ["Maximize panel", "Hide panel"] {
        t.expect(Role::MenuItem, label);
    }
    for label in [
        "Move to the left edge",
        "Move to the right edge",
        "Move to the top edge",
        "Move to the bottom edge",
        "Split right",
    ] {
        assert!(t.find(Role::MenuItem, label).is_none(), "{label}");
    }
    let opener = t.expect(Role::Button, "Explorer panel menu");
    assert_eq!(opener.is_expanded(), Some(true));
    assert!(opener.has_popup());
}

#[test]
fn dragging_to_the_right_edge_and_reset_layout() {
    let dir = project("panel-menu-move");
    let mut h = Harness::new(&dir);
    h.drag_header_to_edge(Panel::Explorer, DockSide::Right);
    let (explorer, editor) = (h.panel_rect(Panel::Explorer), h.panel_rect(Panel::Editor));
    assert!(explorer.x > editor.x, "at the right: {explorer:?} {editor:?}");
    // View: Reset layout puts the panels where they started.
    h.key("ctrl-shift-p");
    h.type_text("reset layout");
    h.key("enter");
    let (explorer, editor) = (h.panel_rect(Panel::Explorer), h.panel_rect(Panel::Editor));
    assert!(explorer.x < editor.x, "back at the left: {explorer:?} {editor:?}");
}

#[test]
fn a_double_click_on_a_header_maximizes_it_and_escape_restores() {
    let dir = project("maximize");
    let mut h = Harness::new(&dir);
    let before = h.panel_rect(Panel::Editor);
    let g = h.grip(Panel::Editor);
    let (x, y) = (g.x + 4.0, g.y + 4.0);
    let double_click = |h: &mut Harness| {
        // Long enough after the last press that this one starts a new count.
        h.frames(12);
        h.press_at(x, y);
        h.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
        h.press_at(x, y);
        h.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
        h.frames(4);
    };
    double_click(&mut h);
    assert!(!h.has_panel(Panel::Explorer), "the others are out of the way");
    let area = h.ui.rect_of(Id::new("dock")).unwrap();
    assert_eq!(h.panel_rect(Panel::Editor).w, area.w, "the maximized panel fills the work area");
    assert!(status(&h).contains("Editor maximized"), "{}", status(&h));
    // The other panels are alive: their state is in the application, and they come back as they were.
    h.key("escape");
    assert!(h.has_panel(Panel::Explorer));
    assert_eq!(h.panel_rect(Panel::Editor), before);
    assert!(status(&h).contains("Editor restored"), "{}", status(&h));
    // A second double click maximizes and a third restores.
    double_click(&mut h);
    assert!(!h.has_panel(Panel::Explorer));
    let g = h.grip(Panel::Editor);
    let _ = g;
    double_click(&mut h);
    assert!(h.has_panel(Panel::Explorer));
    // Pressing a rail button leaves the maximized view.
    double_click(&mut h);
    h.click(Id::new("rail").with("terminal"));
    assert!(h.has_panel(Panel::Explorer) && h.has_panel(Panel::Terminal));
}

#[test]
fn the_layout_is_kept_per_device_next_to_the_machine_settings_and_comes_back() {
    let dir = project("layout-file");
    let host = quiet_host();
    let file = host.machine.as_ref().unwrap().parent().unwrap().join("layout.json");
    let mut h = Harness::with(&[&dir.0], host.clone());
    h.click(Id::new("rail").with("terminal"));
    h.drag_header_to_edge(Panel::Terminal, DockSide::Left);
    // The file is written when the layout changed, at most about once a second.
    h.frames(30);
    let text = std::fs::read_to_string(&file).expect("layout.json next to machine.toml");
    let saved = taco_app::layout_from_json(&text);
    assert!(saved.is_open("terminal") && saved.is_open("explorer"), "{text}");
    // A new window with the same machine settings starts with that layout.
    let h2 = Harness::with(&[&dir.0], host.clone());
    assert!(h2.has_panel(Panel::Terminal), "the terminal is still open");
    assert!(h2.panel_rect(Panel::Terminal).x < h2.panel_rect(Panel::Explorer).x, "and at the left edge");
    // A file that is not a layout gives the defaults, and the program starts.
    std::fs::write(&file, "garbage").unwrap();
    let h3 = Harness::with(&[&dir.0], host);
    assert!(h3.has_panel(Panel::Explorer) && !h3.has_panel(Panel::Terminal));
}

// ---- auto save ----

/// Host settings in a folder of their own: `machine` is the machine file's top-level text.
fn host_in(tag: &str, machine: &str) -> (HostPaths, PathBuf) {
    let dir = std::env::temp_dir().join(format!("taco-ui-host-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("machine.toml");
    std::fs::write(&file, format!("{machine}\n[lsp]\nrust = \"off\"\n")).unwrap();
    (HostPaths { group: None, machine: Some(file), identity: None }, dir)
}

const README: &str = "# Demo\n\nA small project.\n";

fn on_disk_with(dir: &TempDir, host: HostPaths) -> Harness {
    Harness::on(&[&dir.0], host, Box::new(taco_platform_desktop::DesktopPlatform::new()))
}

#[test]
fn auto_save_writes_a_second_after_the_last_edit() {
    let dir = project("auto-timing");
    let (host, _) = host_in("auto-timing", "auto_save = true");
    let mut h = Harness::with(&[&dir.0], host);
    h.open_from_tree("README.md");
    h.type_text("Hi ");
    assert!(status(&h).contains("1 unsaved"), "{}", status(&h));
    h.frames(10);
    assert_eq!(dir.read("README.md"), README, "half a second after the edit nothing is written");
    h.frames(14);
    assert_eq!(dir.read("README.md"), format!("Hi {README}"));
    assert!(!status(&h).contains("unsaved"), "{}", status(&h));
    assert!(!status(&h).starts_with("Saved"), "an auto save is quiet: {}", status(&h));
}

#[test]
fn every_edit_restarts_the_second() {
    let dir = project("auto-restart");
    let (host, _) = host_in("auto-restart", "auto_save = true");
    let mut h = Harness::with(&[&dir.0], host);
    h.open_from_tree("README.md");
    h.type_text("a");
    h.frames(14);
    h.type_text("b");
    h.frames(14);
    assert_eq!(dir.read("README.md"), README, "typing with pauses under a second writes nothing");
    h.frames(6);
    assert_eq!(dir.read("README.md"), format!("ab{README}"));
}

#[test]
fn ctrl_s_still_saves_at_once_and_auto_save_off_leaves_the_file_alone() {
    let dir = project("auto-off");
    let (host, _) = host_in("auto-off", "auto_save = false");
    let mut h = Harness::with(&[&dir.0], host);
    h.open_from_tree("README.md");
    h.type_text("Hi ");
    h.frames(60);
    assert_eq!(dir.read("README.md"), README);
    h.app.save_moment(&mut h.ui.cx, taco_platform::SaveMoment::Closing);
    assert_eq!(dir.read("README.md"), README, "closing does not save either when auto save is off");
    h.key("ctrl-s");
    assert_eq!(dir.read("README.md"), format!("Hi {README}"));
}

#[test]
fn the_project_setting_overrides_the_machine_setting() {
    let dir = project("auto-layers");
    dir.write(".taco/settings.toml", "auto_save = true\n[lsp]\nrust = \"off\"\n");
    let (host, _) = host_in("auto-layers", "auto_save = false");
    let mut h = Harness::with(&[&dir.0], host);
    h.open_from_tree("README.md");
    h.type_text("Hi ");
    h.frames(30);
    assert_eq!(dir.read("README.md"), format!("Hi {README}"));
}

#[test]
fn losing_the_focus_or_closing_saves_at_once() {
    let dir = project("auto-flush");
    let (host, _) = host_in("auto-flush", "auto_save = true");
    let mut h = Harness::with(&[&dir.0], host);
    h.open_from_tree("README.md");
    h.type_text("Hi ");
    assert_eq!(dir.read("README.md"), README);
    h.app.save_moment(&mut h.ui.cx, taco_platform::SaveMoment::Paused);
    assert_eq!(dir.read("README.md"), format!("Hi {README}"), "the window lost the focus");
    h.type_text("Yo ");
    h.app.save_moment(&mut h.ui.cx, taco_platform::SaveMoment::Closing);
    assert_eq!(dir.read("README.md"), format!("Hi Yo {README}"), "the window is closing");
}

#[test]
fn leaving_a_tab_or_the_editor_saves_at_once() {
    let dir = project("auto-leave");
    let (host, _) = host_in("auto-leave", "auto_save = true");
    let mut h = Harness::with(&[&dir.0], host);
    h.open_from_tree("README.md");
    h.type_text("Hi ");
    assert_eq!(dir.read("README.md"), README);
    // Another file's tab takes the focus: the first file is written, not a second later.
    h.open_from_tree("src/main.rs");
    assert_eq!(dir.read("README.md"), format!("Hi {README}"));
    // The focus moves from the editor to the explorer.
    h.type_text("// x\n");
    assert_eq!(dir.read("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n");
    h.click(ids::tree().with("src"));
    assert_eq!(dir.read("src/main.rs"), "// x\nfn main() {\n    println!(\"hello\");\n}\n");
}

#[test]
fn a_settings_file_is_left_to_ctrl_s() {
    let dir = project("auto-settings");
    let (host, host_dir) = host_in("auto-settings", "auto_save = true");
    let before = std::fs::read_to_string(host_dir.join("machine.toml")).unwrap();
    let mut h = Harness::with(&[&dir.0], host);
    h.app.run_command(&mut h.ui.cx, "settings.open_machine");
    h.frames(4);
    h.type_text("# half a line");
    h.frames(40);
    h.app.save_moment(&mut h.ui.cx, taco_platform::SaveMoment::Paused);
    assert_eq!(std::fs::read_to_string(host_dir.join("machine.toml")).unwrap(), before);
}

#[test]
fn a_conflicted_buffer_is_never_written_by_auto_save() {
    let dir = project("auto-conflict");
    let (host, _) = host_in("auto-conflict", "auto_save = true");
    let mut h = on_disk_with(&dir, host);
    h.open_from_tree("README.md");
    h.type_text("mine ");
    dir.write("README.md", "# Theirs\n");
    wait_for(&mut h, "the conflict", |h| h.tree().find(Role::Tab, "README.md (changed on disk)").is_some());
    h.frames(80);
    assert_eq!(dir.read("README.md"), "# Theirs\n", "four seconds later the disk still has the other text");
    h.app.save_moment(&mut h.ui.cx, taco_platform::SaveMoment::Paused);
    h.frames(2);
    assert_eq!(dir.read("README.md"), "# Theirs\n", "losing the focus does not write it either");
    assert!(h.tree().find(Role::Tab, "README.md (changed on disk)").is_some(), "still marked");
    assert!(first_line(&h, "README.md").starts_with("mine "), "the text is kept");
}

#[test]
fn the_echo_of_our_own_save_is_not_a_conflict_when_the_person_typed_on() {
    let dir = project("auto-echo");
    let (host, _) = host_in("auto-echo", "auto_save = true");
    let mut h = on_disk_with(&dir, host);
    h.open_from_tree("README.md");
    h.type_text("a");
    h.frames(24);
    assert_eq!(dir.read("README.md"), format!("a{README}"));
    // More typing before the watcher reports the save: the buffer differs from the disk, and the
    // disk still holds exactly what was written.
    h.type_text("b");
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(25));
        h.frames(1);
    }
    assert!(h.tree().find(Role::Tab, "README.md (changed on disk)").is_none(), "{}", h.tree().dump());
    assert!(!status(&h).contains("changed on disk"), "{}", status(&h));
    h.frames(40);
    assert_eq!(dir.read("README.md"), format!("ab{README}"));
    assert!(!status(&h).contains("unsaved"), "{}", status(&h));
}

// ---- open folder, recent folders ----

fn dialog_platform() -> (HeadlessPlatform, std::rc::Rc<taco_platform::headless::FolderDialogs>) {
    let p = HeadlessPlatform::default().with_folder_dialog();
    let dialogs = p.folder_dialogs.clone();
    (p, dialogs)
}

#[test]
fn open_folder_asks_the_dialog_and_opens_the_answer_as_a_workspace() {
    let a = project("open-a");
    let b = TempDir::new("open-b");
    b.write("notes.md", "# Notes\n");
    let (host, host_dir) = host_in("open-folder", "");
    let (platform, dialogs) = dialog_platform();
    let mut h = Harness::on(&[&a.0], host, Box::new(platform));

    h.app.run_command(&mut h.ui.cx, "folder.open");
    h.frames(2);
    assert!(dialogs.is_open());
    assert_eq!(dialogs.asked.borrow().len(), 1);
    // The window keeps drawing while the dialog is open.
    h.frames(5);
    assert_eq!(h.app.slots.len(), 1);
    // A second request while one is open opens no second dialog.
    h.app.run_command(&mut h.ui.cx, "folder.open");
    h.frames(2);
    assert_eq!(dialogs.asked.borrow().len(), 1);

    assert!(dialogs.answer(Some(b.0.clone())));
    h.frames(3);
    assert_eq!(h.app.slots.len(), 2);
    assert_eq!(h.app.active, 1);
    h.tree().expect(Role::TreeItem, "notes.md");
    let recent = taco_app::recent::Recents::load(&host_dir.join("machine.toml"));
    assert_eq!(recent.folders()[0], std::path::absolute(&b.0).unwrap(), "the new folder is the newest");
    assert_eq!(recent.folders()[1], std::path::absolute(&a.0).unwrap());

    // The first folder again: it is switched to, not opened a second time.
    h.app.run_command(&mut h.ui.cx, "folder.open");
    h.frames(2);
    assert!(dialogs.answer(Some(a.0.clone())));
    h.frames(3);
    assert_eq!(h.app.slots.len(), 2);
    assert_eq!(h.app.active, 0);

    // A cancel changes nothing.
    h.app.run_command(&mut h.ui.cx, "folder.open");
    h.frames(2);
    assert!(dialogs.answer(None));
    h.frames(3);
    assert_eq!((h.app.slots.len(), h.app.active), (2, 0));
}

#[test]
fn a_workspace_with_unsaved_text_is_not_left_by_open_folder() {
    let a = project("open-keep");
    let b = TempDir::new("open-keep-b");
    let (host, _) = host_in("open-keep", "auto_save = false");
    let (platform, dialogs) = dialog_platform();
    let mut h = Harness::on(&[&a.0], host, Box::new(platform));
    h.open_from_tree("README.md");
    h.type_text("x");
    h.app.run_command(&mut h.ui.cx, "folder.open");
    h.frames(2);
    dialogs.answer(Some(b.0.clone()));
    h.frames(3);
    assert_eq!((h.app.slots.len(), h.app.active), (1, 0), "unsaved text keeps the workspace");
    assert!(status(&h).contains("unsaved"), "{}", status(&h));
}

#[test]
fn the_folder_commands_are_hidden_where_there_is_no_dialog() {
    let a = project("open-hidden");
    let mut h = Harness::new(&a);
    h.key("ctrl-shift-p");
    h.type_text("open folder");
    assert!(h.tree().by_role(Role::ListBoxOption).iter().all(|n| !n.label().unwrap_or("").contains("Open folder")));
    h.key("escape");
    h.click(ids::menu_button("File"));
    assert!(h.tree().find(Role::MenuItem, "Open folder...").is_none());
}

#[test]
fn the_palette_and_the_file_menu_list_the_recent_folders() {
    let a = project("recent-a");
    let b = TempDir::new("recent-b");
    b.write("notes.md", "# Notes\n");
    let (host, host_dir) = host_in("recent-list", "");
    let mut seeded = taco_app::recent::Recents::new();
    seeded.add(b.0.clone());
    seeded.save(&host_dir.join("machine.toml")).unwrap();
    let (platform, _) = dialog_platform();
    let mut h = Harness::on(&[&a.0], host, Box::new(platform));

    h.click(ids::menu_button("File"));
    h.tree().expect(Role::MenuItem, "Open folder...");
    let b_label = b.0.display().to_string();
    // The recent folders are a submenu of the File menu.
    assert!(h.tree().expect(Role::MenuItem, "Open recent").has_popup());
    h.click(h.menu_row("Open recent"));
    // A long path is cut in the middle in the menu; the end of the folder name is left.
    let b_name = b.0.file_name().unwrap().to_string_lossy().into_owned();
    let b_name = b_name[b_name.len() - 16..].to_owned();
    assert!(h.tree().by_role(Role::MenuItem).iter().any(|n| n.label().is_some_and(|l| l.ends_with(&b_name))));
    h.key("escape");
    h.key("escape");

    h.key("ctrl-shift-p");
    h.type_text("open recent");
    h.key("enter");
    let options: Vec<String> =
        h.tree().by_role(Role::ListBoxOption).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert!(options.iter().any(|o| o.contains(&b_label)), "{options:?}");
    h.key("down");
    h.key("enter");
    let by_name = h.app.slots.iter().position(|s| s.root.as_deref() == Some(b.0.as_path()));
    assert!(by_name.is_some(), "the recent folder is a workspace now");
    assert_eq!(h.app.active, by_name.unwrap());
}

#[test]
fn without_a_folder_the_window_shows_the_open_folder_button_and_the_recent_list() {
    let b = TempDir::new("empty-b");
    b.write("notes.md", "# Notes\n");
    let (host, host_dir) = host_in("empty-state", "");
    let mut seeded = taco_app::recent::Recents::new();
    seeded.add(PathBuf::from("/taco-folder-that-is-gone"));
    seeded.add(b.0.clone());
    seeded.save(&host_dir.join("machine.toml")).unwrap();
    let (platform, _) = dialog_platform();
    let mut h = Harness::on(&[], host, Box::new(platform));

    assert!(h.app.slots.is_empty());
    h.tree().expect(Role::Button, "Open folder...");
    let b_name = b.0.file_name().unwrap().to_string_lossy().into_owned();
    let b_name = b_name[b_name.len() - 16..].to_owned();
    assert!(h.tree().by_role(Role::Button).iter().any(|n| n.label().is_some_and(|l| l.ends_with(&b_name))));
    assert!(h.tree().by_role(Role::Button).iter().all(|n| !n.label().unwrap_or("").contains("is-gone")));
    let kept = taco_app::recent::Recents::load(&host_dir.join("machine.toml"));
    assert_eq!(kept.folders().len(), 1, "a folder that no longer exists is dropped from the list");

    h.click(Id::new("empty-recent").with("0"));
    assert_eq!(h.app.slots.len(), 1);
    h.tree().expect(Role::TreeItem, "notes.md");
}

#[test]
fn escape_inside_a_maximized_panel_restores_it_before_the_focus_moves() {
    let dir = project("maximize-escape");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.click(Id::new("dock").with("menu-button").with("explorer"));
    let t = h.tree();
    let item = t.expect(Role::MenuItem, "Maximize panel");
    h.click(Id::new("dock").with("menu").with(item.position_in_set().unwrap() - 1));
    assert!(!h.has_panel(Panel::Editor));
    // The focus is in the explorer; Escape restores the layout first.
    h.key("escape");
    assert!(h.has_panel(Panel::Editor));
    // Escape again is the old Escape: the focus goes to the open file.
    h.key("escape");
    assert!(h.tree().expect(Role::MultilineTextInput, "README.md").is_focused());
}

// ---- editor panels ----

impl Harness {
    fn pane_files(&self, pane: &str) -> Vec<String> {
        self.app.live().and_then(|l| l.pane(pane)).map(|p| p.files.clone()).unwrap_or_default()
    }

    fn pane_ids(&self) -> Vec<String> {
        self.app.live().map(|l| l.panes.iter().map(|p| p.id.clone()).collect()).unwrap_or_default()
    }

    fn active_pane(&self) -> String {
        self.app.active_pane_id().unwrap().to_owned()
    }

    fn pane_rect(&self, pane: &str) -> taco_render::Rect {
        let id = taco_ui::widgets::dock_panel_id(App::dock_id(), pane);
        self.ui.rect_of(id).unwrap_or_else(|| panic!("no panel {pane}\n{}", self.tree().dump()))
    }

    fn has_panel_id(&self, pane: &str) -> bool {
        self.ui.rect_of(taco_ui::widgets::dock_panel_id(App::dock_id(), pane)).is_some()
    }

    fn command(&mut self, id: &'static str) {
        self.app.run_command(&mut self.ui.cx, id);
        self.frames(4);
    }

    /// The primary caret of a file as a char offset.
    fn caret(&self, path: &str) -> usize {
        let b = self.app.live().and_then(|l| l.buffer(path)).unwrap();
        self.ui.cx.read(&b.editor, |e| e.doc.selections().primary().head)
    }

    fn text(&self, path: &str) -> String {
        let b = self.app.live().and_then(|l| l.buffer(path)).unwrap();
        self.ui.cx.read(&b.editor, |e| e.doc.text())
    }
}

#[test]
fn split_right_opens_the_active_file_in_a_new_editor_panel_beside_it() {
    let dir = project("split-right");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.key("ctrl-\\");
    assert_eq!(h.pane_ids(), ["editor", "editor-2"]);
    assert_eq!(h.pane_files("editor-2"), ["README.md"]);
    assert_eq!(h.pane_files("editor"), ["README.md"]);
    assert_eq!(h.active_pane(), "editor-2");
    let (first, second) = (h.pane_rect("editor"), h.pane_rect("editor-2"));
    assert!(second.x >= first.right() && (second.y - first.y).abs() < 1.0, "{first:?} {second:?}");
    assert_eq!(second.x - first.right(), 4.0, "the splitter is the 4 px gap");
    // Each panel has its own tab list, and the focus is in the new one.
    let t = h.tree();
    assert!(t.by_role(Role::TabList).iter().any(|n| n.label() == Some("Open files in Editor 2")));
    assert!(t.by_role(Role::TabList).iter().any(|n| n.label() == Some("Open files")));
    assert!(h.ui.cx.is_focused(ids::editor_in("editor-2", "README.md")));
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn split_down_stacks_the_new_editor_below() {
    let dir = project("split-down");
    let mut h = Harness::new(&dir);
    h.open_from_tree("src/main.rs");
    h.command("view.split_down");
    let (first, second) = (h.pane_rect("editor"), h.pane_rect("editor-2"));
    assert!(second.y >= first.bottom() && (second.x - first.x).abs() < 1.0, "{first:?} {second:?}");
    assert_eq!(h.pane_files("editor-2"), ["src/main.rs"]);
}

impl Harness {
    /// Every shown panel reaches the edge of the work area or has a neighbour 4 px beyond it, along
    /// both axes: no part of the work area is left empty.
    fn assert_work_area_is_full(&self, what: &str) {
        let area = self.ui.rect_of(Id::new("dock")).unwrap();
        let mut ids: Vec<String> = Panel::ALL.iter().map(|p| p.id().to_owned()).collect();
        ids.extend(self.pane_ids());
        ids.sort();
        ids.dedup();
        let rects: Vec<(String, taco_render::Rect)> = ids
            .iter()
            .filter_map(|id| {
                self.ui.rect_of(taco_ui::widgets::dock_panel_id(App::dock_id(), id)).map(|r| (id.clone(), r))
            })
            .collect();
        assert!(!rects.is_empty(), "{what}: no panels");
        let overlap = |a0: f32, a1: f32, b0: f32, b1: f32| a0 < b1 - 0.5 && b0 < a1 - 0.5;
        for (id, r) in &rects {
            let below = (r.bottom() - area.bottom()).abs() < 0.5
                || rects
                    .iter()
                    .any(|(_, o)| (o.y - r.bottom() - 4.0).abs() < 0.5 && overlap(r.x, r.right(), o.x, o.right()));
            let beside = (r.right() - area.right()).abs() < 0.5
                || rects
                    .iter()
                    .any(|(_, o)| (o.x - r.right() - 4.0).abs() < 0.5 && overlap(r.y, r.bottom(), o.y, o.bottom()));
            assert!(below, "{what}: empty space below {id} {r:?} in {area:?}: {rects:?}");
            assert!(beside, "{what}: empty space right of {id} {r:?} in {area:?}: {rects:?}");
            assert!(r.h > 60.0 && r.w > 60.0, "{what}: {id} collapsed to {r:?}");
        }
    }
}

#[test]
fn stacked_editors_split_the_whole_column_by_their_weights() {
    let dir = project("split-fill");
    let host = quiet_host();
    {
        let mut h = Harness::with(&[&dir.0], host.clone());
        h.open_from_tree("src/main.rs");
        h.command("view.split_down");
        let area = h.ui.rect_of(Id::new("dock")).unwrap();
        let (first, second) = (h.pane_rect("editor"), h.pane_rect("editor-2"));
        assert_eq!(first.h + second.h + 4.0, area.h, "{first:?} {second:?} {area:?}");
        h.assert_work_area_is_full("split down");
        // A split down inside a row: the new editor is on the right, then the right one splits down.
        h.key("ctrl-\\");
        h.command("view.split_down");
        h.assert_work_area_is_full("split down inside a row");
        let (a, b, row) = (h.pane_rect("editor-3"), h.pane_rect("editor-4"), h.pane_rect("editor-2"));
        assert!((a.h + b.h + 4.0 - row.h).abs() < 0.01 && (a.y - row.y).abs() < 0.01, "{a:?} {b:?} {row:?}");
        h.frames(30);
    }
    // The saved layout comes back and fills the column as well.
    let h = Harness::with(&[&dir.0], host);
    assert_eq!(h.pane_ids(), ["editor", "editor-2", "editor-3", "editor-4"]);
    h.assert_work_area_is_full("after a restart");
}

#[test]
fn editors_stacked_in_a_column_of_moved_panels_fill_it() {
    let dir = project("split-fill-moved");
    let mut h = Harness::new(&dir);
    h.open_from_tree("src/main.rs");
    h.click(Id::new("rail").with("references"));
    let area = h.ui.rect_of(Id::new("dock")).unwrap();
    // The explorer to the right edge, the references below it.
    let g = h.grip(Panel::Explorer);
    h.press_at(g.x + 4.0, g.y + 4.0);
    h.move_at(g.x + 200.0, g.y + 100.0);
    h.move_at(area.right() - 10.0, area.y + area.h / 2.0);
    h.release_at(area.right() - 10.0, area.y + area.h / 2.0);
    h.assert_work_area_is_full("explorer at the right");
    let explorer = h.panel_rect(Panel::Explorer);
    let g = h.grip(Panel::References);
    h.press_at(g.x + 4.0, g.y + 4.0);
    h.move_at(g.x + 20.0, g.y - 100.0);
    h.move_at(explorer.x + explorer.w / 2.0, explorer.bottom() - explorer.h * 0.1);
    h.release_at(explorer.x + explorer.w / 2.0, explorer.bottom() - explorer.h * 0.1);
    h.assert_work_area_is_full("references below the explorer");
    h.command("view.split_down");
    h.assert_work_area_is_full("split down beside a column of moved panels");
    h.command("view.split_down");
    h.assert_work_area_is_full("split down twice");
}

#[test]
fn a_stored_layout_with_small_weights_still_fills_the_work_area() {
    use taco_ui::dock::{Dir, Layout, Node};
    // Weights that add up to less than 1 among the shown panels (the others are hidden): the
    // column once took only that fraction of its height.
    let hidden = Node::split("bottom", Dir::Row, 0.5, vec![Node::panel("terminal", 1.0), Node::panel("problems", 1.0)]);
    let middle = Node::split(
        "middle",
        Dir::Col,
        0.04,
        vec![Node::panel("editor", 0.01), Node::panel("editor-2", 0.01), Node::panel("editor-3", 0.01), hidden],
    );
    let root = Node::split("root", Dir::Row, 1.0, vec![Node::panel("explorer", 0.2), middle]);
    let layout =
        Layout { root: Some(root), open: ["explorer", "editor", "editor-2", "editor-3"].map(str::to_owned).to_vec() };
    let dir = project("split-small-weights");
    let host = quiet_host();
    let file = host.machine.as_ref().unwrap().parent().unwrap().join("layout.json");
    std::fs::write(&file, taco_app::layout_to_json(&layout)).unwrap();
    let h = Harness::with(&[&dir.0], host);
    assert_eq!(h.pane_ids(), ["editor", "editor-2", "editor-3"]);
    h.assert_work_area_is_full("small weights");
    let area = h.ui.rect_of(Id::new("dock")).unwrap();
    let total: f32 = ["editor", "editor-2", "editor-3"].iter().map(|p| h.pane_rect(p).h).sum();
    assert!((total + 8.0 - area.h).abs() < 0.01, "{total} of {}", area.h);
}

#[test]
fn the_menu_of_an_editor_panel_splits_that_panel_right_or_down() {
    let dir = project("split-menu");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.key("ctrl-\\");
    assert_eq!(h.pane_ids(), ["editor", "editor-2"]);
    // The menu of the first editor (not the active one) lists split, maximize and hide.
    h.click(Id::new("dock").with("menu-button").with("editor"));
    let t = h.tree();
    let labels: Vec<&str> = ["Split right", "Split down", "Maximize panel", "Hide panel"].to_vec();
    for label in &labels {
        t.expect(Role::MenuItem, label);
    }
    assert!(t.find(Role::MenuItem, "Move to the left edge").is_none());
    let item = t.expect(Role::MenuItem, "Split down");
    h.click(Id::new("dock").with("menu").with(item.position_in_set().unwrap() - 1));
    // The new editor is below the first one, which is not where the active one is.
    assert_eq!(h.pane_ids(), ["editor", "editor-2", "editor-3"]);
    let (first, third) = (h.pane_rect("editor"), h.pane_rect("editor-3"));
    assert!(third.y >= first.bottom() && (third.x - first.x).abs() < 1.0, "{first:?} {third:?}");
    assert_eq!(h.active_pane(), "editor-3");
    h.assert_work_area_is_full("split down from the menu");
    // A second editor has the menu too, with Close panel in place of Hide panel; Split right works there.
    h.click(Id::new("dock").with("menu-button").with("editor-2"));
    let t = h.tree();
    t.expect(Role::MenuItem, "Close panel");
    let item = t.expect(Role::MenuItem, "Split right");
    h.click(Id::new("dock").with("menu").with(item.position_in_set().unwrap() - 1));
    assert_eq!(h.pane_ids().len(), 4);
    let (second, fourth) = (h.pane_rect("editor-2"), h.pane_rect("editor-4"));
    assert!(fourth.x >= second.right() && (fourth.y - second.y).abs() < 1.0, "{second:?} {fourth:?}");
    h.assert_work_area_is_full("split right from the menu");
    // Other panels have no split items.
    h.click(Id::new("dock").with("menu-button").with("explorer"));
    assert!(h.tree().find(Role::MenuItem, "Split right").is_none());
}

#[test]
fn on_a_narrow_work_area_split_right_stacks_the_editor_below() {
    let dir = project("split-narrow");
    let mut h = Harness::new(&dir);
    h.ui.set_viewport(640.0, 900.0, 1.0);
    h.frames(3);
    h.open_from_tree("README.md");
    h.command("view.split_right");
    let (first, second) = (h.pane_rect("editor"), h.pane_rect("editor-2"));
    assert!(second.y >= first.bottom(), "{first:?} {second:?}");
}

#[test]
fn two_panels_share_the_text_and_keep_their_own_carets() {
    let dir = project("split-carets");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.key("ctrl-\\");
    h.key("ctrl-end");
    let end = h.text("README.md").chars().count();
    assert_eq!(h.caret("README.md"), end, "the caret of the new panel moved");
    h.key("ctrl-1");
    assert_eq!(h.active_pane(), "editor");
    assert_eq!(h.caret("README.md"), 0, "the first panel has its own caret");
    // An edit in one is an edit of the one buffer.
    h.type_text("X");
    assert!(h.text("README.md").starts_with("X# Demo"));
    h.key("ctrl-2");
    assert_eq!(h.active_pane(), "editor-2");
    assert!(h.caret("README.md") >= end, "the second panel's caret is where it was: {}", h.caret("README.md"));
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn a_file_opened_from_the_explorer_goes_into_the_active_editor() {
    let dir = project("split-open");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.key("ctrl-\\");
    h.open_from_tree("src/main.rs");
    assert_eq!(h.pane_files("editor-2"), ["README.md", "src/main.rs"]);
    assert_eq!(h.pane_files("editor"), ["README.md"]);
    h.key("ctrl-1");
    h.open_from_tree("Cargo.toml");
    assert_eq!(h.pane_files("editor"), ["README.md", "Cargo.toml"]);
    assert_eq!(h.pane_files("editor-2"), ["README.md", "src/main.rs"]);
}

#[test]
fn the_focus_moves_between_editors_by_number_and_by_step() {
    let dir = project("split-focus");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.key("ctrl-\\");
    h.command("view.split_down");
    assert_eq!(h.pane_ids(), ["editor", "editor-2", "editor-3"]);
    assert_eq!(h.active_pane(), "editor-3");
    h.key("ctrl-1");
    assert_eq!(h.active_pane(), "editor");
    h.key("ctrl-2");
    assert_eq!(h.active_pane(), "editor-2");
    h.command("view.next_editor");
    assert_eq!(h.active_pane(), "editor-3");
    h.command("view.next_editor");
    assert_eq!(h.active_pane(), "editor", "it wraps");
    h.command("view.previous_editor");
    assert_eq!(h.active_pane(), "editor-3");
    assert!(h.ui.cx.is_focused(ids::editor_in("editor-3", "README.md")));
}

#[test]
fn move_editor_sends_the_open_file_to_the_next_editor_and_an_emptied_extra_editor_goes() {
    let dir = project("split-move");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.key("ctrl-\\");
    h.open_from_tree("src/main.rs");
    assert_eq!(h.active_pane(), "editor-2");
    h.command("view.move_editor");
    assert_eq!(h.pane_files("editor-2"), ["README.md"]);
    assert_eq!(h.pane_files("editor"), ["README.md", "src/main.rs"]);
    assert_eq!(h.active_pane(), "editor");
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("src/main.rs"));
    // Moving the only file of an extra editor removes the panel.
    h.key("ctrl-2");
    h.command("view.move_editor");
    assert_eq!(h.pane_ids(), ["editor"]);
    assert_eq!(h.pane_files("editor"), ["README.md", "src/main.rs"]);
}

#[test]
fn closing_the_last_tab_of_an_extra_editor_removes_its_panel_and_the_first_one_stays() {
    let dir = project("split-close");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.key("ctrl-\\");
    assert!(h.has_panel_id("editor-2"));
    h.key("ctrl-w");
    assert_eq!(h.pane_ids(), ["editor"]);
    assert!(!h.has_panel_id("editor-2"));
    assert_eq!(h.pane_files("editor"), ["README.md"], "the file stays open in the other editor");
    assert_eq!(h.active_pane(), "editor");
    // The last tab of the first editor leaves it empty, and it stays.
    h.key("ctrl-w");
    assert!(h.pane_files("editor").is_empty());
    assert!(h.has_panel(Panel::Editor));
}

#[test]
fn closing_an_editor_panel_moves_its_files_and_closes_none() {
    let dir = project("split-close-panel");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.key("ctrl-\\");
    h.open_from_tree("src/main.rs");
    h.command("view.close_editor");
    assert_eq!(h.pane_ids(), ["editor"]);
    assert_eq!(h.pane_files("editor"), ["README.md", "src/main.rs"]);
    h.command("view.close_editor");
    assert_eq!(h.pane_ids(), ["editor"], "the first editor stays");
}

#[test]
fn the_menu_of_an_extra_editor_closes_it() {
    let dir = project("split-menu");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.key("ctrl-\\");
    h.click(Id::new("dock").with("menu-button").with("editor-2"));
    let t = h.tree();
    let item = t.expect(Role::MenuItem, "Close panel");
    assert!(t.by_role(Role::MenuItem).iter().all(|n| n.label() != Some("Hide panel")));
    h.click(Id::new("dock").with("menu").with(item.position_in_set().unwrap() - 1));
    assert_eq!(h.pane_ids(), ["editor"]);
}

#[test]
fn the_rail_button_hides_and_shows_every_editor_and_the_view_menu_lists_the_commands() {
    let dir = project("split-rail");
    let mut h = Harness::new(&dir);
    h.open_from_tree("README.md");
    h.key("ctrl-\\");
    h.click(Id::new("rail").with("editor"));
    assert!(!h.has_panel(Panel::Editor) && !h.has_panel_id("editor-2"));
    h.click(Id::new("rail").with("editor"));
    assert!(h.has_panel(Panel::Editor) && h.has_panel_id("editor-2"));
    assert_eq!(h.pane_files("editor-2"), ["README.md"], "what they hold lives on");
    h.click(ids::menu_button("View"));
    h.click(h.menu_row("Editor"));
    let t = h.tree();
    for item in ["Split right", "Split down", "Focus next", "Focus previous", "Move file to next panel", "Close panel"]
    {
        t.expect(Role::MenuItem, item);
    }
}

#[test]
fn the_layout_with_a_second_editor_survives_a_restart_and_an_old_layout_is_one_editor() {
    let dir = project("split-restart");
    let host = quiet_host();
    {
        let mut h = Harness::with(&[&dir.0], host.clone());
        h.open_from_tree("README.md");
        h.key("ctrl-\\");
        h.frames(30);
    }
    let saved = std::fs::read_to_string(host.machine.as_ref().unwrap().parent().unwrap().join("layout.json")).unwrap();
    assert!(saved.contains("editor-2"), "{saved}");
    let h = Harness::with(&[&dir.0], host.clone());
    assert_eq!(h.pane_ids(), ["editor", "editor-2"]);
    assert!(h.has_panel_id("editor-2"));
    // A layout file from before editor panels.
    let old = quiet_host();
    let old_file = old.machine.as_ref().unwrap().parent().unwrap().join("layout.json");
    std::fs::write(&old_file, taco_app::layout_to_json(&taco_app::default_layout())).unwrap();
    let h = Harness::with(&[&dir.0], old);
    assert_eq!(h.pane_ids(), ["editor"]);
}

#[test]
fn the_session_carries_the_editors_and_an_old_session_loads_as_one() {
    let dir = project("split-session");
    let mut a = Harness::new(&dir);
    a.open_from_tree("README.md");
    a.key("ctrl-\\");
    a.open_from_tree("src/main.rs");
    let ui = a.app.ui_state(&a.ui.cx);
    assert_eq!(ui.layout["editors"].as_array().unwrap().len(), 2);
    assert_eq!(ui.layout["active_editor"], "editor-2");

    // Another device, with a layout that has no second editor, makes it beside the first.
    let mut b = Harness::new(&dir);
    assert_eq!(b.pane_ids(), ["editor"]);
    b.app.apply_ui_state(&mut b.ui.cx, &ui);
    b.frames(4);
    assert_eq!(b.pane_ids(), ["editor", "editor-2"]);
    assert_eq!(b.pane_files("editor"), a.pane_files("editor"));
    assert_eq!(b.pane_files("editor-2"), a.pane_files("editor-2"));
    assert_eq!(b.active_pane(), "editor-2");
    assert!(b.pane_rect("editor-2").x > b.pane_rect("editor").x);

    // A session from before editor panels: tabs, an active tab and a layout with panels only.
    let mut old = ui.clone();
    old.layout = serde_json::json!({ "open_panels": ["explorer", "editor"] });
    let mut c = Harness::new(&dir);
    c.app.apply_ui_state(&mut c.ui.cx, &old);
    c.frames(4);
    assert_eq!(c.pane_ids(), ["editor"]);
    assert_eq!(c.pane_files("editor").len(), 2, "{:?}", c.pane_files("editor"));
    // And an old session on a device that has a second editor puts everything in the first.
    b.app.apply_ui_state(&mut b.ui.cx, &old);
    b.frames(4);
    assert_eq!(b.pane_ids(), ["editor"]);
    assert_eq!(b.pane_files("editor").len(), 2);
}

// ---- the group panel ----

use taco_node::group::{AcceptView, DeviceView, GroupConnector, GroupView, RunningView};

/// A group that never changes, with invented names.
struct FakeGroup(GroupView);

impl GroupConnector for FakeGroup {
    fn view(&self) -> GroupView {
        self.0.clone()
    }
}

fn accepts(refused: &[&str]) -> Vec<AcceptView> {
    ["build", "test", "format", "agent", "lsp", "shell"]
        .iter()
        .map(|k| AcceptView { kind: (*k).to_owned(), accepted: !refused.contains(k), except: Vec::new() })
        .collect()
}

fn fake_group() -> GroupView {
    let mut alpha = DeviceView::named("alpha");
    alpha.this = true;
    alpha.id = "aaaa1111".into();
    alpha.online = true;
    alpha.form_factor = Some("laptop".into());
    alpha.accepts = accepts(&["agent", "shell"]);
    alpha.os = Some("windows".into());
    alpha.arch = Some("x86_64".into());
    alpha.cores = Some(8);
    alpha.memory_mb = Some(16384);
    alpha.power = Some("battery".into());
    alpha.warm_projects = vec!["demo".into()];
    alpha.language_servers = vec!["rust-analyzer for demo".into()];

    let mut beta = DeviceView::named("beta");
    beta.id = "bbbb2222".into();
    beta.online = true;
    beta.last_seen_secs = Some(0);
    beta.form_factor = Some("desktop".into());
    beta.accepts = accepts(&[]);
    beta.cores = Some(32);
    beta.power = Some("mains".into());
    beta.running_count = 1;
    beta.running =
        vec![RunningView { kind: "test".into(), project: "demo".into(), command: "cargo test".into(), seconds: 7 }];

    let mut gamma = DeviceView::named("gamma");
    gamma.id = "cccc3333".into();
    gamma.form_factor = Some("server".into());
    gamma.last_seen_secs = Some(130);
    gamma.accepts = accepts(&["shell"]);
    gamma.cores = Some(4);

    let mut delta = DeviceView::named("delta");
    delta.id = "dddd4444".into();
    delta.online = true;
    delta.paused = true;
    delta.form_factor = Some("tablet".into());
    delta.accepts = accepts(&["build", "test", "format", "agent", "lsp", "shell"]);
    delta.cores = Some(8);

    GroupView { group: "0123abcd".into(), devices: vec![alpha, beta, delta, gamma], notes: Vec::new() }
}

fn item_labels(h: &Harness) -> Vec<String> {
    h.tree().by_role(Role::TreeItem).iter().filter_map(|n| n.label().map(str::to_owned)).collect()
}

#[test]
fn the_group_panel_lists_this_device_first_and_says_the_state_in_words() {
    let dir = project("group-panel");
    let mut h = Harness::new(&dir);
    h.app.set_group_connector(std::sync::Arc::new(FakeGroup(fake_group())));
    h.key("ctrl-alt-g");
    assert!(h.has_panel(Panel::Group));
    // The group has the room: the rows of a list are built only while they are in view.
    h.click(Id::new("rail").with("editor"));
    let t = h.tree();
    // A tree of devices, labelled, with the panel's title and the count in the header.
    assert!(t.find(Role::Tree, "Devices of the group").is_some(), "{}", t.dump());
    let labels = item_labels(&h);
    let devices: Vec<&String> = labels.iter().filter(|l| l.contains(", online") || l.contains(", offline")).collect();
    assert_eq!(devices.len(), 4, "{labels:?}");
    assert_eq!(devices[0], "alpha (this device), id aaaa1111, laptop, online");
    assert!(labels.contains(&"beta, id bbbb2222, desktop, online, 1 running".to_owned()), "{labels:?}");
    assert!(labels.contains(&"delta, id dddd4444, tablet, online, paused".to_owned()), "{labels:?}");
    assert!(labels.contains(&"gamma, id cccc3333, server, offline, last seen 2 min ago".to_owned()), "{labels:?}");
    // The online devices are open, the one that is offline is not.
    assert!(labels.contains(&"Takes: build, test, format, lsp".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Refuses: agent, shell".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Hardware: windows x86_64, 8 cores, 16 GB, battery power".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Runs test of demo: cargo test (7 s)".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Warm projects: demo".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Language server: rust-analyzer for demo".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Paused: declines every task, finishes the ones it runs".to_owned()), "{labels:?}");
    assert_eq!(
        t.expect(Role::TreeItem, "gamma, id cccc3333, server, offline, last seen 2 min ago").is_expanded(),
        Some(false)
    );
    assert_eq!(t.expect(Role::TreeItem, "alpha (this device), id aaaa1111, laptop, online").is_expanded(), Some(true));
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());

    // Right opens the offline device and the same keys as the explorer move in the tree.
    h.click(Id::new("group-devices").with("gamma-cccc3333"));
    h.key("right");
    assert!(item_labels(&h).contains(&"Refuses: shell".to_owned()));
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn the_group_panel_has_a_rail_button_a_count_and_a_place_in_the_f6_order() {
    let dir = project("group-rail");
    let mut h = Harness::new(&dir);
    h.app.set_group_connector(std::sync::Arc::new(FakeGroup(fake_group())));
    h.frames(4);
    // Hidden, the button still says how many devices answer.
    let t = h.tree();
    assert!(t.find(Role::Button, "Group, 3 of 4 online").is_some(), "{}", t.dump());
    h.click(Id::new("rail").with("group"));
    assert!(h.has_panel(Panel::Group));
    assert!(h.ui.rect_of(Id::new("group-devices")).is_some());
    // Opening the panel moves the focus into it; F6 and Shift+F6 reach it from the editor.
    h.key("f6");
    h.key("shift-f6");
    assert!(h.ui.focused().is_some_and(|f| f == Id::new("group-devices")), "{:?}", h.ui.focused());
    // The View menu lists it, and the command is in the palette.
    assert!(taco_app::commands::find("view.group").is_some());
}

#[test]
fn without_a_group_node_the_panel_says_so_and_offers_the_next_step() {
    let dir = project("group-none");
    let mut h = Harness::new(&dir);
    h.key("ctrl-alt-g");
    let t = h.tree();
    assert!(
        t.by_role(Role::Label).iter().any(|n| n.label().is_some_and(|l| l.contains("no Taco node"))),
        "{}",
        t.dump()
    );
    assert!(t.find(Role::Button, "Pair a device").is_some());
    assert!(t.find(Role::Button, "Join a group").is_some());
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
    h.click(Id::new("group").with("device.pair"));
    // The button runs the command of the palette; this host has no identity folder, and says so.
    assert!(status(&h).contains("No identity folder"), "{}", status(&h));
}

#[test]
fn a_node_that_is_in_no_group_yet_says_so_and_shows_the_notes() {
    let dir = project("group-empty");
    let mut h = Harness::new(&dir);
    let view = GroupView { notes: vec!["The node runs and waits for a group.".into()], ..GroupView::default() };
    h.app.set_group_connector(std::sync::Arc::new(FakeGroup(view)));
    h.app.set_group_note(Some("Both folders hold a group; the node's is used.".into()));
    h.key("ctrl-alt-g");
    let t = h.tree();
    let has = |part: &str| t.by_role(Role::Label).iter().any(|n| n.label().is_some_and(|l| l.contains(part)));
    assert!(has("not in a group yet"), "{}", t.dump());
    assert!(has("waits for a group"), "{}", t.dump());
    assert!(has("the node's is used"), "{}", t.dump());
    assert!(!has("no Taco node"), "{}", t.dump());
    assert!(t.find(Role::Button, "Pair a device").is_some());
    assert!(t.find(Role::Button, "Join a group").is_some());
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn a_group_of_one_offers_pairing() {
    let dir = project("group-alone");
    let mut h = Harness::new(&dir);
    let mut view = fake_group();
    view.devices.truncate(1);
    h.app.set_group_connector(std::sync::Arc::new(FakeGroup(view)));
    h.key("ctrl-alt-g");
    let t = h.tree();
    assert!(t.find(Role::Button, "Pair a device").is_some(), "{}", t.dump());
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

// ---- a terminal on another device ----

use std::sync::{Arc, Mutex};
use taco_node::shell::{RemoteTerminal, ShellConnector, TerminalEvent};

/// What the fake node saw of the terminal the editor opened on it.
#[derive(Default)]
struct Seen {
    opened: Vec<(String, String)>,
    typed: Vec<u8>,
    sizes: Vec<(u16, u16)>,
    killed: bool,
    /// Output the node has for the editor, and whether the shell has ended.
    output: Vec<TerminalEvent>,
}

struct FakeShells(Arc<Mutex<Seen>>);

struct FakeTerminal(Arc<Mutex<Seen>>);

impl ShellConnector for FakeShells {
    fn open(&self, node: &str, project: &str, _rows: u16, _cols: u16) -> std::io::Result<Box<dyn RemoteTerminal>> {
        let mut seen = self.0.lock().unwrap();
        seen.opened.push((node.to_owned(), project.to_owned()));
        seen.output.push(TerminalEvent::Output(b"welcome to beta\r\n".to_vec()));
        Ok(Box::new(FakeTerminal(self.0.clone())))
    }
}

impl RemoteTerminal for FakeTerminal {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let mut seen = self.0.lock().unwrap();
        seen.typed.extend_from_slice(bytes);
        // The fake shell echoes, as a PTY does.
        seen.output.push(TerminalEvent::Output(bytes.to_vec()));
        Ok(())
    }

    fn resize(&mut self, rows: u16, cols: u16) -> std::io::Result<()> {
        self.0.lock().unwrap().sizes.push((rows, cols));
        Ok(())
    }

    fn poll(&mut self, _timeout: Duration) -> Option<TerminalEvent> {
        let mut seen = self.0.lock().unwrap();
        (!seen.output.is_empty()).then(|| seen.output.remove(0))
    }

    fn kill(&mut self) -> std::io::Result<()> {
        self.0.lock().unwrap().killed = true;
        Ok(())
    }

    fn started(&self) -> String {
        "sh on beta".to_owned()
    }
}

fn palette_run(h: &mut Harness, query: &str) {
    h.key("ctrl-shift-p");
    h.type_text(query);
    h.key("enter");
}

fn with_group_and_shells(h: &mut Harness) -> Arc<Mutex<Seen>> {
    let seen = Arc::new(Mutex::new(Seen::default()));
    h.app.set_group_connector(Arc::new(FakeGroup(fake_group())));
    h.app.set_shell_connector(Arc::new(FakeShells(seen.clone())));
    h.frames(4);
    seen
}

#[test]
fn new_terminal_on_offers_only_devices_that_take_a_shell_and_opens_one() {
    let dir = project("remote-shell");
    let mut h = Harness::new(&dir);
    let seen = with_group_and_shells(&mut h);
    palette_run(&mut h, "New terminal on");
    // The devices: beta takes shells; this device, the one that is offline and the one that is paused do not.
    let t = h.tree();
    t.expect(Role::Dialog, "New terminal on");
    let options: Vec<String> =
        t.by_role(Role::ListBoxOption).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert_eq!(options.len(), 1, "{options:?}");
    assert!(options[0].starts_with("beta"), "{options:?}");
    h.key("enter");
    h.until("the terminal on beta", |h| h.tree().find(Role::Terminal, "Terminal").is_some());
    h.frames(4);
    // The panel says which machine it is, in its title and for a screen reader.
    let t = h.tree();
    assert!(t.find(Role::Terminal, "Terminal").is_some_and(|n| n.value().unwrap_or("").contains("welcome to beta")));
    assert!(t.dump().contains("Terminal on beta"), "{}", t.dump());
    assert_eq!(seen.lock().unwrap().opened.len(), 1);
    assert_eq!(seen.lock().unwrap().opened[0].0, "beta");
    assert!(!seen.lock().unwrap().opened[0].1.is_empty(), "the project is named");
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn keys_paste_resize_and_ctrl_c_go_to_the_remote_shell() {
    let dir = project("remote-keys");
    let mut h = Harness::new(&dir);
    let seen = with_group_and_shells(&mut h);
    palette_run(&mut h, "New terminal on");
    h.key("enter");
    h.until("the terminal", |h| h.tree().find(Role::Terminal, "Terminal").is_some());
    assert!(h.tree().expect(Role::Terminal, "Terminal").is_focused());
    h.type_text("ls");
    h.key("enter");
    h.key("ctrl-c");
    h.key("up");
    assert_eq!(seen.lock().unwrap().typed, b"ls\r\x03\x1b[A".to_vec());
    // What the shell wrote shows in the terminal.
    let value = h.tree().expect(Role::Terminal, "Terminal").value().unwrap_or("").to_owned();
    assert!(value.contains("welcome to beta") && value.contains("ls"), "{value}");
    // The PTY follows the size of the panel, as a local one does.
    assert!(!seen.lock().unwrap().sizes.is_empty(), "the node was told the size");
    // Ending the shell shows its exit code, and closing the panel's terminal kills it on the node.
    seen.lock().unwrap().output.push(TerminalEvent::Exit(3));
    h.frames(4);
    let value = h.tree().expect(Role::Terminal, "Terminal").value().unwrap_or("").to_owned();
    assert!(value.contains("[process exited with code 3]"), "{value}");
}

#[test]
fn restarting_the_terminal_ends_the_shell_on_the_node() {
    let dir = project("remote-kill");
    let mut h = Harness::new(&dir);
    let seen = with_group_and_shells(&mut h);
    palette_run(&mut h, "New terminal on");
    h.key("enter");
    h.until("the terminal", |h| h.tree().find(Role::Terminal, "Terminal").is_some());
    assert!(!seen.lock().unwrap().killed);
    palette_run(&mut h, "Restart terminal");
    h.until("the shell is ended", |_| seen.lock().unwrap().killed);
}

#[test]
fn a_device_without_a_pty_offers_the_remote_shell_where_the_terminal_would_be() {
    let dir = project("no-pty");
    let mut platform = HeadlessPlatform::default();
    platform.no_pty = true;
    let mut h = Harness::on(&[&dir.0], quiet_host(), Box::new(platform));
    let _seen = with_group_and_shells(&mut h);
    h.key("ctrl-j");
    h.frames(4);
    let t = h.tree();
    assert!(
        t.by_role(Role::Label)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.contains("no local terminal") && l.contains("New terminal on"))),
        "{}",
        t.dump()
    );
    assert!(t.find(Role::Button, "New terminal on...").is_some());
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
    h.click(Id::new("terminal-remote"));
    h.until("the palette of devices", |h| h.tree().find(Role::Dialog, "New terminal on").is_some());
}

#[test]
fn without_a_candidate_the_command_says_why() {
    let dir = project("remote-none");
    let mut h = Harness::new(&dir);
    let seen = Arc::new(Mutex::new(Seen::default()));
    // Only devices that are offline, paused or refuse shells.
    let mut view = fake_group();
    view.devices.remove(1);
    h.app.set_group_connector(Arc::new(FakeGroup(view)));
    h.app.set_shell_connector(Arc::new(FakeShells(seen.clone())));
    h.frames(4);
    palette_run(&mut h, "New terminal on");
    let s = status(&h);
    assert!(
        s.contains("No device takes a shell now") && s.contains("gamma is offline") && s.contains("delta is paused"),
        "{s}"
    );
    assert!(seen.lock().unwrap().opened.is_empty());
}

// ---- dialogs ----

#[test]
fn a_dialog_is_centred_has_a_header_with_a_close_button_and_closes_with_escape() {
    let dir = project("dialog-card");
    let mut h = Harness::new(&dir);
    h.app.dialog = Some(Dialog::Notice("The session was cut off.".into()));
    h.frames(2);
    let t = h.tree();
    t.expect(Role::Dialog, "Session");
    t.expect(Role::Button, "Close");
    for (w, hh) in [(1280.0, 800.0), (900.0, 640.0)] {
        h.ui.set_viewport(w, hh, 1.0);
        h.frames(2);
        let r = h.ui.rect_of(Id::new("session-dialog")).expect("the dialog is on screen");
        assert!(((r.x + r.w / 2.0) - w / 2.0).abs() <= 1.0, "{w} x {hh}: {r:?}");
        assert!(((r.y + r.h / 2.0) - hh / 2.0).abs() <= 1.0, "{w} x {hh}: {r:?}");
    }
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
    h.key("escape");
    h.frames(2);
    assert!(h.app.dialog.is_none(), "Escape closes the dialog");
}

#[test]
fn the_close_button_of_a_dialog_closes_it() {
    let dir = project("dialog-close");
    let mut h = Harness::new(&dir);
    h.app.dialog = Some(Dialog::Notice("Something happened.".into()));
    h.frames(2);
    h.click(Id::new("session-dialog").with("close"));
    h.frames(2);
    assert!(h.app.dialog.is_none());
}

#[test]
fn the_palette_is_a_dialog_with_a_header_and_a_close_button_in_the_middle_of_the_window() {
    let dir = project("dialog-palette");
    let mut h = Harness::new(&dir);
    h.key("ctrl-shift-p");
    let t = h.tree();
    t.expect(Role::Dialog, "Command palette");
    t.expect(Role::Button, "Close");
    let r = h.ui.rect_of(ids::palette()).expect("the palette is on screen");
    assert!(((r.x + r.w / 2.0) - 640.0).abs() <= 1.0 && ((r.y + r.h / 2.0) - 400.0).abs() <= 1.0, "{r:?}");
    h.click(ids::palette().with("close"));
    h.frames(2);
    assert!(h.tree().find(Role::Dialog, "Command palette").is_none());
}

#[test]
fn the_view_menu_has_a_line_before_find_in_files_that_is_not_an_item() {
    let dir = project("view-separator");
    let mut h = Harness::new(&dir);
    h.click(ids::menu_button("View"));
    let t = h.tree();
    let menu = t.expect(Role::Menu, "View");
    assert_eq!(
        menu.size_of_set(),
        Some(5),
        "Panels, Editor, Theme, Find in files, Reset layout: the line is not counted"
    );
    assert_eq!(t.expect(Role::MenuItem, "Find in files").position_in_set(), Some(4));
    assert_eq!(t.expect(Role::MenuItem, "Reset layout").position_in_set(), Some(5));
    // The arrow keys go from the last submenu to Find in files, over the line.
    let theme = h.ui.rect_of(h.menu_row("Theme")).unwrap();
    let find = h.ui.rect_of(h.menu_row("Find in files")).unwrap();
    assert_eq!(find.y - theme.bottom(), 9.0, "4 px, a 1 px line, 4 px");
}

// ---- the folder browser of a platform without a folder dialog (Android) ----

#[test]
fn a_platform_with_folder_roots_browses_folders_in_a_palette_and_opens_one() {
    let root = TempDir::new("browse-root");
    let a = root.0.join("alpha");
    let b = root.0.join("beta");
    std::fs::create_dir_all(a.join("inner")).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(b.join("notes.md"), "# Notes\n").unwrap();
    let (host, host_dir) = host_in("browse-folders", "");
    let mut platform = HeadlessPlatform::default();
    platform.folder_roots = vec![root.0.clone()];
    let mut h = Harness::on(&[&a], host, Box::new(platform));
    h.frames(2);

    // The commands are offered although there is no dialog.
    h.click(ids::menu_button("File"));
    h.tree().expect(Role::MenuItem, "Open folder...");
    h.key("escape");
    h.app.run_command(&mut h.ui.cx, "folder.open");
    h.frames(3);
    let t = h.tree();
    t.expect(Role::Dialog, "Open folder");
    // It starts above the folder that is open: the siblings are listed, the way up is not (it is the root).
    let labels: Vec<String> =
        t.by_role(Role::ListBoxOption).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert!(labels.iter().any(|l| l.starts_with("Open this folder")), "{labels:?}");
    assert!(labels.iter().any(|l| l == "alpha/") && labels.iter().any(|l| l == "beta/"), "{labels:?}");
    assert!(!labels.iter().any(|l| l.starts_with("..")), "{labels:?}");
    // Into a folder, then up again.
    h.app.handle(&mut h.ui.cx, taco_app::Msg::BrowseTo(a.clone()));
    h.frames(2);
    let labels: Vec<String> =
        h.tree().by_role(Role::ListBoxOption).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert!(labels.iter().any(|l| l == "inner/") && labels.iter().any(|l| l.starts_with("..")), "{labels:?}");
    // Opening the folder shown makes it a workspace and a recent folder.
    h.app.handle(&mut h.ui.cx, taco_app::Msg::OpenFolder(b.clone()));
    h.frames(3);
    assert_eq!(h.app.slots.len(), 2);
    h.tree().expect(Role::TreeItem, "notes.md");
    let recent = taco_app::recent::Recents::load(&host_dir.join("machine.toml"));
    assert_eq!(recent.folders()[0], std::path::absolute(&b).unwrap());
}

// ---- theme files ----

const NIGHT_OWL: &str =
    r##"{ "id": "night-owl", "name": "Night Owl", "base": "dark", "tokens": { "color-accent": "#7fb4f0" } }"##;

/// A host whose configuration folder holds theme files, and the folder `themes` they are in.
fn host_with_themes(files: &[(&str, &str)]) -> (HostPaths, PathBuf) {
    let host = quiet_host();
    let themes = host.machine.as_ref().unwrap().parent().unwrap().join("themes");
    std::fs::create_dir_all(&themes).unwrap();
    for (name, text) in files {
        std::fs::write(themes.join(name), text).unwrap();
    }
    (host, themes)
}

fn chooser_labels(h: &mut Harness) -> Vec<String> {
    h.app.run_command(&mut h.ui.cx, "theme.choose");
    h.frames(2);
    let t = h.tree();
    t.by_role(Role::ListBoxOption).iter().filter_map(|o| o.label()).map(str::to_owned).collect()
}

#[test]
fn a_theme_file_is_listed_with_the_built_in_themes_and_applies_when_chosen() {
    let dir = project("usertheme");
    let (host, _) = host_with_themes(&[("night-owl.json", NIGHT_OWL)]);
    let machine = host.machine.clone().unwrap();
    let mut h = Harness::with(&[&dir.0], host);
    let names = chooser_labels(&mut h);
    assert_eq!(names.len(), 9, "{names:?}");
    assert!(names[8].starts_with("Night Owl") && names[8].contains("themes/night-owl.json"), "{names:?}");
    h.type_text("night owl");
    h.key("enter");
    h.frames(3);
    assert_eq!(h.ui.cx.theme.id, "night-owl");
    assert!(h.ui.cx.theme.dark);
    assert_eq!(h.ui.cx.theme.accent, taco_ui::render::Color::hex(0x7fb4f0));
    assert!(std::fs::read_to_string(machine).unwrap().contains("theme = \"night-owl\""));
}

#[test]
fn machine_toml_can_name_a_theme_file() {
    let dir = project("usertheme-toml");
    let (host, _) = host_with_themes(&[("night-owl.json", NIGHT_OWL)]);
    std::fs::write(host.machine.as_ref().unwrap(), "theme = \"night-owl\"\nauto_save = false\n[lsp]\nrust = \"off\"\n")
        .unwrap();
    let h = Harness::with(&[&dir.0], host);
    assert_eq!(h.ui.cx.theme.id, "night-owl");
    assert!(h.app.settings_problems.is_empty(), "{:?}", h.app.settings_problems);
    assert_eq!(h.app.settings.theme, "night-owl");
}

#[test]
fn a_theme_id_without_a_file_is_reported_and_dark_is_used() {
    let dir = project("usertheme-ghost");
    let host = quiet_host();
    std::fs::write(host.machine.as_ref().unwrap(), "theme = \"ghost\"\nauto_save = false\n[lsp]\nrust = \"off\"\n")
        .unwrap();
    let h = Harness::with(&[&dir.0], host);
    assert_eq!(h.ui.cx.theme.id, "dark");
    assert!(h.app.settings_problems.iter().any(|p| p.contains("ghost")), "{:?}", h.app.settings_problems);
    assert!(status(&h).contains("settings problem"), "{}", status(&h));
}

#[test]
fn a_broken_theme_file_is_one_status_line_with_its_name_and_the_rest_still_works() {
    let dir = project("usertheme-broken");
    let (host, _) = host_with_themes(&[("a-oops.json", "{ not json"), ("night-owl.json", NIGHT_OWL)]);
    let mut h = Harness::with(&[&dir.0], host);
    let line =
        h.app.active_slot().unwrap().status.entries().find(|e| e.text.contains("a-oops.json")).map(|e| e.text.clone());
    let line = line.expect("a line names the file");
    assert!(line.starts_with("Theme file a-oops.json: ") && !line.contains('\n'), "{line}");
    assert_eq!(h.app.settings_problems.len(), 1, "{:?}", h.app.settings_problems);
    let names = chooser_labels(&mut h);
    assert_eq!(names.len(), 9, "the good file is listed, the broken one is not: {names:?}");
}

#[test]
fn a_theme_file_that_changes_is_read_again_and_the_theme_on_screen_follows() {
    let dir = project("usertheme-watch");
    let (host, themes) = host_with_themes(&[("night-owl.json", NIGHT_OWL)]);
    std::fs::write(host.machine.as_ref().unwrap(), "theme = \"night-owl\"\nauto_save = false\n[lsp]\nrust = \"off\"\n")
        .unwrap();
    let mut h = Harness::with(&[&dir.0], host);
    assert_eq!(h.ui.cx.theme.accent, taco_ui::render::Color::hex(0x7fb4f0));
    // An edit, about a second of frames later.
    std::fs::write(themes.join("night-owl.json"), format!("{NIGHT_OWL}\n").replace("#7fb4f0", "#f0b47f")).unwrap();
    h.frames(30);
    assert_eq!(h.ui.cx.theme.accent, taco_ui::render::Color::hex(0xf0b47f), "the new colour is on screen");
    // A typo keeps the last good theme and says so once.
    std::fs::write(themes.join("night-owl.json"), "{ \"id\": \"night-owl\", ").unwrap();
    h.frames(30);
    assert_eq!(h.ui.cx.theme.id, "night-owl");
    assert_eq!(h.ui.cx.theme.accent, taco_ui::render::Color::hex(0xf0b47f));
    assert_eq!(h.app.settings_problems.len(), 1, "{:?}", h.app.settings_problems);
    // A new file appears in the chooser without a restart.
    std::fs::write(themes.join("second.json"), r##"{ "id": "second", "base": "light" }"##).unwrap();
    h.frames(30);
    assert_eq!(chooser_labels(&mut h).len(), 10);
}

#[test]
fn settings_is_a_menu_of_its_own_and_the_file_menu_has_no_settings_items() {
    let dir = project("menu-settings");
    let mut h = Harness::new(&dir);
    h.click(ids::menu_button("File"));
    h.tree().expect(Role::MenuItem, "Save");
    // The one item called Settings is the title in the menu bar.
    let settings = h.tree().by_role(Role::MenuItem).iter().filter(|n| n.label() == Some("Settings")).count();
    assert_eq!(settings, 1, "{}", h.tree().dump());
    assert!(h.tree().find(Role::MenuItem, "Open project settings").is_none());
    h.click(ids::menu_button("File"));
    h.click(ids::menu_button("Settings"));
    assert_eq!(h.open_menu().as_deref(), Some("Settings"));
    for label in ["Open project settings", "Open machine settings", "Open group settings", "Reload settings files"] {
        h.tree().expect(Role::MenuItem, label);
    }
}

// ---- idle, connecting and offline in the group panel ----

/// The group of `fake_group` with a device that sleeps, one that is being dialed and one whose last attempt failed.
fn group_with_states() -> GroupView {
    let mut view = fake_group();
    let mut epsilon = DeviceView::named("epsilon");
    epsilon.id = "eeee5555".into();
    epsilon.online = true;
    epsilon.idle = true;
    epsilon.last_seen_secs = Some(185);
    epsilon.form_factor = Some("laptop".into());
    epsilon.accepts = accepts(&[]);
    epsilon.cores = Some(8);

    let mut zeta = DeviceView::named("zeta");
    zeta.id = "ffff6666".into();
    zeta.connecting = true;
    zeta.last_seen_secs = Some(700);
    zeta.form_factor = Some("server".into());
    zeta.accepts = accepts(&[]);
    zeta.cores = Some(4);

    let mut eta = DeviceView::named("eta");
    eta.id = "99990000".into();
    eta.last_seen_secs = Some(260);
    eta.form_factor = Some("tablet".into());
    eta.failure = Some("cannot connect to 99990000: timed out".into());
    eta.accepts = accepts(&[]);
    eta.cores = Some(4);
    view.devices.extend([epsilon, zeta, eta]);
    view
}

#[test]
fn a_row_says_idle_connecting_and_offline_in_words_a_screen_reader_reads() {
    let dir = project("group-states");
    let mut h = Harness::new(&dir);
    h.app.set_group_connector(std::sync::Arc::new(FakeGroup(group_with_states())));
    h.key("ctrl-alt-g");
    h.click(Id::new("rail").with("editor"));
    let t = h.tree();
    // The accessible name of each row names its state; no state is told by colour or icon alone.
    for name in [
        "alpha (this device), id aaaa1111, laptop, online",
        "epsilon, id eeee5555, laptop, online, idle",
        "zeta, id ffff6666, server, connecting...",
        "eta, id 99990000, tablet, offline, last seen 4 min ago",
        "delta, id dddd4444, tablet, online, paused",
    ] {
        assert!(t.find(Role::TreeItem, name).is_some(), "{name}\n{}", t.dump());
    }
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
    // The reason the last attempt failed is one line under the device, once it is opened.
    h.click(Id::new("group-devices").with("eta-99990000"));
    h.key("right");
    assert!(
        item_labels(&h).contains(&"Last attempt to connect failed: cannot connect to 99990000: timed out".to_owned()),
        "{:?}",
        item_labels(&h)
    );
    // The count in the rail counts the devices that can be reached: the idle one does, the one being dialed not yet.
    h.app.set_group_connector(std::sync::Arc::new(FakeGroup(group_with_states())));
    h.frames(4);
    assert!(h.tree().find(Role::Button, "Group, 4 of 7 online").is_some(), "{}", h.tree().dump());
}

/// A shell connector that waits until the test lets it answer, as a dial that takes its time.
struct SlowShells {
    gate: Mutex<std::sync::mpsc::Receiver<Result<(), String>>>,
    seen: Arc<Mutex<Seen>>,
}

impl ShellConnector for SlowShells {
    fn open(&self, node: &str, project: &str, rows: u16, cols: u16) -> std::io::Result<Box<dyn RemoteTerminal>> {
        match self.gate.lock().unwrap().recv().unwrap() {
            Ok(()) => FakeShells(self.seen.clone()).open(node, project, rows, cols),
            Err(why) => Err(std::io::Error::other(why)),
        }
    }
}

fn slow_shell_harness(tag: &str) -> (Harness, std::sync::mpsc::Sender<Result<(), String>>, Arc<Mutex<Seen>>) {
    let dir = project(tag);
    // A device with no PTY, as the tablet is: the panel where the terminal would be is the place of the shell.
    let mut platform = HeadlessPlatform::default();
    platform.no_pty = true;
    let mut h = Harness::on(&[&dir.0], quiet_host(), Box::new(platform));
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (tx, rx) = std::sync::mpsc::channel();
    // Beta slept: the node is dialing it and the dial has taken longer than a moment.
    let mut view = fake_group();
    view.devices.iter_mut().find(|d| d.name == "beta").unwrap().connecting = true;
    h.app.set_group_connector(Arc::new(FakeGroup(view)));
    h.app.set_shell_connector(Arc::new(SlowShells { gate: Mutex::new(rx), seen: seen.clone() }));
    h.frames(4);
    std::mem::forget(dir);
    (h, tx, seen)
}

#[test]
fn a_shell_on_a_device_that_slept_says_connecting_where_it_was_started_and_then_opens() {
    let (mut h, gate, seen) = slow_shell_harness("remote-connecting");
    palette_run(&mut h, "New terminal on");
    h.key("enter");
    h.frames(4);
    assert!(status(&h).contains("Connecting to beta..."), "{}", status(&h));
    // The panel where the terminal will be says the same, and the dial ends with the terminal.
    h.key("ctrl-j");
    h.frames(4);
    let t = h.tree();
    assert!(t.by_role(Role::Label).iter().any(|n| n.label() == Some("Connecting to beta...")), "{}", t.dump());
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
    gate.send(Ok(())).unwrap();
    h.until("the terminal on beta", |h| h.tree().find(Role::Terminal, "Terminal").is_some());
    assert_eq!(seen.lock().unwrap().opened.len(), 1);
}

#[test]
fn a_shell_whose_dial_fails_ends_with_one_clear_line() {
    let (mut h, gate, _seen) = slow_shell_harness("remote-dial-fails");
    palette_run(&mut h, "New terminal on");
    h.key("enter");
    h.frames(4);
    assert!(status(&h).contains("Connecting to beta..."));
    gate.send(Err("cannot connect to bbbb2222: timed out".into())).unwrap();
    h.until("the failure", |h| status(h).contains("Could not open a shell on beta"));
    let line = status(&h);
    assert!(line.contains("Could not open a shell on beta: cannot connect to bbbb2222: timed out"), "{line}");
    assert!(!line.contains("Connecting"), "the connecting line is gone: {line}");
}
