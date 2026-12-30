//! The view: one function that builds the whole element tree from the application's state.
//!
//! The layout is the shell of Phenome Volumetric (`@object/kit-editor`), in Rust: a grid of
//! 4 px, 4 px of padding around the window and 4 px between all cards. A 40 px top bar with the
//! Taco mark, the menus and the status line; a 42 px rail of 32 px icon
//! buttons in its own card; cards for the side bar, the editor and the bottom panel with 32 px
//! headers (icon, title in mono capitals, options, actions). Every card has a 1 px frame in the
//! line colour, square corners and no shadow, and sits on the page colour. There is no status
//! bar: the caret position and the like are in the header of the editor, what happens is in the
//! top bar. A splitter is the 4 px gap between two cards. Text is 12 px on 16 px lines, rows 24
//! px, controls 24 px, icons 16 px and 20 px in the rail. The focus is a 1 px outline in the ink on
//! the focused element and never on a whole panel.

use std::rc::Rc;

use taco_render::{Color, Rect};
use taco_ui::tokens::layout;
use taco_ui::widgets::{
    BarMenu, ButtonKind, DockPanel, GAP, InputHooks, InputLook, MenuEdges, MenuItem, PanelHeader, RowContent, TabsLook,
    TreeCallbacks, button, dock_rounded, editor_slot_with, icon_button, input_with, list, list_dialog, menu_bar,
    menu_with, status_region, tree,
};
use taco_ui::{Access, Button, Cx, Element, Id, PointerPhase, Role, Side, WindowRequest, canvas, div, text};

use crate::app::{App, MenuKind, Msg, PaletteMode, display_keys, ids, send};
use crate::caption::caption_glyph;
use crate::commands;
use crate::editors::pane_title;
use crate::icons::{ExtraIcon, Icon, SIZE_SMALL, extra_icon_sized, icon_sized};
use crate::panels::{Panel, editor_number};
use crate::settings::{AgentOpenPages, AgentUiControl};
use crate::termview::terminal_view;

/// How much of its strength the find-in-files field has at rest.
const SEARCH_REST_STRENGTH: f32 = 0.5;

/// Maximum width of the palette; clamped to the viewport on narrow phone screens.
const PALETTE_WIDTH: f32 = 480.0;

/// Width of a centered modal dialog, clamped so it stays inside narrow phone viewports.
pub(crate) fn modal_width(cx: &Cx, max_w: f32) -> f32 {
    cx.rect_of(Id::new("app")).map_or(max_w, |r| (r.w - 24.0).max(260.0).min(max_w))
}

/// The room inside the frame of the top bar (40 px with a 1 px line round it). The menu titles and the
/// drag region are as tall as this, so that no outline of a title lies on the frame.
pub(crate) const TOP_BAR_INNER: f32 = 38.0;

/// A menu item for a command: its action name without the category, which the menu or the
/// submenu it is in already says. The palette shows the whole title.
pub(crate) fn command_item(queue: taco_ui::Entity<crate::app::Queue>, id: &'static str) -> MenuItem {
    let c = commands::find(id).expect("a command in the table");
    MenuItem::new(commands::action_name(c.title), c.keys.map(display_keys).as_deref(), move |cx| {
        send(cx, queue, Msg::Command(id))
    })
}

/// The items of a menu from command ids. A command of the menus own category (`home`) is an item; a
/// command of another category goes into a submenu named after that category, made when the
/// first of its commands comes; a command without a category is an item.
pub(crate) fn grouped_items(
    queue: taco_ui::Entity<crate::app::Queue>,
    home: Option<&str>,
    ids: &[&'static str],
) -> Vec<MenuItem> {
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
        // The panel that has the focus is the active editor before the queued commands run.
        self.adopt_focus(cx);
        self.tasks.take_run_selection(cx);
        self.drain(cx);
        self.tasks.place_run_selection(cx);
        let was_phone = self.phone.on;
        let on_phone = self.update_phone_mode(cx);
        self.sync_panes(cx);
        if was_phone && !on_phone && self.panel_open(cx, crate::panels::Panel::Tests) {
            self.prepare_panel(cx, crate::panels::Panel::Tests);
        }
        self.upkeep(cx);
        let t = cx.theme.clone();
        let q = self.queue;

        // A narrow window is the phone layout: one panel, a burger and a panel button (`phone`).
        let (top, body) = if on_phone {
            (self.phone_top_bar(cx), self.phone_body(cx).grow(1.0))
        } else {
            let top = self.top_bar(cx);
            let rail = self.rail(cx);
            let panels = self.dock_panels(cx);
            // On a window the system rounds, the outermost corners of the cards follow it (docs/look.md).
            let work = dock_rounded(cx, App::dock_id(), &self.dock, panels, cx.chrome().outer_radius());
            (top, div().row().gap(GAP).child(rail).child(work.grow(1.0)).grow(1.0))
        };

        let chrome = cx.chrome();
        let access = Access::new(Role::Group).label("Taco");
        // 4 px of padding around the cards and 4 px between them. The top bar is the title bar of
        // a window without a system frame. Windows draws the 1 px border of such a window itself;
        // elsewhere a 1 px line lies in the outer px of the padding, and goes away when maximized.
        let mut content = div().col().gap(GAP).p(GAP).grow(1.0).child(top);
        if let Some(notice) = self.update_notice(cx) {
            content = content.child(notice);
        }
        let content = content.child(body);
        let frame = div().id(Id::new("app")).key_context("App").col().bg(t.canvas).child(content);
        let own_border = cfg!(not(windows)) && chrome.client_decorations && !chrome.maximized;
        let mut root = if own_border { frame.border(t.line_strong) } else { frame }.access(access);
        root = root.on_key(self.chord_handler());
        root = root.on_action("editor::rename", move |cx| send(cx, q, Msg::Ext(crate::features::ExtMsg::RenameHere)));
        for command in commands::COMMANDS {
            let id = command.id;
            root = root.on_action(command.action, move |cx| send(cx, q, Msg::Command(id)));
        }
        // Escape ends a drag of a panel and restores a maximized one, unless something nearer took the key.
        let dock_state = self.dock;
        let tasks_open = self.panel_open(cx, Panel::Tasks);
        root = root.on_key(move |cx, key| {
            if tasks_open && key.key == "tab" && !key.mods.ctrl && !key.mods.alt && !key.mods.meta {
                cx.request_frame_at(cx.now());
            }
            let plain = !key.mods.ctrl && !key.mods.alt && !key.mods.shift && !key.mods.meta;
            key.key == "escape" && plain && cx.update(&dock_state, |d, _| d.escape())
        });
        for card in self.editor_cards(cx) {
            root = root.child(card);
        }
        for overlay in self.present_overlay(cx) {
            root = root.child(overlay);
        }
        if let Some(tip) = self.tab_tooltip_overlay(cx) {
            root = root.child(tip);
        }
        if let Some((kind, anchor)) = self.menu {
            root = root.child(self.menu_popup(cx, kind, anchor));
        }
        if let Some(menu) = self.explorer_menu_popup(cx) {
            root = root.child(menu);
        }
        if let Some(menu) = self.tab_menu_popup(cx) {
            root = root.child(menu);
        }
        if let Some(picker) = self.agents_picker_popup(cx) {
            root = root.child(picker);
        }
        if self.palette.is_some() {
            root = root.child(self.palette_popup(cx));
        }
        if let Some(dialog) = self.dialog_popup(cx) {
            root = root.child(dialog);
        } else if let Some(dialog) = self.file_dialog_popup(cx) {
            root = root.child(dialog);
        } else if let Some(dialog) = self.rename_dialog_popup(cx) {
            root = root.child(dialog);
        } else if let Some(dialog) = self.agents_delete_dialog_popup(cx) {
            root = root.child(dialog);
        } else if let Some(dialog) = self.agents_publish_dialog_popup(cx) {
            root = root.child(dialog);
        } else if let Some(dialog) = self.close_confirm_dialog_popup(cx) {
            root = root.child(dialog);
        } else if let Some(dialog) = self.update_dialog_popup(cx) {
            root = root.child(dialog);
        }
        root
    }

    // ---- top bar and rail ----

    fn top_bar(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let chrome = cx.chrome();
        // The kit's menu bar opens, switches (mouse, finger, tap) and closes the menus. Its titles are
        // as tall as the room inside the frame of the bar (`App::menu_bar`), so that on a touch screen
        // a 40 px title does not put its focus outline under the frame lines.
        let bar_menus =
            MENUS.map(|kind| BarMenu::new(kind.name(), self.menu_items(cx, kind, menu_command_ids(kind)))).to_vec();
        let menus = menu_bar(cx, ids::menu_bar(), "Menu bar", self.menu_bar, bar_menus);
        // The Taco mark in the corner, centred over the rail below it.
        let mark = match crate::logo::corner_mark() {
            Some(image) => canvas(move |rect: Rect, scene, _| scene.image(rect, &image)),
            None => div(),
        }
        .w(crate::logo::MARK_W)
        .h(crate::logo::MARK_H)
        .no_shrink()
        .access(Access::new(Role::Image).label("Taco"));
        let start = div().row().items_center().gap(12.0).child(drag_region("mark", mark)).child(menus);
        // What happens (a task finished, a session changed state, an agent asks) and the other
        // status of the application is the line at the right end of the bar, next to quick pills
        // for pending agent approvals and the device group.
        let status = self.status_line(cx);
        let badges = self.top_badges(cx);
        let mut bar = div()
            .id(Id::new("top-bar"))
            .row()
            .items_center()
            .gap(8.0)
            .h(TOP_BAR_INNER + 2.0)
            .p(1.0)
            .pl((layout::RAIL_WIDTH - crate::logo::MARK_W) / 2.0)
            .pr(if chrome.client_decorations { 1.0 } else { 8.0 })
            .no_shrink()
            .bg(t.paper)
            .border(t.line)
            .rounded([chrome.outer_radius(), chrome.outer_radius(), 0.0, 0.0], t.canvas)
            .child(start)
            .child(drag_region("space", div().grow(1.0).h_full()).grow(1.0).h(TOP_BAR_INNER))
            .child(status)
            .child(badges);
        if chrome.client_decorations {
            let (label, kind) =
                if chrome.maximized { ("Restore", Icon::Restore) } else { ("Maximize", Icon::Maximize) };
            bar = bar.child(div().w(4.0).no_shrink()).child(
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

    fn top_badges(&self, cx: &Cx) -> Element {
        let t = &cx.theme;
        let q = self.queue;
        let mut row = div().row().items_center().gap(6.0).no_shrink();
        let waiting = self.pending_approvals_count();
        if waiting > 0 {
            let word = if waiting == 1 { "approval" } else { "approvals" };
            let badge = div()
                .id(Id::new("top-approvals"))
                .focusable()
                .key_context("Button")
                .row()
                .items_center()
                .gap(4.0)
                .h(24.0)
                .px(6.0)
                .no_shrink()
                .bg(t.accent)
                .hover_bg(t.accent_hover)
                .active_bg(t.accent_active)
                .focus_ring(t.focus)
                .focus_outside()
                .child(icon_sized(Icon::Agents, t.on_accent, SIZE_SMALL))
                .child(text(format!("{waiting} {word}"), t.small_mono(), t.on_accent))
                .on_click(move |cx, _| send(cx, q, Msg::Agents(crate::agents_panel::AgentsMsg::OpenPending)))
                .on_action("button::press", move |cx| {
                    send(cx, q, Msg::Agents(crate::agents_panel::AgentsMsg::OpenPending))
                })
                .access(Access::new(Role::Button).label(format!("{waiting} pending agent {word}")));
            row = row.child(badge);
        }
        if let Some((online, total)) = self.group_counts() {
            let badge = div()
                .id(Id::new("top-group"))
                .focusable()
                .key_context("Button")
                .row()
                .items_center()
                .gap(4.0)
                .h(24.0)
                .px(6.0)
                .no_shrink()
                .bg(t.control)
                .hover_bg(t.hover)
                .active_bg(t.control_active())
                .focus_ring(t.focus)
                .focus_outside()
                .child(icon_sized(Icon::Group, t.text_muted, SIZE_SMALL))
                .child(text(format!("{online}/{total}"), t.small_mono(), t.text))
                .on_click(move |cx, _| send(cx, q, Msg::ShowPanel(Panel::Group)))
                .on_action("button::press", move |cx| send(cx, q, Msg::ShowPanel(Panel::Group)))
                .access(Access::new(Role::Button).label(format!("Devices: {online} of {total} online")));
            row = row.child(badge);
        }
        row
    }

    /// The rail: one button for every panel, grouped into workspace, tools and agents, with Group
    /// apart at the bottom; on while the panel is shown, a press shows or hides it.
    fn rail(&self, cx: &Cx) -> Element {
        let t = &cx.theme;
        let q = self.queue;
        let divider = || div().w(20.0).h(1.0).bg(t.line).no_shrink();
        let make_btn = |p: Panel| {
            // The Editor button stands for every editor panel: on while any is shown.
            let open = if p == Panel::Editor { self.editors_open(cx) } else { self.panel_open(cx, p) };
            let label = self.panel_label(p);
            let badge = match p {
                Panel::Changes => Some((self.changes_count(cx), false)),
                Panel::Problems => Some((self.live().map_or(0, |l| l.problems.len()), false)),
                Panel::Tests => Some((self.tasks.model.counts().failed, false)),
                Panel::Agents => Some((self.pending_approvals_count(), true)),
                _ => None,
            };
            rail_button(
                cx,
                Id::new("rail").with(p.id()),
                &label,
                p.icon_element(t.toggle_icon(open), layout::RAIL_ICON),
                open,
                badge,
                move |cx| send(cx, q, Msg::TogglePanel(p)),
            )
        };
        let mut rail = div()
            .id(Id::new("rail"))
            .col()
            .items_center()
            .w(layout::RAIL_WIDTH)
            .no_shrink()
            .p((layout::RAIL_WIDTH - layout::RAIL_BUTTON) / 2.0)
            .gap(layout::RAIL_GAP)
            .bg(t.paper)
            .border(t.line)
            .rounded([0.0, 0.0, 0.0, cx.chrome().outer_radius()], t.canvas);
        for p in [Panel::Explorer, Panel::Editor, Panel::Changes] {
            rail = rail.child(make_btn(p));
        }
        rail = rail.child(divider());
        for p in [Panel::Terminal, Panel::Problems, Panel::Tasks, Panel::Tests, Panel::References] {
            rail = rail.child(make_btn(p));
        }
        rail = rail.child(divider());
        rail = rail.child(make_btn(Panel::AgentSessions));
        rail = rail.child(make_btn(Panel::Agents));
        rail = rail.child(make_btn(Panel::Web));
        rail = rail.child(div().grow(1.0));
        rail = rail.child(divider());
        rail = rail.child(make_btn(Panel::Group));
        rail.access(Access::new(Role::Toolbar).label("Views").orientation(taco_ui::Orientation::Vertical))
    }

    /// The label of a panel's button in the rail and of its item in the list of the phone layout. A
    /// panel that has something to say says it in the label, shown or not.
    pub(crate) fn panel_label(&self, p: Panel) -> String {
        let note = match p {
            Panel::Tests => self.tests_counter(),
            Panel::Agents => self.agents_counter(),
            Panel::Group => self.group_counter(),
            _ => None,
        };
        match note {
            Some(note) => format!("{}, {note}", p.title()),
            None => p.title().to_owned(),
        }
    }

    // ---- side bar ----

    /// Escape inside a panel sends `msg`: the focus goes back to the open file (the explorer ends a search first).
    pub(crate) fn escape_sends(&self, msg: Msg) -> Rc<dyn Fn(&mut Cx, &taco_ui::Keystroke) -> bool> {
        let q = self.queue;
        Rc::new(move |cx, key| {
            let plain = !key.mods.ctrl && !key.mods.alt && !key.mods.shift && !key.mods.meta;
            if key.key == "escape" && plain {
                send(cx, q, msg.clone());
                return true;
            }
            false
        })
    }

    /// The explorer: the find-in-files field at the top, and the file tree or search results
    /// directly beneath it.
    fn explorer(&self, cx: &mut Cx) -> (PanelHeader, Element) {
        let t = cx.theme.clone();
        let q = self.queue;
        let name = self.active_slot().map(|s| s.name.clone()).unwrap_or_default();
        let Some(live) = self.live() else {
            let header = PanelHeader::new("Explorer").icon(icon_sized(Icon::Files, t.text, SIZE_SMALL)).counter(name);
            return (header, div());
        };
        let searching = self.search_active();
        let counter = if searching { format!("{} results", live.results.hits.len()) } else { name };
        let collapse_btn = icon_button(
            cx,
            Id::new("explorer-collapse"),
            "Collapse all folders",
            24.0,
            None,
            extra_icon_sized(ExtraIcon::Folders, t.text_muted, SIZE_SMALL),
            move |cx| send(cx, q, Msg::ExplorerCollapseAll),
        );
        let refresh_btn = icon_button(
            cx,
            Id::new("explorer-refresh"),
            "Refresh explorer",
            24.0,
            None,
            extra_icon_sized(ExtraIcon::Refresh, t.text_muted, SIZE_SMALL),
            move |cx| send(cx, q, Msg::ExplorerRefresh),
        );
        let actions_id = ids::explorer_actions();
        let actions_open = matches!(self.files.menu, Some((crate::workspace_files::ExplorerMenuTarget::Header, _)));
        let actions_btn = icon_button(
            cx,
            actions_id,
            "Explorer actions",
            24.0,
            None,
            icon_sized(Icon::Dots, t.text_muted, SIZE_SMALL),
            move |cx| {
                let anchor = cx.rect_of(actions_id).unwrap_or_default();
                send(cx, q, Msg::Files(crate::workspace_files::FileMsg::ShowHeaderMenu(anchor)));
            },
        )
        .access(Access::new(Role::Button).label("Explorer actions").has_popup().expanded(actions_open));
        let header = PanelHeader::new("Explorer")
            .icon(icon_sized(Icon::Files, t.text, SIZE_SMALL))
            .counter(counter)
            .action(collapse_btn)
            .action(refresh_btn)
            .action(actions_btn);
        let body = if searching {
            self.search_results(cx)
        } else if live.scan.nodes.is_empty() {
            div().col().p(layout::TEXT_INSET).child(text("This folder is empty.", t.ui_text(), t.text_muted))
        } else {
            let callbacks = TreeCallbacks {
                on_open: Some(Rc::new(move |cx, path| send(cx, q, Msg::Open(path.to_owned())))),
                on_menu: Some(Rc::new(move |cx, path, anchor| {
                    send(cx, q, Msg::Files(crate::workspace_files::FileMsg::ShowNodeMenu(path.to_owned(), anchor)));
                })),
            };
            let tree = tree(cx, ids::tree(), "Project files", &live.tree, &live.scan.nodes, callbacks, t.row_height());
            let content_h = self.explorer_content_height(cx, t.row_height());
            div()
                .id(ids::explorer_touch())
                .col()
                .pt(4.0)
                .child(tree.grow(1.0))
                .on_touch(self.explorer_touch_handler(content_h))
        };
        let field = self.search_field(cx, searching);
        (header, div().col().child(field).child(div().h(1.0).bg(t.line).no_shrink()).child(body.grow(1.0)))
    }

    /// The find-in-files field at the top of the explorer: a 1 px frame, the magnifier, the hint
    /// with the shortcut in mono, plus Match Case (`Aa`) and Clear controls. At rest it is dimmed;
    /// the pointer over it, the focus in it, text in it and a touch screen make it full.
    fn search_field(&self, cx: &mut Cx, searching: bool) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let live = self.live().expect("the explorer has a workspace");
        let full = self.search_field_is_full(cx);
        let strength = if full { 1.0 } else { SEARCH_REST_STRENGTH };
        let case_sensitive = live.search_case_sensitive;
        let has_query = cx.read(&live.search_input, |i| !i.text.is_empty()) || searching;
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
            &format!("Find in files {keys}"),
            &live.search_input,
            hooks,
            look,
        );
        let case_btn = icon_button(
            cx,
            Id::new("search-case"),
            "Match case",
            t.control_height(),
            Some(case_sensitive),
            text("Aa", t.small_mono(), if case_sensitive { t.paper } else { t.text_muted.faded(strength) }),
            move |cx| send(cx, q, Msg::SearchToggleCase),
        );
        let mut row = div().row().items_center().gap(4.0).child(field.grow(1.0)).child(case_btn);
        if has_query {
            row = row.child(icon_button(
                cx,
                Id::new("search-clear"),
                "Clear search",
                t.control_height(),
                None,
                icon_sized(Icon::Close, t.text_muted, SIZE_SMALL),
                move |cx| send(cx, q, Msg::SearchClear),
            ));
        }
        let (enter, leave) = (self.search_hover, self.search_hover);
        div()
            .id(Id::new("search-bar"))
            .col()
            .px(8.0)
            .py(6.0)
            .no_shrink()
            .child(row)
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
                        .child(
                            div()
                                .row()
                                .items_center()
                                .justify_between()
                                .gap(6.0)
                                .child(text(&hit.path, t.small_mono(), t.text_muted))
                                .child(text(format!(":{}", hit.line + 1), t.small_mono(), t.cue)),
                        )
                        .child(text(&hit.text, t.code_text().line_height(16.0), t.text)),
                    label: format!("{}, line {}: {}", hit.path, hit.line + 1, hit.text),
                }
            },
            Some(Rc::new(move |cx, i| send(cx, q, Msg::OpenHit(i)))),
        );
        let clear_tree =
            button(cx, Id::new("search-back-tree"), "Tree", ButtonKind::Ghost, move |cx| send(cx, q, Msg::SearchClear));
        div()
            .col()
            .child(
                div()
                    .row()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .px(8.0)
                    .py(2.0)
                    .bg(t.raised)
                    .no_shrink()
                    .child(text(summary, t.small_mono(), t.text_muted).wrapped().grow(1.0))
                    .child(clear_tree),
            )
            .child(div().h(1.0).bg(t.line).no_shrink())
            .child(results.grow(1.0))
    }

    // ---- panels ----

    /// The panels that are shown, built for this frame. A hidden panel is not built: what it holds
    /// (the terminal, the lists, the editors) lives in entities of the application.
    fn dock_panels(&self, cx: &mut Cx) -> Vec<DockPanel> {
        let mut out = Vec::new();
        for p in Panel::ALL {
            if !self.panel_open(cx, p) {
                continue;
            }
            let (header, body) = self.panel_parts(cx, p);
            // Escape hands the focus back to the file; in the explorer it ends a search first, and the
            // terminal keeps the key for the programs in it (F6 leaves it).
            let on_key = match p {
                Panel::Terminal | Panel::Editor => None,
                Panel::Explorer => Some(self.escape_sends(Msg::SearchEscape)),
                _ => Some(self.escape_sends(Msg::FocusEditor)),
            };
            out.push(DockPanel {
                id: p.id().to_owned(),
                title: p.title().to_owned(),
                icon: p.icon(),
                header,
                body,
                on_key,
                closable: false,
                splittable: p == Panel::Editor,
            });
        }
        // The editors made by splitting: panels like the others, with a menu that closes them.
        let extra: Vec<String> = cx
            .read(&self.dock, |d| d.layout.panel_ids())
            .into_iter()
            .filter(|id| editor_number(id).is_some_and(|n| n >= 2))
            .collect();
        for id in extra {
            if !cx.read(&self.dock, |d| d.layout.is_open(&id)) || self.live().and_then(|l| l.pane(&id)).is_none() {
                continue;
            }
            let (header, body) = self.editor_parts(cx, &id);
            out.push(DockPanel {
                title: pane_title(&id),
                id,
                icon: Panel::Editor.icon(),
                header,
                body,
                on_key: None,
                closable: true,
                splittable: true,
            });
        }
        out
    }

    /// The header and the body of a panel. The dock adds the handle and the "..." menu to the header.
    pub(crate) fn panel_parts(&self, cx: &mut Cx, p: Panel) -> (PanelHeader, Element) {
        let t = cx.theme.clone();
        let header = PanelHeader::new(p.title()).icon(icon_sized(p.icon(), t.text, SIZE_SMALL));
        match p {
            Panel::Explorer => self.explorer(cx),
            Panel::Editor => self.editor_parts(cx, "editor"),
            Panel::Terminal => {
                // The terminal needs Escape for the programs in it; F6 leaves it.
                let q = self.queue;
                let session = self.live().and_then(|l| l.terminal.as_ref());
                let machine = session.and_then(|s| s.borrow().machine.clone());
                let mut header = match machine {
                    Some(m) => {
                        PanelHeader::new(&format!("Terminal on {m}")).icon(icon_sized(p.icon(), t.text, SIZE_SMALL))
                    }
                    None => header.counter("sh"),
                };
                if self.has_shell_connector() {
                    let remote_btn = icon_button(
                        cx,
                        Id::new("terminal-remote"),
                        "New terminal on device",
                        24.0,
                        None,
                        icon_sized(Icon::Server, t.text_muted, SIZE_SMALL),
                        move |cx| send(cx, q, Msg::Command("terminal.remote")),
                    );
                    header = header.action(remote_btn);
                }
                let restart_btn = icon_button(
                    cx,
                    Id::new("terminal-restart"),
                    "Restart terminal",
                    24.0,
                    None,
                    extra_icon_sized(ExtraIcon::Refresh, t.text_muted, SIZE_SMALL),
                    move |cx| send(cx, q, Msg::Command("terminal.new")),
                );
                header = header.action(restart_btn);
                let body = match session {
                    Some(session) => terminal_view(cx, session, self.cell),
                    None => self.terminal_missing(cx),
                };
                (header, body)
            }
            Panel::Problems => self.problems_parts(cx),
            Panel::References => {
                let header = match self.references_title(cx) {
                    Some(title) => header.counter(title),
                    None => header,
                };
                (header, self.references_body(cx))
            }
            Panel::Changes => self.changes_parts(cx),
            Panel::Tasks => self.tasks_parts(cx),
            Panel::Tests => self.tests_parts(cx),
            Panel::AgentSessions => self.agent_sessions_parts(cx),
            Panel::Agents => self.agents_parts(cx),
            Panel::Web => self.web_panel_parts(cx),
            Panel::Group => self.group_parts(cx),
        }
    }

    /// An editor panel (`pane` is its id): a header like the other panels, the tabs and the open
    /// file below it. A review of an agent's branch takes the place of the file in the first
    /// editor, with its own title and buttons.
    pub(crate) fn editor_parts(&self, cx: &mut Cx, pane: &str) -> (PanelHeader, Element) {
        let t = cx.theme.clone();
        let header = PanelHeader::new(&pane_title(pane)).icon(icon_sized(Icon::Code, t.text, SIZE_SMALL));
        if pane == "editor"
            && let Some(review) = self.review_area(cx)
        {
            return review;
        }
        if pane == "editor"
            && let Some(diff) = self.present_diff_area(cx)
        {
            return diff;
        }
        if let Some(diff) = self.diff_area(cx, pane) {
            return (header, diff);
        }
        let q = self.queue;
        if let (Some(live), Some(active_media)) = (self.live(), self.live().and_then(|l| l.pane_media(cx, pane)))
            && let Some(media) = live.media(&active_media)
        {
            let body = crate::media::media_view(cx, pane, media, q);
            let several = live.panes.len() > 1;
            let is_active = live.active().id == pane;
            let status = (is_active || !several).then(|| text(media.status_summary(), t.small_mono(), t.text_muted));
            let look = TabsLook {
                quiet: several && !is_active,
                label: if pane == "editor" {
                    "Open files".to_owned()
                } else {
                    format!("Open files in {}", pane_title(pane))
                },
            };
            let strip = self.editor_tabs(cx, pane, status, body, &look);
            let mut header = header.counter(active_media);
            if self.phone.on && pane != "editor" {
                let close_pane = pane.to_owned();
                header = header.action(icon_button(
                    cx,
                    Id::new("editor-close").with(pane),
                    "Close panel",
                    24.0,
                    None,
                    icon_sized(Icon::Close, t.text_muted, SIZE_SMALL),
                    move |cx| send(cx, q, Msg::PaneCommand(close_pane.clone(), "view.close_editor")),
                ));
            }
            return (header, strip);
        }
        let (Some(live), Some(active)) = (self.live(), self.buffer_in(cx, pane)) else {
            if self.live().is_none() {
                return (header, self.empty_state(cx));
            }
            let hint = |keys: &str, what: &str| {
                div()
                    .row()
                    .items_center()
                    .gap(24.0)
                    .justify_between()
                    .w(320.0)
                    .child(text(what, t.ui_text(), t.text_muted))
                    .child(div().px(6.0).py(2.0).bg(t.raised).child(text(keys, t.small_mono(), t.text)))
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
            return (header, body);
        };
        let buf = live.buffer(&active).expect("the active buffer exists");
        let (editor, is_deleted) = (buf.editor, buf.deleted);
        let pane_entity = live.pane(pane).expect("the editor panel has a pane");
        let mut hooks = self.editor_hooks(cx, &active);
        // Two panels can show the same file: each keeps its own carets and scroll.
        hooks.mirror = pane_entity.view(&active);
        let slot_el = editor_slot_with(cx, ids::editor_in(pane, &active), &editor, &hooks);
        let slot = if is_deleted {
            let close_pane = pane.to_owned();
            let close_id = active.clone();
            let banner = div()
                .row()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(layout::TEXT_INSET)
                .py(6.0)
                .bg(t.raised)
                .no_shrink()
                .child(
                    div()
                        .row()
                        .items_center()
                        .gap(6.0)
                        .grow(1.0)
                        .child(extra_icon_sized(ExtraIcon::Warning, t.note, SIZE_SMALL))
                        .child(text("This file was deleted on disk.", t.ui_text(), t.note).wrapped()),
                )
                .child(
                    div()
                        .row()
                        .items_center()
                        .gap(6.0)
                        .no_shrink()
                        .child(button(
                            cx,
                            Id::new("deleted-recreate").with(pane),
                            "Save to recreate",
                            ButtonKind::Secondary,
                            move |cx| send(cx, q, Msg::Command("file.save")),
                        ))
                        .child(button(
                            cx,
                            Id::new("deleted-close").with(pane),
                            "Close tab",
                            ButtonKind::Ghost,
                            move |cx| send(cx, q, Msg::CloseIn(close_pane.clone(), close_id.clone())),
                        )),
                );
            div().col().grow(1.0).child(banner).child(div().h(1.0).bg(t.line).no_shrink()).child(slot_el.grow(1.0))
        } else {
            slot_el
        };
        // The panel the keys act on shows the caret position; the others have the tab strip a
        // step quieter. With one editor there is nothing to tell apart.
        let several = live.panes.len() > 1;
        let is_active = live.active().id == pane;
        let narrow = cx.rect_of(Id::new("app")).is_some_and(|r| r.w < 520.0);
        let status = (is_active || !several).then(|| {
            let full = self.editor_status(cx, &active);
            let shown = if narrow && full.len() >= 2 {
                let dirty = self.dirty_count(cx);
                if dirty > 0 {
                    format!("{} · {} · {dirty}*", full[0], full[1])
                } else {
                    format!("{} · {}", full[0], full[1])
                }
            } else {
                full.join(" · ")
            };
            text(shown, t.small_mono(), t.text_muted)
        });
        let look = TabsLook {
            quiet: several && !is_active,
            label: if pane == "editor" {
                "Open files".to_owned()
            } else {
                format!("Open files in {}", pane_title(pane))
            },
        };
        let strip = self.editor_tabs(cx, pane, status, slot, &look);
        let diff_pane = pane.to_owned();
        let split_pane = pane.to_owned();
        let diff_btn = icon_button(
            cx,
            Id::new("editor-diff").with(pane),
            "Compare with saved",
            24.0,
            None,
            icon_sized(Icon::Changes, t.text_muted, SIZE_SMALL),
            move |cx| send(cx, q, Msg::PaneCommand(diff_pane.clone(), "diff.saved")),
        );
        let split_btn = icon_button(
            cx,
            Id::new("editor-split").with(pane),
            "Split editor right",
            24.0,
            None,
            extra_icon_sized(ExtraIcon::Columns, t.text_muted, SIZE_SMALL),
            move |cx| send(cx, q, Msg::PaneCommand(split_pane.clone(), "view.split_right")),
        );
        let mut header = header.counter(active).action(diff_btn).action(split_btn);
        if self.phone.on && pane != "editor" {
            let close_pane = pane.to_owned();
            header = header.action(icon_button(
                cx,
                Id::new("editor-close").with(pane),
                "Close panel",
                24.0,
                None,
                icon_sized(Icon::Close, t.text_muted, SIZE_SMALL),
                move |cx| send(cx, q, Msg::PaneCommand(close_pane.clone(), "view.close_editor")),
            ));
        }
        (header, strip)
    }

    fn problems_parts(&self, cx: &mut Cx) -> (PanelHeader, Element) {
        let t = cx.theme.clone();
        let q = self.queue;
        let (total, err_n, warn_n, show_err, show_warn) = self.live().map_or((0, 0, 0, true, true), |l| {
            let errs = l.problems.iter().filter(|p| p.error).count();
            (l.problems.len(), errs, l.problems.len() - errs, l.problems_errors, l.problems_warnings)
        });
        let filter_pill =
            |id: &'static str, label: &str, active: bool, glyph: ExtraIcon, color: Color, n: usize, is_err: bool| {
                let pill = div()
                    .id(Id::new(id))
                    .focusable()
                    .key_context("Button")
                    .row()
                    .items_center()
                    .gap(4.0)
                    .h(22.0)
                    .px(6.0)
                    .no_shrink()
                    .bg(if active { t.cue } else { Color::TRANSPARENT })
                    .hover_bg(if active { t.cue_hover() } else { t.hover })
                    .active_bg(if active { t.cue_active() } else { t.control_active() })
                    .focus_ring(t.focus)
                    .child(extra_icon_sized(glyph, if active { t.paper } else { color }, SIZE_SMALL))
                    .child(text(n.to_string(), t.small_mono(), if active { t.paper } else { t.text_muted }))
                    .on_click(move |cx, _| send(cx, q, Msg::ToggleProblemFilter(is_err)))
                    .on_action("button::press", move |cx| send(cx, q, Msg::ToggleProblemFilter(is_err)))
                    .access(Access::new(Role::Button).label(label).toggled(active));
                // The ink does not read on the cue of a dark theme.
                if active { pill.focus_outside() } else { pill }
            };
        let err_btn =
            filter_pill("problems-filter-errors", "Show errors", show_err, ExtraIcon::XCircle, t.note, err_n, true);
        let warn_btn = filter_pill(
            "problems-filter-warnings",
            "Show warnings",
            show_warn,
            ExtraIcon::Warning,
            t.text_muted,
            warn_n,
            false,
        );
        let header = PanelHeader::new("Problems")
            .icon(icon_sized(Icon::Problems, t.text, SIZE_SMALL))
            .counter(format!("{total} problems"))
            .action(div().row().items_center().gap(4.0).no_shrink().child(err_btn).child(warn_btn));
        (header, self.problems_body(cx))
    }

    fn problems_body(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let Some(live) = self.live() else { return div() };
        if live.problems.is_empty() {
            return div().col().p(layout::TEXT_INSET).child(text(
                "No problems have been reported.",
                t.ui_text(),
                t.text_muted,
            ));
        }
        let filtered: Vec<(usize, crate::app::Problem)> = live
            .problems
            .iter()
            .cloned()
            .enumerate()
            .filter(|(_, p)| if p.error { live.problems_errors } else { live.problems_warnings })
            .collect();
        if filtered.is_empty() {
            return div().col().p(layout::TEXT_INSET).child(text("No matching problems.", t.ui_text(), t.text_muted));
        }
        let rows = Rc::new(filtered);
        let source = rows.clone();
        let click_rows = rows.clone();
        list(
            cx,
            ids::problems(),
            "Problems",
            &live.problems_list,
            rows.len(),
            t.row_height(),
            move |cx, i, _| {
                let t = &cx.theme;
                let (_, p) = &source[i];
                let kind = if p.error { "error" } else { "warning" };
                let sev_icon = if p.error {
                    extra_icon_sized(ExtraIcon::XCircle, t.note, SIZE_SMALL)
                } else {
                    extra_icon_sized(ExtraIcon::Warning, t.text_muted, SIZE_SMALL)
                };
                RowContent {
                    element: div()
                        .row()
                        .items_center()
                        .gap(8.0)
                        .px(layout::TEXT_INSET)
                        .grow(1.0)
                        .child(sev_icon)
                        .child(
                            text(kind, t.small_mono(), if p.error { t.note } else { t.text_muted }).w(52.0).no_shrink(),
                        )
                        .child(text(&p.message, t.ui_text(), t.text).grow(1.0))
                        .child(text(format!("{}:{}", p.path, p.line + 1), t.small_mono(), t.text_muted).no_shrink()),
                    label: format!("{kind}: {}, {} line {}", p.message, p.path, p.line + 1),
                }
            },
            Some(Rc::new(move |cx, i| {
                if let Some((orig, _)) = click_rows.get(i) {
                    send(cx, q, Msg::OpenProblem(*orig));
                }
            })),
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
    pub(crate) fn status_line(&self, cx: &mut Cx) -> Element {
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
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::CloseMenu));
        // The two lists of the phone layout: the four menus under the burger, the panels under the panel button.
        if matches!(kind, MenuKind::Menu | MenuKind::Panels) {
            let items = if kind == MenuKind::Menu { self.phone_menu_items(anchor) } else { self.phone_panel_items() };
            let edges = MenuEdges::default();
            return menu_with(
                cx,
                ids::menu(),
                kind.name(),
                &self.menu_state,
                anchor,
                Side::Below,
                items,
                dismiss,
                edges,
            );
        }
        // One of the four menus chosen under the burger of the phone layout; on the desktop they are
        // the menu bar's (`top_bar`). Left and Right go to the neighbouring menu, under the burger too.
        let items = self.menu_items(cx, kind, menu_command_ids(kind));
        let neighbour = |step: usize| {
            let i = (MENUS.iter().position(|k| *k == kind).unwrap_or(0) + step) % MENUS.len();
            let next = MENUS[i];
            move |cx: &mut Cx| send(cx, q, Msg::ShowMenu(next, anchor))
        };
        let edges =
            MenuEdges { previous: Some(Rc::new(neighbour(MENUS.len() - 1))), next: Some(Rc::new(neighbour(1))) };
        menu_with(cx, ids::menu(), kind.name(), &self.menu_state, anchor, Side::Below, items, dismiss, edges)
    }

    /// The items of a menu: its commands, with the commands of other categories in submenus. The File
    /// menu starts with the folder commands and the recent folders. The View menu is short: a Panels
    /// submenu (each panel with a check mark while it is shown; a click shows or hides it), an Editor
    /// submenu (splitting and moving between editor panels), a Theme submenu, then Find in files and
    /// Reset layout.
    fn menu_items(&self, cx: &Cx, kind: MenuKind, ids: &[&'static str]) -> Vec<MenuItem> {
        let q = self.queue;
        let home = match kind {
            MenuKind::File => Some("File"),
            MenuKind::View => Some("View"),
            MenuKind::Go => None,
            MenuKind::Settings => Some("Settings"),
            MenuKind::Menu | MenuKind::Panels => None,
        };
        let mut items = Vec::new();
        match kind {
            MenuKind::File => {
                let folder_items = self.folder_menu_items();
                let has_folders = !folder_items.is_empty();
                items.extend(folder_items);
                if has_folders {
                    items.push(MenuItem::separator());
                }
                items.extend(grouped_items(q, home, &["file.new", "folder.new", "file.rename", "file.delete"]));
                items.push(MenuItem::separator());
            }
            MenuKind::View => {
                items.push(MenuItem::submenu("Panels", self.panel_menu_items(cx)));
                // Inside the Editor submenu the word "editor" in the titles says nothing new.
                let editor = [
                    ("view.split_right", "Split right"),
                    ("view.split_down", "Split down"),
                    ("view.next_editor", "Focus next"),
                    ("view.previous_editor", "Focus previous"),
                    ("view.move_editor", "Move file to next panel"),
                    ("view.close_editor", "Close panel"),
                ]
                .map(|(id, label)| MenuItem { label: label.to_owned(), ..command_item(q, id) });
                items.push(MenuItem::submenu("Editor", editor.to_vec()));
                items.extend(grouped_items(q, home, &["theme.choose", "theme.toggle_contrast", "theme.toggle_motion"]));
            }
            MenuKind::Go | MenuKind::Settings | MenuKind::Menu | MenuKind::Panels => {}
        }
        // A one-item group would be a submenu of one: in the View menu Find in files is an item.
        if kind == MenuKind::View {
            // A line between the submenus and the commands.
            items.push(MenuItem::separator());
            items.extend(ids.iter().map(|id| command_item(q, id)));
        } else if kind == MenuKind::Settings {
            // The three files to open, then the command that rereads them.
            let (files, reload) = ids.split_at(ids.len() - 1);
            items.extend(grouped_items(q, home, files));
            items.push(MenuItem::separator());
            items.extend(grouped_items(q, home, reload));
            // Updates: look now, and the two standing choices as check boxes.
            items.push(MenuItem::separator());
            items.push(command_item(q, "updates.check"));
            items.push(command_item(q, "updates.toggle_check").checked(self.settings.updates_check));
            items.push(command_item(q, "updates.toggle_install").checked(self.settings.updates_install));
            // Agent web pages (`agents.open_pages`): ask (default), auto, or never.
            items.push(MenuItem::separator());
            let open_pages = self.settings.agents_open_pages;
            items.push(MenuItem::submenu(
                "Open agent pages",
                vec![
                    MenuItem::new("Ask before opening", None, move |cx| {
                        send(cx, q, Msg::Command("agents.open_pages_ask"))
                    })
                    .checked(open_pages == AgentOpenPages::Ask),
                    MenuItem::new("Open automatically", None, move |cx| {
                        send(cx, q, Msg::Command("agents.open_pages_auto"))
                    })
                    .checked(open_pages == AgentOpenPages::Auto),
                    MenuItem::new("Never embed (external browser)", None, move |cx| {
                        send(cx, q, Msg::Command("agents.open_pages_never"))
                    })
                    .checked(open_pages == AgentOpenPages::Never),
                ],
            ));
            // Agent UI control (`agents.ui_control`): ask (default), auto, or never.
            let ui_control = self.settings.agents_ui_control;
            items.push(MenuItem::submenu(
                "Agent UI control",
                vec![
                    MenuItem::new("Ask before acting", None, move |cx| {
                        send(cx, q, Msg::Command("agents.ui_control_ask"))
                    })
                    .checked(ui_control == AgentUiControl::Ask),
                    MenuItem::new("Allow automatically", None, move |cx| {
                        send(cx, q, Msg::Command("agents.ui_control_auto"))
                    })
                    .checked(ui_control == AgentUiControl::Auto),
                    MenuItem::new("Never allow", None, move |cx| send(cx, q, Msg::Command("agents.ui_control_never")))
                        .checked(ui_control == AgentUiControl::Never),
                ],
            ));
        } else {
            items.extend(grouped_items(q, home, ids));
        }
        items
    }

    /// One check box per panel for the Panels submenu of the View menu.
    fn panel_menu_items(&self, cx: &Cx) -> Vec<MenuItem> {
        let q = self.queue;
        Panel::ALL
            .map(|p| {
                let keys = match p {
                    Panel::Explorer => Some("view.sidebar"),
                    Panel::Terminal => Some("view.terminal"),
                    Panel::Problems => Some("view.problems"),
                    Panel::Tasks => Some("view.tasks"),
                    Panel::Tests => Some("view.tests"),
                    Panel::AgentSessions => Some("view.agent_sessions"),
                    Panel::Agents => Some("view.agents"),
                    Panel::Web => Some("view.web"),
                    Panel::Group => Some("view.group"),
                    Panel::Editor | Panel::Changes | Panel::References => None,
                };
                let keys = keys.and_then(commands::find).and_then(|c| c.keys).map(display_keys);
                MenuItem::new(p.title(), keys.as_deref(), move |cx| send(cx, q, Msg::TogglePanel(p)))
                    .checked(if p == Panel::Editor { self.editors_open(cx) } else { self.panel_open(cx, p) })
            })
            .to_vec()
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
            PaletteMode::Recent => ("Open recent folder", "Type a folder name"),
            PaletteMode::Machines => ("New terminal on", "Type a device name"),
            PaletteMode::Browse => match self.folders.browse_purpose {
                crate::folders::PickPurpose::Open => ("Open folder", "Type to narrow the folders"),
                crate::folders::PickPurpose::Add => ("Add folder to workspace", "Type to narrow the folders"),
            },
            PaletteMode::RemoveFolder => ("Remove folder from workspace", "Type a folder name"),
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
        let field = input_with(
            cx,
            ids::palette_input(),
            title,
            placeholder,
            &self.palette_input,
            hooks,
            InputLook {
                icon: Some(icon_sized(Icon::Search, t.text_muted, SIZE_SMALL)),
                mono_placeholder: false,
                strength: 1.0,
            },
        );
        let source = items.clone();
        let is_commands = mode == PaletteMode::Commands;
        let results = list(
            cx,
            ids::palette_list(),
            "Results",
            &self.palette_list,
            n,
            t.row_height() + 2.0,
            move |cx, i, _| {
                let t = &cx.theme;
                let item = &source[i];
                let mut row = div()
                    .row()
                    .items_center()
                    .justify_between()
                    .gap(12.0)
                    .px(layout::TEXT_INSET)
                    .grow(1.0)
                    .child(text(&item.label, t.ui_text(), t.text));
                if let Some(d) = &item.detail {
                    let detail_el = if is_commands {
                        div().px(5.0).py(1.0).bg(t.raised).no_shrink().child(text(d, t.small_mono(), t.text_muted))
                    } else {
                        div().no_shrink().child(text(d, t.small_mono(), t.text_muted))
                    };
                    row = row.child(detail_el);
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
        // Up to ten rows, clamped on short landscape phone screens so the dialog never overflows.
        let row_h = t.row_height() + 2.0;
        let max_h = cx.rect_of(Id::new("app")).map_or(10.0 * row_h, |r| (r.h - 150.0).max(3.0 * row_h));
        let height = (10.0 * row_h).min(max_h);
        let width = modal_width(cx, PALETTE_WIDTH);
        let footer = div()
            .row()
            .items_center()
            .justify_between()
            .h(22.0)
            .px(layout::TEXT_INSET)
            .bg(t.raised)
            .no_shrink()
            .child(text("↑↓ navigate   Enter select   Esc close", t.small_mono(), t.text_muted))
            .child(text(format!("{n} items"), t.small_mono(), t.text_muted));
        let content = div()
            .col()
            .w(width)
            .child(div().p(8.0).child(field.grow(1.0)))
            .child(div().h(1.0).bg(t.line).no_shrink())
            .child(if n == 0 {
                div().h(height).px(layout::TEXT_INSET).items_center().child(text(
                    "No matches.",
                    t.ui_text(),
                    t.text_muted,
                ))
            } else {
                div().h(height).child(results.grow(1.0))
            })
            .child(div().h(1.0).bg(t.line).no_shrink())
            .child(footer);
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::PaletteClose));
        list_dialog(cx, ids::palette(), title, dismiss, content)
    }
}

/// The four menus of the top bar, left to right.
pub(crate) const MENUS: [MenuKind; 4] = [MenuKind::File, MenuKind::View, MenuKind::Go, MenuKind::Settings];

/// The commands of a menu that `App::menu_items` lays out after its own items and submenus.
fn menu_command_ids(kind: MenuKind) -> &'static [&'static str] {
    match kind {
        MenuKind::Menu | MenuKind::Panels => &[],
        MenuKind::File => &["file.save", "file.save_all", "file.close", "diff.saved"],
        // Panels, Editor and Theme are submenus made in `menu_items`; these two stay items.
        MenuKind::View => &["search.open", "view.reset_layout"],
        MenuKind::Go => &["file.open", "palette.open", "workspace.switch", "tab.next", "tab.previous"],
        MenuKind::Settings => {
            &["settings.open_project", "settings.open_machine", "settings.open_group", "settings.reload"]
        }
    }
}

/// A part of the top bar that moves the window when pressed and maximizes it on a double click,
/// in a window without a system title bar.
pub(crate) fn drag_region(name: &str, child: Element) -> Element {
    div().id(Id::new("top-drag").with(name)).row().items_center().child(child).on_pointer(|cx, p| {
        if p.phase == PointerPhase::Down && p.button == Button::Primary && cx.chrome().client_decorations {
            cx.request_window(if p.clicks == 2 { WindowRequest::ToggleMaximize } else { WindowRequest::Drag });
        }
    })
}

fn rail_button(
    cx: &Cx,
    id: Id,
    label: &str,
    glyph: Element,
    active: bool,
    badge: Option<(usize, bool)>,
    on_press: impl Fn(&mut Cx) + 'static,
) -> Element {
    // The caller draws the glyph in `toggle_icon`: the paper on the cue of a button that is on.
    let mut btn = icon_button(cx, id, label, layout::RAIL_BUTTON, Some(active), glyph, on_press);
    if let Some((count, accent)) = badge.filter(|(c, _)| *c > 0) {
        let size = layout::RAIL_BUTTON.max(cx.theme.control_height());
        btn = btn.child(rail_badge(count, accent, active).absolute(size - 16.0, size - 13.0).hit_transparent());
    }
    btn
}

/// A compact numeric badge in the bottom-right corner of a rail button; drawn directly onto the
/// scene so it adds no extra accessibility node. On a button that is on it is paper with the ink: the
/// action colour is close to the cue in some themes and equal to it in Contrast Night.
fn rail_badge(count: usize, accent: bool, on: bool) -> Element {
    let label = if count > 9 { "9+".to_owned() } else { count.to_string() };
    canvas(move |rect: Rect, scene, cx| {
        let t = cx.theme.clone();
        let style = taco_render::TextStyle::mono(9.0).line_height(11.0).weight(600);
        let shaped = cx.text.shape(&label, &style, None);
        let w = (shaped.width + 4.0).ceil().max(11.0);
        let h = 11.0;
        let box_rect = Rect::new(rect.x + rect.w - w, rect.y + rect.h - h, w, h);
        let (fill, ink) = match (on, accent) {
            (true, _) => (t.paper, t.text),
            (false, true) => (t.accent, t.on_accent),
            (false, false) => (t.control, t.text),
        };
        scene.quad(box_rect, fill);
        scene.text(&shaped, (box_rect.x + (w - shaped.width) / 2.0, box_rect.y), ink);
    })
    .size(16.0, 12.0)
    .no_shrink()
}

/// A square button of the window frame (minimize, maximize or restore, close).
pub(crate) fn window_button(
    cx: &Cx,
    name: &str,
    label: &str,
    kind: Icon,
    danger: bool,
    request: WindowRequest,
) -> Element {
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
