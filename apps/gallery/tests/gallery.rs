//! The gallery driven with synthetic events and checked through the accessibility tree: what CI
//! asserts for phase 2. No window and no GPU is involved.

use taco_gallery::{Gallery, ids, new_gallery};
use taco_ui::{A11yTree, Button, Id, Keystroke, Modifiers, Role, TextInput, Theme, ThemeExt, Ui};

struct Harness {
    ui: Ui,
    gallery: Gallery,
    now: f64,
}

impl Harness {
    fn new() -> Harness {
        let (mut ui, gallery) = new_gallery(false);
        ui.set_viewport(1280.0, 800.0, 1.0);
        let mut h = Harness { ui, gallery, now: 0.0 };
        h.frames(3);
        h
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.now += 0.05;
            self.ui.set_time(self.now);
            let g = &mut self.gallery;
            self.ui.frame(self.now, &mut |cx| g.view(cx));
        }
    }

    fn tree(&self) -> A11yTree {
        self.ui.accessibility()
    }

    fn click_at(&mut self, x: f32, y: f32, button: Button) {
        self.ui.pointer_down(x, y, button, Modifiers::NONE, false);
        self.ui.pointer_up(x, y, button, Modifiers::NONE, false);
        self.frames(3);
    }

    fn click(&mut self, id: Id) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}"));
        self.click_at(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Primary);
    }

    fn key(&mut self, keys: &str) {
        self.ui.key_down(&Keystroke::parse(keys).unwrap(), None);
        self.frames(3);
    }

    fn type_text(&mut self, s: &str) {
        self.ui.text_input(&TextInput::Insert(s.into()));
        self.frames(3);
    }
}

#[test]
fn every_widget_is_in_the_accessibility_tree() {
    let h = Harness::new();
    let t = h.tree();
    t.validate().unwrap_or_else(|e| panic!("{e}\n{}", t.dump()));
    for (role, label) in [
        (Role::Window, "Taco gallery"),
        (Role::Region, "Explorer"),
        (Role::Region, "Problems"),
        (Role::Tree, "Project files"),
        (Role::TabList, "Open files"),
        (Role::Tab, "lib.rs"),
        (Role::Tab, "README.md"),
        (Role::TabPanel, "lib.rs"),
        (Role::MultilineTextInput, "src/lib.rs"),
        (Role::ListBox, "Problems"),
        (Role::TextInput, "Command filter"),
        (Role::Button, "Run"),
        (Role::Button, "Save"),
        (Role::Button, "More"),
        (Role::Switch, "High contrast"),
        (Role::Switch, "Reduced motion"),
        (Role::Status, "Status"),
        (Role::Button, "Close lib.rs"),
    ] {
        t.expect(role, label);
    }
    assert_eq!(t.by_role(Role::Splitter).len(), 2, "{}", t.dump());
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn the_tree_exposes_levels_expansion_and_selection() {
    let h = Harness::new();
    let t = h.tree();
    let src = t.expect(Role::TreeItem, "src");
    assert_eq!(src.level(), Some(1));
    assert_eq!(src.is_expanded(), Some(true));
    let examples = t.expect(Role::TreeItem, "examples");
    assert_eq!(examples.is_expanded(), Some(false));
    let lib = t.expect(Role::TreeItem, "lib.rs");
    assert_eq!(lib.level(), Some(2));
    assert_eq!(lib.is_selected(), Some(true));
    assert_eq!(lib.position_in_set(), Some(2));
    assert_eq!(lib.size_of_set(), Some(3));
    let tree = t.expect(Role::Tree, "Project files");
    assert_eq!(tree.active_descendant().and_then(|n| n.label().map(str::to_owned)).as_deref(), Some("lib.rs"));
}

#[test]
fn arrow_keys_walk_the_tree_and_enter_opens_a_file() {
    let mut h = Harness::new();
    h.click(ids::tree().with("src/lib.rs"));
    assert!(h.ui.focused() == Some(ids::tree()));
    h.key("arrowdown");
    assert_eq!(h.tree().expect(Role::TreeItem, "widgets").is_selected(), Some(true));
    h.key("arrowright");
    assert_eq!(h.tree().expect(Role::TreeItem, "widgets").is_expanded(), Some(true));
    h.key("arrowright");
    assert_eq!(h.tree().expect(Role::TreeItem, "list.rs").is_selected(), Some(true));
    h.key("arrowleft");
    assert_eq!(h.tree().expect(Role::TreeItem, "widgets").is_selected(), Some(true));
    h.key("arrowleft");
    assert_eq!(h.tree().expect(Role::TreeItem, "widgets").is_expanded(), Some(false));
    h.key("arrowdown");
    assert_eq!(h.tree().expect(Role::TreeItem, "examples").is_selected(), Some(true));
    h.key("arrowright");
    h.key("arrowdown");
    h.key("enter");
    let t = h.tree();
    t.expect(Role::Tab, "hello.rs");
    assert_eq!(t.expect(Role::Tab, "hello.rs").is_selected(), Some(true));
    t.expect(Role::MultilineTextInput, "examples/hello.rs");
}

#[test]
fn the_list_builds_only_the_visible_rows() {
    let mut h = Harness::new();
    let t = h.tree();
    let rows = t.by_role(Role::ListBoxOption).len();
    assert!(rows > 3 && rows < 40, "{rows} rows built for 5000");
    let first = t.by_role(Role::ListBoxOption)[0];
    assert_eq!(first.size_of_set(), Some(5000));
    assert_eq!(first.position_in_set(), Some(1));
    // Scroll far down: other rows exist, still few.
    let r = h.ui.rect_of(ids::problems()).unwrap();
    h.ui.scroll(r.x + 50.0, r.y + 50.0, 0.0, 24.0 * 3000.0);
    h.frames(3);
    let t = h.tree();
    let rows = t.by_role(Role::ListBoxOption);
    assert!(rows.len() < 40);
    assert!(rows[0].position_in_set().unwrap() > 2900, "{:?}", rows[0].position_in_set());
    // Keyboard: End selects the last row and it is announced.
    h.click(ids::problems().with(3003));
    h.key("end");
    let t = h.tree();
    let list = t.expect(Role::ListBox, "Problems");
    assert_eq!(list.active_descendant().unwrap().position_in_set(), Some(5000));
}

#[test]
fn tabs_switch_with_the_arrow_keys() {
    let mut h = Harness::new();
    h.click(ids::tabs().with("strip").with("README.md"));
    assert_eq!(h.tree().expect(Role::Tab, "README.md").is_selected(), Some(true));
    h.key("home");
    assert_eq!(h.tree().expect(Role::Tab, "lib.rs").is_selected(), Some(true));
    h.key("arrowright");
    assert_eq!(h.tree().expect(Role::Tab, "README.md").is_selected(), Some(true));
    h.tree().expect(Role::TabPanel, "README.md");
}

#[test]
fn closing_a_tab_removes_it_and_its_panel() {
    let mut h = Harness::new();
    h.click(ids::tabs().with("strip").with("src/lib.rs").with("close"));
    let t = h.tree();
    assert!(t.find(Role::Tab, "lib.rs").is_none());
    t.expect(Role::TabPanel, "README.md");
}

#[test]
fn a_splitter_moves_with_the_keyboard_and_reports_its_value() {
    let mut h = Harness::new();
    h.click(Id::new("explorer-split"));
    let before = h.tree().by_role(Role::Splitter)[0].numeric_value().unwrap();
    // Focus the divider by id and nudge it.
    h.ui.set_focus(Some(Id::new("explorer-split")));
    h.frames(1);
    h.key("arrowright");
    let after = h.tree().by_role(Role::Splitter)[0].numeric_value().unwrap();
    assert_eq!(after, before + 8.0);
}

#[test]
fn the_input_field_takes_text_and_offers_suggestions_in_a_popup() {
    let mut h = Harness::new();
    h.click(ids::filter());
    assert!(h.ui.wants_text_input());
    h.type_text("sa");
    let t = h.tree();
    let field = t.expect(Role::TextInput, "Command filter");
    assert_eq!(field.value(), Some("sa"));
    assert_eq!(field.text_selection(), Some((2, 2)));
    t.expect(Role::Dialog, "Suggestions");
    let options: Vec<_> = t.by_role(Role::ListBoxOption).into_iter().filter_map(|n| n.label()).collect();
    assert!(options.contains(&"Save") && options.contains(&"Save all"), "{options:?}");
    // Backspace through the keymap, selection, Escape clears and closes the popup.
    h.key("backspace");
    assert_eq!(h.tree().expect(Role::TextInput, "Command filter").value(), Some("s"));
    h.key("ctrl-a");
    assert_eq!(h.tree().expect(Role::TextInput, "Command filter").text_selection(), Some((0, 1)));
    h.key("escape");
    let t = h.tree();
    assert_eq!(t.expect(Role::TextInput, "Command filter").value(), Some(""));
    assert!(t.find(Role::Dialog, "Suggestions").is_none());
}

#[test]
fn enter_runs_the_chosen_command() {
    let mut h = Harness::new();
    h.click(ids::filter());
    h.type_text("go");
    h.key("arrowdown");
    h.key("enter");
    let t = h.tree();
    assert!(t.by_role(Role::Status)[0].value().unwrap().contains("Ran: Go to symbol"), "{}", t.dump());
}

#[test]
fn the_context_menu_is_a_menu_that_closes_on_escape_and_returns_focus() {
    let mut h = Harness::new();
    let r = h.ui.rect_of(ids::tree().with("README.md")).unwrap();
    h.click_at(r.x + 40.0, r.y + 8.0, Button::Secondary);
    let t = h.tree();
    t.expect(Role::Menu, "Context menu");
    assert_eq!(t.by_role(Role::MenuItem).len(), 4);
    assert!(t.expect(Role::MenuItem, "Open").is_focused() || t.focused().role() == Role::Menu, "{}", t.dump());
    h.key("arrowdown");
    h.key("enter");
    let t = h.tree();
    assert!(t.find(Role::Menu, "Context menu").is_none());
    assert!(t.by_role(Role::Status)[0].value().unwrap().contains("Rename: README.md"));
    assert!(h.ui.focused() == Some(ids::tree()));

    h.click_at(r.x + 40.0, r.y + 8.0, Button::Secondary);
    assert!(h.tree().find(Role::Menu, "Context menu").is_some());
    h.key("escape");
    assert!(h.tree().find(Role::Menu, "Context menu").is_none());
}

#[test]
fn a_press_outside_a_popup_dismisses_it() {
    let mut h = Harness::new();
    h.click(ids::more());
    assert!(h.tree().find(Role::Menu, "Context menu").is_some());
    h.click_at(600.0, 400.0, Button::Primary);
    assert!(h.tree().find(Role::Menu, "Context menu").is_none());
}

#[test]
fn tab_moves_focus_between_widgets() {
    let mut h = Harness::new();
    h.ui.set_focus(None);
    h.key("tab");
    let first = h.ui.focused();
    assert!(first.is_some());
    h.key("tab");
    assert_ne!(h.ui.focused(), first);
    h.key("shift-tab");
    assert_eq!(h.ui.focused(), first);
}

#[test]
fn high_contrast_switches_the_theme_and_keeps_every_node() {
    let mut h = Harness::new();
    let before = h.tree().all().len();
    h.ui.set_focus(Some(Id::new("app")));
    h.key("ctrl-alt-h");
    assert!(h.ui.cx.theme.high_contrast);
    assert_eq!(h.ui.clear_color(), Theme::high_contrast().canvas);
    let t = h.tree();
    assert_eq!(t.all().len(), before);
    assert_eq!(t.expect(Role::Switch, "High contrast").toggled(), Some(taco_ui::Toggled::True));
}

#[test]
fn reduced_motion_stops_the_caret_from_blinking() {
    let mut h = Harness::new();
    h.click(ids::filter());
    assert!(h.ui.next_frame_at().is_some(), "a focused field blinks its caret");
    h.ui.cx.set_reduced_motion(true);
    h.frames(3);
    assert!(h.ui.next_frame_at().is_none(), "no frames are asked for under reduced motion");
}

#[test]
fn the_text_area_reports_its_caret_line_to_assistive_technology() {
    let mut h = Harness::new();
    h.click(ids::editor("src/lib.rs"));
    h.key("ctrl-end");
    let t = h.tree();
    let ed = t.expect(Role::MultilineTextInput, "src/lib.rs");
    assert!(ed.is_focused());
    assert_eq!(ed.caret_line().as_deref(), Some(""), "the caret is on the empty last line");
    h.key("ctrl-home");
    assert!(
        h.tree().expect(Role::MultilineTextInput, "src/lib.rs").caret_line().unwrap().starts_with("//! src/lib.rs")
    );
    let t = h.tree();
    let ed = t.expect(Role::MultilineTextInput, "src/lib.rs");
    let bounds = ed.bounds().unwrap();
    assert!(bounds.x1 > bounds.x0);
}

#[test]
fn typing_into_the_text_area_edits_its_document() {
    let mut h = Harness::new();
    h.click(ids::editor("src/lib.rs"));
    h.key("ctrl-home");
    h.type_text("X");
    let t = h.tree();
    let ed = t.expect(Role::MultilineTextInput, "src/lib.rs");
    assert_eq!(ed.caret_line().as_deref(), Some("X//! src/lib.rs"));
}
