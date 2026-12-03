//! The view: one function that builds the whole element tree from the application's state.
//!
//! The layout is the shell of Phenome Volumetric (`@object/kit-editor`), in Rust: a grid of
//! 4 px, 4 px of padding around the window and 4 px between all cards. A 40 px top bar with the
//! wordmark, the menus, the open document and the status line; a 44 px rail of 32 px icon
//! buttons in its own card; cards for the side bar, the editor and the bottom panel with 32 px
//! headers (icon, title in mono capitals, options, actions). Every card has a 1 px frame in the
//! line colour, square corners and no shadow, and sits on the page colour. There is no status
//! bar: the caret position and the like are in the header of the editor, what happens is in the
//! top bar. A splitter is the 4 px gap between two cards. Text is 12 px on 16 px lines, rows 24
//! px, controls 24 px, icons 16 px. The focus is a 1 px outline in the ink on the focused
//! element and never on a whole panel.

use std::rc::Rc;

use taco_render::{Color, Family, Rect, TextStyle};
use taco_ui::widgets::{
    ButtonKind, Direction, Fixed, GAP, InputHooks, InputLook, MenuEdges, MenuItem, PanelHeader, RowContent,
    TreeCallbacks, button, editor_slot_with, icon_button, input, input_with, list, menu_with, panel_with, popup,
    segment, split, status_region, tabs_with, tree,
};
use taco_ui::{Access, Button, Cx, Element, Id, PointerPhase, Role, Side, WindowRequest, div, text};

use crate::app::{App, BottomView, MenuKind, Msg, PaletteMode, display_keys, ids, send};
use crate::caption::caption_glyph;
use crate::commands;
use crate::icons::{Icon, SIZE_SMALL, icon, icon_sized};
use crate::termview::terminal_view;

/// How much of its strength the find-in-files field has at rest.
const SEARCH_REST_STRENGTH: f32 = 0.6;

/// Width of the palette.
const PALETTE_WIDTH: f32 = 560.0;

/// A menu item for a command: its action name without the category, which the menu or the
/// submenu it is in already says. The palette shows the whole title.
fn command_item(queue: taco_ui::Entity<crate::app::Queue>, id: &'static str) -> MenuItem {
    let c = commands::find(id).expect("a command in the table");
    MenuItem::new(commands::action_name(c.title), c.keys.map(display_keys).as_deref(), move |cx| {
        send(cx, queue, Msg::Command(id))
    })
}

/// The items of a menu from command ids. A command of the menus own category (`home`) is an item; a
/// command of another category goes into a submenu named after that category, made when the
/// first of its commands comes; a command without a category is an item.
fn menu_items(queue: taco_ui::Entity<crate::app::Queue>, home: Option<&str>, ids: &[&'static str]) -> Vec<MenuItem> {
    let mut items: Vec<MenuItem> = Vec::new();
    for id in ids {
        let item = command_item(queue, id);
        let title = commands::find(id).expect("a command in the table").title;
        match commands::category(title).filter(|c| Some(*c) != home) {
            Some(category) => match items.iter_mut().find(|i| i.label == category && !i.submenu.is_empty()) {
                Some(group) => group.submenu.push(item),
                None => items.push(MenuItem::submenu(category, vec![item])),
            },
            None => items.push(item),
        }
    }
    items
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

        let chrome = cx.chrome();
        let access = Access::new(Role::Group).label("Taco");
        // 4 px of padding around the cards and 4 px between them. The top bar is the title bar of
        // a window without a system frame. Windows draws the 1 px border of such a window itself;
        // elsewhere a 1 px line lies in the outer px of the padding, and goes away when maximized.
        let content = div().col().gap(GAP).p(GAP).grow(1.0).child(top).child(body);
        let frame = div().id(Id::new("app")).key_context("App").col().bg(t.canvas).child(content);
        let own_border = cfg!(not(windows)) && chrome.client_decorations && !chrome.maximized;
        let mut root = if own_border { frame.border(t.line_strong) } else { frame }.access(access);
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
        // The wordmark: Major Mono Display, 14 px on 16 px lines, in the ink.
        let mark = text(
            "taco",
            TextStyle { family: Family::Named(taco_ui::fonts::MARK_FAMILY.into()), ..TextStyle::sans(14.0) }
                .line_height(16.0),
            t.text,
        )
        .access(Access::new(Role::Label).label("Taco"));
        let start = div()
            .row()
            .items_center()
            .gap(12.0)
            .child(drag_region("mark", mark))
            .child(menus)
            .child(drag_region("document", text(document, t.code_text().line_height(16.0), t.text_muted)));
        // What happens (a task finished, a session changed state, an agent asks) and the other
        // status of the application is the line at the right end of the bar.
        let status = self.status_line(cx);
        let mut bar = div()
            .id(Id::new("top-bar"))
            .row()
            .items_center()
            .gap(12.0)
            .h(40.0)
            .p(1.0)
            .pl(12.0)
            .pr(if chrome.client_decorations { 1.0 } else { 8.0 })
            .no_shrink()
            .bg(t.paper)
            .border(t.line)
            .child(start)
            .child(drag_region("space", div().grow(1.0).h_full()).grow(1.0).h(38.0))
            .child(status);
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
        icon_button(cx, id, label, 32.0, Some(active), icon(kind, if active { t.cue } else { t.text }), on_press)
    }

    fn rail(&self, cx: &Cx) -> Element {
        let t = &cx.theme;
        let q = self.queue;
        let explorer = self.side_open;
        let terminal = self.bottom == Some(BottomView::Terminal);
        let problems = self.bottom == Some(BottomView::Problems);
        div()
            .id(Id::new("rail"))
            .col()
            .items_center()
            .w(44.0)
            .no_shrink()
            .p(5.0)
            .gap(GAP)
            .bg(t.paper)
            .border(t.line)
            .child(self.rail_button(cx, Id::new("rail-explorer"), "Explorer", Icon::Files, explorer, move |cx| {
                send(cx, q, Msg::Command("view.explorer"))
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
        let q = self.queue;
        // Escape ends a search that is on; with none, it hands the focus back to the open file.
        self.explorer(cx).on_key(move |cx, key| {
            let plain = !key.mods.ctrl && !key.mods.alt && !key.mods.shift && !key.mods.meta;
            if key.key == "escape" && plain {
                send(cx, q, Msg::SearchEscape);
                return true;
            }
            false
        })
    }

    /// The explorer: the file tree, or the results of a search in its place while one is on, and
    /// the find-in-files field at the bottom.
    fn explorer(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let name = self.active_slot().map(|s| s.name.clone()).unwrap_or_default();
        let Some(live) = self.live() else {
            let header = PanelHeader::new("Explorer").icon(icon_sized(Icon::Files, t.text, SIZE_SMALL)).counter(name);
            return panel_with(cx, Id::new("explorer"), header, div());
        };
        let searching = self.search_active();
        let counter = if searching { format!("{} results", live.results.hits.len()) } else { name };
        let header = PanelHeader::new("Explorer").icon(icon_sized(Icon::Files, t.text, SIZE_SMALL)).counter(counter);
        let body = if searching {
            self.search_results(cx)
        } else if live.scan.nodes.is_empty() {
            div().col().p(12.0).child(text("This folder is empty.", t.ui_text(), t.text_muted))
        } else {
            let callbacks = TreeCallbacks {
                on_open: Some(Rc::new(move |cx, path| send(cx, q, Msg::Open(path.to_owned())))),
                on_menu: None,
            };
            let tree = tree(cx, ids::tree(), "Project files", &live.tree, &live.scan.nodes, callbacks, t.row_height());
            div().col().pt(4.0).child(tree.grow(1.0))
        };
        let field = self.search_field(cx, searching);
        panel_with(cx, Id::new("explorer"), header, div().col().child(body.grow(1.0)).child(field))
    }

    /// The find-in-files field at the bottom of the explorer: a 1 px frame, the magnifier, the hint
    /// with the shortcut in mono. At rest it is dimmed; the pointer over it, the focus in it, text
    /// in it and a touch screen (no pointer to show it) make it full.
    fn search_field(&self, cx: &mut Cx, searching: bool) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let live = self.live().expect("the explorer has a workspace");
        let hover = cx.read(&self.search_hover, |h| *h);
        let typed = cx.read(&live.search_input, |i| !i.text.is_empty());
        let full = t.touch || hover || typed || cx.focus_within(ids::search_input());
        let strength = if full { 1.0 } else { SEARCH_REST_STRENGTH };
        let keys = commands::find("search.open").and_then(|c| c.keys).map(display_keys).unwrap_or_default();
        let hooks = InputHooks {
            on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Search))),
            on_change: Some(Rc::new(move |cx| send(cx, q, Msg::SearchChanged))),
            on_down: Some(Rc::new(move |cx| {
                cx.request_focus(if searching { ids::search_list() } else { ids::tree() })
            })),
            on_escape: Some(Rc::new(move |cx| send(cx, q, Msg::SearchEscape))),
            ..InputHooks::default()
        };
        let look = InputLook {
            icon: Some(icon_sized(Icon::Search, t.text.faded(strength), SIZE_SMALL)),
            mono_placeholder: true,
            strength,
        };
        let field = input_with(
            cx,
            ids::search_input(),
            "Search in files",
            &format!("Find in files...  {keys}"),
            &live.search_input,
            hooks,
            look,
        );
        let (enter, leave) = (self.search_hover, self.search_hover);
        div()
            .id(Id::new("search-bar"))
            .col()
            .p(8.0)
            .no_shrink()
            .child(field)
            .on_hover_enter(move |cx| cx.update(&enter, |h, _| *h = true))
            .on_hover_leave(move |cx| cx.update(&leave, |h, _| *h = false))
    }

    /// What replaces the tree while a search is on: a line with the count, then one row per hit.
    fn search_results(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let live = self.live().expect("a search has a workspace");
        let hits = live.results.hits.clone();
        let count = hits.len();
        let summary = format!(
            "{count} results in {} files{}",
            live.results.files_searched,
            if live.results.truncated { ", stopped at the limit" } else { "" }
        );
        let rows = Rc::new(hits);
        let row_source = rows.clone();
        let results = list(
            cx,
            ids::search_list(),
            "Search results",
            &live.search_list,
            count,
            t.row_height() * 2.0 - 4.0,
            move |cx, i, _| {
                let t = &cx.theme;
                let hit = &row_source[i];
                RowContent {
                    element: div()
                        .col()
                        .px(8.0)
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
        div()
            .col()
            .child(div().p(12.0).no_shrink().child(text(summary, t.ui_text(), t.text_muted).wrapped()))
            .child(results.grow(1.0))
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
            return panel_with(
                cx,
                Id::new("editor-panel"),
                PanelHeader::new("Editor").icon(icon_sized(Icon::Files, t.text, SIZE_SMALL)),
                body,
            );
        };
        let editor = live.buffer(&active).map(|b| b.editor).expect("the active buffer exists");
        let hooks = self.editor_hooks(cx, &active);
        let slot = editor_slot_with(cx, ids::editor(&active), &editor, &hooks);
        let close = Rc::new(move |cx: &mut Cx, id: &str| send(cx, q, Msg::Close(id.to_owned())));
        let status = text(self.editor_status(cx, &active).join("   "), t.small_mono(), t.text_muted);
        let strip = tabs_with(cx, ids::tabs(), &live.tabs, &items, Some(close), Some(status), slot);
        div().id(Id::new("editor-panel")).col().p(1.0).bg(t.paper).border(t.line).child(strip.grow(1.0)).clip()
    }

    // ---- bottom panel ----

    fn bottom_panel(&self, cx: &mut Cx, view: BottomView) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let problems = self.live().map_or(0, |l| l.problems.len());
        // The views of the panel are a segmented control in the header: unframed, the open one
        // with the selected fill, a line in the cue colour and a semibold label.
        let switch = |cx: &Cx, id: &str, label: &str, to: BottomView| {
            segment(cx, Id::new(id), label, view == to, move |cx| send(cx, q, Msg::ShowBottom(to)))
        };
        let mut options = vec![
            switch(cx, "bottom-terminal", "Terminal", BottomView::Terminal),
            switch(cx, "bottom-problems", &format!("Problems {problems}"), BottomView::Problems),
        ];
        options.push(switch(cx, "bottom-tasks", "Tasks", BottomView::Tasks));
        options.push(switch(cx, "bottom-tests", &self.tests_title(), BottomView::Tests));
        if let Some(title) = self.references_title(cx) {
            options.push(switch(cx, "bottom-references", &title, BottomView::References));
        }
        if let Some(title) = self.changes_title(cx) {
            options.push(switch(cx, "bottom-changes", &title, BottomView::Changes));
        }
        options.push(switch(cx, "bottom-agents", &self.agents_title(), BottomView::Agents));
        let close =
            icon_button(cx, Id::new("bottom-close"), "Close", 24.0, None, icon(Icon::Close, t.text), move |cx| {
                send(cx, q, Msg::HideBottom)
            });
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
        let glyph = match view {
            BottomView::Terminal => Icon::Terminal,
            BottomView::Problems => Icon::Problems,
            BottomView::References => Icon::References,
            BottomView::Changes => Icon::Changes,
            BottomView::Tasks => Icon::Tasks,
            BottomView::Tests => Icon::Tests,
            BottomView::Agents => Icon::Agents,
        };
        let header =
            PanelHeader::new(title).icon(icon_sized(glyph, t.text, SIZE_SMALL)).options(options).actions(vec![close]);
        let panel = panel_with(cx, Id::new("bottom-panel"), header, body);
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
                        .px(8.0)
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

    // ---- status ----

    /// What the header of the editor shows: the caret position, the language, the indent and the
    /// count of unsaved files. It is what the status bar used to hold, next to the text it is about.
    fn editor_status(&self, cx: &Cx, active: &str) -> Vec<String> {
        let mut items = Vec::new();
        if let Some(b) = self.live().and_then(|l| l.buffer(active)) {
            let s = cx.read(&b.editor, |e| e.accessibility());
            items.push(format!("Ln {}, Col {}", s.caret.line + 1, s.caret.column + 1));
            items.push(
                b.language
                    .and_then(rustaco_syntax::info)
                    .map_or_else(|| "Plain text".to_owned(), |i| i.name.to_owned()),
            );
            items.push(format!("Spaces: {}", self.settings.tab_size));
        }
        let dirty = self.dirty_count(cx);
        if dirty > 0 {
            items.push(format!("{dirty} unsaved"));
        }
        items
    }

    /// The status line at the right end of the top bar: what happens is announced; what is merely
    /// true is not (see `status_region`).
    fn status_line(&self, cx: &mut Cx) -> Element {
        let slot = self.active_slot();
        let mut left = Vec::new();
        if let Some(active) = self.active_buffer_id(cx) {
            left = self.editor_status(cx, &active);
        }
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
            // A warning is the note colour with a word, never colour alone.
            messages.push(format!("{} settings problems", self.settings_problems.len()));
        }
        if let Some(s) = slot {
            right.push(s.name.clone());
        }
        right.push(cx.theme.name.to_owned());
        status_region(cx, Id::new("status"), &left, &messages, &right)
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
                "view.sidebar",
                "view.terminal",
                "view.problems",
                "view.tasks",
                "view.tests",
                "view.agents",
                "search.open",
                "git.changes",
                "agents.review",
                "theme.choose",
                "theme.toggle_contrast",
                "theme.toggle_motion",
            ],
            MenuKind::Go => &["file.open", "palette.open", "workspace.switch", "tab.next", "tab.previous"],
        };
        let home = match kind {
            MenuKind::File => Some("File"),
            MenuKind::View => Some("View"),
            MenuKind::Go => None,
        };
        let items = menu_items(q, home, ids_of);
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::CloseMenu));
        let neighbour = |step: usize| {
            let i = (MENUS.iter().position(|k| *k == kind).unwrap_or(0) + step) % MENUS.len();
            let (next, id) = (MENUS[i], ids::menu_button(MENUS[i].name()));
            move |cx: &mut Cx| {
                let anchor = cx.rect_of(id).unwrap_or_default();
                send(cx, q, Msg::ShowMenu(next, anchor));
            }
        };
        let edges =
            MenuEdges { previous: Some(Rc::new(neighbour(MENUS.len() - 1))), next: Some(Rc::new(neighbour(1))) };
        menu_with(cx, ids::menu(), kind.name(), &self.menu_state, anchor, Side::Below, items, dismiss, edges)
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
                let mut row = div().row().items_center().justify_between().gap(16.0).px(8.0).grow(1.0).child(text(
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
    // Windows 11 colours the close button red under the pointer; a light theme gets a pale red so
    // that the ink stays readable. The glyph is the cross, so the meaning is not the colour.
    let hover = match (danger, t.dark) {
        (true, true) => Color::hex(0xc42b1c),
        (true, false) => Color::hex(0xf0b4ae),
        (false, _) => t.hover,
    };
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
        .child(caption_glyph(kind, t.text))
        .on_click(move |cx, _| cx.request_window(request))
        .on_action("button::press", move |cx| cx.request_window(request))
        .access(Access::new(Role::Button).label(label))
}
