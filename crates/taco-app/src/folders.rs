//! Opening a folder as a workspace: File: Open folder... (the system's folder dialog), the list
//! of recent folders (`recent`), what the window shows while no folder is open, and the
//! Ctrl+K Ctrl+O chord that opens the dialog.
//!
//! The dialog is the platform's (`Platform::pick_folder`). It runs on a thread of its own, so
//! the window keeps drawing while it is open; the answer is read from a channel every frame.
//! A platform without such a dialog (the browser, Android, Linux for now) hides both commands.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

use taco_platform::Platform;
use taco_ui::widgets::{ButtonKind, MenuItem, button};
use taco_ui::{Cx, Element, Entity, Id, Keystroke, div, text};

use crate::app::{App, BufferKind, Msg, Slot, WorkspaceSpec, send};
use crate::fs::{WorkspaceFolder, scan_folders};
use crate::recent::{Recents, display_name, same_folder};
use crate::status::StatusStream;

/// Whether a pending folder dialog / browser opens a new workspace or adds a folder to the current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickPurpose {
    Open,
    Add,
}

/// Seconds between the two keys of the chord (Ctrl+K, Ctrl+O).
const CHORD_WINDOW: f64 = 2.0;
/// How soon to look again at an open dialog.
const POLL: f64 = 0.25;

pub(crate) struct FolderState {
    /// The platform has a folder dialog (asked every frame in `service`).
    can_pick: bool,
    /// The person asked for the dialog; the next `service` opens it.
    want_dialog: Option<PickPurpose>,
    /// The open dialog's answer and what to do with it.
    pending: Option<(PickPurpose, Receiver<Option<PathBuf>>)>,
    /// What the built-in folder browser is picking for.
    pub(crate) browse_purpose: PickPurpose,
    /// When Ctrl+K was pressed outside the editor.
    chord: Entity<Option<f64>>,
    /// Where the editor's own folder browser starts when the platform has no dialog but has folders to
    /// browse (`Platform::folder_roots`); read again each time the browser opens.
    roots: Vec<PathBuf>,
    roots_stale: bool,
    /// The folder the browser shows.
    pub(crate) browse: PathBuf,
}

impl FolderState {
    pub(crate) fn new(cx: &mut Cx) -> FolderState {
        FolderState {
            can_pick: false,
            want_dialog: None,
            pending: None,
            browse_purpose: PickPurpose::Open,
            chord: cx.new_entity(None),
            roots: Vec::new(),
            roots_stale: true,
            browse: PathBuf::new(),
        }
    }

    /// The folder commands exist: the platform has a dialog, or the editor browses folders itself.
    pub(crate) fn offered(&self) -> bool {
        self.can_pick || !self.roots.is_empty()
    }

    /// Whether the palette offers a command: the folder commands need the system's dialog or browser roots.
    pub(crate) fn offers(&self, command: &str) -> bool {
        self.offered() || !matches!(command, "folder.open" | "folder.recent" | "folder.add")
    }
}

impl App {
    // ---- the list ----

    pub(crate) fn load_recents(&mut self) {
        let Some(machine) = self.host.machine.clone() else { return };
        let mut recents = Recents::load(&machine);
        if recents.prune() {
            self.recents = recents;
            self.save_recents();
        } else {
            self.recents = recents;
        }
    }

    fn save_recents(&self) {
        let Some(machine) = &self.host.machine else { return };
        if let Err(e) = self.recents.save(machine) {
            log::warn!("recent folders: {e}");
        }
    }

    /// A folder was opened: it goes to the top of the list.
    pub(crate) fn note_recent(&mut self, root: PathBuf) {
        let root = std::path::absolute(&root).unwrap_or(root);
        if self.recents.add(root) {
            self.save_recents();
        }
    }

    /// Remembers the active workspace's local folders in `state.toml`, so they return after restart.
    pub(crate) fn persist_workspace_folders(&mut self) {
        let roots: Vec<PathBuf> = self
            .active_slot()
            .map(|s| {
                s.folders
                    .iter()
                    .filter_map(|f| f.root.as_ref().map(|r| std::path::absolute(r).unwrap_or_else(|_| r.clone())))
                    .collect()
            })
            .unwrap_or_default();
        if self.recents.set_workspace(roots) {
            self.save_recents();
        }
    }

    pub(crate) fn remove_folder_items(&self, query: &str) -> Vec<crate::app::PaletteItem> {
        let Some(slot) = self.active_slot() else { return Vec::new() };
        let labels: Vec<&str> = slot.folders.iter().map(|f| f.label.as_str()).collect();
        crate::search::rank(query, labels)
            .into_iter()
            .filter_map(|(_, label)| {
                let i = slot.folders.iter().position(|f| f.label == label)?;
                let detail = slot.folders[i].root.as_ref().map(|p| p.display().to_string());
                Some(crate::app::PaletteItem { label: label.to_owned(), detail, run: Msg::RemoveWorkspaceFolder(i) })
            })
            .collect()
    }

    pub(crate) fn recent_items(&self, query: &str) -> Vec<crate::app::PaletteItem> {
        let paths: Vec<String> = self.recents.folders().iter().map(|p| p.display().to_string()).collect();
        crate::search::rank(query, paths.iter().map(String::as_str))
            .into_iter()
            .map(|(_, path)| crate::app::PaletteItem {
                label: display_name(Path::new(path)),
                detail: Some(path.to_owned()),
                run: Msg::OpenFolder(PathBuf::from(path)),
            })
            .collect()
    }

    /// The items of the folder browser: this folder, the way up and the folders inside.
    pub(crate) fn browse_items(&self, query: &str) -> Vec<crate::app::PaletteItem> {
        let dir = self.folders.browse.clone();
        let item = |label: String, detail: Option<String>, run: Msg| crate::app::PaletteItem { label, detail, run };
        let mut items = Vec::new();
        if query.is_empty() {
            let (verb, msg) = match self.folders.browse_purpose {
                PickPurpose::Open => ("Open this folder", Msg::OpenFolder(dir.clone())),
                PickPurpose::Add => ("Add this folder to workspace", Msg::AddFolder(dir.clone())),
            };
            items.push(item(format!("{verb}: {}", display_name(&dir)), Some(dir.display().to_string()), msg));
            let above = dir.parent().filter(|p| self.folders.roots.iter().any(|r| p.starts_with(r)));
            if let Some(parent) = above {
                items.push(item("..".to_owned(), Some(parent.display().to_string()), Msg::BrowseTo(parent.to_owned())));
            }
            for root in self.folders.roots.iter().filter(|r| **r != dir) {
                items.push(item(format!("Go to {}", root.display()), None, Msg::BrowseTo(root.clone())));
            }
        }
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with('.'))
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        for (_, name) in crate::search::rank(query, names) {
            items.push(item(format!("{name}/"), None, Msg::BrowseTo(dir.join(name))));
        }
        items
    }

    // ---- opening ----

    /// Opens `path` as a workspace and switches to it; when it is open already, switches to it.
    pub(crate) fn open_folder(&mut self, cx: &mut Cx, path: PathBuf) {
        if !path.is_dir() {
            self.say(format!("{} is not a folder or no longer exists", path.display()));
            if self.recents.remove(&path) {
                self.save_recents();
            }
            return;
        }
        let open = self.slots.iter().position(|s| s.root.as_deref().is_some_and(|r| same_folder(r, &path)));
        if let Some(i) = open {
            if i != self.active || self.live().is_none() {
                self.leave_and_activate(cx, i);
            }
            self.note_recent(path);
            return;
        }
        let spec = match WorkspaceSpec::local(&path) {
            Ok(spec) => spec,
            Err(e) => {
                self.say(format!("Cannot open {}: {e}", path.display()));
                return;
            }
        };
        if self.live().is_some() && !self.leave_workspace(cx) {
            return;
        }
        let root = spec.root.clone();
        self.slots.push(Slot {
            name: spec.name,
            ws: spec.ws,
            root: spec.root,
            folders: spec.folders,
            status: StatusStream::default(),
            live: None,
            session: None,
        });
        let index = self.slots.len() - 1;
        self.leave_and_activate(cx, index);
        if let Some(root) = root {
            self.note_recent(root);
        }
    }

    /// Adds `path` as another root folder in the active workspace (or opens it when none is open).
    pub(crate) fn add_folder_to_workspace(&mut self, cx: &mut Cx, path: PathBuf) {
        if !path.is_dir() {
            self.say(format!("{} is not a folder or no longer exists", path.display()));
            return;
        }
        if self.slots.is_empty() || self.live().is_none() {
            self.open_folder(cx, path);
            return;
        }
        if self.slots[self.active].folders.iter().any(|f| f.root.as_deref().is_some_and(|r| same_folder(r, &path))) {
            self.say(format!("{} is already in the workspace", display_name(&path)));
            return;
        }
        let folder = match WorkspaceFolder::local(&path) {
            Ok(f) => f,
            Err(e) => {
                self.say(format!("Cannot add {}: {e}", path.display()));
                return;
            }
        };
        let before = self.folders_before_change();
        let was_single = !self.slots[self.active].is_multi_root();
        let old_keys: Vec<String> = self.slots[self.active].folders.iter().map(|f| f.key.clone()).collect();
        self.slots[self.active].folders.push(folder);
        self.slots[self.active].rebuild_workspace();
        let new_keys: Vec<String> = self.slots[self.active].folders.iter().map(|f| f.key.clone()).collect();
        let added_label = self.slots[self.active].folders.last().map(|f| f.label.clone()).unwrap_or_default();
        if was_single {
            let first_key = new_keys[0].clone();
            self.remap_workspace_paths(cx, |id| Some(format!("{first_key}/{id}")));
        } else {
            self.remap_root_keys(cx, &old_keys, &new_keys);
        }
        self.refresh_after_folder_change(cx, true, &before);
        self.note_recent(path);
        self.persist_workspace_folders();
        self.say(format!("Added {added_label} to workspace"));
    }

    /// "File: Remove folder from workspace": removes the only folder, or opens a picker when there
    /// are several. Never deletes anything on disk.
    pub(crate) fn remove_folder_command(&mut self, cx: &mut Cx) {
        let Some(slot) = self.active_slot() else {
            self.say("No folder is open");
            return;
        };
        if slot.folders.len() <= 1 {
            self.remove_folder_from_workspace(cx, 0);
        } else {
            self.open_palette(cx, crate::app::PaletteMode::RemoveFolder);
        }
    }

    /// Removes root folder `index` from the active workspace. Never deletes anything on disk.
    pub(crate) fn remove_folder_from_workspace(&mut self, cx: &mut Cx, index: usize) {
        let Some(slot) = self.slots.get(self.active) else {
            self.say("No folder is open");
            return;
        };
        if index >= slot.folders.len() {
            return;
        }
        if slot.folders.len() == 1 {
            if !self.leave_workspace(cx) {
                return;
            }
            let removed_name = self.slots[self.active].folders[0].label.clone();
            self.deactivate(cx);
            self.slots.remove(self.active);
            self.tasks.retain_diagnostics_for_slots(&self.slots);
            if self.slots.is_empty() {
                self.active = 0;
                self.tasks_clear_workspace(cx);
            } else {
                let next = self.active.min(self.slots.len() - 1);
                self.activate(cx, next);
            }
            self.persist_workspace_folders();
            self.say(format!("Removed {removed_name} from workspace"));
            cx.notify();
            return;
        }
        // Multi-folder workspace: flush auto-save, then refuse if any buffer in that root is dirty.
        self.auto_save_flush(cx);
        let removed_key = self.slots[self.active].folders[index].key.clone();
        let removed_label = self.slots[self.active].folders[index].label.clone();
        let prefix = format!("{removed_key}/");
        let dirty = self.live().map_or(0, |l| {
            l.buffers
                .iter()
                .filter(|b| b.kind == BufferKind::File && b.id.starts_with(&prefix) && b.is_dirty(cx))
                .count()
        });
        if dirty > 0 {
            self.say(format!(
                "{removed_label} has {dirty} unsaved files: save or close them before removing the folder"
            ));
            return;
        }
        // Close clean open buffers and media tabs belonging to the removed folder.
        let to_close: Vec<String> = self
            .live()
            .map(|l| {
                l.buffers
                    .iter()
                    .filter(|b| b.kind == BufferKind::File && b.id.starts_with(&prefix))
                    .map(|b| b.id.clone())
                    .chain(l.media.iter().filter(|m| m.id.starts_with(&prefix)).map(|m| m.id.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for id in to_close {
            let panes: Vec<String> = self
                .live()
                .map(|l| l.panes.iter().filter(|p| p.has(&id)).map(|p| p.id.clone()).collect())
                .unwrap_or_default();
            for pane in panes {
                self.close_tab(cx, &pane, &id);
            }
        }
        let before = self.folders_before_change();
        let old_keys: Vec<String> = self.slots[self.active]
            .folders
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != index)
            .map(|(_, f)| f.key.clone())
            .collect();
        self.slots[self.active].folders.remove(index);
        self.slots[self.active].rebuild_workspace();
        self.tasks.retain_diagnostics_for_slots(&self.slots);
        let new_keys: Vec<String> = self.slots[self.active].folders.iter().map(|f| f.key.clone()).collect();
        if self.slots[self.active].folders.len() == 1 {
            let remaining_old = format!("{}/", old_keys[0]);
            self.remap_workspace_paths(cx, |id| id.strip_prefix(&remaining_old).map(str::to_owned));
        } else {
            self.remap_root_keys(cx, &old_keys, &new_keys);
        }
        self.refresh_after_folder_change(cx, false, &before);
        self.persist_workspace_folders();
        self.say(format!("Removed {removed_label} from workspace"));
    }

    fn remap_root_keys(&mut self, cx: &mut Cx, old_keys: &[String], new_keys: &[String]) {
        let pairs: Vec<(String, String)> = old_keys
            .iter()
            .zip(new_keys.iter())
            .filter(|(a, b)| a != b)
            .map(|(a, b)| (format!("{a}/"), format!("{b}/")))
            .collect();
        if pairs.is_empty() {
            return;
        }
        self.remap_workspace_paths(cx, |id| {
            pairs.iter().find_map(|(old_p, new_p)| id.strip_prefix(old_p).map(|rest| format!("{new_p}{rest}")))
        });
    }

    /// Rewrites workspace-relative file ids across open buffers, panes, tree state and LSP after
    /// switching between single-root and multi-root (or renaming a disambiguated root key).
    pub(crate) fn remap_workspace_paths(&mut self, cx: &mut Cx, map: impl Fn(&str) -> Option<String>) {
        let Some(live) = self.live_mut() else { return };
        for b in &mut live.buffers {
            if b.kind == BufferKind::File
                && let Some(new_id) = map(&b.id)
            {
                b.id = new_id;
            }
        }
        for m in &mut live.media {
            if let Some(new_id) = map(&m.id) {
                m.id = new_id;
            }
        }
        for pane in &mut live.panes {
            for f in &mut pane.files {
                if let Some(new_id) = map(f) {
                    *f = new_id;
                }
            }
            pane.pinned = pane.pinned.iter().map(|id| map(id).unwrap_or_else(|| id.clone())).collect();
            for (b, _) in &mut pane.views {
                if let Some(new_id) = map(b) {
                    *b = new_id;
                }
            }
            let tabs = pane.tabs;
            cx.update(&tabs, |t, _| {
                if let Some(new_id) = map(&t.active) {
                    t.active = new_id;
                }
            });
        }
        let tree = live.tree;
        cx.update(&tree, |t, _| {
            t.expanded = t.expanded.iter().map(|id| map(id).unwrap_or_else(|| id.clone())).collect();
            if let Some(sel) = t.selected.as_deref().and_then(&map) {
                t.selected = Some(sel);
            }
        });
        for hit in &mut live.results.hits {
            if let Some(new_id) = map(&hit.path) {
                hit.path = new_id;
            }
        }
        if let Some(lsp) = live.lsp.as_mut() {
            lsp.remap_paths(&map);
        }
        self.autosave.reset();
    }

    fn refresh_after_folder_change(
        &mut self,
        cx: &mut Cx,
        expand_roots: bool,
        before: &[crate::tasks::FolderBeforeChange],
    ) {
        let Some(slot) = self.slots.get(self.active) else { return };
        let fresh = scan_folders(&slot.folders, &self.settings.exclude, crate::app::SCAN_LIMIT);
        let multi = slot.is_multi_root();
        let root_keys: Vec<String> = slot.folders.iter().map(|f| f.key.clone()).collect();
        if let Some(live) = self.live_mut() {
            live.scan = fresh;
            if multi && expand_roots {
                let tree = live.tree;
                cx.update(&tree, |t, _| {
                    for key in &root_keys {
                        t.expanded.insert(key.clone());
                    }
                });
            }
        }
        self.read_project_settings();
        self.apply_settings(cx);
        self.services.watch = None;
        self.tasks_on_folders_changed(cx, before);
        self.refresh_problems(cx);
        cx.notify();
    }

    /// Makes workspace `index` the active one, closing the current one first (the caller has
    /// checked that nothing unsaved is in it, or this does).
    fn leave_and_activate(&mut self, cx: &mut Cx, index: usize) {
        if self.live().is_some() {
            if index == self.active {
                return;
            }
            if !self.leave_workspace(cx) {
                return;
            }
            self.deactivate(cx);
        }
        self.activate(cx, index);
    }

    /// File: Open folder...: the dialog opens at the next frame, where the platform is at hand.
    pub(crate) fn pick_folder(&mut self, cx: &mut Cx) {
        self.request_folder_pick(cx, PickPurpose::Open);
    }

    /// File: Add folder to workspace...: opens the folder dialog (or built-in browser) to add a root.
    pub(crate) fn pick_add_folder(&mut self, cx: &mut Cx) {
        self.request_folder_pick(cx, PickPurpose::Add);
    }

    fn request_folder_pick(&mut self, cx: &mut Cx, purpose: PickPurpose) {
        if !self.folders.offered() {
            self.say("This platform has no folder dialog");
            return;
        }
        if self.folders.pending.is_some() {
            self.say("The folder dialog is open already");
            return;
        }
        self.folders.want_dialog = Some(purpose);
        self.folders.roots_stale = true;
        cx.notify();
    }

    /// Every frame, with the platform: opens the dialog when asked and reads its answer.
    pub(crate) fn folders_service(&mut self, cx: &mut Cx, platform: &mut dyn Platform) {
        self.folders.can_pick = platform.can_pick_folder();
        if std::mem::take(&mut self.folders.roots_stale) && !self.folders.can_pick {
            self.folders.roots = platform.folder_roots();
        }
        if !self.folders.can_pick
            && let Some(purpose) = self.folders.want_dialog
            && !self.folders.roots.is_empty()
        {
            self.folders.want_dialog = None;
            self.folders.browse_purpose = purpose;
            let start = self.active_slot().and_then(|s| s.root.as_deref()).and_then(Path::parent).map(Path::to_owned);
            let start = start.filter(|r| self.folders.roots.iter().any(|root| r.starts_with(root)));
            self.folders.browse = start.unwrap_or_else(|| self.folders.roots[0].clone());
            self.open_palette(cx, crate::app::PaletteMode::Browse);
            return;
        }
        if let Some(purpose) = self.folders.want_dialog.take()
            && self.folders.pending.is_none()
        {
            let start = self.active_slot().and_then(|s| s.root.as_deref()).and_then(Path::parent).map(Path::to_owned);
            match platform.pick_folder(start.as_deref()) {
                Ok(rx) => self.folders.pending = Some((purpose, rx)),
                Err(e) => self.say(format!("Cannot open the folder dialog: {e}")),
            }
        }
        let Some((purpose, rx)) = &self.folders.pending else { return };
        let purpose = *purpose;
        match rx.try_recv() {
            Ok(answer) => {
                self.folders.pending = None;
                if let Some(path) = answer {
                    match purpose {
                        PickPurpose::Open => self.open_folder(cx, path),
                        PickPurpose::Add => self.add_folder_to_workspace(cx, path),
                    }
                }
                cx.notify();
            }
            Err(TryRecvError::Empty) => {
                let at = cx.now() + POLL;
                cx.request_frame_at(at);
            }
            Err(TryRecvError::Disconnected) => {
                self.folders.pending = None;
                self.say("The folder dialog closed without an answer");
            }
        }
    }

    // ---- what the window shows ----

    /// The folder commands and the recent folders: the first items of the File menu.
    pub(crate) fn folder_menu_items(&self) -> Vec<MenuItem> {
        let q = self.queue;
        let mut items: Vec<MenuItem> = Vec::new();
        if self.folders.offered() {
            items.push(MenuItem::new("Open folder...", Some("Ctrl+K Ctrl+O"), move |cx| {
                send(cx, q, Msg::Command("folder.open"))
            }));
            // The recent folders are a submenu; the last item of it is the palette with all of them.
            let recents = self.recents.folders();
            let more = MenuItem::new("Open recent...", None, move |cx| send(cx, q, Msg::Command("folder.recent")));
            if recents.is_empty() {
                items.push(more);
            } else {
                let mut sub: Vec<MenuItem> = recents
                    .iter()
                    .map(|folder| {
                        let path = folder.clone();
                        MenuItem::new(&recent_label(folder), None, move |cx| send(cx, q, Msg::OpenFolder(path.clone())))
                    })
                    .collect();
                sub.push(MenuItem::new("More...", None, move |cx| send(cx, q, Msg::Command("folder.recent"))));
                items.push(MenuItem::submenu("Open recent", sub));
            }
            items.push(MenuItem::new("Add folder to workspace...", None, move |cx| {
                send(cx, q, Msg::Command("folder.add"))
            }));
        }
        if self.active_slot().is_some() {
            items.push(MenuItem::new("Remove folder from workspace", None, move |cx| {
                send(cx, q, Msg::Command("folder.remove"))
            }));
        }
        items
    }

    /// The editor area while no folder is open.
    pub(crate) fn empty_state(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let mut body = div()
            .col()
            .grow(1.0)
            .items_center()
            .justify_center()
            .gap(10.0)
            .bg(t.paper)
            .child(text("TACO", t.label_text().weight(700), t.text_muted))
            .child(text("No folder is open.", t.ui_text(), t.text_muted));
        let mut actions = div().row().items_center().gap(8.0);
        if self.folders.offered() {
            actions = actions.child(button(
                cx,
                Id::new("empty-open-folder"),
                "Open folder...",
                ButtonKind::Primary,
                move |cx| send(cx, q, Msg::Command("folder.open")),
            ));
        }
        actions = actions.child(button(
            cx,
            Id::new("empty-commands"),
            "Show all commands",
            ButtonKind::Secondary,
            move |cx| send(cx, q, Msg::Command("palette.open")),
        ));
        body = body.child(actions);
        if self.folders.offered() {
            if !self.recents.folders().is_empty() {
                body = body.child(div().h(8.0)).child(text("Recent folders", t.label_text(), t.text_muted));
            }
            for (i, folder) in self.recents.folders().iter().enumerate() {
                let path = folder.clone();
                body = body.child(button(
                    cx,
                    Id::new("empty-recent").with(i.to_string()),
                    &recent_label(folder),
                    ButtonKind::Ghost,
                    move |cx| send(cx, q, Msg::OpenFolder(path.clone())),
                ));
            }
        } else {
            body = body.child(text("Start Taco with a folder: taco <folder>", t.ui_text(), t.text_muted));
        }
        body
    }

    // ---- the chord ----

    /// A key handler for the root: Ctrl+K, then Ctrl+O, opens the folder dialog from anywhere
    /// the editor text area does not take the keys itself.
    pub(crate) fn chord_handler(&self) -> impl Fn(&mut Cx, &Keystroke) -> bool + 'static {
        let (q, chord) = (self.queue, self.folders.chord);
        move |cx, key| {
            let ctrl_only = key.mods.ctrl && !key.mods.shift && !key.mods.alt && !key.mods.meta;
            let now = cx.now();
            let pressed_at = cx.read(&chord, |c| *c);
            if pressed_at.is_some() {
                cx.update(&chord, |c, _| *c = None);
            }
            if ctrl_only && key.key == "o" && pressed_at.is_some_and(|at| now - at < CHORD_WINDOW) {
                send(cx, q, Msg::Command("folder.open"));
                return true;
            }
            if ctrl_only && key.key == "k" {
                cx.update(&chord, |c, _| *c = Some(now));
                return true;
            }
            false
        }
    }
}

/// A recent folder as a menu or the empty state lists it: its path, cut in the middle when long.
fn recent_label(folder: &Path) -> String {
    const MAX: usize = 56;
    let full = folder.display().to_string();
    let chars: Vec<char> = full.chars().collect();
    if chars.len() <= MAX {
        return full;
    }
    let head: String = chars[..20].iter().collect();
    let tail: String = chars[chars.len() - (MAX - 23)..].iter().collect();
    format!("{head}...{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_path_is_cut_in_the_middle_and_a_short_one_is_whole() {
        assert_eq!(recent_label(Path::new("/work/demo")), "/work/demo");
        let long = format!("/{}/project", "deep".repeat(30));
        let label = recent_label(Path::new(&long));
        assert!(label.chars().count() <= 56, "{label}");
        assert!(label.contains("...") && label.ends_with("/project"), "{label}");
    }

    #[test]
    fn the_folder_commands_are_offered_only_where_the_platform_has_a_dialog() {
        let mut cx = Cx::new(<taco_ui::Theme as taco_ui::ThemeExt>::dark());
        let mut state = FolderState::new(&mut cx);
        assert!(!state.offers("folder.open") && !state.offers("folder.recent"));
        assert!(state.offers("file.save"));
        state.can_pick = true;
        assert!(state.offers("folder.open") && state.offers("folder.recent"));
    }
}
