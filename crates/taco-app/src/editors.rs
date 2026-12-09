//! The editor panels. The Editor of the window can have more than one instance: each is a panel
//! of the dock (`editor`, `editor-2`, ...) with its own header, tab strip and text area, and is
//! moved, docked, resized and maximized like any other panel. "Split editor right" and "Split
//! editor down" make a new instance beside the one in use and open the same file in it.
//!
//! A [`Pane`] is what an instance holds: its tabs. A buffer is the file (text, undo history,
//! marks) and exists once; two panes can show it, and each then has its own carets and scroll
//! (a [`ViewSlot`] per pane and buffer; the editor holds the state of one of them and the text
//! areas of the others swap theirs in, see `taco_ui::widgets::ViewSlot`). Edits are shared
//! because the buffer is.
//!
//! The layout of the dock says which instances exist; [`App::sync_panes`] makes the panes of the
//! workspace follow it every frame, so a layout that comes back from `layout.json`, a reset or a
//! panel closed from its menu needs no other bookkeeping.

use std::collections::HashSet;

use taco_ui::dock::DockSide;
use taco_ui::widgets::{Tab, TabsState, ViewSlot, dock_panel_id};
use taco_ui::{Cx, Entity, Id, RustacoEditor};

use crate::app::{App, Live, ids};
use crate::panels::{MOST_EDITORS, editor_number, editor_panel_id};

/// Below this width of the work area, "Split editor right" stacks the new editor below instead:
/// two columns of less than 360 px do not hold code.
pub const NARROW: f32 = 720.0;

/// One instance of the Editor panel: its tabs.
pub struct Pane {
    /// The panel id: `editor`, `editor-2`, ...
    pub id: String,
    pub tabs: Entity<TabsState>,
    /// The tab the pointer is currently over in this pane's tab strip.
    pub(crate) hover: Entity<Option<String>>,
    /// The ids of its tabs in order: pinned tabs first, then unpinned buffers and diff tabs.
    pub files: Vec<String>,
    /// The ids of pinned tabs in this pane (skipped by bulk close commands).
    pub pinned: HashSet<String>,
    /// The carets and scroll of this pane's view of each buffer in it.
    pub(crate) views: Vec<(String, Entity<ViewSlot>)>,
    /// The pane this one was split from and on which side of it, kept in the session so that
    /// another device can put it in the same place.
    pub(crate) split: Option<(String, DockSide)>,
}

impl Pane {
    pub(crate) fn new(cx: &mut Cx, id: &str) -> Pane {
        Pane {
            id: id.to_owned(),
            tabs: cx.new_entity(TabsState::default()),
            hover: cx.new_entity(None),
            files: Vec::new(),
            pinned: HashSet::new(),
            views: Vec::new(),
            split: None,
        }
    }

    pub fn has(&self, id: &str) -> bool {
        self.files.iter().any(|f| f == id)
    }

    pub fn is_pinned(&self, id: &str) -> bool {
        self.pinned.contains(id)
    }

    /// Keeps pinned tabs before unpinned tabs while preserving the relative order within each group.
    pub(crate) fn normalize_tab_order(&mut self) {
        self.pinned.retain(|p| self.files.iter().any(|f| f == p));
        let mut pinned_files = Vec::with_capacity(self.pinned.len());
        let mut unpinned_files = Vec::with_capacity(self.files.len());
        for f in self.files.drain(..) {
            if self.pinned.contains(&f) {
                pinned_files.push(f);
            } else {
                unpinned_files.push(f);
            }
        }
        self.files = pinned_files;
        self.files.extend(unpinned_files);
    }

    pub(crate) fn view(&self, buffer: &str) -> Option<Entity<ViewSlot>> {
        self.views.iter().find(|(b, _)| b == buffer).map(|(_, v)| *v)
    }
}

/// The name of a side in the session.
pub(crate) fn side_name(side: DockSide) -> &'static str {
    match side {
        DockSide::Left => "left",
        DockSide::Right => "right",
        DockSide::Top => "top",
        DockSide::Bottom => "bottom",
    }
}

pub(crate) fn side_from(name: &str) -> Option<DockSide> {
    DockSide::ALL.into_iter().find(|s| side_name(*s) == name)
}

impl Live {
    pub fn pane(&self, id: &str) -> Option<&Pane> {
        self.panes.iter().find(|p| p.id == id)
    }

    pub(crate) fn pane_mut(&mut self, id: &str) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|p| p.id == id)
    }

    /// The pane the keys and the commands act on: the one that had the focus last.
    pub fn active(&self) -> &Pane {
        self.pane(&self.active_pane).unwrap_or(&self.panes[0])
    }

    /// The buffer a pane shows: its open tab when that is a text buffer, else its first text buffer
    /// (unless the open tab is a media tab).
    pub fn pane_buffer(&self, cx: &Cx, pane: &str) -> Option<String> {
        let pane = self.pane(pane)?;
        let open = cx.read(&pane.tabs, |t| t.active.clone());
        if pane.has(&open) {
            if self.buffer(&open).is_some() {
                return Some(open);
            }
            if self.media(&open).is_some() {
                return None;
            }
        }
        pane.files.iter().find(|f| self.buffer(f).is_some()).cloned()
    }

    /// The media tab a pane shows, when its active tab (or first non-diff tab) is an image or binary.
    pub fn pane_media(&self, cx: &Cx, pane: &str) -> Option<String> {
        let pane = self.pane(pane)?;
        let open = cx.read(&pane.tabs, |t| t.active.clone());
        if pane.has(&open) {
            if self.media(&open).is_some() {
                return Some(open);
            }
            if self.buffer(&open).is_some() {
                return None;
            }
        }
        pane.files.iter().find(|f| self.media(f).is_some()).cloned()
    }

    /// The active text or media tab in `pane`.
    pub fn pane_active_tab(&self, cx: &Cx, pane: &str) -> Option<String> {
        self.pane_buffer(cx, pane).or_else(|| self.pane_media(cx, pane))
    }

    /// Gives a pane's entities back to the context. The views of a buffer that others still show
    /// hand the editor's state over to one of them.
    fn release_pane(&mut self, cx: &mut Cx, pane: Pane) {
        for (buffer, view) in &pane.views {
            let siblings: Vec<Entity<ViewSlot>> =
                self.panes.iter().filter(|p| p.id != pane.id).filter_map(|p| p.view(buffer)).collect();
            release_view(cx, self.buffer(buffer).map(|b| b.editor), *view, &siblings);
        }
        cx.remove(pane.tabs);
        cx.remove(pane.hover);
    }
}

/// Removes a view; when it held the editor's state, the first of the `siblings` takes the editor.
fn release_view(
    cx: &mut Cx,
    editor: Option<Entity<RustacoEditor>>,
    view: Entity<ViewSlot>,
    siblings: &[Entity<ViewSlot>],
) {
    let was_live = cx.read(&view, |m| m.live);
    if was_live && let (Some(editor), Some(next)) = (editor, siblings.first()) {
        let state = cx.read(next, |m| m.state.clone());
        cx.update(&editor, |e, _| e.swap_view_state(state));
        cx.update(next, |m, _| m.live = true);
    }
    cx.remove(view);
}

impl App {
    // ---- reading ----

    /// The id of the pane the keys act on.
    pub fn active_pane_id(&self) -> Option<&str> {
        self.live().map(|l| l.active().id.as_str())
    }

    /// The element of the text area that has the active file: where the keys go.
    pub(crate) fn active_editor_element(&self, cx: &Cx) -> Option<Id> {
        let live = self.live()?;
        let pane = live.active();
        live.pane_buffer(cx, &pane.id).map(|b| ids::editor_in(&pane.id, &b))
    }

    /// The buffer the pane `pane` shows.
    pub(crate) fn buffer_in(&self, cx: &Cx, pane: &str) -> Option<String> {
        self.live()?.pane_buffer(cx, pane)
    }

    /// The tabs of a pane, in order: its files and its diffs.
    pub fn pane_items(&self, cx: &Cx, pane: &str) -> Vec<Tab> {
        let Some(live) = self.live() else { return Vec::new() };
        let Some(pane) = live.pane(pane) else { return Vec::new() };
        let diffs = self.diff_tab_items(cx);
        pane.files
            .iter()
            .filter_map(|id| {
                if let Some(b) = live.buffer(id) {
                    let label = if b.deleted {
                        format!("{} (deleted)", b.label)
                    } else if b.conflict {
                        format!("{} (changed on disk)", b.label)
                    } else {
                        b.label.clone()
                    };
                    let t = Tab::new(&b.id, &label);
                    return Some(if cx.read(&b.editor, |e| e.doc.model().version()) != b.saved {
                        t.modified()
                    } else {
                        t
                    });
                }
                if let Some(m) = live.media(id) {
                    let label = if m.deleted { format!("{} (deleted)", m.label) } else { m.label.clone() };
                    return Some(Tab::new(&m.id, &label));
                }
                diffs.iter().find(|d| d.id == *id).cloned()
            })
            .collect()
    }

    /// The editor panels of the layout that are shown, in the order of the layout (left to
    /// right, top to bottom).
    pub(crate) fn editors_in_order(&self, cx: &Cx) -> Vec<String> {
        let tree = cx.read(&self.dock, |d| d.layout.visible_tree());
        let ids = tree.map(|t| t.panel_ids()).unwrap_or_default();
        ids.into_iter().filter(|id| editor_number(id).is_some()).collect()
    }

    /// Whether any editor panel is shown.
    pub fn editors_open(&self, cx: &Cx) -> bool {
        if self.phone.on {
            return editor_number(&self.phone.panel).is_some();
        }
        !self.editors_in_order(cx).is_empty()
    }

    // ---- keeping the panes in step ----

    /// The panel that has the focus makes its pane the active one. A request for a focus that
    /// has not arrived yet holds this off for a few frames, or the old focus would win.
    pub(crate) fn adopt_focus(&mut self, cx: &mut Cx) {
        let Some(live) = self.live() else { return };
        let focused =
            live.panes.iter().find(|p| cx.focus_within(dock_panel_id(App::dock_id(), &p.id))).map(|p| p.id.clone());
        let pending = live.pending_focus.clone();
        let Some(live) = self.live_mut() else { return };
        match pending {
            Some((pane, frames)) => {
                live.pending_focus = if focused.as_deref() == Some(pane.as_str()) || frames == 0 {
                    None
                } else {
                    Some((pane, frames - 1))
                };
            }
            None => {
                if let Some(f) = focused {
                    live.active_pane = f;
                }
            }
        }
    }

    /// Makes the panes of the workspace what the layout and the buffers say: an instance for each
    /// editor panel, none without one (its tabs go to the pane before it), every buffer in a pane,
    /// a view for each buffer a pane shows, and the editor holding the carets of the active pane.
    pub(crate) fn sync_panes(&mut self, cx: &mut Cx) {
        if self.live().is_none() {
            return;
        }
        let wanted: Vec<String> = cx
            .read(&self.dock, |d| d.layout.panel_ids())
            .into_iter()
            .filter(|id| editor_number(id).is_some_and(|n| n >= 2))
            .collect();
        // Instances follow the layout.
        for id in &wanted {
            if self.live().is_some_and(|l| l.pane(id).is_none()) {
                let pane = Pane::new(cx, id);
                self.live_mut().expect("live").panes.push(pane);
            }
        }
        self.live_mut().expect("live").panes.sort_by_key(|p| editor_number(&p.id));
        let gone: Vec<String> = self
            .live()
            .expect("live")
            .panes
            .iter()
            .filter(|p| p.id != "editor" && !wanted.contains(&p.id))
            .map(|p| p.id.clone())
            .collect();
        for id in gone {
            self.merge_pane(cx, &id);
        }
        // Every buffer and diff is in a pane; a pane lists only what exists.
        let diffs: Vec<String> = self.diff_tab_items(cx).into_iter().map(|t| t.id).collect();
        let live = self.live_mut().expect("live");
        let active = live.active_pane.clone();
        let buffers: Vec<String> = live.buffers.iter().map(|b| b.id.clone()).collect();
        let media: Vec<String> = live.media.iter().map(|m| m.id.clone()).collect();
        for pane in &mut live.panes {
            pane.files.retain(|f| buffers.contains(f) || media.contains(f) || diffs.contains(f));
            pane.files.dedup();
            pane.normalize_tab_order();
        }
        for id in &buffers {
            if !live.panes.iter().any(|p| p.has(id)) {
                live.panes[0].files.push(id.clone());
            }
        }
        for id in &media {
            if !live.panes.iter().any(|p| p.has(id)) {
                live.panes[0].files.push(id.clone());
            }
        }
        for id in &diffs {
            if !live.panes.iter().any(|p| p.has(id)) {
                let at = live.panes.iter().position(|p| p.id == active).unwrap_or(0);
                live.panes[at].files.push(id.clone());
            }
        }
        if live.pane(&live.active_pane).is_none() {
            live.active_pane = "editor".to_owned();
        }
        self.sync_views(cx);
        if let Some(pane) = self.active_pane_id().map(str::to_owned)
            && let Some(buffer) = self.buffer_in(cx, &pane)
        {
            self.claim_view(cx, &pane, &buffer);
        }
    }

    /// A view for every buffer of every pane; none for a buffer that left the pane.
    fn sync_views(&mut self, cx: &mut Cx) {
        // The views that are not needed any more.
        let live = self.live().expect("live");
        let mut stale: Vec<(String, String)> = Vec::new();
        for pane in &live.panes {
            for (buffer, _) in &pane.views {
                if !pane.has(buffer) || live.buffer(buffer).is_none() {
                    stale.push((pane.id.clone(), buffer.clone()));
                }
            }
        }
        for (pane_id, buffer) in stale {
            let live = self.live_mut().expect("live");
            let Some(pane) = live.pane_mut(&pane_id) else { continue };
            let Some(at) = pane.views.iter().position(|(b, _)| *b == buffer) else { continue };
            let (_, view) = pane.views.remove(at);
            let siblings: Vec<Entity<ViewSlot>> = live.panes.iter().filter_map(|p| p.view(&buffer)).collect();
            let editor = live.buffer(&buffer).map(|b| b.editor);
            release_view(cx, editor, view, &siblings);
        }
        // The views that are missing: the first view of a buffer holds the editor's state; a
        // later one starts where it is, so a split begins at the same line.
        loop {
            let live = self.live().expect("live");
            let missing = live.panes.iter().find_map(|p| {
                p.files
                    .iter()
                    .find(|f| live.buffer(f).is_some() && p.view(f).is_none())
                    .map(|f| (p.id.clone(), f.clone()))
            });
            let Some((pane_id, buffer)) = missing else { break };
            let editor = live.buffer(&buffer).expect("the buffer exists").editor;
            let others_live = live.panes.iter().filter_map(|p| p.view(&buffer)).any(|v| cx.read(&v, |m| m.live));
            let state = cx.read(&editor, |e| e.view_state());
            let view = cx.new_entity(ViewSlot { state, live: !others_live });
            self.live_mut().expect("live").pane_mut(&pane_id).expect("the pane exists").views.push((buffer, view));
        }
    }

    /// The editor holds the carets and scroll of `pane`'s view of `buffer`: the state that was
    /// in it goes back to the view it belonged to.
    pub(crate) fn claim_view(&mut self, cx: &mut Cx, pane: &str, buffer: &str) {
        let Some(live) = self.live() else { return };
        let Some(editor) = live.buffer(buffer).map(|b| b.editor) else { return };
        let Some(mine) = live.pane(pane).and_then(|p| p.view(buffer)) else { return };
        if cx.read(&mine, |m| m.live) {
            return;
        }
        let holder =
            live.panes.iter().filter(|p| p.id != pane).filter_map(|p| p.view(buffer)).find(|v| cx.read(v, |m| m.live));
        if let Some(old) = holder {
            let state = cx.read(&editor, |e| e.view_state());
            cx.update(&old, |m, _| {
                m.state = state;
                m.live = false;
            });
        }
        let state = cx.read(&mine, |m| m.state.clone());
        cx.update(&editor, |e, _| e.swap_view_state(state));
        cx.update(&mine, |m, _| m.live = true);
    }

    /// Moves what `pane` holds into the pane before it, and removes the pane.
    fn merge_pane(&mut self, cx: &mut Cx, id: &str) {
        let live = self.live_mut().expect("live");
        let Some(at) = live.panes.iter().position(|p| p.id == id) else { return };
        let pane = live.panes.remove(at);
        let target = at.saturating_sub(1).min(live.panes.len() - 1);
        for f in &pane.files {
            if !live.panes[target].has(f) {
                live.panes[target].files.push(f.clone());
            }
            if pane.is_pinned(f) {
                live.panes[target].pinned.insert(f.clone());
            }
        }
        live.panes[target].normalize_tab_order();
        let target_id = live.panes[target].id.clone();
        if live.active_pane == id {
            live.active_pane = target_id;
        }
        live.release_pane(cx, pane);
    }

    // ---- making the active pane ----

    /// Makes `pane` the one the keys act on and moves the focus into it.
    pub(crate) fn activate_pane(&mut self, cx: &mut Cx, pane: &str) {
        let Some(live) = self.live_mut() else { return };
        if live.pane(pane).is_none() {
            return;
        }
        live.active_pane = pane.to_owned();
        live.pending_focus = Some((pane.to_owned(), 3));
        cx.update(&self.dock, |d, _| d.show(pane));
        self.phone_follow(pane);
        self.sync_panes(cx);
        self.focus_pane(cx, pane);
        self.close_armed = None;
    }

    /// The focus goes to the text area (or media view) of the pane's file, or into the panel when it is empty.
    pub(crate) fn focus_pane(&mut self, cx: &mut Cx, pane: &str) {
        if let Some(b) = self.buffer_in(cx, pane) {
            cx.request_focus(ids::editor_in(pane, &b));
        } else if let Some(m) = self.live().and_then(|l| l.pane_media(cx, pane)) {
            cx.request_focus(ids::media_in(pane, &m));
        } else {
            cx.request_focus_in(dock_panel_id(App::dock_id(), pane));
        }
    }

    /// Opens (or shows) tab `id` in the active pane.
    pub(crate) fn activate_tab(&mut self, cx: &mut Cx, id: &str) {
        if self.live().is_none() {
            return;
        }
        // Leaving a tab saves it (auto save), so the file on disk is what the next tab's work sees.
        if self.active_buffer_id(cx).is_some_and(|current| current != id) {
            self.auto_save_flush(cx);
        }
        let live = self.live_mut().expect("live");
        let pane_id = live.active().id.clone();
        // A file that is opened is shown: on a phone its editor takes the screen.
        self.phone_follow(&pane_id);
        let live = self.live_mut().expect("live");
        let pane = live.pane_mut(&pane_id).expect("the active pane exists");
        if !pane.has(id) {
            pane.files.push(id.to_owned());
        }
        let tabs = pane.tabs;
        live.pending_focus = Some((pane_id.clone(), 3));
        cx.update(&tabs, |t, _| t.active = id.to_owned());
        self.sync_panes(cx);
        let is_media = self.live().is_some_and(|l| l.media(id).is_some());
        if is_media {
            cx.request_focus(ids::media_in(&pane_id, id));
        } else {
            self.claim_view(cx, &pane_id, id);
            cx.request_focus(ids::editor_in(&pane_id, id));
        }
        self.close_armed = None;
    }

    /// Pins tab `id` in `pane_id`, moving it to the end of the pinned section at the start of the strip.
    pub(crate) fn pin_tab(&mut self, cx: &mut Cx, pane_id: &str, id: &str) {
        let Some(live) = self.live_mut() else { return };
        let Some(pane) = live.pane_mut(pane_id) else { return };
        if !pane.has(id) {
            return;
        }
        if pane.is_pinned(id) {
            self.say(format!("{id} is already pinned"));
            return;
        }
        if let Some(pos) = pane.files.iter().position(|f| f == id) {
            let item = pane.files.remove(pos);
            let insert_at = pane.files.iter().take_while(|f| pane.pinned.contains(*f)).count();
            pane.files.insert(insert_at, item);
        }
        pane.pinned.insert(id.to_owned());
        self.say(format!("Pinned {id}"));
        cx.notify();
    }

    /// Unpins tab `id` in `pane_id`, moving it right after the remaining pinned tabs.
    pub(crate) fn unpin_tab(&mut self, cx: &mut Cx, pane_id: &str, id: &str) {
        let Some(live) = self.live_mut() else { return };
        let Some(pane) = live.pane_mut(pane_id) else { return };
        if !pane.has(id) {
            return;
        }
        if !pane.pinned.remove(id) {
            self.say(format!("{id} is not pinned"));
            return;
        }
        if let Some(pos) = pane.files.iter().position(|f| f == id) {
            let item = pane.files.remove(pos);
            let insert_at = pane.files.iter().take_while(|f| pane.pinned.contains(*f)).count();
            pane.files.insert(insert_at, item);
        }
        self.say(format!("Unpinned {id}"));
        cx.notify();
    }

    /// Whether tab `id` is pinned in `pane_id`.
    pub fn is_tab_pinned(&self, pane_id: &str, id: &str) -> bool {
        self.live().and_then(|l| l.pane(pane_id)).is_some_and(|p| p.is_pinned(id))
    }

    /// Takes tab `id` out of a pane; the next tab opens. The buffer stays. Returns whether the
    /// pane has no tabs left, after removing a pane that is not the first.
    pub(crate) fn remove_tab(&mut self, cx: &mut Cx, pane_id: &str, id: &str) {
        let live = self.live_mut().expect("live");
        let Some(pane) = live.pane_mut(pane_id) else { return };
        let Some(at) = pane.files.iter().position(|f| f == id) else { return };
        pane.files.remove(at);
        pane.pinned.remove(id);
        let tabs = pane.tabs;
        let next = pane.files.get(at.min(pane.files.len().saturating_sub(1))).cloned();
        let was_open = cx.read(&tabs, |t| t.active == id);
        if was_open {
            cx.update(&tabs, |t, _| t.active = next.clone().unwrap_or_default());
        }
        let empty = self.live().and_then(|l| l.pane(pane_id)).is_some_and(|p| p.files.is_empty());
        if empty && pane_id != "editor" {
            // The last tab of an extra editor takes the panel with it.
            self.remove_editor_panel(cx, pane_id);
        } else {
            self.sync_panes(cx);
        }
    }

    /// Takes an extra editor panel out of the layout. Its tabs go to the pane before it.
    pub(crate) fn remove_editor_panel(&mut self, cx: &mut Cx, id: &str) {
        if id == "editor" {
            return;
        }
        let was_active = self.live().is_some_and(|l| l.active_pane == id);
        cx.update(&self.dock, |d, _| d.remove_panel(id));
        self.sync_panes(cx);
        if was_active && let Some(pane) = self.active_pane_id().map(str::to_owned) {
            self.activate_pane(cx, &pane);
        }
    }

    // ---- commands ----

    /// "Split editor right" and "Split editor down": a new editor panel beside the active one,
    /// with the active file open in it.
    pub(crate) fn split_editor(&mut self, cx: &mut Cx, side: DockSide) {
        let from = self.live().map(|l| l.active().id.clone());
        self.split_editor_panel(cx, from, side);
    }

    /// The same for the panel `from` (the "Split right" and "Split down" of the menu of an editor panel).
    pub(crate) fn split_editor_panel(&mut self, cx: &mut Cx, from: Option<String>, side: DockSide) {
        self.split_editor_panel_with_file(cx, from, None, side);
    }

    /// Splits `from` on `side`, opening `file` in the new editor panel (or `from`'s active buffer when `None`).
    pub(crate) fn split_editor_panel_with_file(
        &mut self,
        cx: &mut Cx,
        from: Option<String>,
        file: Option<String>,
        side: DockSide,
    ) {
        let Some(live) = self.live() else {
            self.say("Open a folder before splitting the editor");
            return;
        };
        if live.panes.len() >= MOST_EDITORS {
            self.say(format!("There are {MOST_EDITORS} editors already"));
            return;
        }
        let Some(from) = from.filter(|f| live.pane(f).is_some()) else { return };
        let Some(id) = (2..=MOST_EDITORS).map(editor_panel_id).find(|id| live.pane(id).is_none()) else { return };
        let file =
            file.filter(|f| live.buffer(f).is_some() || live.media(f).is_some()).or_else(|| self.buffer_in(cx, &from));
        // On a narrow screen two columns do not hold code: the new editor goes below.
        let width = cx.rect_of(App::dock_id()).map_or(f32::INFINITY, |r| r.w);
        let side = match side {
            DockSide::Left | DockSide::Right if width < NARROW => DockSide::Bottom,
            other => other,
        };
        cx.update(&self.dock, |d, _| {
            d.show(&from);
            d.add_panel(&id, &from, side);
        });
        if !cx.read(&self.dock, |d| d.layout.panel_ids().contains(&id)) {
            self.say("The editor could not be split");
            return;
        }
        let mut pane = Pane::new(cx, &id);
        pane.split = Some((from, side));
        if let Some(file) = file {
            pane.files.push(file.clone());
            cx.update(&pane.tabs, |t, _| t.active = file);
        }
        self.live_mut().expect("live").panes.push(pane);
        self.activate_pane(cx, &id);
        self.say(format!(
            "Split the editor: {}",
            match side {
                DockSide::Right => "new editor on the right",
                DockSide::Left => "new editor on the left",
                DockSide::Bottom => "new editor below",
                DockSide::Top => "new editor above",
            }
        ));
    }

    /// The editors in the order they are laid out and the place of the active one in it.
    fn editor_cycle(&self, cx: &Cx) -> (Vec<String>, usize) {
        let order = self.editors_in_order(cx);
        let here = self.active_pane_id().and_then(|a| order.iter().position(|id| id == a)).unwrap_or(0);
        (order, here)
    }

    /// "Focus next editor" and "Focus previous editor".
    pub(crate) fn focus_editor_step(&mut self, cx: &mut Cx, step: isize) {
        let (order, here) = self.editor_cycle(cx);
        if order.len() < 2 {
            self.say("There is only one editor");
            return;
        }
        let next = (here as isize + step).rem_euclid(order.len() as isize) as usize;
        self.activate_pane(cx, &order[next].clone());
    }

    /// Ctrl+1, Ctrl+2, Ctrl+3: the focus goes to the editor with that number (its title).
    pub(crate) fn focus_editor_number(&mut self, cx: &mut Cx, n: usize) {
        let id = editor_panel_id(n);
        if self.live().is_some_and(|l| l.pane(&id).is_some()) {
            self.activate_pane(cx, &id);
        } else {
            self.say(format!("There is no editor {n}"));
        }
    }

    /// "Move editor to next panel": the open file leaves this editor for the next one in the layout.
    pub(crate) fn move_editor(&mut self, cx: &mut Cx) {
        let (order, here) = self.editor_cycle(cx);
        let Some(from) = self.active_pane_id().map(str::to_owned) else { return };
        let Some(file) = self.buffer_in(cx, &from) else {
            self.say("There is no open file to move");
            return;
        };
        if order.len() < 2 {
            self.say("There is no other editor to move the file to: split the editor first");
            return;
        }
        let to = order[(here + 1) % order.len()].clone();
        let live = self.live_mut().expect("live");
        let target = live.pane_mut(&to).expect("the next editor exists");
        if !target.has(&file) {
            target.files.push(file.clone());
        }
        let tabs = target.tabs;
        cx.update(&tabs, |t, _| t.active = file.clone());
        self.remove_tab(cx, &from, &file);
        // The target may be the pane that was merged away; the file is where it is now.
        let to = if self.live().is_some_and(|l| l.pane(&to).is_some()) { to } else { "editor".to_owned() };
        self.activate_pane(cx, &to);
        self.say(format!("Moved {file} to {}", pane_title(&to)));
    }

    /// "Close editor panel": the active editor goes away, its files move to the editor before it.
    pub(crate) fn close_editor_panel(&mut self, cx: &mut Cx) {
        let Some(id) = self.active_pane_id().map(str::to_owned) else { return };
        if id == "editor" {
            self.say("The first editor stays; close its files with Ctrl+W");
            return;
        }
        self.remove_editor_panel(cx, &id);
        self.say(format!("Closed {}", pane_title(&id)));
    }

    /// The rail's Editor button: shows every editor panel, or hides them all.
    pub(crate) fn toggle_editors(&mut self, cx: &mut Cx) {
        let all: Vec<String> = cx
            .read(&self.dock, |d| d.layout.panel_ids())
            .into_iter()
            .filter(|id| editor_number(id).is_some())
            .collect();
        if self.editors_open(cx) {
            cx.update(&self.dock, |d, _| all.iter().for_each(|id| d.hide(id)));
            // The focus must not stay in a panel that is gone.
            if let Some(tree) = self.live().map(|_| ids::tree()) {
                cx.request_focus(tree);
            }
        } else {
            cx.update(&self.dock, |d, _| all.iter().for_each(|id| d.show(id)));
            if let Some(pane) = self.active_pane_id().map(str::to_owned) {
                self.focus_pane(cx, &pane);
            }
        }
    }
}

/// "Editor" or "Editor 2": the title of the panel.
pub fn pane_title(id: &str) -> String {
    match editor_number(id) {
        Some(n) if n >= 2 => format!("Editor {n}"),
        _ => "Editor".to_owned(),
    }
}
