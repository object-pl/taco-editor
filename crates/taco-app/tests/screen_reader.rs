//! What a screen reader relies on for the four actions of alpha criterion 6: open a file, move
//! through it, read a diagnostic at the caret, accept a completion. Asserted on the AccessKit
//! tree and through the same text-range walk the Windows and Android adapters do
//! (`taco_automation::reader`), with no window and no screen reader.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use taco_app::{App, HostPaths, LspHandle, Msg, WorkspaceSpec, ids, new_app};
use taco_automation::Unit;
use taco_automation::reader::traverse;
use taco_platform::headless::HeadlessPlatform;
use taco_ui::{A11yNode, A11yTree, Button, Id, Keystroke, Modifiers, ReaderProfile, Role, TextInput, Ui};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        // Two tests can read the same clock value on Windows; the counter keeps the names apart.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-sr-{tag}-{}-{n}-{k}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join(".taco")).unwrap();
        // No real server: the scripted one is attached by hand where a test wants it.
        std::fs::write(dir.join(".taco/settings.toml"), "auto_save = false\n[lsp]\nrust = \"off\"\n").unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n").unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "mod util;\n\npub fn run() -> u32 {\n    util::answer()\n}\n").unwrap();
        std::fs::write(dir.join("src/util.rs"), "pub fn answer() -> u32 {\n    42\n}\n").unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Harness {
    ui: Ui,
    app: App,
    now: f64,
    platform: HeadlessPlatform,
}

impl Harness {
    fn new(dir: &Path) -> Harness {
        let (mut ui, app) = new_app(false, vec![WorkspaceSpec::local(dir).unwrap()], HostPaths::default());
        ui.set_viewport(1280.0, 800.0, 1.0);
        let mut h = Harness { ui, app, now: 0.0, platform: HeadlessPlatform::default() };
        h.frames(4);
        h
    }

    /// With the scripted language server of `taco-fake-lsp` on `src/lib.rs`.
    fn with_server(dir: &Path) -> Harness {
        let mut h = Harness::new(dir);
        let mut client = taco_fake_lsp::in_process().unwrap();
        client.initialize(Some(&format!("file://{}", dir.display().to_string().replace('\\', "/")))).unwrap();
        h.app.handle(&mut h.ui.cx, Msg::Open("src/lib.rs".into()));
        h.frames(3);
        h.app.set_language_server(&mut h.ui.cx, LspHandle::attach(client, "rust", dir));
        h.frames(3);
        h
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
        for c in s.chars() {
            self.ui.text_input(&TextInput::Insert(c.to_string()));
            self.frames(2);
        }
    }

    fn wait(&mut self, what: &str, ready: impl Fn(&A11yTree) -> bool) {
        let start = Instant::now();
        loop {
            self.frames(1);
            let tree = self.tree();
            if ready(&tree) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "waiting for {what}\n{}", tree.dump());
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    /// Opens a file of the project from the tree, folders on the way expanded.
    fn open(&mut self, path: &str) {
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

    /// One move of a screen reader; returns what it says.
    fn read(&mut self, unit: Unit, forward: bool) -> String {
        let moved = traverse(&mut self.ui, unit, forward, false).unwrap_or_else(|e| panic!("{unit:?} {forward}: {e}"));
        self.frames(3);
        moved.spoken
    }
}

/// The run (one per line) and the column in it that offset `at` of the text stands for.
fn run_at(editor: &A11yNode<'_>, at: usize) -> accesskit::TextPosition {
    let mut before = 0;
    for run in editor.text_runs() {
        let len = run.value().map_or(0, |v| v.chars().count());
        if at < before + len {
            return accesskit::TextPosition { node: run.id(), character_index: at - before };
        }
        before += len;
    }
    let last = editor.text_runs().pop().expect("a run");
    accesskit::TextPosition { node: last.id(), character_index: last.value().map_or(0, |v| v.chars().count()) }
}

#[test]
fn opening_a_file_focuses_a_named_text_area_with_the_whole_file_as_runs() {
    let dir = TempDir::new("open");
    let mut h = Harness::new(&dir.0);
    h.open("src/main.rs");
    let t = h.tree();
    t.validate().unwrap_or_else(|e| panic!("{e}\n{}", t.dump()));
    let editor = t.expect(Role::MultilineTextInput, "src/main.rs");
    assert!(editor.is_focused(), "{}", t.dump());
    // The whole file, line breaks included, and nothing of the gutter.
    assert_eq!(editor.text().as_deref(), Some("fn main() {\n    println!(\"hello\");\n}\n"));
    assert_eq!(editor.value(), None, "a text area has no value of its own, its text is the runs");
    let runs = editor.text_runs();
    assert_eq!(runs.len(), 4, "three lines and the empty last line");
    assert_eq!(runs[1].value(), Some("    println!(\"hello\");\n"));
    assert_eq!(runs[3].value(), Some(""));
    // Word starts: the indent, `println`, the symbols, `hello`, the closing symbols.
    assert_eq!(runs[1].word_starts(), vec![0, 4, 11, 14, 19]);
    assert_eq!(editor.text_selection_offsets(), Some((0, 0)));
    assert_eq!(editor.description(), Some("Line 1 of 4, column 1."));
    assert!(editor.can_set_selection());
    assert!(!editor.is_read_only());
    // The tab and its panel are named too.
    t.expect(Role::Tab, "main.rs");
    t.expect(Role::TabPanel, "main.rs");
}

#[test]
fn the_caret_moves_across_the_runs_and_the_description_follows() {
    let dir = TempDir::new("caret");
    let mut h = Harness::new(&dir.0);
    h.open("src/main.rs");
    h.key("down");
    h.key("end");
    let t = h.tree();
    let editor = t.expect(Role::MultilineTextInput, "src/main.rs");
    assert_eq!(editor.caret_line().as_deref(), Some("    println!(\"hello\");"));
    assert_eq!(editor.text_selection_offsets(), Some((12 + 22, 12 + 22)));
    assert_eq!(editor.caret_column(), Some(22));
    assert_eq!(editor.description(), Some("Line 2 of 4, column 23."));
    h.key("ctrl-end");
    let t = h.tree();
    let editor = t.expect(Role::MultilineTextInput, "src/main.rs");
    assert_eq!(editor.caret_line().as_deref(), Some(""));
    assert_eq!(editor.text_selection_offsets(), Some((37, 37)));
    // A selection over two lines is one selection over two runs.
    h.key("ctrl-home");
    h.key("shift-down");
    let t = h.tree();
    let editor = t.expect(Role::MultilineTextInput, "src/main.rs");
    assert_eq!(editor.text_selection_offsets(), Some((0, 12)));
    assert_eq!(editor.description(), Some("Line 2 of 4, column 1. 12 characters selected."));
}

#[test]
fn a_screen_reader_can_place_the_caret_with_a_text_selection_request() {
    let dir = TempDir::new("setsel");
    let mut h = Harness::new(&dir.0);
    h.open("src/main.rs");
    let t = h.tree();
    let editor = t.expect(Role::MultilineTextInput, "src/main.rs");
    // The word `hello` on the second line, as a reader would select it.
    let start = 12 + 14;
    let request = accesskit::ActionRequest {
        action: accesskit::Action::SetTextSelection,
        target_tree: accesskit::TreeId::ROOT,
        target_node: editor.id(),
        data: Some(accesskit::ActionData::SetTextSelection(accesskit::TextSelection {
            anchor: run_at(&editor, start),
            focus: run_at(&editor, start + 5),
        })),
    };
    assert!(h.ui.accessibility_action(&request));
    h.frames(3);
    let t = h.tree();
    let editor = t.expect(Role::MultilineTextInput, "src/main.rs");
    assert_eq!(editor.text_selection_offsets(), Some((start, start + 5)));
    assert_eq!(editor.description(), Some("Line 2 of 4, column 20. 5 characters selected."));
    // A request that names a run of another node is refused.
    let wrong = accesskit::ActionRequest {
        data: Some(accesskit::ActionData::SetTextSelection(accesskit::TextSelection {
            anchor: accesskit::TextPosition { node: accesskit::NodeId(7), character_index: 0 },
            focus: accesskit::TextPosition { node: accesskit::NodeId(7), character_index: 0 },
        })),
        ..request
    };
    assert!(!h.ui.accessibility_action(&wrong));
}

#[test]
fn a_screen_reader_walks_the_text_by_character_word_and_line() {
    let dir = TempDir::new("walk");
    let mut h = Harness::new(&dir.0);
    h.open("src/main.rs");
    let caret_line = |h: &Harness| h.tree().expect(Role::MultilineTextInput, "src/main.rs").caret_line().unwrap();
    let column = |h: &Harness| h.tree().expect(Role::MultilineTextInput, "src/main.rs").caret_column().unwrap();
    // Lines: each says its text, and the caret ends up on the next line.
    assert_eq!(h.read(Unit::Line, true), "fn main() {\n");
    assert_eq!(caret_line(&h), "    println!(\"hello\");");
    assert_eq!(h.read(Unit::Line, true), "    println!(\"hello\");\n");
    assert_eq!(caret_line(&h), "}");
    // Backwards reads the line before the caret.
    assert_eq!(h.read(Unit::Line, false), "    println!(\"hello\");\n");
    // Words on the second line, from its start: the indent, the names and the symbols.
    h.key("ctrl-home");
    h.key("down");
    assert_eq!(h.read(Unit::Word, true), "    ");
    assert_eq!(h.read(Unit::Word, true), "println");
    assert_eq!(h.read(Unit::Word, true), "!(\"");
    assert_eq!(h.read(Unit::Word, true), "hello");
    assert_eq!(column(&h), 19, "the caret is after `hello`");
    assert_eq!(h.read(Unit::Word, false), "hello");
    // Characters.
    assert_eq!(h.read(Unit::Character, true), "h");
    assert_eq!(h.read(Unit::Character, true), "e");
    assert_eq!(h.read(Unit::Character, false), "e");
    // Both ends of the text refuse to move.
    h.key("ctrl-home");
    assert!(traverse(&mut h.ui, Unit::Character, false, false).is_err());
    h.key("ctrl-end");
    assert!(traverse(&mut h.ui, Unit::Line, true, false).is_err());
}

#[test]
fn a_long_line_is_several_runs_and_still_reads_in_order() {
    let dir = TempDir::new("long");
    let long: String = (0..60).map(|i| format!("word{i} ")).collect();
    std::fs::write(dir.0.join("long.txt"), format!("{long}\nnext\n")).unwrap();
    let mut h = Harness::new(&dir.0);
    h.open("long.txt");
    let t = h.tree();
    t.validate().unwrap_or_else(|e| panic!("{e}\n{}", t.dump()));
    let editor = t.expect(Role::MultilineTextInput, "long.txt");
    assert!(editor.text_runs().len() > 3, "the long line is split into runs");
    assert_eq!(editor.text().as_deref(), Some(format!("{long}\nnext\n").as_str()));
    // Word by word through the whole line and past the split, in order.
    for i in 0..60 {
        let said = h.read(Unit::Word, true);
        assert_eq!(said.trim_end(), format!("word{i}"), "word {i}");
    }
    assert_eq!(h.read(Unit::Word, true), "next\n");
}

#[test]
fn the_caret_position_is_not_announced_but_messages_are() {
    let dir = TempDir::new("live");
    let mut h = Harness::new(&dir.0);
    h.open("src/main.rs");
    let live = |h: &Harness| -> Vec<(String, String)> {
        h.tree()
            .all()
            .into_iter()
            .filter(|n| n.live().is_some())
            .map(|n| (n.label().unwrap_or("").to_owned(), n.value().unwrap_or("").to_owned()))
            .collect()
    };
    let before = live(&h);
    assert!(!before.is_empty(), "the status bar has a live region: {before:?}");
    // Moving the caret changes the position in the status bar and nothing that is announced.
    h.key("down");
    h.key("end");
    let after = live(&h);
    assert_eq!(before, after, "caret movement must not change a live region");
    let status = h.tree().expect(Role::Status, "Status").value().unwrap().to_owned();
    assert!(status.contains("Ln 2, Col 23"), "{status}");
    assert!(after.iter().all(|(_, v)| !v.contains("Ln ")), "{after:?}");
    // A message of the editor is announced: saving says so.
    h.type_text("x");
    h.key("ctrl-s");
    let saved = live(&h);
    assert!(saved.iter().any(|(l, _)| l.contains("Saved")), "{saved:?}");
}

#[test]
fn a_diagnostic_is_in_the_description_and_announced_when_the_caret_arrives() {
    let dir = TempDir::new("diag");
    let mut h = Harness::with_server(&dir.0);
    h.open("src/lib.rs");
    h.key("ctrl-end");
    h.type_text("// FIXME now\n");
    h.type_text("// TODO later\n");
    let start = Instant::now();
    while h.app.live().unwrap().problems.len() < 2 {
        assert!(start.elapsed() < Duration::from_secs(5), "problems: {:?}", h.app.live().unwrap().problems);
        h.frames(1);
        std::thread::sleep(Duration::from_millis(15));
    }
    // Typing the lines announced nothing about them.
    let announced = |h: &Harness| -> String {
        let tree = h.tree();
        let live = tree.all().into_iter().find(|n| n.live().is_some() && n.label().is_some());
        live.and_then(|n| n.label().map(str::to_owned)).unwrap_or_default()
    };
    assert!(!announced(&h).contains("FIXME"), "{}", announced(&h));
    // Arriving on the line by moving the caret says the error, and the description of the text
    // area names it.
    h.key("ctrl-home");
    for _ in 0..5 {
        h.key("down");
    }
    for _ in 0..3 {
        h.key("right");
    }
    h.frames(3);
    let tree = h.tree();
    let editor = tree.expect(Role::MultilineTextInput, "src/lib.rs");
    assert!(
        editor.description().unwrap().contains("error: FIXME must be fixed before release"),
        "{:?}",
        editor.description()
    );
    assert!(
        announced(&h).contains("error: FIXME must be fixed before release"),
        "announced: {:?}\n{}",
        announced(&h),
        tree.dump()
    );
    // Moving on to the next diagnostic replaces the message.
    h.key("down");
    h.frames(3);
    assert!(announced(&h).contains("warning: unfinished work: TODO"), "{}", announced(&h));
}

#[test]
fn a_completion_is_a_list_box_the_reader_can_activate() {
    let dir = TempDir::new("complete");
    let mut h = Harness::with_server(&dir.0);
    h.open("src/lib.rs");
    h.key("ctrl-end");
    h.type_text("pri");
    h.wait("the completion list", |t| t.find(Role::ListBox, "Completions").is_some());
    let t = h.tree();
    let list = t.expect(Role::ListBox, "Completions");
    assert!(list.size_of_set().is_some_and(|n| n >= 2), "{}", t.dump());
    let options = t.by_role(Role::ListBoxOption);
    assert!(options.len() >= 2);
    for (i, o) in options.iter().enumerate() {
        assert!(o.label().is_some_and(|l| !l.is_empty()), "option {i} has a name");
        assert_eq!(o.position_in_set(), Some(i + 1));
        assert!(o.can_click(), "option {i} can be activated by a double tap");
    }
    // The text area names the option the keys are on, and keeps the focus.
    let editor = t.expect(Role::MultilineTextInput, "src/lib.rs");
    let active = editor.active_descendant().expect("an active option");
    assert_eq!(active.role(), Role::ListBoxOption);
    assert_eq!(active.is_selected(), Some(true));
    assert_eq!(editor.is_expanded(), Some(true));
    // The platform sees the active option as the focus, so a reader says it.
    let consumer = accesskit_consumer::Tree::new(h.ui.accessibility_update(), true);
    assert_eq!(consumer.state().focus().map(|n| n.role()), Some(Role::ListBoxOption));
    // Enter takes the selected option.
    h.key("enter");
    let t = h.tree();
    assert!(t.find(Role::ListBox, "Completions").is_none(), "the list closes");
    let editor = t.expect(Role::MultilineTextInput, "src/lib.rs");
    assert!(editor.caret_line().unwrap().starts_with("println!"), "{:?}", editor.caret_line());

    // A double tap is the click action on an option: it inserts that entry.
    h.key("end");
    h.key("enter");
    h.type_text("print");
    h.wait("the list again", |t| t.find(Role::ListBox, "Completions").is_some());
    let t = h.tree();
    let wanted = t
        .by_role(Role::ListBoxOption)
        .into_iter()
        .find(|o| o.label().is_some_and(|l| l.starts_with("print!")))
        .expect("an option print!");
    let request = accesskit::ActionRequest {
        action: accesskit::Action::Click,
        target_tree: accesskit::TreeId::ROOT,
        target_node: wanted.id(),
        data: None,
    };
    assert!(h.ui.accessibility_action(&request));
    h.frames(4);
    let t = h.tree();
    assert!(t.find(Role::ListBox, "Completions").is_none(), "the list closes");
    let editor = t.expect(Role::MultilineTextInput, "src/lib.rs");
    assert!(editor.caret_line().unwrap().starts_with("print!"), "{:?}", editor.caret_line());
}

// ---- the surfaces ----

impl Harness {
    fn command(&mut self, id: &'static str) {
        self.app.handle(&mut self.ui.cx, Msg::Command(id));
        self.frames(4);
    }
}

/// What a screen reader needs of every surface, asserted on each: names on every control, state
/// on toggles, tabs and lists, dialogs that are modal and named, and a consistent tree.
#[test]
fn every_surface_has_names_states_and_a_consistent_tree() {
    let dir = TempDir::new("audit");
    let mut h = Harness::with_server(&dir.0);
    let mut failures: Vec<String> = Vec::new();
    let mut check = |h: &Harness, what: &str| {
        let t = h.tree();
        if let Err(e) = t.validate() {
            failures.push(format!("{what}: the tree is inconsistent: {e}"));
        }
        for p in t.audit() {
            failures.push(format!("{what}: {p}"));
        }
        let missing = h.ui.audit_accessibility();
        failures.extend(missing.into_iter().map(|m| format!("{what}: {m}")));
    };
    check(&h, "the shell");
    h.open("src/main.rs");
    check(&h, "a file open");
    for (command, what) in [
        ("palette.open", "the command palette"),
        ("file.open", "go to file"),
        ("search.open", "find in files"),
        ("view.explorer", "the explorer"),
        ("view.problems", "the problems panel"),
        ("view.tasks", "the tasks panel"),
        ("view.tests", "the test explorer"),
        ("view.agents", "the agents panel"),
        ("view.terminal", "the terminal"),
        ("git.changes", "the changes list"),
        ("session.info", "the session state"),
        ("theme.toggle_contrast", "the high contrast theme"),
        ("theme.toggle_motion", "reduced motion"),
    ] {
        h.command(command);
        check(&h, what);
        // The palette and its list close with Escape; for the rest it does no harm.
        h.key("escape");
    }
    for kind in
        [taco_app::MenuKind::File, taco_app::MenuKind::View, taco_app::MenuKind::Go, taco_app::MenuKind::Settings]
    {
        let rect = h.ui.rect_of(ids::menu_button(kind.name())).unwrap_or_default();
        h.app.handle(&mut h.ui.cx, Msg::ShowMenu(kind, rect));
        h.frames(4);
        check(&h, &format!("the {} menu", kind.name()));
        h.app.handle(&mut h.ui.cx, Msg::CloseMenu);
        h.frames(2);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn f6_cycles_the_regions_and_escape_goes_back_to_the_file() {
    let dir = TempDir::new("regions");
    let mut h = Harness::new(&dir.0);
    h.open("src/main.rs");
    h.command("view.problems");
    let editor = ids::editor("src/main.rs");
    assert!(h.ui.cx.focus_within(taco_app::Panel::Problems.element()), "opening a panel moves the focus into it");
    h.key("escape");
    assert_eq!(h.ui.focused(), Some(editor), "Escape in a panel goes back to the file");
    // The side panel, the editor and the bottom panel, in that order, and round again.
    h.key("f6");
    assert!(h.ui.cx.focus_within(taco_app::Panel::Problems.element()), "F6 from the editor goes to the bottom panel");
    h.key("f6");
    assert_eq!(h.ui.focused(), Some(ids::tree()), "then round to the side panel");
    h.key("f6");
    assert_eq!(h.ui.focused(), Some(editor), "then the editor");
    h.key("shift-f6");
    assert_eq!(h.ui.focused(), Some(ids::tree()), "Shift+F6 goes the other way");
    // Closing the panel the focus is in gives the focus to the file.
    h.key("f6");
    h.key("f6");
    assert!(h.ui.cx.focus_within(taco_app::Panel::Problems.element()));
    h.command("view.problems");
    assert_eq!(h.ui.focused(), Some(editor), "a panel that closes under the focus hands it to the file");
}

#[test]
fn a_popup_is_a_modal_dialog_and_gives_the_focus_back() {
    let dir = TempDir::new("popup");
    let mut h = Harness::new(&dir.0);
    h.open("src/main.rs");
    let editor = ids::editor("src/main.rs");
    assert_eq!(h.ui.focused(), Some(editor));
    h.command("palette.open");
    let t = h.tree();
    let dialog = t.by_role(Role::Dialog).into_iter().next().expect("the palette is a dialog");
    assert!(dialog.is_modal() && dialog.label().is_some(), "{}", t.dump());
    assert_eq!(h.ui.focused(), Some(ids::palette_input()), "the focus moves into the dialog");
    h.key("escape");
    assert_eq!(h.ui.focused(), Some(editor), "and comes back when it closes");
}

// ---- the browser's mirror of the same flow ----

impl Harness {
    /// The mirror page of the current tree; written to `TACO_ARIA_HTML_DIR/<name>.html` when that
    /// is set, so that `taco-aria-snapshot` (`tests/web-driver`) can read it in a browser.
    fn mirror(&self, name: &str) -> String {
        let html = taco_platform_web::aria::html_of(&self.ui.accessibility_update());
        if let Some(dir) = std::env::var_os("TACO_ARIA_HTML_DIR") {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(Path::new(&dir).join(format!("{name}.html")), &html).unwrap();
        }
        html
    }
}

#[test]
fn the_browser_mirror_has_a_textbox_with_a_line_per_element_and_the_open_list() {
    let dir = TempDir::new("mirror");
    let mut h = Harness::with_server(&dir.0);
    h.open("src/main.rs");
    h.key("down");
    let html = h.mirror("file-open");
    assert!(html.contains("role=\"textbox\""), "{html}");
    assert!(html.contains("aria-multiline=\"true\""));
    assert!(html.contains("aria-label=\"src/main.rs\""));
    assert!(html.contains("aria-description=\"Line 2 of 4, column 1.\""));
    // One element per line, with the line break in its text.
    assert!(
        html.contains("    println!(&quot;hello&quot;);\n</div>") || html.contains("    println!(\"hello\");\n</div>")
    );
    assert!(html.contains("role=\"tab\""));
    assert!(html.contains("role=\"tree\""));

    h.open("src/lib.rs");
    h.key("ctrl-end");
    h.type_text("pri");
    h.wait("the completion list", |t| t.find(Role::ListBox, "Completions").is_some());
    let html = h.mirror("completion");
    assert!(html.contains("role=\"listbox\""));
    assert!(html.contains("role=\"option\""));
    assert!(html.contains("aria-selected=\"true\""));
    assert!(html.contains("aria-expanded=\"true\""));
    assert!(html.contains("data-activedescendant="));
    // The mirror names its own focus.
    assert!(html.contains("aria-activedescendant=\"taco-a-"));
}

impl Harness {
    /// With the tree a platform's screen readers get (`ReaderProfile`).
    fn with_profile(dir: &Path, profile: ReaderProfile) -> Harness {
        let mut h = Harness::new(dir);
        h.ui.cx.set_reader_profile(profile);
        h.frames(3);
        h
    }
}

#[test]
fn on_windows_the_char_after_the_caret_at_the_end_of_a_line_is_not_the_line_break() {
    let dir = TempDir::new("filler");
    let mut h = Harness::with_profile(&dir.0, ReaderProfile::WINDOWS);
    h.open("src/lib.rs");
    let t = h.tree();
    t.validate().unwrap_or_else(|e| panic!("{e}\n{}", t.dump()));
    let editor = t.expect(Role::MultilineTextInput, "src/lib.rs");
    let runs = editor.text_runs();
    // A line with text has the invisible char before its break; an empty line keeps the plain
    // break, which NVDA says "blank" for; the last line has no break.
    assert_eq!(runs[0].value(), Some("mod util;\u{200B}\n"));
    assert_eq!(runs[1].value(), Some("\n"));
    assert_eq!(runs[5].value(), Some(""));
    assert_eq!(runs[0].word_starts(), vec![0, 4, 8], "the filler is not a word of its own");
    // End on the first line: the caret is before the filler, which is what NVDA reads.
    h.key("end");
    let t = h.tree();
    let editor = t.expect(Role::MultilineTextInput, "src/lib.rs");
    assert_eq!(editor.text_selection_offsets(), Some((9, 9)));
    assert_eq!(editor.caret_column(), Some(9));
    assert_eq!(h.read(Unit::Character, true), "\u{200B}");
    // Two lines down is the third line, after the empty one.
    h.key("ctrl-home");
    h.key("down");
    h.key("down");
    let t = h.tree();
    let editor = t.expect(Role::MultilineTextInput, "src/lib.rs");
    assert_eq!(editor.description(), Some("Line 3 of 6, column 1."));
    // Placing the caret from the reader: in the run of the third line, and after the filler of
    // the first line (which is the end of its text).
    let request = |editor: &A11yNode<'_>, at: usize| accesskit::ActionRequest {
        action: accesskit::Action::SetTextSelection,
        target_tree: accesskit::TreeId::ROOT,
        target_node: editor.id(),
        data: Some(accesskit::ActionData::SetTextSelection(accesskit::TextSelection {
            anchor: run_at(editor, at),
            focus: run_at(editor, at),
        })),
    };
    // Run offsets: the first line is 9 chars, the filler and the break, 11 in all; the empty line
    // is 1 char, so the third line starts at 12 and its fifth column is 4 further.
    assert!(h.ui.accessibility_action(&request(&editor, 12 + 4)));
    h.frames(3);
    let t = h.tree();
    let editor = t.expect(Role::MultilineTextInput, "src/lib.rs");
    assert_eq!(editor.description(), Some("Line 3 of 6, column 5."));
    assert!(h.ui.accessibility_action(&request(&editor, 10)));
    h.frames(3);
    let t = h.tree();
    let editor = t.expect(Role::MultilineTextInput, "src/lib.rs");
    assert_eq!(editor.description(), Some("Line 1 of 6, column 10."), "after the filler is the end of the text");
}

#[test]
fn on_android_the_text_area_exposes_only_the_lines_round_the_caret() {
    let dir = TempDir::new("window");
    let lines: String = (0..60).map(|i| format!("line {i}\n")).collect();
    std::fs::write(dir.0.join("many.txt"), lines).unwrap();
    let mut h = Harness::with_profile(&dir.0, ReaderProfile::ANDROID);
    h.open("many.txt");
    let t = h.tree();
    let editor = t.expect(Role::MultilineTextInput, "many.txt");
    assert_eq!(editor.text_runs().len(), 4, "the first line and three below it");
    for _ in 0..20 {
        h.key("down");
    }
    let t = h.tree();
    let editor = t.expect(Role::MultilineTextInput, "many.txt");
    let runs = editor.text_runs();
    assert_eq!(runs.len(), 7, "the caret line and three on each side");
    assert_eq!(runs[3].value(), Some("line 20\n"));
    assert_eq!(editor.description(), Some("Line 21 of 61, column 1."));
    assert_eq!(editor.text().map(|t| t.lines().count()), Some(7));
}
