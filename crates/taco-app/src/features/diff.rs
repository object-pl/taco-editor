//! The diff view in the application: "Compare with saved" for the active buffer against its file,
//! and "Changes (git)", the files git reports with a diff tab for each.
//!
//! A diff opens as a tab next to the buffers. Its sources:
//!
//! | Source | Old side | New side | Actions of a hunk |
//! |--------|----------|----------|-------------------|
//! | saved | the file on disk | the buffer | Revert |
//! | working tree | the index (HEAD when the file is not in it) | the buffer, or the file | Stage, Revert |
//! | staged | HEAD | the index | none |
//!
//! Revert puts the old lines of the hunk back in the buffer (an undoable edit) or, when the file
//! is not open, in the file. Stage applies the hunk alone to the index with `git apply
//! --cached`. The widget is `taco_ui::widgets::diff_view`; this module chooses the sides and
//! runs the actions.

use std::path::Path;
use std::rc::Rc;

use rustaco_core::{Edit, Rope};
#[cfg(feature = "grammars")]
use taco_render::Color;
use taco_ui::widgets::{
    DiffHandles, DiffModel, HunkAction, ListState, PanelHeader, RowContent, Spans, Tab, TabsLook, TabsState, diff_view,
    icon_button, list, tabs_in,
};
use taco_ui::{Cx, Element, Entity, Id, Theme, div, text};

use super::{EditorExt, ExtMsg};
use crate::app::{App, Msg, ids, send};
use crate::gitcli::{self, Entry};
use crate::icons::{ExtraIcon, Icon, SIZE_SMALL, extra_icon_sized, icon_sized};
use crate::panels::Panel;
#[cfg(feature = "grammars")]
use crate::syntax::{language_id, style_table};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Saved,
    WorkingTree,
    Staged,
}

impl Source {
    fn key(self) -> &'static str {
        match self {
            Source::Saved => "saved",
            Source::WorkingTree => "tree",
            Source::Staged => "staged",
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Source::Saved => "saved",
            Source::WorkingTree => "changes",
            Source::Staged => "staged",
        }
    }
}

/// What a hunk action does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkOp {
    Revert,
    Stage,
}

pub(crate) struct DiffTab {
    pub id: String,
    pub title: String,
    pub path: String,
    pub source: Source,
    pub model: Rc<DiffModel>,
    pub handles: DiffHandles,
    /// The version of the buffer the model was made from.
    pub seen: Option<u64>,
}

pub(crate) struct ChangeList {
    pub entries: Vec<Entry>,
    pub list: Entity<ListState>,
    pub error: Option<String>,
}

/// The tab id of a diff.
fn tab_id(source: Source, path: &str) -> String {
    format!("diff:{}:{path}", source.key())
}

fn view_id(tab: &str) -> Id {
    Id::new("diff").with(tab)
}

#[cfg(feature = "grammars")]
fn color_of(rgba: u32) -> Color {
    let [r, g, b, a] = rgba.to_be_bytes();
    Color::rgba(r, g, b, a)
}

/// Without the grammars (the browser build) a diff has no syntax colours.
#[cfg(not(feature = "grammars"))]
pub(crate) fn spans_of(_path: &str, _text: &str, _theme: &Theme) -> Spans {
    Vec::new()
}

/// Syntax colours for each line of `text`, empty for a file without a grammar or a very large one.
#[cfg(feature = "grammars")]
pub(crate) fn spans_of(path: &str, text: &str, theme: &Theme) -> Spans {
    let first = text.lines().next().unwrap_or("");
    let Some(def) = language_id(path, first).and_then(rustaco_syntax::by_id) else { return Vec::new() };
    let rope = Rope::from_str(text);
    if rope.len_chars() > 400_000 {
        return Vec::new();
    }
    let Ok(mut syntax) = rustaco_syntax::Syntax::new(def) else { return Vec::new() };
    syntax.parse(&rope);
    let highlights = syntax.highlight(&rope, 0..rope.len_lines());
    let styles = style_table(theme);
    (0..rope.len_lines())
        .map(|l| {
            highlights
                .line(l)
                .iter()
                .filter(|s| s.style != 0)
                .filter_map(|s| styles.get(s.style as usize).map(|st| (s.start..s.end, color_of(st.color))))
                .collect()
        })
        .collect()
}

impl App {
    fn workspace_root(&self) -> Option<&Path> {
        self.slots.get(self.active)?.root.as_deref()
    }

    fn disk_text(&self, path: &str) -> Option<String> {
        let bytes = self.slots.get(self.active)?.ws.read(Path::new(path)).ok()?;
        String::from_utf8(bytes).ok()
    }

    fn buffer_text(&self, cx: &Cx, path: &str) -> Option<(String, u64)> {
        let b = self.live()?.buffer(path)?;
        Some(cx.read(&b.editor, |e| (e.doc.text(), e.doc.model().version())))
    }

    /// The two sides of a diff, and the version of the buffer the new side came from.
    fn sides(&self, cx: &Cx, source: Source, path: &str) -> Result<(String, String, Option<u64>), String> {
        match source {
            Source::Saved => {
                let (new, version) = self.buffer_text(cx, path).ok_or("The file is not open")?;
                let old = self.disk_text(path).unwrap_or_default();
                Ok((old, new, Some(version)))
            }
            Source::WorkingTree => {
                let (root, rel) = self
                    .slots
                    .get(self.active)
                    .and_then(|s| s.resolve_local_root_and_rel(path))
                    .ok_or("Git needs a folder on this device")?;
                let old =
                    gitcli::show(root, &rel, false).or_else(|| gitcli::show(root, &rel, true)).unwrap_or_default();
                match self.buffer_text(cx, path) {
                    Some((new, version)) => Ok((old, new, Some(version))),
                    None => Ok((old, self.disk_text(path).unwrap_or_default(), None)),
                }
            }
            Source::Staged => {
                let (root, rel) = self
                    .slots
                    .get(self.active)
                    .and_then(|s| s.resolve_local_root_and_rel(path))
                    .ok_or("Git needs a folder on this device")?;
                let old = gitcli::show(root, &rel, true).unwrap_or_default();
                let new = gitcli::show(root, &rel, false).unwrap_or_default();
                Ok((old, new, None))
            }
        }
    }

    fn build_model(&self, cx: &Cx, source: Source, path: &str) -> Result<(DiffModel, Option<u64>), String> {
        let (old, new, version) = self.sides(cx, source, path)?;
        let (old_spans, new_spans) = (spans_of(path, &old, &cx.theme), spans_of(path, &new, &cx.theme));
        Ok((DiffModel::new(&old, &new).with_spans(old_spans, new_spans), version))
    }

    /// The actions of the hunks of a source, which send a message to the application.
    fn hunk_actions(&self, source: Source, tab: &str) -> Vec<HunkAction> {
        let q = self.queue;
        let make = |label: &str, op: HunkOp| {
            let tab = tab.to_owned();
            HunkAction::new(label, move |cx, hunk| {
                send(cx, q, Msg::Ext(ExtMsg::HunkAction { tab: tab.clone(), op, hunk }))
            })
        };
        match source {
            Source::Saved => vec![make("Revert", HunkOp::Revert)],
            Source::WorkingTree => vec![make("Stage", HunkOp::Stage), make("Revert", HunkOp::Revert)],
            Source::Staged => Vec::new(),
        }
    }

    pub(crate) fn compare_with_saved(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else {
            self.say("Open a file to compare it with the saved version");
            return;
        };
        self.open_diff(cx, Source::Saved, &path);
    }

    /// Opens (or refreshes and shows) the diff tab for `path`.
    fn open_diff(&mut self, cx: &mut Cx, source: Source, path: &str) {
        let (model, seen) = match self.build_model(cx, source, path) {
            Ok(m) => m,
            Err(e) => {
                self.say(e);
                return;
            }
        };
        let id = tab_id(source, path);
        let name = path.rsplit('/').next().unwrap_or(path);
        let title = format!("{name} ({})", source.suffix());
        let Some(live) = self.live() else { return };
        let (ext, tabs_entity) = (live.ext, live.active().tabs);
        let model = Rc::new(model);
        let known = cx.read(&ext, |s| s.diffs.iter().position(|d| d.id == id));
        match known {
            Some(i) => cx.update(&ext, |s, _| {
                let d = &mut s.diffs[i];
                d.model = model.clone();
                d.seen = seen;
            }),
            None => {
                let handles = DiffHandles::new(cx);
                let tab = DiffTab {
                    id: id.clone(),
                    title,
                    path: path.to_owned(),
                    source,
                    model: model.clone(),
                    handles,
                    seen,
                };
                cx.update(&ext, |s, _| s.diffs.push(tab));
            }
        }
        cx.update(&tabs_entity, |t, _| t.active = id.clone());
        cx.request_focus(view_id(&id).with("body"));
        if model.is_empty() {
            self.say(format!("{path}: no differences"));
        } else {
            let (a, r) = model.stats();
            self.say(format!("{path}: {} changes, +{a} -{r}", model.hunk_count()));
        }
    }

    /// Lists the files git reports and shows them in the bottom panel.
    pub(crate) fn show_changes(&mut self, cx: &mut Cx) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        let active_file = self.active_buffer_id(cx);
        let root_and_prefix = self.slots.get(self.active).and_then(|slot| {
            let multi = slot.is_multi_root();
            if let Some(id) = active_file.as_deref()
                && let Some((idx, _)) = crate::fs::resolve_in_folders(&slot.folders, id)
                && let Some(folder) = slot.folders.get(idx)
                && let Some(root) = folder.root.as_deref()
            {
                return Some((root.to_owned(), multi.then(|| format!("{}/", folder.key))));
            }
            let root = slot.root.as_deref()?.to_owned();
            let prefix = multi.then(|| format!("{}/", slot.folders[0].key));
            Some((root, prefix))
        });
        let result = match root_and_prefix {
            Some((root, prefix)) => gitcli::status(&root).map(|mut entries| {
                if let Some(prefix) = prefix {
                    for e in &mut entries {
                        e.path = format!("{prefix}{}", e.path);
                    }
                }
                entries
            }),
            None => Err("Git needs a folder on this device".to_owned()),
        };
        let (entries, error) = match result {
            Ok(e) => (e, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        let list = cx.new_entity(ListState { selected: Some(0), ..ListState::default() });
        let message = match &error {
            Some(e) => format!("Changes: {e}"),
            None if entries.is_empty() => "No changes".to_owned(),
            None => format!("{} changed files", entries.len()),
        };
        if let Some(old) = cx.update(&ext, |s, _| s.changes.replace(ChangeList { entries, list, error })) {
            cx.remove(old.list);
        }
        self.show_panel(cx, Panel::Changes);
        self.focus_panel(cx, Panel::Changes);
        self.say(message);
    }

    pub(crate) fn open_change(&mut self, cx: &mut Cx, i: usize) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        let Some(e) = cx.read(&ext, |s| s.changes.as_ref().and_then(|c| c.entries.get(i).cloned())) else { return };
        let source = if e.untracked() || e.unstaged() { Source::WorkingTree } else { Source::Staged };
        self.open_diff(cx, source, &e.path);
    }

    pub(crate) fn hunk_action(&mut self, cx: &mut Cx, tab: &str, op: HunkOp, hunk: usize) {
        let Some(live) = self.live() else { return };
        let ext = live.ext;
        let Some((model, source, path)) = cx
            .read(&ext, |s| s.diffs.iter().find(|d| d.id == tab).map(|d| (d.model.clone(), d.source, d.path.clone())))
        else {
            return;
        };
        if hunk >= model.hunk_count() {
            return;
        }
        let result = match op {
            HunkOp::Revert => self.revert_hunk(cx, &model, &path, hunk),
            HunkOp::Stage => {
                match (self.slots.get(self.active).and_then(|s| s.resolve_local_root_and_rel(&path)), source) {
                    (Some((root, rel)), Source::WorkingTree) => {
                        // The patch names the file; the model's old side is the index's.
                        gitcli::stage_patch(root, &model.hunk_patch(hunk, &rel))
                    }
                    _ => Err("Only changes of the working tree can be staged".to_owned()),
                }
            }
        };
        match result {
            Ok(()) => {
                self.say(match op {
                    HunkOp::Revert => format!("Reverted change {} in {path}", hunk + 1),
                    HunkOp::Stage => format!("Staged change {} in {path}", hunk + 1),
                });
                self.refresh_diff(cx, tab);
            }
            Err(e) => self.say(format!("Could not change {path}: {e}")),
        }
    }

    /// Puts the old lines of a hunk back in the buffer, or in the file when it is not open.
    fn revert_hunk(&mut self, cx: &mut Cx, model: &DiffModel, path: &str, hunk: usize) -> Result<(), String> {
        let (range, with) = model.revert_edit(hunk);
        if let Some(b) = self.live().and_then(|l| l.buffer(path)) {
            let editor = b.editor;
            // The diff may be older than the text; refuse rather than edit the wrong place.
            if cx.read(&editor, |e| e.doc.text()) != model.new_text() {
                return Err("The buffer changed since the diff was made; it is refreshed now".to_owned());
            }
            cx.update(&editor, |e, _| e.doc.apply_edits(vec![Edit::new(range.start, range.end, with)]));
            return Ok(());
        }
        let mut rope = Rope::from_str(&self.disk_text(path).ok_or("The file cannot be read")?);
        if rope != model.new_text() {
            return Err("The file changed since the diff was made; it is refreshed now".to_owned());
        }
        rope.remove(range.clone());
        rope.insert(range.start, &with);
        let slot = self.slots.get(self.active).ok_or("no workspace")?;
        slot.ws.write(Path::new(path), rope.to_string().as_bytes()).map_err(|e| e.to_string())
    }

    fn refresh_diff(&mut self, cx: &mut Cx, tab: &str) {
        let Some(live) = self.live() else { return };
        let ext = live.ext;
        let Some((source, path)) =
            cx.read(&ext, |s| s.diffs.iter().find(|d| d.id == tab).map(|d| (d.source, d.path.clone())))
        else {
            return;
        };
        if let Ok((model, seen)) = self.build_model(cx, source, &path) {
            let model = Rc::new(model);
            cx.update(&ext, |s, _| {
                if let Some(d) = s.diffs.iter_mut().find(|d| d.id == tab) {
                    d.model = model;
                    d.seen = seen;
                }
            });
        }
    }

    /// Keeps the shown diff in step with the buffer it reads.
    pub(crate) fn diff_upkeep(&mut self, cx: &mut Cx) {
        let Some(live) = self.live() else { return };
        let ext = live.ext;
        let Some(active) = self.displayed_tab(cx, &live.active().id) else { return };
        let stale = cx.read(&ext, |s| {
            let d = s.diffs.iter().find(|d| d.id == active)?;
            let version = self.live()?.buffer(&d.path).map(|b| cx.read(&b.editor, |e| e.doc.model().version()));
            (d.source != Source::Staged && version.is_some() && version != d.seen).then(|| d.id.clone())
        });
        if let Some(tab) = stale {
            self.refresh_diff(cx, &tab);
        }
    }

    pub(crate) fn close_diff(&mut self, cx: &mut Cx, id: &str) -> bool {
        let Some(live) = self.live() else { return false };
        let ext = live.ext;
        let Some(i) = cx.read(&ext, |s| s.diffs.iter().position(|d| d.id == id)) else { return false };
        // The strips that have it open show another tab; the active one takes the focus there.
        let active_pane = live.active().id.clone();
        let strips: Vec<(String, Entity<TabsState>, Option<String>)> = live
            .panes
            .iter()
            .filter(|p| p.has(id))
            .map(|p| {
                let next = p.files.iter().find(|f| *f != id).cloned();
                (p.id.clone(), p.tabs, next)
            })
            .collect();
        let tab = cx.update(&ext, |s, _| s.diffs.remove(i));
        tab.handles.release(cx);
        let mut focus = None;
        for (pane, tabs, next) in strips {
            if cx.read(&tabs, |t| t.active == id) {
                cx.update(&tabs, |t, _| t.active = next.clone().unwrap_or_default());
                if pane == active_pane {
                    focus = Some(match next.filter(|n| self.live().is_some_and(|l| l.buffer(n).is_some())) {
                        Some(n) => ids::editor_in(&pane, &n),
                        None => ids::tree(),
                    });
                }
            }
            if let Some(p) = self.live_mut().and_then(|l| l.pane_mut(&pane)) {
                p.files.retain(|f| f != id);
                p.pinned.remove(id);
            }
        }
        if let Some(focus) = focus {
            cx.request_focus(focus);
        }
        true
    }

    /// The id of the tab the strip of `pane` shows as open: the one named in its state, else its
    /// first (the strip does the same when the state names no open tab).
    fn displayed_tab(&self, cx: &Cx, pane: &str) -> Option<String> {
        let live = self.live()?;
        let active = cx.read(&live.pane(pane)?.tabs, |t| t.active.clone());
        let items = self.pane_items(cx, pane);
        if items.iter().any(|t| t.id == active) { Some(active) } else { items.first().map(|t| t.id.clone()) }
    }

    /// Closes the diff tab that is showing in the active editor, for Ctrl+W.
    pub(crate) fn close_active_diff(&mut self, cx: &mut Cx) -> bool {
        let Some(pane) = self.active_pane_id().map(str::to_owned) else { return false };
        let Some(shown) = self.displayed_tab(cx, &pane) else { return false };
        self.close_diff(cx, &shown)
    }

    pub(crate) fn diff_tab_items(&self, cx: &Cx) -> Vec<Tab> {
        let Some(live) = self.live() else { return Vec::new() };
        cx.read(&live.ext, |s| s.diffs.iter().map(|d| Tab::new(&d.id, &d.title)).collect())
    }

    /// The editor area with a diff in it, when the active tab is a diff.
    pub(crate) fn diff_area(&self, cx: &mut Cx, pane: &str) -> Option<Element> {
        let live = self.live()?;
        let active = self.displayed_tab(cx, pane)?;
        let (title, handles, model, source) = cx.read(&live.ext, |s| {
            s.diffs.iter().find(|d| d.id == active).map(|d| (d.title.clone(), d.handles, d.model.clone(), d.source))
        })?;
        let actions = self.hunk_actions(source, &active);
        let content = diff_view(cx, view_id(&active), &title, &handles, &model, &actions);
        let q = self.queue;
        let owner = pane.to_owned();
        let close = Rc::new(move |cx: &mut Cx, id: &str| send(cx, q, Msg::CloseIn(owner.clone(), id.to_owned())));
        let items = self.pane_items(cx, pane);
        let look = TabsLook {
            quiet: live.panes.len() > 1 && live.active().id != pane,
            label: if pane == "editor" {
                "Open files".to_owned()
            } else {
                format!("Open files in {}", crate::editors::pane_title(pane))
            },
        };
        let strip = tabs_in(cx, ids::tabs_in(pane), &live.pane(pane)?.tabs, &items, Some(close), None, content, &look);
        Some(div().col().child(strip.grow(1.0)).clip())
    }

    pub(crate) fn changes_count(&self, cx: &Cx) -> usize {
        self.live().map_or(0, |l| cx.read(&l.ext, |s| s.changes.as_ref().map_or(0, |c| c.entries.len())))
    }

    /// The title of the changes panel.
    pub(crate) fn changes_title(&self, cx: &Cx) -> Option<String> {
        let live = self.live()?;
        let branch = self.workspace_root().and_then(gitcli::branch);
        let count = cx.read(&live.ext, |s| s.changes.as_ref().map(|c| c.entries.len()));
        match (branch, count) {
            (Some(b), Some(n)) => Some(format!("{b} · {n} changes")),
            (Some(b), None) => Some(b),
            (None, Some(n)) => Some(format!("Changes {n}")),
            (None, None) => None,
        }
    }

    pub(crate) fn changes_parts(&self, cx: &mut Cx) -> (PanelHeader, Element) {
        let t = cx.theme.clone();
        let q = self.queue;
        let refresh = icon_button(
            cx,
            Id::new("changes-refresh"),
            "Refresh changes",
            24.0,
            None,
            extra_icon_sized(ExtraIcon::Refresh, t.text_muted, SIZE_SMALL),
            move |cx| send(cx, q, Msg::Command("git.changes")),
        );
        let mut header =
            PanelHeader::new("Source control").icon(icon_sized(Icon::Changes, t.text, SIZE_SMALL)).action(refresh);
        if let Some(title) = self.changes_title(cx) {
            header = header.counter(title);
        }
        (header, self.changes_body(cx))
    }

    pub(crate) fn changes_body(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let Some(live) = self.live() else { return div() };
        let Some((entries, state, error)) =
            cx.read(&live.ext, |s| s.changes.as_ref().map(|c| (c.entries.clone(), c.list, c.error.clone())))
        else {
            return div().col().p(12.0).child(text(
                "Run Source control: Changes (git) to list the changed files.",
                t.ui_text(),
                t.text_muted,
            ));
        };
        if let Some(e) = error {
            return div().col().p(12.0).child(text(e, t.ui_text(), t.note).wrapped());
        }
        if entries.is_empty() {
            return div().col().p(12.0).child(text(
                "No changes: the working tree matches the index and HEAD.",
                t.ui_text(),
                t.text_muted,
            ));
        }
        let rows = Rc::new(entries);
        let source = rows.clone();
        list(
            cx,
            Id::new("changes-list"),
            "Changed files",
            &state,
            rows.len(),
            t.row_height(),
            move |cx, i, _| {
                let t = &cx.theme;
                let e = &source[i];
                let what = e.describe();
                let (letter, staged) = e.badge();
                let (dir, file) = e.path.rsplit_once('/').unwrap_or(("", e.path.as_str()));
                let badge_color = if staged {
                    t.cue
                } else if e.untracked() {
                    t.text_muted
                } else {
                    t.note
                };
                let mut left =
                    div().row().items_center().gap(8.0).grow(1.0).clip().child(text(file, t.ui_text(), t.text));
                if !dir.is_empty() {
                    left = left.child(text(dir, t.small_mono(), t.text_muted));
                }
                RowContent {
                    element: div()
                        .row()
                        .items_center()
                        .justify_between()
                        .gap(12.0)
                        .px(10.0)
                        .grow(1.0)
                        .child(left)
                        .child(
                            div()
                                .row()
                                .items_center()
                                .gap(8.0)
                                .no_shrink()
                                .child(text(&what, t.small_mono(), t.text_muted))
                                .child(
                                    div()
                                        .row()
                                        .items_center()
                                        .justify_center()
                                        .w(18.0)
                                        .h(16.0)
                                        .bg(t.raised)
                                        .border(t.line)
                                        .child(text(letter.to_string(), t.small_mono().weight(600), badge_color)),
                                ),
                        ),
                    label: format!("{what}: {}", e.path),
                }
            },
            Some(Rc::new(move |cx, i| send(cx, q, Msg::Ext(ExtMsg::OpenChange(i))))),
        )
        .grow(1.0)
    }
}

/// Gives back the entities of the diffs and the list of changes.
pub(crate) fn release_all(cx: &mut Cx, ext: &mut EditorExt) {
    for d in ext.diffs.drain(..) {
        d.handles.release(cx);
    }
    if let Some(c) = ext.changes.take() {
        cx.remove(c.list);
    }
}
