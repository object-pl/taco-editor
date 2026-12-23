//! Editor tab strip, tab context menu (right-click, touch long-press, Shift+F10),
//! pinned tabs, bulk close with unsaved-changes confirmation, and tab path/reveal commands.

use std::rc::Rc;

use taco_render::{Color, Rect};
use taco_ui::dock::DockSide;
use taco_ui::tokens::layout;
use taco_ui::widgets::{ButtonKind, MenuItem, MenuState, TabsLook, button, dialog, menu};
use taco_ui::{Access, Button, Cx, Element, Entity, PointerPhase, Role, Side, TouchPhase, div, text};

use crate::app::{App, BufferKind, Msg, ids, send};
use crate::icons::{ExtraIcon, Icon, SIZE_SMALL, extra_icon_sized, icon_sized};
use crate::panels::{MOST_EDITORS, Panel};
use crate::view::modal_width;

/// How long a finger stays still on an editor tab before opening its context menu, in seconds.
const LONG_PRESS_SECS: f64 = 0.5;
/// How far a finger may move and still count as a tap or long press, in logical pixels.
const HOLD_SLOP: f32 = 10.0;
const CONFIRM_DIALOG_WIDTH: f32 = 440.0;
const MAX_LISTED_DIRTY: usize = 8;

/// Messages for editor tab context menus, pinning, bulk close, and confirmation dialogs.
#[derive(Clone, Debug)]
pub enum TabMsg {
    ShowMenu { pane: String, tab: String, anchor: Rect },
    CloseMenu,
    Close { pane: String, tab: String },
    CloseOthers { pane: String, tab: String },
    CloseToRight { pane: String, tab: String },
    CloseSaved { pane: String },
    CloseAll { pane: String },
    Pin { pane: String, tab: String },
    Unpin { pane: String, tab: String },
    CopyPath { tab: String },
    CopyRelativePath { tab: String },
    RevealInExplorer { tab: String },
    SplitRight { pane: String, tab: String },
    ConfirmSaveAndClose,
    ConfirmDiscardAndClose,
    ConfirmCancel,
    TabTap { pane: String, tab: String, rx: f32, ry: f32 },
}

/// Which tab the open tab context menu targets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabMenuTarget {
    pub pane: String,
    pub tab: String,
}

/// Pending bulk close waiting for the user's answer on unsaved files.
#[derive(Clone, Debug)]
pub struct CloseConfirm {
    pub pane: String,
    /// All unpinned candidate tabs that will close if confirmed.
    pub targets: Vec<String>,
    /// The subset of `targets` that are dirty buffers not shown in any other pane.
    pub dirty: Vec<String>,
}

/// Tracks a touch gesture on an editor tab for tap and long-press context menu.
#[derive(Default)]
pub(crate) struct TabTouch {
    finger: Option<u64>,
    pane: String,
    tab: String,
    start: (f32, f32),
    at: f64,
    moved: bool,
    fired: bool,
}

pub(crate) struct TabMenuState {
    pub(crate) menu: Option<(TabMenuTarget, Rect)>,
    pub(crate) menu_state: Entity<MenuState>,
    pub(crate) confirm_close: Option<CloseConfirm>,
    pub(crate) touch: Entity<TabTouch>,
}

impl TabMenuState {
    pub(crate) fn new(cx: &mut Cx) -> TabMenuState {
        TabMenuState {
            menu: None,
            menu_state: cx.new_entity(MenuState::default()),
            confirm_close: None,
            touch: cx.new_entity(TabTouch::default()),
        }
    }
}

fn rect_contains(r: Rect, x: f32, y: f32) -> bool {
    x >= r.x && x <= r.right() && y >= r.y && y <= r.bottom()
}

impl App {
    /// Whether the bulk-close unsaved-changes confirmation dialog is open.
    pub fn close_confirm_open(&self) -> bool {
        self.tab_menu.confirm_close.is_some()
    }

    /// The displayed tab id in `pane` (active tab if still present, else first tab).
    pub(crate) fn active_displayed_tab(&self, cx: &Cx, pane_id: &str) -> Option<String> {
        let live = self.live()?;
        let pane = live.pane(pane_id)?;
        let open = cx.read(&pane.tabs, |t| t.active.clone());
        if pane.has(&open) { Some(open) } else { pane.files.first().cloned() }
    }

    /// Whether `id` is a buffer with unsaved changes.
    pub(crate) fn is_tab_dirty(&self, cx: &Cx, id: &str) -> bool {
        self.live().and_then(|l| l.buffer(id)).is_some_and(|b| b.is_dirty(cx))
    }

    // ---- upkeep (touch long-press) ----

    /// Checks whether a touch hold on an editor tab has crossed the long-press threshold.
    pub(crate) fn tab_menu_upkeep(&mut self, cx: &mut Cx) {
        let now = cx.now();
        let touch_entity = self.tab_menu.touch;
        let hold = cx.read(&touch_entity, |t| {
            t.finger.filter(|_| !t.moved && !t.fired).map(|_| (t.pane.clone(), t.tab.clone(), t.start, t.at))
        });
        let Some((pane, tab, (rx, ry), started)) = hold else { return };
        if now - started < LONG_PRESS_SECS {
            cx.request_frame_at(started + LONG_PRESS_SECS);
            return;
        }
        cx.update(&touch_entity, |t, _| t.fired = true);
        let tab_el_id = ids::tabs_in(&pane).with("strip").with(&tab);
        let Some(rect) = cx.rect_of(tab_el_id) else { return };
        let anchor = Rect::new(rect.x + rx, rect.y + ry, 1.0, 1.0);
        self.open_tab_menu(cx, pane, tab, anchor);
    }

    // ---- message & command handling ----

    pub(crate) fn tab_command(&mut self, cx: &mut Cx, id: &str) -> bool {
        let pane = self.active_pane_id().map(str::to_owned);
        let active_tab = pane.as_deref().and_then(|p| self.active_displayed_tab(cx, p));
        match id {
            "view.close_others" => {
                match (pane, active_tab) {
                    (Some(p), Some(t)) => self.close_other_tabs(cx, &p, &t),
                    _ => self.say("There is no open tab"),
                }
                true
            }
            "view.close_right" => {
                match (pane, active_tab) {
                    (Some(p), Some(t)) => self.close_tabs_to_right(cx, &p, &t),
                    _ => self.say("There is no open tab"),
                }
                true
            }
            "view.close_saved" => {
                match pane {
                    Some(p) => self.close_saved_tabs(cx, &p),
                    None => self.say("There is no open tab"),
                }
                true
            }
            "view.close_all" => {
                match pane {
                    Some(p) => self.close_all_tabs(cx, &p),
                    None => self.say("There is no open tab"),
                }
                true
            }
            "view.pin_tab" => {
                match (pane, active_tab) {
                    (Some(p), Some(t)) => self.pin_tab(cx, &p, &t),
                    _ => self.say("There is no open tab to pin"),
                }
                true
            }
            "view.unpin_tab" => {
                match (pane, active_tab) {
                    (Some(p), Some(t)) => self.unpin_tab(cx, &p, &t),
                    _ => self.say("There is no open tab to unpin"),
                }
                true
            }
            "file.copy_path" => {
                match active_tab {
                    Some(t) => self.copy_tab_path(cx, &t),
                    None => self.say("There is no open tab"),
                }
                true
            }
            "file.copy_relative_path" => {
                match active_tab {
                    Some(t) => self.copy_tab_relative_path(cx, &t),
                    None => self.say("There is no open tab"),
                }
                true
            }
            "file.reveal_in_explorer" => {
                match active_tab {
                    Some(t) => self.reveal_tab_in_explorer(cx, &t),
                    None => self.say("There is no open tab"),
                }
                true
            }
            _ => false,
        }
    }

    pub(crate) fn handle_tab_msg(&mut self, cx: &mut Cx, msg: TabMsg) {
        match msg {
            TabMsg::ShowMenu { pane, tab, anchor } => self.open_tab_menu(cx, pane, tab, anchor),
            TabMsg::CloseMenu => self.close_tab_menu(cx),
            TabMsg::Close { pane, tab } => self.close_tab(cx, &pane, &tab),
            TabMsg::CloseOthers { pane, tab } => self.close_other_tabs(cx, &pane, &tab),
            TabMsg::CloseToRight { pane, tab } => self.close_tabs_to_right(cx, &pane, &tab),
            TabMsg::CloseSaved { pane } => self.close_saved_tabs(cx, &pane),
            TabMsg::CloseAll { pane } => self.close_all_tabs(cx, &pane),
            TabMsg::Pin { pane, tab } => self.pin_tab(cx, &pane, &tab),
            TabMsg::Unpin { pane, tab } => self.unpin_tab(cx, &pane, &tab),
            TabMsg::CopyPath { tab } => self.copy_tab_path(cx, &tab),
            TabMsg::CopyRelativePath { tab } => self.copy_tab_relative_path(cx, &tab),
            TabMsg::RevealInExplorer { tab } => self.reveal_tab_in_explorer(cx, &tab),
            TabMsg::SplitRight { pane, tab } => {
                self.split_editor_panel_with_file(cx, Some(pane), Some(tab), DockSide::Right);
            }
            TabMsg::ConfirmSaveAndClose => self.confirm_save_and_close(cx),
            TabMsg::ConfirmDiscardAndClose => self.confirm_discard_and_close(cx),
            TabMsg::ConfirmCancel => self.cancel_close_confirm(cx),
            TabMsg::TabTap { pane, tab, rx, ry } => self.handle_tab_tap(cx, &pane, &tab, rx, ry),
        }
    }

    fn handle_tab_tap(&mut self, cx: &mut Cx, pane_id: &str, tab_id: &str, rx: f32, ry: f32) {
        let strip_id = ids::tabs_in(pane_id).with("strip");
        let tab_el_id = strip_id.with(tab_id);
        let Some(tab_rect) = cx.rect_of(tab_el_id) else { return };
        let (vx, vy) = (tab_rect.x + rx, tab_rect.y + ry);
        let pinned = self.is_tab_pinned(pane_id, tab_id);
        if pinned {
            if let Some(pin_rect) = cx.rect_of(tab_el_id.with("pin"))
                && rect_contains(pin_rect, vx, vy)
            {
                self.unpin_tab(cx, pane_id, tab_id);
                return;
            }
        } else if let Some(close_rect) = cx.rect_of(tab_el_id.with("close"))
            && rect_contains(close_rect, vx, vy)
        {
            self.close_tab(cx, pane_id, tab_id);
            return;
        }
        if let Some(tabs) = self.live().and_then(|l| l.pane(pane_id)).map(|p| p.tabs) {
            cx.update(&tabs, |t, _| t.active = tab_id.to_owned());
        }
    }

    // ---- context menu ----

    fn open_tab_menu(&mut self, cx: &mut Cx, pane: String, tab: String, anchor: Rect) {
        if self.live().and_then(|l| l.pane(&pane)).is_none_or(|p| !p.has(&tab)) {
            return;
        }
        self.close_bar_menu(cx);
        self.menu = None;
        self.files.menu = None;
        self.agents.close_picker();
        if self.tab_menu.menu.is_none() {
            self.restore_focus = cx.focused_id();
        }
        self.tab_menu.menu = Some((TabMenuTarget { pane, tab }, anchor));
        let now = cx.now();
        let state = self.tab_menu.menu_state;
        cx.update(&state, |m, _| *m = MenuState::opened(now));
        cx.request_focus(ids::tab_menu());
    }

    pub(crate) fn close_tab_menu(&mut self, cx: &mut Cx) {
        if self.tab_menu.menu.take().is_some()
            && let Some(id) = self.restore_focus.take()
        {
            cx.request_focus(id);
        }
    }

    pub(crate) fn tab_menu_popup(&self, cx: &mut Cx) -> Option<Element> {
        let (target, anchor) = self.tab_menu.menu.clone()?;
        let live = self.live()?;
        let pane = live.pane(&target.pane)?;
        if !pane.has(&target.tab) {
            return None;
        }
        let q = self.queue;
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Tabs(TabMsg::CloseMenu)));
        let is_pinned = pane.is_pinned(&target.tab);
        let has_others = !self.close_others_candidates(&target.pane, &target.tab).is_empty();
        let has_right = !self.close_right_candidates(&target.pane, &target.tab).is_empty();
        let has_saved = !self.close_saved_candidates(cx, &target.pane).is_empty();
        let has_all = !self.close_all_candidates(&target.pane).is_empty();
        let has_full_path = self.tab_full_path(cx, &target.tab).is_some();
        let has_rel_path = self.tab_relative_path(cx, &target.tab).is_some();
        let can_reveal = self.tab_explorer_id(cx, &target.tab).is_some();
        let can_split = live.panes.len() < MOST_EDITORS;

        let item = |label: &str, keys: Option<&str>, enabled: bool, msg: TabMsg| -> MenuItem {
            let mut m = MenuItem::new(label, keys, move |cx| send(cx, q, Msg::Tabs(msg.clone())));
            m.enabled = enabled;
            m
        };

        let pin_item = if is_pinned {
            item("Unpin tab", None, true, TabMsg::Unpin { pane: target.pane.clone(), tab: target.tab.clone() })
        } else {
            item("Pin tab", None, true, TabMsg::Pin { pane: target.pane.clone(), tab: target.tab.clone() })
        };

        let items = vec![
            item("Close", Some("Ctrl+W"), true, TabMsg::Close { pane: target.pane.clone(), tab: target.tab.clone() }),
            item(
                "Close others",
                None,
                has_others,
                TabMsg::CloseOthers { pane: target.pane.clone(), tab: target.tab.clone() },
            ),
            item(
                "Close to the right",
                None,
                has_right,
                TabMsg::CloseToRight { pane: target.pane.clone(), tab: target.tab.clone() },
            ),
            item("Close saved", None, has_saved, TabMsg::CloseSaved { pane: target.pane.clone() }),
            item("Close all", None, has_all, TabMsg::CloseAll { pane: target.pane.clone() }),
            MenuItem::separator(),
            pin_item,
            MenuItem::separator(),
            item("Copy path", None, has_full_path, TabMsg::CopyPath { tab: target.tab.clone() }),
            item("Copy relative path", None, has_rel_path, TabMsg::CopyRelativePath { tab: target.tab.clone() }),
            item("Reveal in Explorer", None, can_reveal, TabMsg::RevealInExplorer { tab: target.tab.clone() }),
            MenuItem::separator(),
            item(
                "Split right",
                None,
                can_split,
                TabMsg::SplitRight { pane: target.pane.clone(), tab: target.tab.clone() },
            ),
        ];

        Some(menu(cx, ids::tab_menu(), "Tab actions", &self.tab_menu.menu_state, anchor, Side::Below, items, dismiss))
    }

    // ---- bulk close ----

    fn close_others_candidates(&self, pane_id: &str, keep: &str) -> Vec<String> {
        let Some(pane) = self.live().and_then(|l| l.pane(pane_id)) else { return Vec::new() };
        pane.files.iter().filter(|f| f.as_str() != keep && !pane.is_pinned(f)).cloned().collect()
    }

    fn close_right_candidates(&self, pane_id: &str, from: &str) -> Vec<String> {
        let Some(pane) = self.live().and_then(|l| l.pane(pane_id)) else { return Vec::new() };
        let Some(pos) = pane.files.iter().position(|f| f == from) else { return Vec::new() };
        pane.files[pos + 1..].iter().filter(|f| !pane.is_pinned(f)).cloned().collect()
    }

    fn close_saved_candidates(&self, cx: &Cx, pane_id: &str) -> Vec<String> {
        let Some(pane) = self.live().and_then(|l| l.pane(pane_id)) else { return Vec::new() };
        pane.files.iter().filter(|f| !pane.is_pinned(f) && !self.is_tab_dirty(cx, f)).cloned().collect()
    }

    fn close_all_candidates(&self, pane_id: &str) -> Vec<String> {
        let Some(pane) = self.live().and_then(|l| l.pane(pane_id)) else { return Vec::new() };
        pane.files.iter().filter(|f| !pane.is_pinned(f)).cloned().collect()
    }

    pub(crate) fn close_other_tabs(&mut self, cx: &mut Cx, pane_id: &str, keep: &str) {
        let targets = self.close_others_candidates(pane_id, keep);
        self.close_tabs_bulk(cx, pane_id, targets, "No other unpinned tabs to close");
    }

    pub(crate) fn close_tabs_to_right(&mut self, cx: &mut Cx, pane_id: &str, from: &str) {
        let targets = self.close_right_candidates(pane_id, from);
        self.close_tabs_bulk(cx, pane_id, targets, "No unpinned tabs to the right");
    }

    pub(crate) fn close_saved_tabs(&mut self, cx: &mut Cx, pane_id: &str) {
        let targets = self.close_saved_candidates(cx, pane_id);
        self.close_tabs_bulk(cx, pane_id, targets, "No saved unpinned tabs to close");
    }

    pub(crate) fn close_all_tabs(&mut self, cx: &mut Cx, pane_id: &str) {
        let targets = self.close_all_candidates(pane_id);
        self.close_tabs_bulk(cx, pane_id, targets, "No unpinned tabs to close");
    }

    fn close_tabs_bulk(&mut self, cx: &mut Cx, pane_id: &str, targets: Vec<String>, empty_msg: &str) {
        if targets.is_empty() {
            self.say(empty_msg);
            return;
        }
        let dirty: Vec<String> = targets
            .iter()
            .filter(|id| {
                let shown_elsewhere = self.live().is_some_and(|l| l.panes.iter().any(|p| p.id != pane_id && p.has(id)));
                !shown_elsewhere && self.is_tab_dirty(cx, id)
            })
            .cloned()
            .collect();
        if !dirty.is_empty() {
            self.tab_menu.menu = None;
            self.close_bar_menu(cx);
            self.menu = None;
            self.files.menu = None;
            self.tab_menu.confirm_close = Some(CloseConfirm { pane: pane_id.to_owned(), targets, dirty });
            cx.request_focus(ids::close_dialog_save());
            return;
        }
        self.force_close_tabs(cx, pane_id, &targets);
    }

    fn confirm_save_and_close(&mut self, cx: &mut Cx) {
        let Some(confirm) = self.tab_menu.confirm_close.take() else { return };
        let mut kept_dirty = Vec::new();
        for id in &confirm.dirty {
            let Some(buf) = self.live().and_then(|l| l.buffer(id)) else { continue };
            if buf.conflict {
                self.say(format!("{id} changed on disk and was kept open"));
                kept_dirty.push(id.clone());
                continue;
            }
            self.write_buffer(cx, id, false);
            if self.is_tab_dirty(cx, id) {
                kept_dirty.push(id.clone());
            }
        }
        let closable: Vec<String> = confirm
            .targets
            .into_iter()
            .filter(|id| {
                if kept_dirty.contains(id) {
                    return false;
                }
                let shown_elsewhere =
                    self.live().is_some_and(|l| l.panes.iter().any(|p| p.id != confirm.pane && p.has(id)));
                shown_elsewhere || !self.is_tab_dirty(cx, id)
            })
            .collect();
        if !closable.is_empty() {
            self.force_close_tabs(cx, &confirm.pane, &closable);
        }
    }

    fn confirm_discard_and_close(&mut self, cx: &mut Cx) {
        let Some(confirm) = self.tab_menu.confirm_close.take() else { return };
        self.force_close_tabs(cx, &confirm.pane, &confirm.targets);
    }

    fn cancel_close_confirm(&mut self, cx: &mut Cx) {
        if self.tab_menu.confirm_close.take().is_some()
            && let Some(pane) = self.active_pane_id().map(str::to_owned)
        {
            self.focus_pane(cx, &pane);
        }
    }

    /// Closes every tab in `targets` from `pane_id` without prompting (caller already confirmed or
    /// verified clean).
    fn force_close_tabs(&mut self, cx: &mut Cx, pane_id: &str, targets: &[String]) {
        if targets.is_empty() {
            return;
        }
        let was_active_pane = self.active_pane_id() == Some(pane_id);
        let mut closed = 0usize;
        for id in targets {
            if self.close_diff(cx, id) {
                closed += 1;
                continue;
            }
            let Some(live) = self.live() else { break };
            if live.pane(pane_id).is_none_or(|p| !p.has(id)) {
                continue;
            }
            let shown_elsewhere = live.panes.iter().any(|p| p.id != pane_id && p.has(id));
            if live.media(id).is_some() {
                if !shown_elsewhere
                    && let Some(live) = self.live_mut()
                    && let Some(at) = live.media.iter().position(|m| m.id == *id)
                {
                    live.media.remove(at);
                }
                if let Some(pane) = self.live_mut().and_then(|l| l.pane_mut(pane_id)) {
                    pane.files.retain(|f| f != id);
                    pane.pinned.remove(id);
                }
                closed += 1;
                continue;
            }
            if live.buffer(id).is_some() {
                if !shown_elsewhere {
                    if let Some(live) = self.live_mut()
                        && let Some(at) = live.buffers.iter().position(|b| b.id == *id)
                    {
                        let removed = live.buffers.remove(at);
                        cx.remove(removed.editor);
                    }
                    self.lsp_did_close(id);
                    self.autosave.forget(id);
                }
                if let Some(pane) = self.live_mut().and_then(|l| l.pane_mut(pane_id)) {
                    pane.files.retain(|f| f != id);
                    pane.pinned.remove(id);
                }
                closed += 1;
            }
        }
        if closed == 0 {
            return;
        }
        self.close_armed = None;
        let (pane_empty, tabs_update) = match self.live().and_then(|l| l.pane(pane_id)) {
            Some(pane) => {
                let current = cx.read(&pane.tabs, |t| t.active.clone());
                let next = if pane.has(&current) {
                    None
                } else {
                    Some((pane.tabs, pane.files.first().cloned().unwrap_or_default()))
                };
                (pane.files.is_empty(), next)
            }
            None => (false, None),
        };
        if let Some((tabs, next)) = tabs_update {
            cx.update(&tabs, |t, _| t.active = next);
        }
        if pane_empty && pane_id != "editor" {
            self.remove_editor_panel(cx, pane_id);
        } else {
            self.sync_panes(cx);
        }
        if was_active_pane {
            let pane = self.active_pane_id().map(str::to_owned);
            let has_tabs = pane.as_deref().and_then(|p| self.live()?.pane(p)).is_some_and(|p| !p.files.is_empty());
            match pane.filter(|_| has_tabs) {
                Some(p) => self.focus_pane(cx, &p),
                None => cx.request_focus(ids::tree()),
            }
        }
        if closed == 1 {
            self.say(format!("Closed {}", targets[0]));
        } else {
            self.say(format!("Closed {closed} tabs"));
        }
    }

    pub(crate) fn close_confirm_dialog_popup(&self, cx: &mut Cx) -> Option<Element> {
        let confirm = self.tab_menu.confirm_close.as_ref()?;
        let t = cx.theme.clone();
        let q = self.queue;
        let width = modal_width(cx, CONFIRM_DIALOG_WIDTH);
        let n = confirm.dirty.len();
        let prompt = if n == 1 {
            "Save changes to 1 unsaved file before closing?".to_owned()
        } else {
            format!("Save changes to {n} unsaved files before closing?")
        };
        let mut body = div().col().gap(8.0).p(16.0).child(text(prompt, t.ui_text(), t.text).wrapped());
        let mut list = div().col().gap(4.0).px(10.0).py(8.0).bg(t.raised).border(t.line);
        for path in confirm.dirty.iter().take(MAX_LISTED_DIRTY) {
            list = list.child(text(path, t.small_mono(), t.text));
        }
        if n > MAX_LISTED_DIRTY {
            list = list.child(text(format!("... and {} more", n - MAX_LISTED_DIRTY), t.small_mono(), t.text_muted));
        }
        body = body.child(list);

        let save_btn = button(cx, ids::close_dialog_save(), "Save and close", ButtonKind::Primary, move |cx| {
            send(cx, q, Msg::Tabs(TabMsg::ConfirmSaveAndClose))
        });
        let discard_btn =
            button(cx, ids::close_dialog_discard(), "Discard changes", ButtonKind::Secondary, move |cx| {
                send(cx, q, Msg::Tabs(TabMsg::ConfirmDiscardAndClose))
            });
        let cancel_btn = button(cx, ids::close_dialog_cancel(), "Cancel", ButtonKind::Ghost, move |cx| {
            send(cx, q, Msg::Tabs(TabMsg::ConfirmCancel))
        });
        let content = div().col().w(width).child(body).child(div().h(1.0).bg(t.line).no_shrink()).child(
            div()
                .row()
                .items_center()
                .justify_end()
                .gap(8.0)
                .px(16.0)
                .py(10.0)
                .bg(t.raised)
                .child(save_btn)
                .child(discard_btn)
                .child(cancel_btn),
        );
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Tabs(TabMsg::ConfirmCancel)));
        Some(dialog(cx, ids::close_dialog(), "Save changes?", dismiss, content))
    }

    // ---- path copy & reveal ----

    fn tab_workspace_id(&self, cx: &Cx, tab: &str) -> Option<String> {
        let live = self.live()?;
        if let Some(b) = live.buffer(tab) {
            return match b.kind {
                BufferKind::File => Some(b.id.clone()),
                BufferKind::Compare => b.id.strip_prefix("compare:").map(str::to_owned),
                // Not a workspace file: copying or revealing it would point at the wrong one.
                BufferKind::Host(_) | BufferKind::AgentSession => None,
            };
        }
        if live.media(tab).is_some() {
            return Some(tab.to_owned());
        }
        cx.read(&live.ext, |ext| ext.diffs.iter().find(|d| d.id == tab).map(|d| d.path.clone()))
    }

    fn tab_full_path(&self, cx: &Cx, tab: &str) -> Option<String> {
        if let Some(BufferKind::Host(layer)) = self.live().and_then(|l| l.buffer(tab)).map(|b| &b.kind) {
            return self.host.path(*layer).map(|p| p.display().to_string());
        }
        let ws_id = self.tab_workspace_id(cx, tab)?;
        self.active_slot().and_then(|s| s.local_path(&ws_id)).map(|p| p.display().to_string()).or(Some(ws_id))
    }

    fn tab_relative_path(&self, cx: &Cx, tab: &str) -> Option<String> {
        if let Some(ws_id) = self.tab_workspace_id(cx, tab) {
            return Some(ws_id);
        }
        if let Some(BufferKind::Host(layer)) = self.live().and_then(|l| l.buffer(tab)).map(|b| &b.kind) {
            return self.host.path(*layer).and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        }
        None
    }

    fn tab_explorer_id(&self, cx: &Cx, tab: &str) -> Option<String> {
        let ws_id = self.tab_workspace_id(cx, tab)?;
        self.live()?.scan.files.iter().any(|f| f == &ws_id).then_some(ws_id)
    }

    fn copy_tab_path(&mut self, cx: &mut Cx, tab: &str) {
        match self.tab_full_path(cx, tab) {
            Some(path) => {
                cx.set_clipboard(path.clone());
                self.say(format!("Copied path: {path}"));
            }
            None => self.say("This tab has no path on disk"),
        }
    }

    fn copy_tab_relative_path(&mut self, cx: &mut Cx, tab: &str) {
        match self.tab_relative_path(cx, tab) {
            Some(rel) => {
                cx.set_clipboard(rel.clone());
                self.say(format!("Copied relative path: {rel}"));
            }
            None => self.say("This tab has no relative path"),
        }
    }

    fn reveal_tab_in_explorer(&mut self, cx: &mut Cx, tab: &str) {
        let Some(ws_id) = self.tab_explorer_id(cx, tab) else {
            self.say("This file is not in the Explorer");
            return;
        };
        self.search_clear(cx);
        self.reveal_in_tree(cx, &ws_id);
        if self.phone.on {
            self.phone_show(cx, Panel::Explorer.id(), true);
        } else {
            self.open_panel(cx, Panel::Explorer);
        }
        self.say(format!("Revealed {ws_id} in Explorer"));
    }

    // ---- editor tab strip widget ----

    /// Builds the editor tab strip for `pane` with pinned tabs first (`PushPin` icon in place of
    /// the close button), right-click & touch long-press context menu, keyboard `Shift+F10`, and
    /// full accessibility metadata.
    pub(crate) fn editor_tabs(
        &self,
        cx: &Cx,
        pane_id: &str,
        status: Option<Element>,
        content: Element,
        look: &TabsLook,
    ) -> Element {
        let live = self.live().expect("editor_tabs requires an active workspace");
        let pane = live.pane(pane_id).expect("editor_tabs requires an existing pane");
        let items = self.pane_items(cx, pane_id);
        let state = pane.tabs;
        let hover_entity = pane.hover;
        let t = &cx.theme;
        let q = self.queue;
        let id = ids::tabs_in(pane_id);
        let strip_id = id.with("strip");

        let active = cx.read(&state, |s| items.iter().position(|tab| tab.id == s.active).unwrap_or(0));
        let hovered = cx.read(&hover_entity, Clone::clone);
        let tab_ids: Rc<Vec<String>> = Rc::new(items.iter().map(|tab| tab.id.clone()).collect());
        let menu_target = self.tab_menu.menu.as_ref().map(|(target, _)| target.clone());

        let mut strip = div().row().items_center().h(t.bar_height()).no_shrink().bg(t.tabs).clip();
        let mut tab_row = div().row().h(t.bar_height()).no_shrink().clip();
        for (i, tab) in items.iter().enumerate() {
            let is_active = i == active;
            let is_hovered = hovered.as_deref() == Some(tab.id.as_str());
            let is_pinned = pane.is_pinned(&tab.id);
            let is_menu_open = menu_target.as_ref().is_some_and(|m| m.pane == pane_id && m.tab == tab.id);
            let tab_el_id = strip_id.with(&tab.id);

            let fg = if is_active && !look.quiet { t.text } else { t.text_muted };
            let st_click = state;
            let click_id = tab.id.clone();
            let (hv_enter, hv_leave) = (hover_entity, hover_entity);
            let (enter_id, leave_id) = (tab.id.clone(), tab.id.clone());

            let menu_pane = pane_id.to_owned();
            let menu_tab = tab.id.clone();
            let act_pane = pane_id.to_owned();
            let act_tab = tab.id.clone();

            let touch_entity = self.tab_menu.touch;
            let touch_pane = pane_id.to_owned();
            let touch_tab = tab.id.clone();

            let agent_changed: Option<&str> =
                live.buffer(&tab.id).filter(|_| tab.modified).and_then(|b| b.changed_by_agent.as_deref());
            let desc = match (is_pinned, tab.modified, agent_changed) {
                (true, true, Some(a)) => format!("pinned, Changed by {a}, not saved"),
                (false, true, Some(a)) => format!("Changed by {a}, not saved"),
                (true, true, None) => "pinned, unsaved changes".to_owned(),
                (true, false, _) => "pinned".to_owned(),
                (false, true, None) => "unsaved changes".to_owned(),
                (false, false, _) => String::new(),
            };

            let mut e = div()
                .id(tab_el_id)
                .row()
                .items_center()
                .gap(8.0)
                .px(layout::TEXT_INSET)
                .h(t.bar_height())
                .no_shrink()
                .bg(if is_active { t.tab_active } else { Color::TRANSPARENT })
                .hover_bg(if is_active { t.tab_active } else { t.raised_hover });
            if agent_changed.is_some() {
                e = e.child(icon_sized(Icon::Agents, t.accent, SIZE_SMALL));
            }
            let mut e = e
                .child(text(&tab.label, t.ui_text(), fg))
                .on_click(move |cx, _| cx.update(&st_click, |s, _| s.active = click_id.clone()))
                .on_pointer(move |cx, p| {
                    if p.phase == PointerPhase::Down && p.button == Button::Secondary {
                        send(
                            cx,
                            q,
                            Msg::Tabs(TabMsg::ShowMenu {
                                pane: menu_pane.clone(),
                                tab: menu_tab.clone(),
                                anchor: Rect::new(p.x, p.y, 1.0, 1.0),
                            }),
                        );
                    }
                })
                .on_touch(move |cx, touch| match touch.phase {
                    TouchPhase::Start => {
                        let now = cx.now();
                        cx.update(&touch_entity, |st, _| {
                            if st.finger.is_none() {
                                st.finger = Some(touch.id);
                                st.pane = touch_pane.clone();
                                st.tab = touch_tab.clone();
                                st.start = (touch.x, touch.y);
                                st.at = now;
                                st.moved = false;
                                st.fired = false;
                            }
                        });
                        cx.request_frame_at(now + LONG_PRESS_SECS);
                    }
                    TouchPhase::Move => {
                        cx.update(&touch_entity, |st, _| {
                            if st.finger == Some(touch.id)
                                && !st.fired
                                && (touch.x - st.start.0).hypot(touch.y - st.start.1) > HOLD_SLOP
                            {
                                st.moved = true;
                            }
                        });
                    }
                    TouchPhase::End => {
                        let tap = cx.update(&touch_entity, |st, _| {
                            if st.finger != Some(touch.id) {
                                return None;
                            }
                            st.finger = None;
                            (!st.moved && !st.fired).then_some((st.pane.clone(), st.tab.clone(), st.start))
                        });
                        if let Some((pane, tab, (rx, ry))) = tap {
                            send(cx, q, Msg::Tabs(TabMsg::TabTap { pane, tab, rx, ry }));
                        }
                    }
                    TouchPhase::Cancel => {
                        cx.update(&touch_entity, |st, _| {
                            if st.finger == Some(touch.id) {
                                st.finger = None;
                            }
                        });
                    }
                })
                .on_action("tabs::menu", move |cx| {
                    let anchor = cx.rect_of(tab_el_id).unwrap_or_default();
                    send(
                        cx,
                        q,
                        Msg::Tabs(TabMsg::ShowMenu {
                            pane: act_pane.clone(),
                            tab: act_tab.clone(),
                            anchor: Rect::new(anchor.x, anchor.bottom(), 1.0, 1.0),
                        }),
                    );
                })
                .on_hover_enter(move |cx| cx.update(&hv_enter, |h, _| *h = Some(enter_id.clone())))
                .on_hover_leave(move |cx| {
                    cx.update(&hv_leave, |h, _| {
                        if h.as_deref() == Some(leave_id.as_str()) {
                            *h = None;
                        }
                    })
                })
                .access(
                    Access::new(Role::Tab)
                        .label(&tab.label)
                        .selected(is_active)
                        .position(i + 1, items.len())
                        .has_popup()
                        .expanded(is_menu_open)
                        .description(desc),
                );

            let dot_color = if agent_changed.is_some() {
                t.accent
            } else if look.quiet {
                t.text_muted
            } else {
                t.text
            };
            if is_pinned {
                if tab.modified {
                    e = e.child(text("\u{25CF}", t.ui_text(), dot_color));
                }
                let unpin_pane = pane_id.to_owned();
                let unpin_tab = tab.id.clone();
                let pin_glyph = extra_icon_sized(ExtraIcon::PushPin, fg, SIZE_SMALL);
                e = e.child(
                    div()
                        .id(tab_el_id.with("pin"))
                        .w(18.0)
                        .h(18.0)
                        .no_shrink()
                        .row()
                        .items_center()
                        .justify_center()
                        .hover_bg(t.line)
                        .child(pin_glyph)
                        .on_click(move |cx, _| {
                            send(cx, q, Msg::Tabs(TabMsg::Unpin { pane: unpin_pane.clone(), tab: unpin_tab.clone() }))
                        })
                        .access(Access::new(Role::Button).label(format!("Unpin {}", tab.label))),
                );
            } else {
                let close_pane = pane_id.to_owned();
                let close_tab = tab.id.clone();
                let show_x = is_active || is_hovered || t.touch;
                let glyph = if tab.modified && !is_hovered && !t.touch {
                    text("\u{25CF}", t.ui_text(), dot_color)
                } else if show_x || tab.modified {
                    icon_sized(Icon::Close, fg, SIZE_SMALL)
                } else {
                    div().w(SIZE_SMALL).h(SIZE_SMALL)
                };
                e = e.child(
                    div()
                        .id(tab_el_id.with("close"))
                        .w(18.0)
                        .h(18.0)
                        .no_shrink()
                        .row()
                        .items_center()
                        .justify_center()
                        .hover_bg(t.line)
                        .child(glyph)
                        .on_click(move |cx, _| send(cx, q, Msg::CloseIn(close_pane.clone(), close_tab.clone())))
                        .access(Access::new(Role::Button).label(format!("Close {}", tab.label))),
                );
            }
            tab_row = tab_row.child(e);
        }
        strip = strip.child(tab_row).child(div().grow(1.0));
        if let Some(status) = status {
            strip = strip.child(div().row().items_center().px(layout::TEXT_INSET).clip().child(status));
        }

        let (st_prev, st_next, st_first, st_last, st_menu) = (state, state, state, state, state);
        let (i_prev, i_next, i_first, i_last, i_menu) =
            (tab_ids.clone(), tab_ids.clone(), tab_ids.clone(), tab_ids.clone(), tab_ids);
        let menu_pane = pane_id.to_owned();

        let mut strip_access = Access::new(Role::TabList).label(&look.label);
        if let Some(active_tab) = items.get(active) {
            strip_access = strip_access.active_descendant(strip_id.with(&active_tab.id));
        }
        let strip = div()
            .id(strip_id)
            .focusable()
            .key_context("TabList")
            .focus_ring(Color::TRANSPARENT)
            .col()
            .child(strip)
            .on_action("tabs::prev", move |cx| {
                cx.update(&st_prev, |s, _| {
                    if !i_prev.is_empty() {
                        let i = i_prev.iter().position(|id| *id == s.active).unwrap_or(0);
                        s.active = i_prev[i.saturating_sub(1)].clone();
                    }
                })
            })
            .on_action("tabs::next", move |cx| {
                cx.update(&st_next, |s, _| {
                    if !i_next.is_empty() {
                        let i = i_next.iter().position(|id| *id == s.active).unwrap_or(0);
                        s.active = i_next[(i + 1).min(i_next.len() - 1)].clone();
                    }
                })
            })
            .on_action("tabs::first", move |cx| {
                cx.update(&st_first, |s, _| {
                    if let Some(first) = i_first.first() {
                        s.active = first.clone();
                    }
                })
            })
            .on_action("tabs::last", move |cx| {
                cx.update(&st_last, |s, _| {
                    if let Some(last) = i_last.last() {
                        s.active = last.clone();
                    }
                })
            })
            .on_action("tabs::menu", move |cx| {
                let current = cx.read(&st_menu, |s| {
                    let i = i_menu.iter().position(|id| *id == s.active).unwrap_or(0);
                    i_menu.get(i).cloned()
                });
                if let Some(tab_id) = current {
                    let anchor = cx.rect_of(strip_id.with(&tab_id)).unwrap_or_default();
                    send(
                        cx,
                        q,
                        Msg::Tabs(TabMsg::ShowMenu {
                            pane: menu_pane.clone(),
                            tab: tab_id,
                            anchor: Rect::new(anchor.x, anchor.bottom(), 1.0, 1.0),
                        }),
                    );
                }
            })
            .no_shrink()
            .access(strip_access);

        let panel_label = items.get(active).map_or("", |tab| tab.label.as_str());
        let panel = div()
            .id(id.with("panel"))
            .col()
            .grow(1.0)
            .child(content.grow(1.0))
            .access(Access::new(Role::TabPanel).label(panel_label));
        div().id(id).col().child(strip).child(panel)
    }

    /// Floating tooltip shown under a hovered tab that has unsaved changes made by an agent.
    pub(crate) fn tab_tooltip_overlay(&self, cx: &Cx) -> Option<Element> {
        let live = self.live()?;
        let t = &cx.theme;
        for pane in &live.panes {
            let Some(tab_id) = cx.read(&pane.hover, Clone::clone) else { continue };
            let Some(buf) = live.buffer(&tab_id) else { continue };
            let dirty = buf.is_dirty(cx);
            let Some(agent) = buf.changed_by_agent.as_deref().filter(|_| dirty) else { continue };
            let tab_el_id = ids::tabs_in(&pane.id).with("strip").with(&tab_id);
            let rect = cx.rect_of(tab_el_id).filter(|r| !r.is_empty())?;
            let tip = format!("Changed by {agent}, not saved");
            return Some(
                div()
                    .id(taco_ui::Id::new("tab-agent-tooltip"))
                    .absolute(rect.x, rect.bottom() + 2.0)
                    .row()
                    .items_center()
                    .gap(6.0)
                    .px(8.0)
                    .py(4.0)
                    .bg(t.raised)
                    .border(t.line_strong)
                    .hit_transparent()
                    .child(icon_sized(Icon::Agents, t.accent, SIZE_SMALL))
                    .child(text(&tip, t.small_mono(), t.text))
                    .access(Access::new(Role::Tooltip).label(tip)),
            );
        }
        None
    }
}
