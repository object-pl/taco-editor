//! The gallery: every widget of `taco-ui` in the layout of an editor. Explorer tree on the left,
//! tabs and the text area in the middle, a bottom panel with a virtualized list and the form
//! widgets, a status bar. Colours and spacing follow the Object Design System dark theme.

use std::collections::HashMap;
use std::rc::Rc;

use taco_render::Rect;
use taco_ui::widgets::{
    ButtonKind, Direction, Fixed, InputHooks, InputState, ListState, MenuItem, MenuState, RowContent, SplitState, Tab,
    TabsState, TreeCallbacks, TreeState, button, editor_slot, input, list, menu, panel, split, status_bar, tabs,
    toggle, tree,
};
use taco_ui::{Cx, Element, Entity, Id, RustacoEditor, Side, Theme, div, text};

use crate::files;

/// Entities that outlive a frame and belong to the app, not to a widget.
pub struct AppState {
    pub open: Vec<Tab>,
    pub status: String,
    /// The context menu: where it is anchored and which tree node it is for.
    pub menu: Option<(Rect, Option<String>)>,
    /// What had focus before a popup took it.
    pub restore_focus: Option<Id>,
}

#[derive(Default)]
pub struct Editors {
    map: HashMap<String, Entity<RustacoEditor>>,
}

impl Editors {
    fn get(&mut self, cx: &mut Cx, path: &str) -> Entity<RustacoEditor> {
        if let Some(e) = self.map.get(path) {
            return *e;
        }
        let editor = RustacoEditor::new(&files::content(path), path, &mut cx.text, &cx.theme);
        let e = cx.new_entity(editor);
        self.map.insert(path.to_owned(), e);
        e
    }
}

pub struct Gallery {
    pub app: Entity<AppState>,
    pub tree: Entity<TreeState>,
    pub tabs: Entity<TabsState>,
    pub editors: Entity<Editors>,
    pub explorer_split: Entity<SplitState>,
    pub bottom_split: Entity<SplitState>,
    pub problems: Entity<ListState>,
    pub filter: Entity<InputState>,
    pub suggestions: Entity<ListState>,
    pub menu: Entity<MenuState>,
    nodes: Vec<taco_ui::widgets::TreeNode>,
}

pub mod ids {
    use taco_ui::Id;

    pub fn tree() -> Id {
        Id::new("explorer-tree")
    }
    pub fn filter() -> Id {
        Id::new("command-filter")
    }
    pub fn menu() -> Id {
        Id::new("context-menu")
    }
    pub fn more() -> Id {
        Id::new("more-button")
    }
    pub fn editor(path: &str) -> Id {
        Id::new("editor").with(path)
    }
    pub fn tabs() -> Id {
        Id::new("editor-tabs")
    }
    pub fn problems() -> Id {
        Id::new("problems")
    }
    pub fn suggestions() -> Id {
        Id::new("suggestions")
    }
}

const PROBLEM_COUNT: usize = 5000;

fn problem(i: usize) -> (&'static str, String, String) {
    let kind = if i.is_multiple_of(7) { "error" } else { "warning" };
    (kind, format!("unused variable `value_{i}`"), format!("src/widgets/list.rs:{}", 10 + i % 400))
}

impl Gallery {
    pub fn new(cx: &mut Cx) -> Gallery {
        let mut tree_state = TreeState::default();
        tree_state.expanded.insert("src".into());
        tree_state.expanded.insert("src/widgets".into());
        tree_state.selected = Some("src/lib.rs".into());
        let app = AppState {
            open: vec![Tab::new("src/lib.rs", "lib.rs"), Tab::new("README.md", "README.md")],
            status: "Ready".into(),
            menu: None,
            restore_focus: None,
        };
        let tabs_state = TabsState { active: "src/lib.rs".into() };
        Gallery {
            app: cx.new_entity(app),
            tree: cx.new_entity(tree_state),
            tabs: cx.new_entity(tabs_state),
            editors: cx.new_entity(Editors::default()),
            explorer_split: cx.new_entity(SplitState::new(260.0, 160.0, 520.0)),
            bottom_split: cx.new_entity(SplitState::new(220.0, 80.0, 520.0)),
            problems: cx.new_entity(ListState::default()),
            filter: cx.new_entity(InputState::new("")),
            suggestions: cx.new_entity(ListState { selected: Some(0), ..ListState::default() }),
            menu: cx.new_entity(MenuState::default()),
            nodes: files::tree(),
        }
    }

    /// The editor that has keyboard focus, if one does.
    pub fn focused_editor(&self, cx: &mut Cx) -> Option<Entity<RustacoEditor>> {
        focused_editor(&self.app, &self.editors, cx)
    }

    /// `focused_editor` as a closure that owns the handles it needs, for a platform shell.
    pub fn editor_finder(&self) -> impl FnMut(&mut Cx) -> Option<Entity<RustacoEditor>> + 'static {
        let (app, editors) = (self.app, self.editors);
        move |cx| focused_editor(&app, &editors, cx)
    }

    fn set_status(cx: &mut Cx, app: &Entity<AppState>, message: impl Into<String>) {
        let message = message.into();
        cx.update(app, |a, _| a.status = message);
    }

    fn matching(cx: &Cx, filter: &Entity<InputState>) -> Vec<&'static str> {
        let q = cx.read(filter, |f| f.text.to_lowercase());
        if q.is_empty() {
            return Vec::new();
        }
        files::COMMANDS.iter().copied().filter(|c| c.to_lowercase().contains(&q)).collect()
    }

    /// Applies a theme to the UI and to every open editor.
    pub fn apply_theme(&self, cx: &mut Cx, theme: Theme) {
        cx.set_theme(theme.clone());
        let editors = self.editors;
        cx.update(&editors, |m, cx| {
            for e in m.map.values() {
                cx.update(e, |ed, _| ed.set_theme(&theme));
            }
        });
    }

    pub fn view(&mut self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let (open, status, menu_target) = cx.read(&self.app, |a| (a.open.clone(), a.status.clone(), a.menu.clone()));
        let active = cx.read(&self.tabs, |s| s.active.clone());
        let active = if open.iter().any(|t| t.id == active) {
            active
        } else {
            open.first().map(|t| t.id.clone()).unwrap_or_default()
        };

        // The status bar.
        let (line, col) = if open.is_empty() {
            (0, 0)
        } else {
            let editors = self.editors;
            let ed = cx.update(&editors, |m, cx| m.get(cx, &active));
            let s = cx.read(&ed, |e| e.accessibility());
            (s.caret.line + 1, s.caret.column + 1)
        };
        let left = vec![
            format!("Ln {line}, Col {col}"),
            "UTF-8".to_owned(),
            if active.is_empty() { "no file".into() } else { active.clone() },
        ];
        let mut right = vec![status];
        if cx.settings.reduced_motion {
            right.push("reduced motion".into());
        }
        right.push(t.name.to_owned());

        let body = self.body(cx, &open, &active);
        let header = self.header(cx);
        let mut root = div()
            .id(Id::new("app"))
            .key_context("App")
            .col()
            .bg(t.canvas)
            .p(8.0)
            .gap(8.0)
            .child(header)
            .child(body)
            .child(status_bar(cx, Id::new("status"), &left, &[], &right))
            .on_action("app::high_contrast", {
                let g = self.handles();
                move |cx| g.toggle_high_contrast(cx)
            })
            .on_action("app::reduced_motion", |cx| {
                let on = !cx.settings.reduced_motion;
                cx.set_reduced_motion(on);
            });

        if let Some((anchor, node)) = menu_target {
            root = root.child(self.context_menu(cx, anchor, node));
        }
        if let Some(popup) = self.suggestion_popup(cx) {
            root = root.child(popup);
        }
        root
    }

    fn header(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let app = self.app;
        let g = self.handles();
        let more_menu = self.menu;
        let high = t.high_contrast;
        let reduced = cx.settings.reduced_motion;
        let g2 = self.handles();
        let toolbar = div()
            .row()
            .items_center()
            .gap(8.0)
            .child(button(cx, Id::new("run"), "Run", ButtonKind::Primary, move |cx| {
                Gallery::set_status(cx, &app, "Run: nothing to run in a gallery");
            }))
            .child(button(cx, Id::new("save"), "Save", ButtonKind::Secondary, move |cx| {
                Gallery::set_status(cx, &app, "Saved (not really)");
            }))
            .child(button(cx, ids::more(), "More", ButtonKind::Ghost, move |cx| {
                let anchor = cx.rect_of(ids::more()).unwrap_or_default();
                let now = cx.now();
                cx.update(&more_menu, |m, _| *m = MenuState { active: 0, opened_at: now });
                cx.update(&app, |a, _| {
                    a.menu = Some((anchor, None));
                    a.restore_focus = Some(ids::more());
                });
                cx.request_focus(ids::menu());
            }));
        let switches = div()
            .row()
            .items_center()
            .gap(16.0)
            .child(toggle(cx, Id::new("hc-toggle"), "High contrast", high, move |cx, _| g.toggle_high_contrast(cx)))
            .child(toggle(cx, Id::new("rm-toggle"), "Reduced motion", reduced, move |cx, on| {
                cx.set_reduced_motion(on);
                let _ = &g2;
            }));
        div()
            .row()
            .items_center()
            .justify_between()
            .h(t.bar_height() + 8.0)
            .px(12.0)
            .no_shrink()
            .bg(t.panel)
            .border(t.line)
            .child(
                div().row().items_center().gap(16.0).child(text("TACO GALLERY", t.label_text(), t.text)).child(toolbar),
            )
            .child(switches)
    }

    fn body(&mut self, cx: &mut Cx, open: &[Tab], active: &str) -> Element {
        let explorer = self.explorer(cx);
        let editor_area = self.editor_area(cx, open, active);
        let bottom = self.bottom_panel(cx);
        let right =
            split(cx, Id::new("bottom-split"), &self.bottom_split, Direction::Rows, Fixed::Second, editor_area, bottom);
        split(cx, Id::new("explorer-split"), &self.explorer_split, Direction::Columns, Fixed::First, explorer, right)
    }

    fn explorer(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let g = self.handles();
        let menu_state = self.menu;
        let app = self.app;
        let callbacks = TreeCallbacks {
            on_open: Some(Rc::new(move |cx, id| g.open_file(cx, id))),
            on_menu: Some(Rc::new(move |cx, node, anchor| {
                let now = cx.now();
                cx.update(&menu_state, |m, _| *m = MenuState { active: 0, opened_at: now });
                cx.update(&app, |a, _| {
                    a.menu = Some((anchor, Some(node.to_owned())));
                    a.restore_focus = Some(ids::tree());
                });
                cx.request_focus(ids::menu());
            })),
        };
        let body = tree(cx, ids::tree(), "Project files", &self.tree, &self.nodes, callbacks, t.row_height());
        panel(cx, Id::new("explorer"), "Explorer", Vec::new(), div().col().pt(4.0).child(body.grow(1.0)))
    }

    fn editor_area(&self, cx: &mut Cx, open: &[Tab], active: &str) -> Element {
        let t = cx.theme.clone();
        if open.is_empty() {
            return panel(
                cx,
                Id::new("editor-panel"),
                "Editor",
                Vec::new(),
                div().col().items_center().justify_center().bg(t.paper).child(text(
                    "Open a file from the explorer.",
                    t.ui_text(),
                    t.text_muted,
                )),
            );
        }
        let editors = self.editors;
        let editor = cx.update(&editors, |m, cx| m.get(cx, active));
        let slot = editor_slot(cx, ids::editor(active), &editor);
        let g = self.handles();
        let close = Rc::new(move |cx: &mut Cx, id: &str| g.close_tab(cx, id));
        let strip = tabs(cx, ids::tabs(), &self.tabs, open, Some(close), slot);
        div().col().bg(t.paper).border(t.line).child(strip.grow(1.0)).clip()
    }

    fn bottom_panel(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let row_h = t.row_height();
        let problems = list(
            cx,
            ids::problems(),
            "Problems",
            &self.problems,
            PROBLEM_COUNT,
            row_h,
            |cx, i, _| {
                let t = &cx.theme;
                let (kind, message, place) = problem(i);
                let kind_color = if kind == "error" { t.error } else { t.text_muted };
                RowContent {
                    element: div()
                        .row()
                        .items_center()
                        .gap(12.0)
                        .px(12.0)
                        .grow(1.0)
                        .child(text(kind, t.code_text().line_height(16.0), kind_color).w(56.0))
                        .child(text(&message, t.ui_text(), t.text).grow(1.0))
                        .child(text(&place, t.code_text().line_height(16.0), t.text_muted)),
                    label: format!("{kind}: {message}, {place}"),
                }
            },
            None,
        );
        let more = self.menu;
        let app = self.app;
        let filter = self.filter;
        let suggestions = self.suggestions;
        let hooks = InputHooks {
            on_submit: Some(Rc::new(move |cx, text| {
                let matches = Gallery::matching(cx, &filter);
                let at = cx.read(&suggestions, |s| s.selected.unwrap_or(0));
                if let Some(c) = matches.get(at) {
                    Gallery::set_status(cx, &app, format!("Ran: {c}"));
                } else {
                    Gallery::set_status(cx, &app, format!("No command matches \"{text}\""));
                }
                cx.update(&filter, |f, _| *f = InputState::new(""));
            })),
            on_change: Some(Rc::new(move |cx| {
                if cx.read(&suggestions, |s| s.selected) != Some(0) {
                    cx.update(&suggestions, |s, _| s.selected = Some(0));
                }
            })),
            on_up: Some(Rc::new(move |cx| {
                cx.update(&suggestions, |s, _| s.selected = Some(s.selected.unwrap_or(0).saturating_sub(1)))
            })),
            on_down: Some(Rc::new(move |cx| {
                let n = Gallery::matching(cx, &filter).len();
                cx.update(&suggestions, |s, _| {
                    s.selected = Some((s.selected.unwrap_or(0) + 1).min(n.saturating_sub(1)))
                })
            })),
            on_escape: Some(Rc::new(move |cx| cx.update(&filter, |f, _| *f = InputState::new("")))),
        };
        let _ = more;
        let form = div()
            .col()
            .w(320.0)
            .no_shrink()
            .p(12.0)
            .gap(8.0)
            .child(text("COMMAND FILTER", t.label_text(), t.text_muted))
            .child(input(cx, ids::filter(), "Command filter", "Type a command name", &self.filter, hooks))
            .child(
                text("Type run, save or go. Up and Down choose, Enter runs, Escape clears.", t.ui_text(), t.text_muted)
                    .wrapped(),
            );
        let content = div().row().child(problems.grow(1.0)).child(div().w(1.0).bg(t.line).no_shrink()).child(form);
        panel(cx, Id::new("bottom"), "Problems", Vec::new(), content)
    }

    fn context_menu(&self, cx: &mut Cx, anchor: Rect, node: Option<String>) -> Element {
        let app = self.app;
        let g = self.handles();
        let target = node.clone().unwrap_or_else(|| "workspace".into());
        let pick = |name: &'static str, keys: Option<&'static str>| {
            let target = target.clone();
            MenuItem::new(name, keys, move |cx| Gallery::set_status(cx, &app, format!("{name}: {target}")))
        };
        let mut items =
            vec![pick("Open", Some("Enter")), pick("Rename", Some("F2")), pick("Copy path", Some("Ctrl+Shift+C"))];
        let mut delete = pick("Delete", Some("Del"));
        delete.enabled = false;
        items.push(delete);
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| g.close_menu(cx));
        menu(cx, ids::menu(), "Context menu", &self.menu, anchor, Side::Below, items, dismiss)
    }

    fn suggestion_popup(&self, cx: &mut Cx) -> Option<Element> {
        if !cx.is_focused(ids::filter()) {
            return None;
        }
        let matches = Gallery::matching(cx, &self.filter);
        if matches.is_empty() {
            return None;
        }
        let t = cx.theme.clone();
        let anchor = cx.rect_of(ids::filter().with("caret")).or_else(|| cx.rect_of(ids::filter()))?;
        let h = matches.len().min(6) as f32 * t.row_height();
        let names = Rc::new(matches);
        let rows = names.clone();
        let suggestions = list(
            cx,
            ids::suggestions(),
            "Command suggestions",
            &self.suggestions,
            names.len(),
            t.row_height(),
            move |cx, i, _| RowContent {
                element: text(rows[i], cx.theme.ui_text(), cx.theme.text).px(12.0),
                label: rows[i].to_owned(),
            },
            None,
        );
        let filter = self.filter;
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| cx.update(&filter, |f, _| *f = InputState::new("")));
        Some(taco_ui::widgets::popup(
            cx,
            Id::new("suggestion-popup"),
            "Suggestions",
            anchor,
            Side::Below,
            f64::NEG_INFINITY,
            dismiss,
            div().col().w(300.0).h(h).child(suggestions.grow(1.0)),
        ))
    }

    fn handles(&self) -> Handles {
        Handles { app: self.app, tree: self.tree, tabs: self.tabs, editors: self.editors }
    }
}

/// The handles callbacks need, small enough to copy into every closure.
#[derive(Clone, Copy)]
struct Handles {
    app: Entity<AppState>,
    tree: Entity<TreeState>,
    tabs: Entity<TabsState>,
    editors: Entity<Editors>,
}

impl Handles {
    fn open_file(&self, cx: &mut Cx, path: &str) {
        let label = path.rsplit('/').next().unwrap_or(path).to_owned();
        cx.update(&self.app, |a, _| {
            if !a.open.iter().any(|t| t.id == path) {
                a.open.push(Tab::new(path, &label));
            }
            a.status = format!("Opened {path}");
        });
        cx.update(&self.tabs, |s, _| s.active = path.to_owned());
        let _ = (&self.tree, &self.editors);
    }

    fn close_tab(&self, cx: &mut Cx, path: &str) {
        let remaining = cx.update(&self.app, |a, _| {
            a.open.retain(|t| t.id != path);
            a.status = format!("Closed {path}");
            a.open.first().map(|t| t.id.clone())
        });
        let active = cx.read(&self.tabs, |s| s.active.clone());
        if active == path {
            cx.update(&self.tabs, |s, _| s.active = remaining.unwrap_or_default());
        }
    }

    fn close_menu(&self, cx: &mut Cx) {
        let restore = cx.update(&self.app, |a, _| {
            a.menu = None;
            a.restore_focus.take()
        });
        if let Some(id) = restore {
            cx.request_focus(id);
        }
    }

    fn toggle_high_contrast(&self, cx: &mut Cx) {
        let touch = cx.theme.touch;
        let theme = if cx.theme.high_contrast { Theme::dark() } else { Theme::high_contrast() }.with_touch(touch);
        cx.set_theme(theme.clone());
        let editors = self.editors;
        cx.update(&editors, |m, cx| {
            for e in m.map.values() {
                cx.update(e, |ed, _| ed.set_theme(&theme));
            }
        });
    }
}

fn focused_editor(app: &Entity<AppState>, editors: &Entity<Editors>, cx: &mut Cx) -> Option<Entity<RustacoEditor>> {
    let open: Vec<String> = cx.read(app, |a| a.open.iter().map(|t| t.id.clone()).collect());
    open.into_iter().find(|p| cx.is_focused(ids::editor(p))).map(|p| cx.update(editors, |m, cx| m.get(cx, &p)))
}
