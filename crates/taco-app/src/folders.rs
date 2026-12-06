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

use crate::app::{App, Msg, Slot, WorkspaceSpec, send};
use crate::recent::{Recents, display_name, same_folder};
use crate::status::StatusStream;

/// Seconds between the two keys of the chord (Ctrl+K, Ctrl+O).
const CHORD_WINDOW: f64 = 2.0;
/// How soon to look again at an open dialog.
const POLL: f64 = 0.25;

pub(crate) struct FolderState {
    /// The platform has a folder dialog (asked every frame in `service`).
    can_pick: bool,
    /// The person asked for the dialog; the next `service` opens it.
    want_dialog: bool,
    /// The open dialog's answer.
    pending: Option<Receiver<Option<PathBuf>>>,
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
            want_dialog: false,
            pending: None,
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

    /// Whether the palette offers a command: the folder commands need the system's dialog.
    pub(crate) fn offers(&self, command: &str) -> bool {
        self.offered() || !matches!(command, "folder.open" | "folder.recent")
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
            items.push(item(
                format!("Open this folder: {}", display_name(&dir)),
                Some(dir.display().to_string()),
                Msg::OpenFolder(dir.clone()),
            ));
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
        if !self.folders.offered() {
            self.say("This platform has no folder dialog");
            return;
        }
        if self.folders.pending.is_some() {
            self.say("The folder dialog is open already");
            return;
        }
        self.folders.want_dialog = true;
        self.folders.roots_stale = true;
        cx.notify();
    }

    /// Every frame, with the platform: opens the dialog when asked and reads its answer.
    pub(crate) fn folders_service(&mut self, cx: &mut Cx, platform: &mut dyn Platform) {
        self.folders.can_pick = platform.can_pick_folder();
        if std::mem::take(&mut self.folders.roots_stale) && !self.folders.can_pick {
            self.folders.roots = platform.folder_roots();
        }
        if !self.folders.can_pick && self.folders.want_dialog && !self.folders.roots.is_empty() {
            self.folders.want_dialog = false;
            let start = self.active_slot().and_then(|s| s.root.as_deref()).and_then(Path::parent).map(Path::to_owned);
            let start = start.filter(|r| self.folders.roots.iter().any(|root| r.starts_with(root)));
            self.folders.browse = start.unwrap_or_else(|| self.folders.roots[0].clone());
            self.open_palette(cx, crate::app::PaletteMode::Browse);
            return;
        }
        if std::mem::take(&mut self.folders.want_dialog) && self.folders.pending.is_none() {
            let start = self.active_slot().and_then(|s| s.root.as_deref()).and_then(Path::parent).map(Path::to_owned);
            match platform.pick_folder(start.as_deref()) {
                Ok(rx) => self.folders.pending = Some(rx),
                Err(e) => self.say(format!("Cannot open the folder dialog: {e}")),
            }
        }
        let Some(rx) = &self.folders.pending else { return };
        match rx.try_recv() {
            Ok(answer) => {
                self.folders.pending = None;
                if let Some(path) = answer {
                    self.open_folder(cx, path);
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
