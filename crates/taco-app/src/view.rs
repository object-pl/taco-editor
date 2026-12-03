//! The view: one function that builds the whole element tree from the application's state.
//!
//! The layout follows the shell of a browser code editor built on the Object design system:
//! a top bar with the product mark, menus, the open document and the one primary action; a
//! 44 px activity rail of icon buttons in its own card; cards for the side bar, the editor and
//! the bottom panel with 32 px headers in small mono capitals; a status bar at the bottom. The
//! cards sit on the canvas colour with 4 px gaps, borders are 1 px lines, corners are square
//! and nothing casts a shadow. The explorer is a tree with 22 px rows and a 2 px marker on the
//! selected row, tabs have a 2 px focus-coloured line on the active one.

use std::rc::Rc;

use taco_render::{Color, Rect};
use taco_ui::widgets::{
    ButtonKind, Direction, Fixed, InputHooks, MenuItem, RowContent, TreeCallbacks, button, editor_slot_with, input,
    list, menu, panel, popup, split, status_bar, tabs, tree,
};
use taco_ui::{Access, Button, Cx, Element, Id, PointerPhase, Role, Side, WindowRequest, canvas, div, text};

use crate::app::{App, BottomView, MenuKind, Msg, PaletteMode, SideView, display_keys, ids, send};
use crate::commands;
use crate::icons::{Icon, icon};
use crate::termview::terminal_view;

/// Gap between cards and the canvas padding.
const GAP: f32 = 4.0;
/// Width of the palette.
const PALETTE_WIDTH: f32 = 560.0;

fn command_item(queue: taco_ui::Entity<crate::app::Queue>, id: &'static str) -> MenuItem {
    let c = commands::find(id).expect("a command in the table");
    MenuItem::new(c.title, c.keys.map(display_keys).as_deref(), move |cx| send(cx, queue, Msg::Command(id)))
}

impl App {
    /// Builds the whole tree for one frame. Applies queued messages and the per-frame upkeep
    /// first; both change the context only when something happened.
    pub fn view(&mut self, cx: &mut Cx) -> Element {
        self.drain(cx);
        self.upkeep(cx);
        let t = cx.theme.clone();
        let q = self.queue;

        let top = self.top_bar(cx);
        let rail = self.rail(cx);
        let editor = self.editor_area(cx);
        let center = match self.bottom {
            Some(view) => {
                let bottom = self.bottom_panel(cx, view);
                split(cx, Id::new("bottom-split"), &self.bottom_split, Direction::Rows, Fixed::Second, editor, bottom)
            }
            None => editor,
        };
        let main = if self.side_open {
            let side = self.side_panel(cx);
            split(cx, Id::new("side-split"), &self.side_split, Direction::Columns, Fixed::First, side, center)
        } else {
            center
        };
        let body = div().row().gap(GAP).child(rail).child(main.grow(1.0)).grow(1.0);
        let status = self.status(cx);

        let chrome = cx.chrome();
        let access = Access::new(Role::Group).label("Taco");
        let mut root = if chrome.client_decorations {
            // The top bar is the title bar: flush with the top, inside a 1 px border that goes
            // away when the window is maximized.
            let content = div().col().gap(GAP).p(GAP).grow(1.0).child(body).child(status);
            let frame = div().id(Id::new("app")).key_context("App").col().bg(t.canvas).child(top).child(content);
            if chrome.maximized { frame } else { frame.p(1.0).border(t.line_strong) }
        } else {
            div()
                .id(Id::new("app"))
                .key_context("App")
                .col()
                .bg(t.canvas)
                .p(GAP)
                .gap(GAP)
                .child(top)
                .child(body)
                .child(status)
        }
        .access(access);
        for command in commands::COMMANDS {
            let id = command.id;
            root = root.on_action(command.action, move |cx| send(cx, q, Msg::Command(id)));
        }
        for card in self.editor_cards(cx) {
            root = root.child(card);
        }
        if let Some((kind, anchor)) = self.menu {
            root = root.child(self.menu_popup(cx, kind, anchor));
        }
        if self.palette.is_some() {
            root = root.child(self.palette_popup(cx));
        }
        if let Some(dialog) = self.dialog_popup(cx) {
            root = root.child(dialog);
        }
        root
    }

    // ---- top bar and rail ----

    fn top_bar(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let chrome = cx.chrome();
        let slot_name = self.active_slot().map(|s| s.name.clone()).unwrap_or_default();
        let document = match self.active_buffer_id(cx) {
            Some(id) => format!("{slot_name} / {id}"),
            None => slot_name,
        };
        let open = self.menu.map(|(kind, _)| kind);
        let mut menus = div().row().items_center().gap(2.0);
        for kind in MENUS {
            let id = ids::menu_button(kind.name());
            let mut entry = button(cx, id, kind.name(), ButtonKind::Ghost, move |cx| {
                let anchor = cx.rect_of(id).unwrap_or_default();
                send(cx, q, Msg::ShowMenu(kind, anchor));
            });
            // While a menu is open, the pointer over another title opens that menu.
            if open.is_some_and(|o| o != kind) {
                entry = entry.on_hover_enter(move |cx| {
                    let anchor = cx.rect_of(id).unwrap_or_default();
                    send(cx, q, Msg::ShowMenu(kind, anchor));
                });
            }
            menus = menus.child(entry);
        }
        let mark = match &self.logo {
            Some(image) => {
                let image = image.clone();
                canvas(move |rect, scene, _| scene.image(rect, &image))
                    .size(LOGO_SIZE.0, LOGO_SIZE.1)
                    .no_shrink()
                    .access(Access::new(Role::Image).label("Taco"))
            }
            None => text("TACO", t.label_text().weight(700), t.text),
        };
        let start = div()
            .row()
            .items_center()
            .gap(12.0)
            .child(drag_region("mark", mark))
            .child(menus)
            .child(drag_region("document", text(document, t.code_text().line_height(16.0), t.text_muted)));
        let save = button(cx, Id::new("top-save"), "Save", ButtonKind::Primary, move |cx| {
            send(cx, q, Msg::Command("file.save"));
        });
        let mut bar = div()
            .id(Id::new("top-bar"))
            .row()
            .items_center()
            .h(40.0)
            .pl(12.0)
            .pr(if chrome.client_decorations { 0.0 } else { 12.0 })
            .no_shrink()
            .bg(t.paper)
            .border(t.line)
            .child(start)
            .child(drag_region("space", div().grow(1.0).h_full()).grow(1.0).h(38.0))
            .child(save);
        if chrome.client_decorations {
            let (label, kind) =
                if chrome.maximized { ("Restore", Icon::Restore) } else { ("Maximize", Icon::Maximize) };
            bar = bar.child(div().w(8.0).no_shrink()).child(
                div()
                    .row()
                    .no_shrink()
                    .child(window_button(cx, "minimize", "Minimize", Icon::Minimize, false, WindowRequest::Minimize))
                    .child(window_button(cx, "maximize", label, kind, false, WindowRequest::ToggleMaximize))
                    .child(window_button(cx, "close", "Close", Icon::Close, true, WindowRequest::Close)),
            );
        }
        bar.access(Access::new(Role::Toolbar).label("Application bar"))
    }

    fn rail_button(
        &self,
        cx: &Cx,
        id: Id,
        label: &str,
        kind: Icon,
        active: bool,
        on_press: impl Fn(&mut Cx) + 'static,
    ) -> Element {
        let t = &cx.theme;
        let press: Rc<dyn Fn(&mut Cx)> = Rc::new(on_press);
        let click = press.clone();
        div()
            .id(id)
            .focusable()
            .key_context("Button")
            .row()
            .items_center()
            .justify_center()
            .size(32.0, 32.0)
            .no_shrink()
            .bg(if active { t.selection } else { Color::TRANSPARENT })
            .hover_bg(t.hover)
            .focus_ring(t.focus)
            .child(icon(kind, if active { t.cue } else { t.text_muted }))
            .on_click(move |cx, _| click(cx))
            .on_action("button::press", move |cx| press(cx))
            .access(Access::new(Role::Button).label(label).toggled(active))
    }

    fn rail(&self, cx: &Cx) -> Element {
        let t = &cx.theme;
        let q = self.queue;
        let explorer = self.side_open && self.side == SideView::Explorer;
        let search = self.side_open && self.side == SideView::Search;
        let terminal = self.bottom == Some(BottomView::Terminal);
        let problems = self.bottom == Some(BottomView::Problems);
        div()
            .id(Id::new("rail"))
            .col()
            .items_center()
            .w(44.0)
            .no_shrink()
            .p(5.0)
            .gap(4.0)
            .bg(t.paper)
            .border(t.line)
            .child(self.rail_button(cx, Id::new("rail-explorer"), "Explorer", Icon::Files, explorer, move |cx| {
                send(cx, q, Msg::Command("view.explorer"))
            }))
            .child(self.rail_button(cx, Id::new("rail-search"), "Search", Icon::Search, search, move |cx| {
                send(cx, q, Msg::Command("search.open"))
            }))
            .child(self.rail_button(cx, Id::new("rail-terminal"), "Terminal", Icon::Terminal, terminal, move |cx| {
                send(cx, q, Msg::Command("view.terminal"))
            }))
            .child(self.rail_button(cx, Id::new("rail-problems"), "Problems", Icon::Problems, problems, move |cx| {
                send(cx, q, Msg::Command("view.problems"))
            }))
            .access(Access::new(Role::Toolbar).label("Views").orientation(taco_ui::Orientation::Vertical))
    }

    // ---- side bar ----

    /// Escape inside a panel hands the focus back to the open file.
    fn leave_on_escape(&self, panel: Element) -> Element {
        let q = self.queue;
        panel.on_key(move |cx, key| {
            let plain = !key.mods.ctrl && !key.mods.alt && !key.mods.shift && !key.mods.meta;
            if key.key == "escape" && plain {
                send(cx, q, Msg::FocusEditor);
                return true;
            }
            false
        })
    }

    fn side_panel(&self, cx: &mut Cx) -> Element {
        let panel = match self.side {
            SideView::Explorer => self.explorer(cx),
            SideView::Search => self.search(cx),
        };
        self.leave_on_escape(panel)
    }

    fn explorer(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let name = self.active_slot().map(|s| s.name.clone()).unwrap_or_default();
        let Some(live) = self.live() else {
            return panel(cx, Id::new("explorer"), "Explorer", Vec::new(), div());
        };
        let header = vec![text(name, t.code_text().line_height(16.0), t.text_muted)];
        if live.scan.nodes.is_empty() {
            return panel(
                cx,
                Id::new("explorer"),
                "Explorer",
                header,
                div().col().p(12.0).child(text("This folder is empty.", t.ui_text(), t.text_muted)),
            );
        }
        let callbacks = TreeCallbacks {
            on_open: Some(Rc::new(move |cx, path| send(cx, q, Msg::Open(path.to_owned())))),
            on_menu: None,
        };
        let body = tree(cx, ids::tree(), "Project files", &live.tree, &live.scan.nodes, callbacks, t.row_height());
        panel(cx, Id::new("explorer"), "Explorer", header, div().col().pt(4.0).child(body.grow(1.0)))
    }

    fn search(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let Some(live) = self.live() else {
            return panel(cx, Id::new("search"), "Search", Vec::new(), div());
        };
        let list_state = live.search_list;
        let hooks = InputHooks {
            on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Search))),
            on_down: Some(Rc::new(move |cx| cx.request_focus(ids::search_list()))),
            ..InputHooks::default()
        };
        let field = input(cx, ids::search_input(), "Search in files", "Find in files", &live.search_input, hooks);
        let hits = live.results.hits.clone();
        let count = hits.len();
        let summary = if live.results.query.is_empty() {
            "Press Enter to search the workspace.".to_owned()
        } else {
            format!(
                "{count} results in {} files{}",
                live.results.files_searched,
                if live.results.truncated { ", stopped at the limit" } else { "" }
            )
        };
        let rows = Rc::new(hits);
        let row_source = rows.clone();
        let results = list(
            cx,
            ids::search_list(),
            "Search results",
            &list_state,
            count,
            t.row_height() * 2.0 - 4.0,
            move |cx, i, _| {
                let t = &cx.theme;
                let hit = &row_source[i];
                RowContent {
                    element: div()
                        .col()
                        .px(12.0)
                        .grow(1.0)
                        .justify_center()
                        .child(text(&hit.text, t.ui_text(), t.text))
                        .child(text(
                            format!("{}:{}", hit.path, hit.line + 1),
                            t.code_text().line_height(16.0),
                            t.text_muted,
                        )),
                    label: format!("{}, line {}: {}", hit.path, hit.line + 1, hit.text),
                }
            },
            Some(Rc::new(move |cx, i| send(cx, q, Msg::OpenHit(i)))),
        );
        let body = div()
            .col()
            .gap(8.0)
            .p(12.0)
            .child(field)
            .child(text(summary, t.ui_text(), t.text_muted).wrapped())
            .child(results.grow(1.0));
        panel(cx, Id::new("search"), "Search", Vec::new(), body)
    }

    // ---- editor area ----

    fn editor_area(&self, cx: &mut Cx) -> Element {
        if let Some(review) = self.review_area(cx) {
            return review;
        }
        if let Some(diff) = self.diff_area(cx) {
            return diff;
        }
        let t = cx.theme.clone();
        let q = self.queue;
        let items = self.tabs(cx);
        let (Some(live), Some(active)) = (self.live(), self.active_buffer_id(cx)) else {
            let hint = |keys: &str, what: &str| {
                div()
                    .row()
                    .gap(24.0)
                    .justify_between()
                    .w(320.0)
                    .child(text(what, t.ui_text(), t.text_muted))
                    .child(text(keys, t.code_text().line_height(16.0), t.text))
            };
            let body = div()
                .col()
                .items_center()
                .justify_center()
                .gap(8.0)
                .bg(t.paper)
                .child(text("TACO", t.label_text().weight(700), t.text_muted))
                .child(div().h(8.0))
                .child(hint("Ctrl+P", "Go to file"))
                .child(hint("Ctrl+Shift+P", "Show all commands"))
                .child(hint("Ctrl+Shift+F", "Find in files"))
                .child(hint("Ctrl+J", "Toggle terminal"));
            return panel(cx, Id::new("editor-panel"), "Editor", Vec::new(), body);
        };
        let editor = live.buffer(&active).map(|b| b.editor).expect("the active buffer exists");
        let hooks = self.editor_hooks(cx, &active);
        let slot = editor_slot_with(cx, ids::editor(&active), &editor, &hooks);
        let close = Rc::new(move |cx: &mut Cx, id: &str| send(cx, q, Msg::Close(id.to_owned())));
        let strip = tabs(cx, ids::tabs(), &live.tabs, &items, Some(close), slot);
        div().col().bg(t.paper).border(t.line).child(strip.grow(1.0)).clip()
    }

    // ---- bottom panel ----

    fn bottom_panel(&self, cx: &mut Cx, view: BottomView) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let problems = self.live().map_or(0, |l| l.problems.len());
        let switch = |cx: &Cx, id: &str, label: &str, to: BottomView| {
            button(cx, Id::new(id), label, ButtonKind::Ghost, move |cx| send(cx, q, Msg::ShowBottom(to)))
        };
        let mut actions = vec![
            switch(cx, "bottom-terminal", "Terminal", BottomView::Terminal),
            switch(cx, "bottom-problems", &format!("Problems {problems}"), BottomView::Problems),
        ];
        actions.push(switch(cx, "bottom-tasks", "Tasks", BottomView::Tasks));
        actions.push(switch(cx, "bottom-tests", &self.tests_title(), BottomView::Tests));
        if let Some(title) = self.references_title(cx) {
            actions.push(switch(cx, "bottom-references", &title, BottomView::References));
        }
        if let Some(title) = self.changes_title(cx) {
            actions.push(switch(cx, "bottom-changes", &title, BottomView::Changes));
        }
        actions.push(switch(cx, "bottom-agents", &self.agents_title(), BottomView::Agents));
        actions.push(button(cx, Id::new("bottom-close"), "Close", ButtonKind::Ghost, move |cx| {
            send(cx, q, Msg::HideBottom)
        }));
        let (title, body) = match view {
            BottomView::Terminal => {
                let body = match self.live().and_then(|l| l.terminal.as_ref()) {
                    Some(session) => terminal_view(cx, session, self.cell),
                    None => div().col().p(12.0).child(text(
                        "No terminal is running. Use Terminal: Restart terminal from the command palette.",
                        t.ui_text(),
                        t.text_muted,
                    )),
                };
                ("Terminal", body)
            }
            BottomView::Problems => ("Problems", self.problems_body(cx)),
            BottomView::References => ("References", self.references_body(cx)),
            BottomView::Changes => ("Changes", self.changes_body(cx)),
            BottomView::Tasks => ("Tasks", self.tasks_body(cx)),
            BottomView::Tests => ("Test explorer", self.tests_body(cx)),
            BottomView::Agents => ("Agents", self.agents_body(cx)),
        };
        let panel = panel(cx, Id::new("bottom-panel"), title, actions, body);
        // The terminal needs Escape for the programs in it; F6 leaves it.
        if view == BottomView::Terminal { panel } else { self.leave_on_escape(panel) }
    }

    fn problems_body(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let Some(live) = self.live() else { return div() };
        if live.problems.is_empty() {
            return div().col().p(12.0).child(text("No problems have been reported.", t.ui_text(), t.text_muted));
        }
        let rows = Rc::new(live.problems.clone());
        let source = rows.clone();
        list(
            cx,
            ids::problems(),
            "Problems",
            &live.problems_list,
            rows.len(),
            t.row_height(),
            move |cx, i, _| {
                let t = &cx.theme;
                let p = &source[i];
                let kind = if p.error { "error" } else { "warning" };
                RowContent {
                    element: div()
                        .row()
                        .items_center()
                        .gap(12.0)
                        .px(12.0)
                        .grow(1.0)
                        .child(
                            text(kind, t.code_text().line_height(16.0), if p.error { t.note } else { t.text_muted })
                                .w(56.0),
                        )
                        .child(text(&p.message, t.ui_text(), t.text).grow(1.0))
                        .child(text(
                            format!("{}:{}", p.path, p.line + 1),
                            t.code_text().line_height(16.0),
                            t.text_muted,
                        )),
                    label: format!("{kind}: {}, {} line {}", p.message, p.path, p.line + 1),
                }
            },
            Some(Rc::new(move |cx, i| send(cx, q, Msg::OpenProblem(i)))),
        )
        .grow(1.0)
    }

    // ---- status bar ----

    fn status(&self, cx: &mut Cx) -> Element {
        let slot = self.active_slot();
        let mut left = Vec::new();
        if let (Some(live), Some(active)) = (self.live(), self.active_buffer_id(cx)) {
            if let Some(b) = live.buffer(&active) {
                let s = cx.read(&b.editor, |e| e.accessibility());
                left.push(format!("Ln {}, Col {}", s.caret.line + 1, s.caret.column + 1));
                left.push(
                    b.language
                        .and_then(rustaco_syntax::info)
                        .map_or_else(|| "Plain text".to_owned(), |i| i.name.to_owned()),
                );
                left.push(format!("Spaces: {}", self.settings.tab_size));
            }
            let dirty = self.dirty_count(cx);
            if dirty > 0 {
                left.push(format!("{dirty} unsaved"));
            }
        }
        // What happens is announced; what is merely true is not (see `status_bar`).
        let mut messages = Vec::new();
        if let Some(line) = self.session_line() {
            messages.push(line);
        }
        if let Some(line) = self.agents_line() {
            messages.push(line);
        }
        if let Some(message) = slot.and_then(|s| s.status.last()) {
            messages.push(message.to_owned());
        }
        let mut right = Vec::new();
        if !self.settings_problems.is_empty() {
            right.push(format!("{} settings problems", self.settings_problems.len()));
        }
        if let Some(s) = slot {
            right.push(s.name.clone());
        }
        right.push(cx.theme.name.to_owned());
        status_bar(cx, Id::new("status"), &left, &messages, &right)
    }

    // ---- popups ----

    fn menu_popup(&self, cx: &mut Cx, kind: MenuKind, anchor: Rect) -> Element {
        let q = self.queue;
        let ids_of: &[&'static str] = match kind {
            MenuKind::File => &[
                "file.save",
                "file.save_all",
                "file.close",
                "diff.saved",
                "settings.open_project",
                "settings.open_machine",
                "settings.open_group",
            ],
            MenuKind::View => &[
                "view.explorer",
                "search.open",
                "view.terminal",
                "view.problems",
                "git.changes",
                "view.agents",
                "agents.review",
                "view.sidebar",
                "theme.toggle_contrast",
                "theme.toggle_motion",
            ],
            MenuKind::Go => &["file.open", "palette.open", "workspace.switch", "tab.next", "tab.previous"],
        };
        let items = ids_of.iter().map(|id| command_item(q, id)).collect();
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::CloseMenu));
        let neighbour = |step: usize| {
            let i = (MENUS.iter().position(|k| *k == kind).unwrap_or(0) + step) % MENUS.len();
            let (next, id) = (MENUS[i], ids::menu_button(MENUS[i].name()));
            move |cx: &mut Cx| {
                let anchor = cx.rect_of(id).unwrap_or_default();
                send(cx, q, Msg::ShowMenu(next, anchor));
            }
        };
        menu(cx, ids::menu(), kind.name(), &self.menu_state, anchor, Side::Below, items, dismiss)
            .on_action("menu::previous", neighbour(MENUS.len() - 1))
            .on_action("menu::next", neighbour(1))
    }

    fn palette_popup(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let mode = self.palette.unwrap_or(PaletteMode::Commands);
        let items = Rc::new(self.palette_items(cx));
        let n = items.len();
        let list_state = self.palette_list;
        let (title, placeholder) = match mode {
            PaletteMode::Commands => ("Command palette", "Type a command"),
            PaletteMode::Files => ("Go to file", "Type a file name"),
            PaletteMode::Workspaces => ("Switch workspace", "Type a workspace name"),
            PaletteMode::Themes => ("Choose theme", "Type a theme name"),
        };
        let hooks = InputHooks {
            on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::PaletteRun(None)))),
            on_change: Some(Rc::new(move |cx| cx.update(&list_state, |l, _| l.selected = Some(0)))),
            on_up: Some(Rc::new(move |cx| {
                cx.update(&list_state, |l, _| l.selected = Some(l.selected.unwrap_or(0).saturating_sub(1)))
            })),
            on_down: Some(Rc::new(move |cx| {
                cx.update(&list_state, |l, _| l.selected = Some((l.selected.unwrap_or(0) + 1).min(n.saturating_sub(1))))
            })),
            on_escape: Some(Rc::new(move |cx| send(cx, q, Msg::PaletteClose))),
        };
        let field = input(cx, ids::palette_input(), title, placeholder, &self.palette_input, hooks);
        let source = items.clone();
        let results = list(
            cx,
            ids::palette_list(),
            "Results",
            &self.palette_list,
            n,
            t.row_height(),
            move |cx, i, _| {
                let t = &cx.theme;
                let item = &source[i];
                let mut row = div().row().items_center().justify_between().gap(16.0).px(12.0).grow(1.0).child(text(
                    &item.label,
                    t.ui_text(),
                    t.text,
                ));
                if let Some(d) = &item.detail {
                    row = row.child(text(d, t.code_text().line_height(16.0), t.text_muted));
                }
                RowContent {
                    element: row,
                    label: format!(
                        "{}{}",
                        item.label,
                        item.detail.as_deref().map_or(String::new(), |d| format!(", {d}"))
                    ),
                }
            },
            Some(Rc::new(move |cx, i| send(cx, q, Msg::PaletteRun(Some(i))))),
        );
        let height = (n.clamp(1, 10) as f32) * t.row_height();
        let content = div()
            .col()
            .w(PALETTE_WIDTH)
            .child(div().p(8.0).child(field.grow(1.0)))
            .child(div().h(1.0).bg(t.line).no_shrink())
            .child(if n == 0 {
                div().h(height).px(12.0).items_center().child(text("No matches.", t.ui_text(), t.text_muted))
            } else {
                div().h(height).child(results.grow(1.0))
            });
        let root = cx.rect_of(Id::new("app")).unwrap_or(Rect::new(0.0, 0.0, 1280.0, 800.0));
        let anchor = Rect::new(root.x + (root.w - PALETTE_WIDTH) / 2.0, root.y + 44.0, PALETTE_WIDTH, 0.0);
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::PaletteClose));
        popup(cx, ids::palette(), title, anchor, Side::Below, f64::NEG_INFINITY, dismiss, content)
    }
}

/// The three menus of the top bar, left to right.
const MENUS: [MenuKind; 3] = [MenuKind::File, MenuKind::View, MenuKind::Go];
/// Size of the mark in the top bar, logical pixels (the image is 4:3).
const LOGO_SIZE: (f32, f32) = (32.0, 24.0);

/// A part of the top bar that moves the window when pressed and maximizes it on a double click,
/// in a window without a system title bar.
fn drag_region(name: &str, child: Element) -> Element {
    div().id(Id::new("top-drag").with(name)).row().items_center().child(child).on_pointer(|cx, p| {
        if p.phase == PointerPhase::Down && p.button == Button::Primary && cx.chrome().client_decorations {
            cx.request_window(if p.clicks == 2 { WindowRequest::ToggleMaximize } else { WindowRequest::Drag });
        }
    })
}

/// A square button of the window frame (minimize, maximize or restore, close).
fn window_button(cx: &Cx, name: &str, label: &str, kind: Icon, danger: bool, request: WindowRequest) -> Element {
    let t = &cx.theme;
    let hover = if danger { t.note.faded(0.45) } else { t.hover.over(t.paper) };
    div()
        .id(Id::new("window").with(name))
        .focusable()
        .key_context("Button")
        .row()
        .items_center()
        .justify_center()
        .size(46.0, 38.0)
        .no_shrink()
        .hover_bg(hover)
        .focus_ring(t.focus)
        .child(icon(kind, t.text))
        .on_click(move |cx, _| cx.request_window(request))
        .on_action("button::press", move |cx| cx.request_window(request))
        .access(Access::new(Role::Button).label(label))
}
