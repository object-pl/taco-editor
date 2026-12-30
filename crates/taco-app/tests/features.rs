//! Completion, hover, definitions, references and diagnostics of the editor against the scripted
//! language server of `taco-fake-lsp`, in process: no window, asserted on the accessibility tree
//! and on the buffers.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use taco_app::{App, ExtMsg, HostPaths, LspHandle, Msg, Panel, WorkspaceSpec, ids, new_app};
use taco_platform::headless::HeadlessPlatform;
use taco_render::{Color, Primitive};
use taco_ui::{A11yTree, Id, Keystroke, Role, TextInput, Theme, Ui};

struct Project(PathBuf);

impl Project {
    fn new(tag: &str) -> Project {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        // Two tests can read the same clock value on Windows; the counter keeps the names apart.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-features-{tag}-{}-{n}-{k}", std::process::id()));
        std::fs::create_dir_all(dir.join("src/util")).unwrap();
        std::fs::create_dir_all(dir.join(".taco")).unwrap();
        // No real server: the scripted one is attached by hand.
        std::fs::write(dir.join(".taco/settings.toml"), "auto_save = false\n[lsp]\nrust = \"off\"\n").unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "mod util;\n\npub fn run() -> u32 {\n    util::answer()\n}\n").unwrap();
        std::fs::write(dir.join("src/util/mod.rs"), "pub fn answer() -> u32 {\n    42\n}\n").unwrap();
        Project(dir)
    }
}

impl Drop for Project {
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
        h.frames(3);
        h
    }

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

    /// Runs frames until `ready` holds for the tree, for up to five seconds.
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

    fn key(&mut self, keys: &str) {
        self.ui.key_down(&Keystroke::parse(keys).unwrap(), None);
        self.frames(3);
    }

    fn type_text(&mut self, s: &str) {
        for c in s.chars() {
            self.ui.text_input(&TextInput::Insert(c.to_string()));
            self.frames(2);
        }
    }

    fn text_of(&self, path: &str) -> String {
        let b = self.app.live().unwrap().buffer(path).unwrap();
        self.ui.cx.read(&b.editor, |e| e.doc.text())
    }

    fn place_caret(&mut self, path: &str, offset: usize) {
        let b = self.app.live().unwrap().buffer(path).unwrap();
        self.ui.cx.update(&b.editor, |e, _| {
            e.doc.set_selections(rustaco_core::Selections::single(rustaco_core::Selection::cursor(offset)));
        });
        self.frames(2);
    }

    fn caret_of(&self, path: &str) -> usize {
        let b = self.app.live().unwrap().buffer(path).unwrap();
        self.ui.cx.read(&b.editor, |e| e.doc.selections().primary().head)
    }

    fn click_labeled(&mut self, role: Role, label: &str) {
        let tree = self.tree();
        let node = tree.find(role, label).unwrap_or_else(|| panic!("no {role:?} {label:?}\n{}", tree.dump()));
        let b = node.bounds().expect("bounds");
        let (x, y) = (((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32);
        self.ui.pointer_down(x, y, taco_ui::Button::Primary, taco_ui::Modifiers::NONE, false);
        self.ui.pointer_up(x, y, taco_ui::Button::Primary, taco_ui::Modifiers::NONE, false);
        self.frames(4);
    }

    /// Whether a toggle button is on, with the colours of its fill and of its label or icon, under the
    /// pointer or not. A button without a fill shows the paper.
    fn toggle_look(&mut self, label: &str, hovered: bool) -> (bool, (Color, Color)) {
        let tree = self.tree();
        let node = tree.find(Role::Button, label).unwrap_or_else(|| panic!("no {label:?}\n{}", tree.dump()));
        let b = node.bounds().expect("bounds");
        let over = (((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32);
        let (x, y) = if hovered { over } else { (1.0, 1.0) };
        self.ui.pointer_move(x, y, taco_ui::Modifiers::NONE, false);
        self.frames(2);
        let tree = self.tree();
        let node = tree.find(Role::Button, label).unwrap_or_else(|| panic!("no {label:?}\n{}", tree.dump()));
        let b = node.bounds().expect("bounds");
        let (x0, y0, x1, y1) = (b.x0 as f32, b.y0 as f32, b.x1 as f32, b.y1 as f32);
        let (mut fill, mut ink) = (self.ui.cx.theme.paper, None);
        for p in self.ui.scene().primitives() {
            match p {
                Primitive::Quad { rect, color }
                    if (rect.x - x0).abs() < 0.6
                        && (rect.y - y0).abs() < 0.6
                        && (rect.right() - x1).abs() < 0.6
                        && (rect.bottom() - y1).abs() < 0.6 =>
                {
                    fill = *color;
                }
                Primitive::Glyphs { origin: (x, y), color, .. }
                    if (x0..x1).contains(x) && (y0 - 4.0..y1).contains(y) =>
                {
                    ink = Some(*color);
                }
                _ => {}
            }
        }
        (node.toggled() == Some(taco_ui::Toggled::True), (fill, ink.expect("a label or an icon")))
    }

    fn status(&self) -> String {
        self.tree().expect(Role::Status, "Status").value().unwrap_or("").to_owned()
    }

    fn wait_status(&mut self, text: &str) {
        self.wait(text, |t| t.expect(Role::Status, "Status").value().is_some_and(|v| v.contains(text)));
    }

    /// Renames the symbol under the caret through the dialog.
    fn rename_to(&mut self, name: &str) {
        self.key("f2");
        assert!(self.tree().find(Role::Dialog, "Rename symbol").is_some(), "{}", self.tree().dump());
        self.type_text(name);
        self.key("enter");
    }

    fn set_text(&mut self, path: &str, text: &str) {
        let b = self.app.live().unwrap().buffer(path).unwrap();
        self.ui.cx.update(&b.editor, |e, _| {
            let len = e.doc.len_chars();
            e.doc.apply_edits(vec![rustaco_core::Edit::new(0, len, text)]);
        });
        self.frames(3);
    }

    fn command(&mut self, id: &'static str) {
        self.app.handle(&mut self.ui.cx, Msg::Command(id));
        self.frames(4);
    }

    /// The labels of the list box options on screen.
    fn options(&self) -> Vec<String> {
        self.tree().by_role(Role::ListBoxOption).iter().filter_map(|n| n.label().map(str::to_owned)).collect()
    }
}

fn has_list(tree: &A11yTree, label: &str) -> bool {
    tree.find(Role::ListBox, label).is_some()
}

#[test]
fn typing_opens_completion_that_narrows_and_inserts_a_snippet() {
    let dir = Project::new("snippet");
    let mut h = Harness::with_server(&dir.0);
    // Inside the body of `run`, on the empty line before `}`.
    let text = h.text_of("src/lib.rs");
    h.place_caret("src/lib.rs", text.find("util::answer()").unwrap() + "util::answer()".len());
    h.key("enter");
    h.type_text("pri");
    h.wait("the completion list", |t| has_list(t, "Completions"));

    // The editor is on the selected option, and the list is narrowed to what matches "pri".
    let tree = h.tree();
    let editor = tree.expect(Role::MultilineTextInput, "src/lib.rs");
    let active = editor.active_descendant().expect("the text area names the selected option");
    assert_eq!(active.role(), Role::ListBoxOption);
    assert_eq!(active.is_selected(), Some(true));
    let labels = h.options();
    assert!(labels.iter().any(|l| l.starts_with("println!")), "{labels:?}");
    assert!(labels.iter().any(|l| l.starts_with("print!")), "{labels:?}");
    assert!(!labels.iter().any(|l| l.starts_with("main")), "{labels:?}");
    tree.validate().expect("the tree with the list is consistent");
    // The keyboard focus stays in the text area while the list is open.
    assert!(tree.focused().label() == Some("src/lib.rs"), "focus is on {:?}", tree.focused().label());

    // Typing narrows further; Down and Up move; Enter inserts the snippet with its placeholder
    // text selected.
    h.type_text("ntl");
    h.wait("narrowing", |t| t.by_role(Role::ListBoxOption).len() == 1);
    h.key("arrowdown");
    h.key("arrowup");
    h.key("enter");
    assert!(!has_list(&h.tree(), "Completions"), "the list closes");
    let text = h.text_of("src/lib.rs");
    assert!(text.contains("    println!(\"text\")\n}"), "{text:?}");
    let caret_line = h.tree().expect(Role::MultilineTextInput, "src/lib.rs").caret_line();
    assert_eq!(caret_line.as_deref(), Some("    println!(\"text\")"));
    // The placeholder `text` is selected, so typing replaces it.
    h.type_text("hi");
    assert!(h.text_of("src/lib.rs").contains("println!(\"hi\")"));
}

#[test]
fn escape_closes_the_list_and_the_arrow_keys_reach_the_text_when_it_is_closed() {
    let dir = Project::new("escape");
    let mut h = Harness::with_server(&dir.0);
    let end = h.text_of("src/lib.rs").len();
    h.place_caret("src/lib.rs", end);
    h.type_text("ma");
    h.wait("the list", |t| has_list(t, "Completions"));
    h.key("escape");
    assert!(!has_list(&h.tree(), "Completions"));
    assert_eq!(h.text_of("src/lib.rs").lines().last(), Some("ma"), "Escape inserts nothing");
    h.key("arrowup");
    assert_ne!(h.caret_of("src/lib.rs"), end, "Up moves the caret again");
}

#[test]
fn a_completion_with_an_additional_edit_adds_the_use_line() {
    let dir = Project::new("additional");
    let mut h = Harness::with_server(&dir.0);
    let end = h.text_of("src/lib.rs").len();
    h.place_caret("src/lib.rs", end);
    h.type_text("ans");
    h.wait("the list", |t| {
        t.by_role(Role::ListBoxOption).iter().any(|o| o.label().is_some_and(|l| l.starts_with("answer")))
    });
    h.key("tab");
    let text = h.text_of("src/lib.rs");
    assert!(text.starts_with("use crate::util::answer;\nmod util;"), "{text:?}");
    assert!(text.ends_with("}\nanswer"), "{text:?}");
    // The caret is after the inserted word, shifted by the line added above.
    assert_eq!(h.caret_of("src/lib.rs"), text.len());
}

#[test]
fn ctrl_space_asks_for_completion_without_typing() {
    let dir = Project::new("manual");
    let mut h = Harness::with_server(&dir.0);
    let end = h.text_of("src/lib.rs").len();
    h.place_caret("src/lib.rs", end);
    h.key("ctrl-space");
    h.wait("the list", |t| has_list(t, "Completions"));
    assert_eq!(h.options().len(), 6);
    // A click on an option inserts it, and the focus stays in the text area.
    let id = taco_app::completion_option_id(3);
    let r = h.ui.rect_of(id).expect("the fourth row");
    h.ui.pointer_down(r.x + 10.0, r.y + 5.0, taco_ui::Button::Primary, taco_ui::Modifiers::NONE, false);
    h.ui.pointer_up(r.x + 10.0, r.y + 5.0, taco_ui::Button::Primary, taco_ui::Modifiers::NONE, false);
    h.frames(3);
    assert!(h.text_of("src/lib.rs").ends_with("String::new"), "{:?}", h.text_of("src/lib.rs"));
    assert_eq!(h.tree().focused().label(), Some("src/lib.rs"));
}

#[test]
fn hover_shows_the_markdown_as_text_and_closes_on_a_key() {
    let dir = Project::new("hover");
    let mut h = Harness::with_server(&dir.0);
    let text = h.text_of("src/lib.rs");
    let at = text.find("answer").unwrap() + 2;
    h.place_caret("src/lib.rs", at);
    h.app.handle(&mut h.ui.cx, Msg::Ext(ExtMsg::Hover(None)));
    h.wait("the hover card", |t| !t.by_role(Role::Tooltip).is_empty());
    let tree = h.tree();
    let card = tree.by_role(Role::Tooltip);
    let label = card[0].label().unwrap_or("").to_owned();
    assert!(label.contains("fn answer() -> u32"), "{label}");
    assert!(label.contains("Returns the demo answer, see the docs and main."), "markup is reduced to text: {label}");
    assert!(!label.contains("**") && !label.contains("https://"), "{label}");
    tree.validate().expect("the tree with the card is consistent");
    h.key("arrowright");
    assert!(h.tree().by_role(Role::Tooltip).is_empty(), "a key closes the card");
}

#[test]
fn definition_opens_the_other_file_and_back_returns() {
    let dir = Project::new("definition");
    let mut h = Harness::with_server(&dir.0);
    let text = h.text_of("src/lib.rs");
    let at = text.find("answer").unwrap() + 1;
    h.place_caret("src/lib.rs", at);
    h.key("f12");
    h.wait("the definition", |t| t.find(Role::MultilineTextInput, "src/util/mod.rs").is_some_and(|n| n.is_focused()));
    assert_eq!(h.caret_of("src/util/mod.rs"), "pub fn ".len(), "the caret is on the name");
    h.key("alt-left");
    h.wait("the way back", |t| t.find(Role::MultilineTextInput, "src/lib.rs").is_some_and(|n| n.is_focused()));
    assert_eq!(h.caret_of("src/lib.rs"), at);
}

#[test]
fn references_fill_a_panel_whose_rows_open_the_places() {
    let dir = Project::new("references");
    let mut h = Harness::with_server(&dir.0);
    let text = h.text_of("src/lib.rs");
    h.place_caret("src/lib.rs", text.find("answer").unwrap() + 1);
    h.key("shift-f12");
    h.wait("the references", |t| t.find(Role::ListBox, "References").is_some());
    let rows = h.options();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().any(|r| r.starts_with("src/lib.rs, line 4")), "{rows:?}");
    assert!(rows.iter().any(|r| r.starts_with("src/util/mod.rs, line 1")), "{rows:?}");
    assert!(h.app.panel_open(&h.ui.cx, Panel::References));
    h.app.handle(&mut h.ui.cx, Msg::Ext(ExtMsg::OpenReference(1)));
    h.frames(3);
    assert!(h.tree().find(Role::MultilineTextInput, "src/util/mod.rs").is_some_and(|n| n.is_focused()));
}

#[test]
fn diagnostics_are_underlined_and_f8_steps_through_them() {
    let dir = Project::new("diagnostics");
    let mut h = Harness::with_server(&dir.0);
    let end = h.text_of("src/lib.rs").len();
    h.place_caret("src/lib.rs", end);
    h.type_text("// FIXME now\n");
    h.type_text("// TODO later\n");
    let start = Instant::now();
    while h.app.live().unwrap().problems.len() < 2 {
        assert!(start.elapsed() < Duration::from_secs(5), "problems: {:?}", h.app.live().unwrap().problems);
        h.frames(1);
        std::thread::sleep(Duration::from_millis(15));
    }
    // Both words are underlined on the text.
    let b = h.app.live().unwrap().buffer("src/lib.rs").unwrap();
    let marks = h.ui.cx.read(&b.editor, |e| e.doc.model().decorations.len());
    assert_eq!(marks, 2);
    // F8 goes to the first problem after the caret, wrapping round at the end.
    h.place_caret("src/lib.rs", 0);
    h.key("f8");
    let first = h.caret_of("src/lib.rs");
    assert_eq!(&h.text_of("src/lib.rs")[first..first + 5], "FIXME");
    h.key("f8");
    let second = h.caret_of("src/lib.rs");
    assert_eq!(&h.text_of("src/lib.rs")[second..second + 4], "TODO");
    h.key("f8");
    assert_eq!(h.caret_of("src/lib.rs"), first, "wraps to the first");
    h.key("shift-f8");
    assert_eq!(h.caret_of("src/lib.rs"), second, "Shift+F8 goes back");
    assert!(h.app.live().unwrap().problems.iter().any(|p| p.error));
    let _ = ids::problems();
}

#[test]
fn hover_on_a_diagnostic_shows_its_message() {
    let dir = Project::new("diaghover");
    let mut h = Harness::with_server(&dir.0);
    let end = h.text_of("src/lib.rs").len();
    h.place_caret("src/lib.rs", end);
    h.type_text("// FIXME now");
    let start = Instant::now();
    while h.app.live().unwrap().problems.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(5));
        h.frames(1);
        std::thread::sleep(Duration::from_millis(15));
    }
    h.frames(2);
    let at = h.text_of("src/lib.rs").find("FIXME").unwrap() + 1;
    h.place_caret("src/lib.rs", at);
    h.app.handle(&mut h.ui.cx, Msg::Ext(ExtMsg::Hover(None)));
    h.wait("the hover card", |t| !t.by_role(Role::Tooltip).is_empty());
    let label = h.tree().by_role(Role::Tooltip)[0].label().unwrap_or("").to_owned();
    assert!(label.contains("error: FIXME must be fixed before release"), "{label}");
}

// ---- the diff view ----

fn lines_of(h: &Harness) -> Vec<String> {
    h.tree().by_role(Role::ListItem).iter().filter_map(|n| n.label().map(str::to_owned)).collect()
}

#[test]
fn compare_with_saved_lists_the_changes_and_a_hunk_can_be_reverted() {
    let dir = Project::new("diffsaved");
    let mut h = Harness::new(&dir.0);
    h.app.handle(&mut h.ui.cx, Msg::Open("src/lib.rs".into()));
    h.frames(3);
    h.place_caret("src/lib.rs", 0);
    h.type_text("// note\n");
    h.command("diff.saved");

    let tree = h.tree();
    assert!(tree.find(Role::Tab, "lib.rs (saved)").is_some(), "{}", tree.dump());
    assert!(tree.find(Role::Group, "Diff: lib.rs (saved)").is_some());
    // The list of changes has one option per hunk, named the way a screen reader says it.
    let options = h.options();
    assert_eq!(options.len(), 1, "{options:?}");
    assert_eq!(options[0], "Added line 1: // note");
    let lines = lines_of(&h);
    assert!(lines.iter().any(|l| l == "added: // note"), "{lines:?}");
    assert!(lines.iter().any(|l| l == "unchanged: mod util;"), "{lines:?}");
    tree.validate().expect("the tree of the diff is consistent");
    assert!(h.tree().find(Role::Status, "No differences").is_none());

    // Revert puts the saved lines back in the buffer and the diff has nothing to show.
    h.click_labeled(Role::Button, "Revert hunk 1");
    assert_eq!(h.text_of("src/lib.rs"), "mod util;\n\npub fn run() -> u32 {\n    util::answer()\n}\n");
    assert!(h.tree().find(Role::Status, "No differences").is_some(), "{}", h.tree().dump());
}

#[test]
fn the_split_layout_pairs_lines_and_f7_moves_between_hunks() {
    let dir = Project::new("diffsplit");
    let mut h = Harness::new(&dir.0);
    h.app.handle(&mut h.ui.cx, Msg::Open("src/lib.rs".into()));
    h.frames(3);
    h.place_caret("src/lib.rs", 4);
    h.type_text("X");
    let end = h.text_of("src/lib.rs").len();
    h.place_caret("src/lib.rs", end);
    h.type_text("// tail");
    h.command("diff.saved");
    assert_eq!(h.options().len(), 2, "{:?}", h.options());
    let selected =
        |h: &Harness| h.tree().by_role(Role::ListBoxOption).iter().position(|n| n.is_selected() == Some(true));
    assert_eq!(selected(&h), Some(0));
    h.key("f7");
    assert_eq!(selected(&h), Some(1));
    h.key("f7");
    assert_eq!(selected(&h), Some(0), "F7 wraps round");
    h.key("shift-f7");
    assert_eq!(selected(&h), Some(1));

    h.click_labeled(Role::Button, "Side by side");
    let lines = lines_of(&h);
    assert!(lines.iter().any(|l| l == "removed: mod util;; added: mod Xutil;"), "{lines:?}");
    assert_eq!(h.tree().find(Role::Button, "Side by side").unwrap().toggled(), Some(taco_ui::Toggled::True));
}

#[test]
fn a_button_that_is_on_looks_different_from_one_that_is_off_in_every_theme() {
    use taco_ui::ThemeExt;
    for id in Theme::ids() {
        let dir = Project::new("toggles");
        let settings = format!("auto_save = false\ntheme = \"{id}\"\n[lsp]\nrust = \"off\"\n");
        std::fs::write(dir.0.join(".taco/settings.toml"), settings).unwrap();
        let mut h = Harness::new(&dir.0);
        assert_eq!(h.ui.cx.theme.id, id);
        h.app.handle(&mut h.ui.cx, Msg::Open("src/lib.rs".into()));
        h.frames(3);
        h.place_caret("src/lib.rs", 4);
        h.type_text("X");
        h.command("diff.saved");
        h.app.handle(&mut h.ui.cx, Msg::ShowPanel(Panel::Problems));
        h.frames(3);
        // The template is last: its dialog covers the rest.
        for label in ["Wrap", "Side by side", "Match case", "Show errors", "Explorer", "JSON"] {
            if label == "JSON" {
                h.command("file.new");
            }
            let (was_on, before) = h.toggle_look(label, false);
            let (_, before_hovered) = h.toggle_look(label, true);
            h.click_labeled(Role::Button, label);
            let (is_on, after) = h.toggle_look(label, false);
            let (_, after_hovered) = h.toggle_look(label, true);
            assert_ne!(was_on, is_on, "{id}: {label} is a toggle");
            for (what, before, after) in [("at rest", before, after), ("hovered", before_hovered, after_hovered)] {
                let ((on, on_ink), (off, off_ink)) = if is_on { (after, before) } else { (before, after) };
                assert!(on.contrast(off) >= 1.5, "{id}: {label} {what} looks the same on and off: {on:?} {off:?}");
                assert!(on_ink.contrast(on) >= 3.0, "{id}: {label} {what} does not read on: {on_ink:?} on {on:?}");
                assert!(off_ink.contrast(off) >= 2.0, "{id}: {label} {what} does not read off: {off_ink:?} on {off:?}");
            }
        }
    }
}

#[test]
fn the_focus_of_a_filter_that_is_on_stands_outside_its_fill() {
    let dir = Project::new("filter-focus");
    let mut h = Harness::new(&dir.0);
    h.app.handle(&mut h.ui.cx, Msg::ShowPanel(Panel::Problems));
    h.frames(3);
    let (errors, warnings) = (Id::new("problems-filter-errors"), Id::new("problems-filter-warnings"));
    h.ui.set_focus(Some(errors));
    h.key("tab");
    assert_eq!(h.ui.focused(), Some(warnings));
    let at = h.ui.rect_of(warnings).unwrap().inflate(2.0);
    let ring = h.ui.cx.theme.focus;
    let drawn = |p: &Primitive| matches!(p, Primitive::Border { rect, color, .. } if *rect == at && *color == ring);
    assert!(h.ui.scene().primitives().any(drawn), "an outline outside the button");
    assert!(h.ui.rect_of(errors).unwrap().right() < at.x, "the other filter does not touch it");
}

fn have_git() -> bool {
    std::process::Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success())
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Demo", "-c", "user.email=demo@example.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn changes_from_git_open_as_diffs_and_a_hunk_can_be_staged() {
    if !have_git() {
        return;
    }
    let dir = Project::new("diffgit");
    git(&dir.0, &["init", "-q"]);
    git(&dir.0, &["add", "."]);
    git(&dir.0, &["commit", "-q", "-m", "first"]);
    std::fs::write(dir.0.join("src/lib.rs"), "mod util;\n\npub fn run() -> u32 {\n    util::answer() + 1\n}\n")
        .unwrap();
    std::fs::write(dir.0.join("notes.md"), "# Notes\n").unwrap();

    let mut h = Harness::new(&dir.0);
    h.command("git.changes");
    assert!(h.app.panel_open(&h.ui.cx, Panel::Changes));
    let options = h.options();
    assert!(options.contains(&"modified: src/lib.rs".to_owned()), "{options:?}");
    assert!(options.contains(&"untracked: notes.md".to_owned()), "{options:?}");

    // Opening a file's change shows its diff against the index, without the file being open.
    let index = options.iter().position(|o| o == "modified: src/lib.rs").unwrap();
    h.app.handle(&mut h.ui.cx, Msg::Ext(ExtMsg::OpenChange(index)));
    h.frames(4);
    assert!(h.tree().find(Role::Tab, "lib.rs (changes)").is_some(), "{}", h.tree().dump());
    let lines = lines_of(&h);
    assert!(
        lines.iter().any(|l| l == "removed:     util::answer()")
            && lines.iter().any(|l| l == "added:     util::answer() + 1"),
        "{lines:?}"
    );

    // Staging the hunk moves it into the index: git agrees, and the diff is empty.
    h.click_labeled(Role::Button, "Stage hunk 1");
    assert!(git(&dir.0, &["diff", "--cached", "--stat"]).contains("src/lib.rs"));
    assert_eq!(git(&dir.0, &["diff", "--stat", "--", "src/lib.rs"]).trim(), "");
    assert!(h.tree().find(Role::Status, "No differences").is_some());

    // Reverting works on the file when it is not open.
    std::fs::write(dir.0.join("src/util/mod.rs"), "pub fn answer() -> u32 {\n    43\n}\n").unwrap();
    h.command("git.changes");
    let options = h.options();
    let index = options.iter().position(|o| o == "modified: src/util/mod.rs").unwrap();
    h.app.handle(&mut h.ui.cx, Msg::Ext(ExtMsg::OpenChange(index)));
    h.frames(4);
    h.click_labeled(Role::Button, "Revert hunk 1");
    assert_eq!(
        std::fs::read_to_string(dir.0.join("src/util/mod.rs")).unwrap(),
        "pub fn answer() -> u32 {\n    42\n}\n"
    );
}

// ---- the pointer ----

/// The window position of the char at `offset` of the buffer's text area.
fn position_of(h: &Harness, path: &str, offset: usize) -> (f32, f32) {
    let b = h.app.live().unwrap().buffer(path).unwrap();
    let r = h.ui.cx.read(&b.editor, |e| e.view.position_rect(e.doc.rope(), offset)).expect("on screen");
    let area = h.ui.rect_of(ids::editor(path)).expect("the text area");
    (area.x + r.x + r.width / 2.0 + 2.0, area.y + r.y + r.height / 2.0)
}

#[test]
fn a_resting_pointer_opens_the_hover_and_moving_away_closes_it() {
    let dir = Project::new("pointer");
    let mut h = Harness::with_server(&dir.0);
    let text = h.text_of("src/lib.rs");
    let at = text.find("answer").unwrap() + 2;
    let (x, y) = position_of(&h, "src/lib.rs", at);
    h.ui.pointer_move(x, y, taco_ui::Modifiers::NONE, false);
    h.frames(2);
    assert!(h.tree().by_role(Role::Tooltip).is_empty(), "not before the pointer rested");
    // Half a second of rest, with a little time for the server.
    let start = Instant::now();
    loop {
        h.frames(4);
        if !h.tree().by_role(Role::Tooltip).is_empty() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "{}", h.tree().dump());
        std::thread::sleep(Duration::from_millis(15));
    }
    let label = h.tree().by_role(Role::Tooltip)[0].label().unwrap_or("").to_owned();
    assert!(label.contains("fn answer() -> u32"), "{label}");
    // The pointer moves to another word: the card goes.
    let (x2, y2) = position_of(&h, "src/lib.rs", text.find("run").unwrap() + 1);
    h.ui.pointer_move(x2, y2, taco_ui::Modifiers::NONE, false);
    h.frames(3);
    assert!(h.tree().by_role(Role::Tooltip).is_empty());
}

#[test]
fn ctrl_click_goes_to_the_definition() {
    let dir = Project::new("ctrlclick");
    let mut h = Harness::with_server(&dir.0);
    let text = h.text_of("src/lib.rs");
    let (x, y) = position_of(&h, "src/lib.rs", text.find("answer").unwrap() + 2);
    let ctrl = taco_ui::Modifiers { ctrl: true, ..taco_ui::Modifiers::NONE };
    h.ui.pointer_down(x, y, taco_ui::Button::Primary, ctrl, false);
    h.ui.pointer_up(x, y, taco_ui::Button::Primary, ctrl, false);
    h.wait("the definition", |t| t.find(Role::MultilineTextInput, "src/util/mod.rs").is_some_and(|n| n.is_focused()));
    assert_eq!(h.caret_of("src/util/mod.rs"), "pub fn ".len());
    // The click did not move the caret in the file it started from, so the way back is exact.
    h.key("alt-left");
    h.wait("the way back", |t| t.find(Role::MultilineTextInput, "src/lib.rs").is_some_and(|n| n.is_focused()));
}

#[test]
fn a_long_press_on_a_word_asks_for_the_hover() {
    let dir = Project::new("longpress");
    let mut h = Harness::with_server(&dir.0);
    let text = h.text_of("src/lib.rs");
    let (x, y) = position_of(&h, "src/lib.rs", text.find("answer").unwrap() + 2);
    let touch = |h: &mut Harness, phase| h.ui.touch(taco_ui::Touch { id: 1, phase, x, y });
    touch(&mut h, taco_ui::TouchPhase::Start);
    h.frames(2);
    h.now += 0.7;
    h.frames(2);
    touch(&mut h, taco_ui::TouchPhase::End);
    h.wait("the hover card", |t| !t.by_role(Role::Tooltip).is_empty());
}

#[test]
fn ctrl_w_closes_a_diff_tab_also_when_it_is_the_only_tab() {
    let dir = Project::new("diffclose");
    let mut h = Harness::new(&dir.0);
    h.app.handle(&mut h.ui.cx, Msg::Open("README.md".into()));
    h.frames(3);
    std::fs::write(dir.0.join("README.md"), "# Demo\n").unwrap();
    h.app.handle(&mut h.ui.cx, Msg::Open("src/lib.rs".into()));
    h.frames(3);
    h.place_caret("src/lib.rs", 0);
    h.type_text("x");
    h.command("diff.saved");
    assert!(h.tree().find(Role::Tab, "lib.rs (saved)").is_some());
    // Closing the diff leaves the buffers; closing them too leaves nothing, and a diff of a
    // file that is not open stays reachable with Ctrl+W.
    h.key("ctrl-w");
    assert!(h.tree().find(Role::Tab, "lib.rs (saved)").is_none());
    assert!(h.tree().find(Role::Tab, "lib.rs").is_some());
    h.command("diff.saved");
    h.key("ctrl-w");
    h.key("ctrl-w");
    h.key("ctrl-w");
    h.key("ctrl-w");
    assert!(h.tree().by_role(Role::Tab).len() <= 1, "{}", h.tree().dump());
    h.key("ctrl-w");
    h.key("ctrl-w");
    assert!(h.tree().by_role(Role::Tab).is_empty(), "{}", h.tree().dump());
}

#[test]
fn f2_opens_the_rename_prompt_on_the_symbol_under_the_caret() {
    let dir = Project::new("rename");
    let mut h = Harness::with_server(&dir.0);
    let text = h.text_of("src/lib.rs");
    let at = text.find("run").unwrap() + 1;
    h.place_caret("src/lib.rs", at);
    h.key("f2");
    let tree = h.tree();
    assert!(tree.find(Role::Dialog, "Rename symbol").is_some(), "{}", tree.dump());
    let field = tree.find(Role::TextInput, "New name").unwrap_or_else(|| panic!("{}", tree.dump()));
    assert_eq!(field.value(), Some("run"), "the word under the caret fills the field");
    tree.validate().expect("the tree with the rename prompt is consistent");
    // Escape closes the prompt and returns the focus to the text.
    h.key("escape");
    assert!(h.tree().find(Role::Dialog, "Rename symbol").is_none(), "{}", h.tree().dump());
    h.wait("the focus back in the editor", |t| {
        t.find(Role::MultilineTextInput, "src/lib.rs").is_some_and(|n| n.is_focused())
    });
    assert_eq!(h.caret_of("src/lib.rs"), at, "cancelling renames nothing");
    assert_eq!(h.text_of("src/lib.rs"), text);
    // On a blank line there is no symbol to rename.
    h.place_caret("src/lib.rs", text.find("\n\n").unwrap() + 1);
    h.command("lsp.rename");
    assert!(h.tree().find(Role::Dialog, "Rename symbol").is_none(), "{}", h.tree().dump());
}

#[test]
fn f2_in_the_explorer_and_in_a_file_without_a_server_renames_the_file() {
    let dir = Project::new("rename-file");
    let mut h = Harness::with_server(&dir.0);
    h.ui.cx.request_focus(ids::tree());
    h.frames(3);
    h.key("f2");
    assert!(h.tree().find(Role::Dialog, "Rename file").is_some(), "{}", h.tree().dump());
    h.key("escape");
    h.app.handle(&mut h.ui.cx, Msg::Open("Cargo.toml".into()));
    h.frames(4);
    assert_eq!(h.tree().focused().label(), Some("Cargo.toml"));
    h.key("f2");
    assert!(h.tree().find(Role::Dialog, "Rename file").is_some(), "{}", h.tree().dump());
}

#[test]
fn a_rename_reaches_the_file_that_is_not_open_and_is_one_undo_step_in_each() {
    let dir = Project::new("rename-two");
    let mut h = Harness::with_server(&dir.0);
    let (lib, util) = (h.text_of("src/lib.rs"), std::fs::read_to_string(dir.0.join("src/util/mod.rs")).unwrap());
    h.place_caret("src/lib.rs", lib.find("answer").unwrap() + 1);
    h.rename_to("reply");
    h.wait_status("Renamed to reply in 2 files");
    assert_eq!(h.text_of("src/lib.rs"), lib.replace("answer", "reply"));
    assert_eq!(h.text_of("src/util/mod.rs"), util.replace("answer", "reply"));
    // The other file is a tab that can be seen and saved; the one in front stays in front.
    assert!(h.tree().by_role(Role::Tab).iter().any(|t| t.label().is_some_and(|l| l.contains("mod.rs"))));
    assert_eq!(h.tree().focused().label(), Some("src/lib.rs"));
    h.key("ctrl-z");
    assert_eq!(h.text_of("src/lib.rs"), lib);
    h.app.handle(&mut h.ui.cx, Msg::Open("src/util/mod.rs".into()));
    h.frames(4);
    h.key("ctrl-z");
    assert_eq!(h.text_of("src/util/mod.rs"), util);
}

#[test]
fn a_rename_in_a_workspace_of_two_folders_finds_the_files_of_the_first() {
    let (dir, other) = (Project::new("rename-multi"), Project::new("rename-multi-b"));
    let mut h = Harness::with_server(&dir.0);
    h.app.handle(&mut h.ui.cx, Msg::AddFolder(other.0.clone()));
    h.frames(4);
    let id = |h: &Harness, end: &str| {
        let live = h.app.live().unwrap();
        live.buffers.iter().map(|b| b.id.clone()).find(|b| b.ends_with(end))
    };
    let lib = id(&h, "/src/lib.rs").expect("the ids got the folder in front");
    // The text area has a new id, so the focus has to go to it again.
    h.app.handle(&mut h.ui.cx, Msg::Open(lib.clone()));
    h.frames(4);
    let at = h.text_of(&lib).find("answer").unwrap() + 1;
    h.place_caret(&lib, at);
    h.rename_to("reply");
    h.wait_status("Renamed to reply in 2 files");
    assert!(h.text_of(&lib).contains("util::reply()"));
    let util = id(&h, "/src/util/mod.rs").expect("the other file is open");
    assert_eq!(lib.split('/').next(), util.split('/').next(), "both are in the first folder");
    assert!(h.text_of(&util).starts_with("pub fn reply()"));
}

#[test]
fn nothing_is_renamed_when_one_of_the_files_cannot_be() {
    let dir = Project::new("rename-refused");
    let mut h = Harness::with_server(&dir.0);
    let lib = h.text_of("src/lib.rs");
    std::fs::remove_file(dir.0.join("src/util/mod.rs")).unwrap();
    h.place_caret("src/lib.rs", lib.find("answer").unwrap() + 1);
    h.rename_to("reply");
    h.wait_status("Not renamed: cannot open src/util/mod.rs");
    assert_eq!(h.text_of("src/lib.rs"), lib);
}

#[test]
fn a_read_only_text_is_neither_renamed_nor_formatted() {
    let dir = Project::new("read-only");
    let mut h = Harness::with_server(&dir.0);
    let lib = "pub fn run() {}   \n".to_owned();
    h.set_text("src/lib.rs", &lib);
    let editor = h.app.live().unwrap().buffer("src/lib.rs").unwrap().editor;
    h.place_caret("src/lib.rs", 8);
    h.ui.cx.update(&editor, |e, _| e.read_only = true);
    // One command at a time, before the session's upkeep gives the text back.
    h.app.handle(&mut h.ui.cx, Msg::Command("lsp.rename"));
    h.ui.cx.update(&editor, |e, _| e.read_only = true);
    h.app.handle(&mut h.ui.cx, Msg::Command("editor.format"));
    h.frames(6);
    assert!(h.tree().find(Role::Dialog, "Rename symbol").is_none());
    assert!(h.status().contains("src/lib.rs is read-only"), "{}", h.status());
    assert_eq!(h.text_of("src/lib.rs"), lib);
}

#[test]
fn formatting_is_one_undo_step() {
    let dir = Project::new("format");
    let mut h = Harness::with_server(&dir.0);
    h.set_text("src/lib.rs", "pub fn run() {  \n    1;\t\n}\n");
    h.key("shift-alt-f");
    h.wait_status("Formatted the document");
    assert_eq!(h.text_of("src/lib.rs"), "pub fn run() {\n    1;\n}\n");
    h.key("ctrl-z");
    assert_eq!(h.text_of("src/lib.rs"), "pub fn run() {  \n    1;\t\n}\n");
    h.key("ctrl-y");
    h.key("shift-alt-f");
    h.wait_status("Already formatted");
}

#[test]
fn the_code_action_list_works_from_the_keyboard_and_is_announced() {
    let dir = Project::new("actions");
    let mut h = Harness::with_server(&dir.0);
    h.set_text("src/lib.rs", "// FIXME this\n");
    h.place_caret("src/lib.rs", 5);
    h.key("ctrl-.");
    h.wait("the list", |t| has_list(t, "Code actions"));
    h.frames(2);
    let active = |h: &Harness| {
        let tree = h.tree();
        tree.validate().expect("the tree with the list is consistent");
        assert_eq!(tree.focused().label(), Some("src/lib.rs"), "the focus stays in the text");
        tree.focused().active_descendant().and_then(|n| n.label().map(str::to_owned))
    };
    assert_eq!(active(&h).as_deref(), Some("Fix number 1"));
    // Ten actions, eight rows: the list moves with the selection.
    assert_eq!(h.options().len(), 8);
    h.key("arrowdown");
    assert_eq!(active(&h).as_deref(), Some("Fix number 2"));
    h.key("pagedown");
    assert_eq!(active(&h).as_deref(), Some("Fix number 10"));
    h.key("arrowup");
    h.key("enter");
    h.wait_status("Applied Fix number 9");
    assert_eq!(h.text_of("src/lib.rs"), "// fixed_9 this\n");
    h.key("ctrl-z");
    assert_eq!(h.text_of("src/lib.rs"), "// FIXME this\n");
}

#[test]
fn the_code_action_list_closes_when_its_text_is_not_there_any_more() {
    let dir = Project::new("actions-stale");
    let mut h = Harness::with_server(&dir.0);
    let open = |h: &mut Harness| {
        h.set_text("src/lib.rs", "// TODO this\n");
        h.place_caret("src/lib.rs", 5);
        h.key("ctrl-.");
        h.wait("the list", |t| has_list(t, "Code actions"));
    };
    // Another tab.
    open(&mut h);
    h.app.handle(&mut h.ui.cx, Msg::Open("src/util/mod.rs".into()));
    h.frames(4);
    assert!(!has_list(&h.tree(), "Code actions"));
    h.app.handle(&mut h.ui.cx, Msg::Open("src/lib.rs".into()));
    h.frames(4);
    assert!(!has_list(&h.tree(), "Code actions"), "it does not come back with the tab");
    // A text changed by something else than the keyboard.
    open(&mut h);
    h.set_text("src/lib.rs", "// a TODO that moved\n");
    assert!(!has_list(&h.tree(), "Code actions"));
    // Escape.
    open(&mut h);
    h.key("escape");
    assert!(!has_list(&h.tree(), "Code actions"));
    assert_eq!(h.text_of("src/lib.rs"), "// TODO this\n");
}

#[test]
fn signature_help_follows_the_call_and_closes_after_it() {
    let dir = Project::new("signature");
    let mut h = Harness::with_server(&dir.0);
    h.set_text("src/lib.rs", "add()\n");
    h.place_caret("src/lib.rs", 4);
    h.key("ctrl-shift-space");
    let card = |part: &'static str| {
        move |t: &A11yTree| t.by_role(Role::Tooltip).iter().any(|n| n.label().is_some_and(|l| l.contains(part)))
    };
    h.wait("the first parameter", card("Parameter: left"));
    h.type_text("1, ");
    h.wait("the second parameter", card("Parameter: right"));
    h.key("arrowleft");
    h.key("arrowleft");
    h.wait("the first parameter again", card("Parameter: left"));
    h.key("end");
    h.wait("no card after the call", |t| t.by_role(Role::Tooltip).is_empty());
    assert_eq!(h.text_of("src/lib.rs"), "add(1, )\n");
}

#[test]
fn escape_closes_the_completion_list_before_the_signature_card() {
    let dir = Project::new("signature-completion");
    let mut h = Harness::with_server(&dir.0);
    h.set_text("src/lib.rs", "add()\n");
    h.place_caret("src/lib.rs", 4);
    h.key("ctrl-shift-space");
    h.wait("the card", |t| !t.by_role(Role::Tooltip).is_empty());
    h.key("ctrl-space");
    h.wait("the completion list", |t| has_list(t, "Completions"));
    assert!(!h.tree().by_role(Role::Tooltip).is_empty(), "both are open");
    h.key("escape");
    assert!(!has_list(&h.tree(), "Completions"));
    assert!(!h.tree().by_role(Role::Tooltip).is_empty(), "the card stays");
    h.key("escape");
    assert!(h.tree().by_role(Role::Tooltip).is_empty());
}

/// A server of one test: `answer` gets every request (after the handshake) and a way to send.
fn scripted(
    dir: &Path,
    capabilities: serde_json::Value,
    mut answer: impl FnMut(&serde_json::Value, &mut dyn FnMut(serde_json::Value)) + Send + 'static,
) -> LspHandle {
    let (client_in, mut to_client) = std::io::pipe().unwrap();
    let (server_in, client_out) = std::io::pipe().unwrap();
    std::thread::spawn(move || {
        let mut input = std::io::BufReader::new(server_in);
        while let Ok(Some(msg)) = rustaco_lsp::read_message(&mut input) {
            let mut send = |m: serde_json::Value| {
                let _ = rustaco_lsp::write_message(&mut to_client, &m);
            };
            if msg["method"] == "initialize" {
                send(
                    serde_json::json!({ "jsonrpc": "2.0", "id": msg["id"], "result": { "capabilities": capabilities } }),
                );
            } else {
                answer(&msg, &mut send);
            }
        }
    });
    let mut client = rustaco_lsp::LspClient::new(rustaco_lsp::Connection::new(client_in, client_out));
    client.initialize(None).unwrap();
    LspHandle::attach(client, "rust", dir)
}

/// An edit that puts `text` at the start of the document `uri`.
fn insert_at_start(uri: &serde_json::Value, text: &str) -> serde_json::Value {
    let zero = serde_json::json!({ "line": 0, "character": 0 });
    let edit = serde_json::json!({ "range": { "start": zero, "end": zero }, "newText": text });
    serde_json::json!({ "changes": { uri.as_str().unwrap(): [edit] } })
}

#[test]
fn an_answer_for_a_text_that_changed_renames_nothing() {
    let dir = Project::new("rename-late");
    let mut h = Harness::new(&dir.0);
    h.app.handle(&mut h.ui.cx, Msg::Open("src/lib.rs".into()));
    h.frames(3);
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let server = scripted(&dir.0, serde_json::json!({ "renameProvider": true }), move |msg, send| {
        if msg["method"] == "textDocument/rename" {
            wait.recv().unwrap();
            let edit = insert_at_start(&msg["params"]["textDocument"]["uri"], "late");
            send(serde_json::json!({ "jsonrpc": "2.0", "id": msg["id"], "result": edit }));
        }
    });
    h.app.set_language_server(&mut h.ui.cx, server);
    h.frames(3);
    let at = h.text_of("src/lib.rs").find("run").unwrap() + 1;
    h.place_caret("src/lib.rs", at);
    h.rename_to("walk");
    h.set_text("src/lib.rs", "// other\n");
    go.send(()).unwrap();
    h.wait_status("Not renamed: src/lib.rs changed in the meantime");
    assert_eq!(h.text_of("src/lib.rs"), "// other\n");
    // What this server does not offer is said and not asked for.
    h.command("editor.format");
    assert!(h.status().contains("does not offer formatting"), "{}", h.status());
}

#[test]
fn the_edit_of_a_command_is_applied_and_one_nobody_asked_for_is_refused() {
    let dir = Project::new("apply-edit");
    let mut h = Harness::new(&dir.0);
    h.app.handle(&mut h.ui.cx, Msg::Open("src/lib.rs".into()));
    h.frames(3);
    let lib = h.text_of("src/lib.rs");
    let (tell, told) = std::sync::mpsc::channel::<serde_json::Value>();
    let capabilities = serde_json::json!({
        "codeActionProvider": true, "executeCommandProvider": { "commands": ["demo.fix"] },
    });
    let mut uri = serde_json::Value::Null;
    let mut running = serde_json::Value::Null;
    let server = scripted(&dir.0, capabilities, move |msg, send| {
        let apply = |id: &str, uri: &serde_json::Value, text: &str| {
            serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": "workspace/applyEdit",
                "params": { "edit": insert_at_start(uri, text) } })
        };
        match msg["method"].as_str() {
            Some("textDocument/didOpen") => {
                uri = msg["params"]["textDocument"]["uri"].clone();
                send(apply("unasked", &uri, "no"));
            }
            Some("textDocument/codeAction") => send(serde_json::json!({ "jsonrpc": "2.0", "id": msg["id"],
                "result": [{ "title": "Run the fix", "command": { "title": "fix", "command": "demo.fix" } }] })),
            Some("workspace/executeCommand") => {
                running = msg["id"].clone();
                send(apply("first", &uri, "// one\n"));
            }
            // An answer of the editor to one of the edits.
            None => {
                tell.send(msg.clone()).unwrap();
                match msg["id"].as_str() {
                    Some("first") => send(apply("second", &uri, "// two\n")),
                    Some("second") => send(serde_json::json!({ "jsonrpc": "2.0", "id": running, "result": null })),
                    _ => {}
                }
            }
            _ => {}
        }
    });
    h.app.set_language_server(&mut h.ui.cx, server);
    h.frames(3);
    let answer = |h: &mut Harness, id: &str| {
        let start = Instant::now();
        loop {
            h.frames(1);
            if let Ok(m) = told.recv_timeout(Duration::from_millis(15)) {
                assert_eq!(m["id"], id, "{m}");
                return m["result"]["applied"].as_bool();
            }
            assert!(start.elapsed() < Duration::from_secs(5), "no answer to {id}");
        }
    };
    assert_eq!(answer(&mut h, "unasked"), Some(false));
    assert_eq!(h.text_of("src/lib.rs"), lib);
    h.key("ctrl-.");
    h.wait("the list", |t| has_list(t, "Code actions"));
    h.key("enter");
    assert_eq!(answer(&mut h, "first"), Some(true));
    assert_eq!(answer(&mut h, "second"), Some(true));
    h.wait_status("Applied Run the fix");
    assert_eq!(h.text_of("src/lib.rs"), format!("// two\n// one\n{lib}"));
}

#[test]
fn a_late_code_action_and_a_command_that_cannot_run_are_explained() {
    let dir = Project::new("actions-explained");
    let mut h = Harness::new(&dir.0);
    h.app.handle(&mut h.ui.cx, Msg::Open("src/lib.rs".into()));
    h.frames(3);
    let (go, wait) = std::sync::mpsc::channel::<()>();
    // Code actions, but no commands.
    let server = scripted(&dir.0, serde_json::json!({ "codeActionProvider": true }), move |msg, send| {
        if msg["method"] == "textDocument/codeAction" {
            wait.recv().unwrap();
            let edit = insert_at_start(&msg["params"]["textDocument"]["uri"], "// one\n");
            send(serde_json::json!({ "jsonrpc": "2.0", "id": msg["id"], "result": [
                { "title": "Fix it", "edit": edit, "command": { "title": "fix", "command": "demo.fix" } }
            ] }));
        }
    });
    h.app.set_language_server(&mut h.ui.cx, server);
    h.frames(3);
    h.place_caret("src/lib.rs", 0);
    h.key("ctrl-.");
    h.set_text("src/lib.rs", "// other\n");
    go.send(()).unwrap();
    h.wait_status("No code actions: the text changed in the meantime");
    assert!(!has_list(&h.tree(), "Code actions"));
    h.key("ctrl-.");
    go.send(()).unwrap();
    h.wait("the list", |t| has_list(t, "Code actions"));
    h.key("enter");
    h.wait_status("Applied the edit of Fix it, but not its command");
    assert_eq!(h.text_of("src/lib.rs"), "// one\n// other\n");
}
