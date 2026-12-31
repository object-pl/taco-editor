//! What the application does with the platform's services: the file watcher, the terminal's
//! PTY and the lifecycle. The platform is passed in once per frame ([`App::service`], called by
//! the shell before the view is built); everything else in the application only sets a flag or
//! reads what was delivered, so no handler needs the platform.
//!
//! The watcher keeps one non-recursive watch per folder of the file tree, so the folders the
//! `exclude` setting hides (`target`, `.git`) cost no watches. External changes then do this:
//!
//! - a created, removed or renamed entry rescans the tree;
//! - a modified open file whose buffer has no unsaved changes is reloaded;
//! - a modified open file whose buffer has unsaved changes is marked as a conflict and keeps
//!   its text (saving asks twice, "File: Reload from disk" takes the disk's text);
//! - a change that leaves the disk equal to the buffer (the app's own save) is ignored.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use taco_platform::{FileWatcher, FsEvent, FsEventKind, Lifecycle, Platform};
use taco_ui::Cx;

use crate::app::{App, BufferKind, SCAN_LIMIT};
use crate::fs::{excluded, scan_folders};
use crate::terminal::{TerminalSession, shell_spec};

/// How soon to look at the file watcher again; its events come from another thread. Every look is
/// a whole frame, so an idle window looks once a second, on the same beat as the themes folder and
/// the agents poll, and a change on disk shows within a second.
const WATCH_POLL: f64 = 1.0;

/// The beat that the background looks of an idle window keep (file watcher, terminal, agents).
const IDLE_BEAT: f64 = 0.25;

/// `at` moved up to the next beat of [`IDLE_BEAT`]. Every wake-up builds a whole frame, so the
/// looks that do not need to happen at an exact time share frames instead of taking one each.
pub(crate) fn on_beat(at: f64) -> f64 {
    (at / IDLE_BEAT).ceil() * IDLE_BEAT
}

/// An app that was in the background for less than this does not look at the disk again when it returns.
const RESYNC_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

/// One watched root folder inside a workspace.
struct WatchedRoot {
    /// Prefix key when the workspace has 2+ roots; `None` for a single-folder workspace.
    key: Option<String>,
    root: PathBuf,
    /// The root as the file system names it, for events that arrive with another spelling
    /// (`\\?\C:\...` on Windows).
    canonical: Option<PathBuf>,
}

/// A watcher on all local root folders of one workspace.
pub(crate) struct Watch {
    watcher: Box<dyn FileWatcher>,
    roots: Vec<WatchedRoot>,
    /// Folders under watch, as full paths on disk.
    folders: HashSet<PathBuf>,
    /// Folders the system refused to watch (no permission, no room for another watch). They are
    /// tried again when the app comes back from the background.
    refused: HashSet<PathBuf>,
}

#[derive(Default)]
pub(crate) struct Services {
    pub(crate) watch: Option<Watch>,
    /// The workspace index the watch belongs to.
    watched_slot: Option<usize>,
    /// Watching failed for this workspace; the reason was said once.
    watch_failed: Option<usize>,
    pub(crate) want_terminal: bool,
    /// The platform can open the camera to scan a pairing code.
    pub(crate) can_scan: bool,
    /// "Scan QR code" was pressed; the scanner opens at the next frame, where the platform is at hand.
    pub(crate) want_scan: bool,
    /// The scanner that is open, and the answer it will give.
    pub(crate) scanning: Option<std::sync::mpsc::Receiver<taco_platform::QrScan>>,
    /// Look at everything again at the next frame: the app came back from the background.
    pub(crate) resync: bool,
    /// When the app went to the background, until it comes back.
    paused_at: Option<std::time::Instant>,
}

impl Watch {
    fn matches_roots(&self, current: &[(Option<String>, PathBuf)]) -> bool {
        self.roots.len() == current.len()
            && self.roots.iter().zip(current.iter()).all(|(a, (k, r))| a.key == *k && a.root == *r)
    }

    fn relative(&self, path: &Path) -> Option<String> {
        for r in &self.roots {
            let rel = path
                .strip_prefix(&r.root)
                .ok()
                .or_else(|| r.canonical.as_deref().and_then(|c| path.strip_prefix(c).ok()));
            if let Some(rel) = rel {
                let id = crate::fs::node_id(rel);
                return Some(match &r.key {
                    Some(k) if !id.is_empty() => format!("{k}/{id}"),
                    Some(k) => k.clone(),
                    None => id,
                });
            }
        }
        None
    }

    fn disk_path(&self, node_id: &str) -> Option<PathBuf> {
        if node_id.is_empty() {
            return self.roots.first().map(|r| r.root.clone());
        }
        for r in &self.roots {
            match &r.key {
                None => return Some(r.root.join(node_id)),
                Some(k) if node_id == k => return Some(r.root.clone()),
                Some(k) => {
                    if let Some(rest) = node_id.strip_prefix(k).and_then(|s| s.strip_prefix('/')) {
                        return Some(r.root.join(rest));
                    }
                }
            }
        }
        None
    }
}

fn folders_of(nodes: &[taco_ui::widgets::TreeNode], out: &mut HashSet<String>) {
    for n in nodes {
        if n.folder {
            out.insert(n.id.clone());
            folders_of(&n.children, out);
        }
    }
}

impl App {
    /// The per-frame work that needs the platform. Call it before [`App::view`].
    pub fn service(&mut self, cx: &mut Cx, platform: &mut dyn Platform) {
        if !platform.has_pty() && self.remote.no_pty.is_none() {
            self.remote.no_pty = Some(format!("{} has no pseudo-terminal", platform.name()));
            cx.notify();
        }
        self.start_terminal(cx, platform);
        self.pump_terminal(cx);
        self.folders_service(cx, platform);
        self.files_service(cx, platform);
        self.keep_watch(cx, platform);
        if std::mem::take(&mut self.services.resync) {
            self.resync(cx);
        }
        self.apply_fs_events(cx);
        self.pump_session(cx);
        self.scan_service(cx, platform);
        self.update_service(cx, platform);
        self.pump_tasks(cx);
        self.pump_agents(cx);
        self.pump_group(cx);
        self.pump_remote_terminal(cx);
        self.poll_user_themes(cx);
        self.web_service(cx, platform);
    }

    /// Looks at the themes folder about once a second: a theme file that was added, edited or removed is read
    /// again, and the theme on screen is built from the new colours.
    fn poll_user_themes(&mut self, cx: &mut Cx) {
        if self.user_themes.changed(cx.now()) {
            self.read_user_themes();
            self.theme_dirty = true;
            self.apply_settings(cx);
            cx.notify();
        }
        if let Some(at) = self.user_themes.next_poll() {
            cx.request_frame_at(on_beat(at));
        }
    }

    /// The platform's lifecycle changed. For now this is a line in the status stream; a session
    /// takes its snapshot here once sessions exist (spec 6).
    pub fn lifecycle(&mut self, state: Lifecycle) {
        self.session_lifecycle(state);
        match state {
            Lifecycle::Paused => {
                self.services.paused_at.get_or_insert_with(std::time::Instant::now);
                let pairing = self.pairing_in_progress();
                if let Some(group) = self.group_connector() {
                    // A node that closes its network in the background waits while a pairing is open.
                    group.set_busy(pairing);
                    group.set_foreground(false);
                }
                let unsaved = self.live().map_or(0, |l| l.buffers.len());
                self.say(format!("Paused, {unsaved} buffers open"));
            }
            Lifecycle::Resumed => {
                if let Some(group) = self.group_connector() {
                    group.set_busy(None);
                    group.set_foreground(true);
                }
                // A watcher can miss what happened while the app was in the background. A glance at
                // another window (a desktop window that lost the focus for a moment) is not worth a
                // rescan, nor a line in the status bar.
                let away = self.services.paused_at.take().map(|at| at.elapsed());
                if away.is_none_or(|d| d >= RESYNC_AFTER) {
                    self.say("Resumed");
                    self.services.resync = true;
                }
            }
            Lifecycle::Suspended => {}
            Lifecycle::LowMemory => self.say("The system is short of memory"),
        }
    }

    /// What the pairing dialogs are doing, in words, when the network should stay open for it: a code is
    /// shown and nobody has joined yet, or a group is being joined.
    fn pairing_in_progress(&self) -> Option<String> {
        use crate::session_app::Dialog;
        match self.dialog.as_ref()? {
            Dialog::Pair(p) if p.joined.is_none() => match &p.host {
                crate::session_app::PairState::Ready(_) => Some("a pairing code is shown".to_owned()),
                crate::session_app::PairState::Preparing(_) => Some("a pairing code is being prepared".to_owned()),
                crate::session_app::PairState::Failed(_) => None,
            },
            Dialog::Join(j) if j.pending.is_some() => Some("a group is being joined".to_owned()),
            _ => None,
        }
    }

    // ---- terminal ----

    fn start_terminal(&mut self, cx: &mut Cx, platform: &mut dyn Platform) {
        if !std::mem::take(&mut self.services.want_terminal) {
            return;
        }
        let active_file = self.active_buffer_id(cx);
        let Some(root) = self.slots.get(self.active).and_then(|s| s.root_for_path(active_file.as_deref())) else {
            return;
        };
        let mut spec = shell_spec(self.settings.shell.as_deref());
        spec.cwd = root;
        let program = spec.program.clone();
        let Some(live) = self.live_mut() else { return };
        if live.terminal.is_some() {
            return;
        }
        match TerminalSession::spawn(platform, spec, 100, 24) {
            Ok(session) => {
                live.terminal = Some(std::rc::Rc::new(std::cell::RefCell::new(session)));
                self.say("Terminal started");
                // The panel asked for focus before the terminal existed.
                cx.request_focus(crate::app::ids::terminal());
            }
            Err(e) => {
                // A device with no PTY (a tablet, the browser) offers a shell on another node instead.
                self.remote.no_pty = Some(e.to_string());
                self.say(format!("Could not start {program}: {e}"));
            }
        }
        cx.notify();
    }

    fn pump_terminal(&mut self, cx: &mut Cx) {
        let Some(live) = self.slots.get(self.active).and_then(|s| s.live.as_ref()) else { return };
        let Some(term) = &live.terminal else { return };
        if term.borrow_mut().pump() {
            cx.notify();
        }
        // Output arrives from another thread, so ask to look again: soon while the terminal is
        // busy, on the idle beat once it has been quiet for a while.
        let Some(wait) = term.borrow().next_look() else { return };
        let at = cx.now() + wait;
        cx.request_frame_at(if wait >= IDLE_BEAT { on_beat(at) } else { at });
    }

    // ---- watching ----

    /// Makes the watcher follow the active workspace and all of its local root folders.
    fn keep_watch(&mut self, cx: &mut Cx, platform: &mut dyn Platform) {
        let active = self.active;
        let roots = self.slots.get(active).filter(|s| s.live.is_some()).map(|s| s.local_roots()).unwrap_or_default();
        if roots.is_empty() {
            self.services.watch = None;
            self.services.watched_slot = None;
            return;
        }
        let changed = self.services.watched_slot != Some(active)
            || self.services.watch.as_ref().is_none_or(|w| !w.matches_roots(&roots));
        if changed {
            self.services.watch = None;
            self.services.watched_slot = Some(active);
            if self.services.watch_failed == Some(active) {
                return;
            }
            match platform.file_watcher() {
                Ok(watcher) => {
                    let watched_roots = roots
                        .into_iter()
                        .map(|(key, root)| {
                            let canonical = root.canonicalize().ok().filter(|c| *c != root);
                            WatchedRoot { key, root, canonical }
                        })
                        .collect();
                    self.services.watch =
                        Some(Watch { watcher, roots: watched_roots, folders: HashSet::new(), refused: HashSet::new() });
                }
                Err(e) => {
                    self.services.watch_failed = Some(active);
                    self.say(format!("Files are not watched: {e}"));
                    return;
                }
            }
        }
        self.sync_watches();
        if self.services.watch.is_some() {
            let at = on_beat(cx.now() + WATCH_POLL);
            cx.request_frame_at(at);
        }
    }

    /// Watches the folders of the current tree across all local roots and drops watches of folders that are gone.
    fn sync_watches(&mut self) {
        let Some(live) = self.slots.get(self.active).and_then(|s| s.live.as_ref()) else { return };
        let mut node_ids = HashSet::new();
        folders_of(&live.scan.nodes, &mut node_ids);
        let Some(watch) = &mut self.services.watch else { return };
        let mut wanted: HashSet<PathBuf> = watch.roots.iter().map(|r| r.root.clone()).collect();
        for id in &node_ids {
            if let Some(p) = watch.disk_path(id) {
                wanted.insert(p);
            }
        }
        let known: HashSet<PathBuf> = watch.folders.union(&watch.refused).cloned().collect();
        if known == wanted {
            return;
        }
        watch.refused.retain(|f| wanted.contains(f));
        let mut failure = None;
        for gone in watch.folders.difference(&wanted).cloned().collect::<Vec<_>>() {
            let _ = watch.watcher.unwatch(&gone);
            watch.folders.remove(&gone);
        }
        for new in wanted.difference(&known) {
            match watch.watcher.watch(new, false) {
                Ok(()) => {
                    watch.folders.insert(new.clone());
                }
                Err(e) => {
                    watch.refused.insert(new.clone());
                    failure.get_or_insert(e.to_string());
                }
            }
        }
        if let Some(e) = failure {
            self.say(format!("Some folders are not watched: {e}"));
        }
    }

    fn apply_fs_events(&mut self, cx: &mut Cx) {
        let Some(watch) = &mut self.services.watch else { return };
        let events: Vec<FsEvent> = watch.watcher.drain();
        if events.is_empty() {
            return;
        }
        // Something changed, maybe the permission that made a folder unwatchable.
        if let Some(w) = &mut self.services.watch {
            w.refused.clear();
        }
        let mut rescan = false;
        let mut changed: Vec<String> = Vec::new();
        for event in &events {
            let Some(rel) = self.services.watch.as_ref().and_then(|w| w.relative(&event.path)) else { continue };
            if rel.is_empty()
                || rel.rsplit('/').next().is_some_and(taco_fs::is_temporary)
                || rel.split('/').any(|part| excluded(part, &self.settings.exclude))
            {
                continue;
            }
            match event.kind {
                FsEventKind::Created | FsEventKind::Removed | FsEventKind::Renamed => {
                    // A save swaps a new file into place, which on Windows also reports the old one
                    // as removed. A file that the tree shows and that is there changes nothing in it.
                    let still_there = self.live().is_some_and(|l| l.scan.files.contains(&rel))
                        && self.services.watch.as_ref().and_then(|w| w.disk_path(&rel)).is_some_and(|p| p.is_file());
                    rescan |= !still_there;
                    changed.push(rel);
                }
                FsEventKind::Modified => changed.push(rel),
            }
        }
        if rescan {
            self.rescan(cx);
        }
        changed.sort();
        changed.dedup();
        for id in changed {
            if self.live().is_some_and(|l| l.buffer(&id).is_some_and(|b| b.kind == BufferKind::File)) {
                self.check_buffer(cx, &id);
            } else if self.live().is_some_and(|l| l.media(&id).is_some()) {
                self.check_media(cx, &id);
            }
        }
    }

    /// Reads the tree again after a change on disk.
    pub(crate) fn rescan(&mut self, cx: &mut Cx) {
        let Some(slot) = self.slots.get(self.active) else { return };
        let fresh = scan_folders(&slot.folders, &self.settings.exclude, SCAN_LIMIT);
        if let Some(live) = self.live_mut() {
            live.scan = fresh;
        }
        self.sync_watches();
        cx.notify();
    }

    /// Everything again: the tree and every open file. For when events may have been missed.
    fn resync(&mut self, cx: &mut Cx) {
        if let Some(w) = &mut self.services.watch {
            w.refused.clear();
        }
        self.rescan(cx);
        let ids: Vec<String> = self
            .live()
            .map(|l| l.buffers.iter().filter(|b| b.kind == BufferKind::File).map(|b| b.id.clone()).collect())
            .unwrap_or_default();
        for id in ids {
            self.check_buffer(cx, &id);
        }
        let media_ids: Vec<String> =
            self.live().map(|l| l.media.iter().map(|m| m.id.clone()).collect()).unwrap_or_default();
        for id in media_ids {
            self.check_media(cx, &id);
        }
    }

    fn check_media(&mut self, cx: &mut Cx, id: &str) {
        let Some(slot) = self.slots.get(self.active) else { return };
        match slot.ws.read(Path::new(id)) {
            Ok(bytes) => {
                let updated = match crate::media::classify_file(id, &bytes) {
                    crate::media::FileContent::Image(decoded) => crate::media::MediaKind::Image(decoded),
                    crate::media::FileContent::Binary { bytes } => crate::media::MediaKind::Binary { bytes },
                    crate::media::FileContent::Text(t) => crate::media::MediaKind::Binary { bytes: t.len() },
                };
                if let Some(m) = self.live_mut().and_then(|l| l.media_mut(id)) {
                    m.kind = updated;
                    m.deleted = false;
                }
                cx.notify();
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(m) = self.live_mut().and_then(|l| l.media_mut(id)) {
                    m.deleted = true;
                }
                cx.notify();
            }
            Err(_) => {}
        }
    }

    // ---- open buffers against the disk ----

    /// Compares the open file `id` with the disk and reloads it, marks a conflict or does
    /// nothing.
    pub(crate) fn check_buffer(&mut self, cx: &mut Cx, id: &str) {
        let Some(slot) = self.slots.get(self.active) else { return };
        let disk = slot.ws.read(Path::new(id));
        let Some(buffer) = self.live().and_then(|l| l.buffer(id)) else { return };
        let (editor, saved, was_conflict, known_disk) = (buffer.editor, buffer.saved, buffer.conflict, buffer.disk);
        let (text, version) = cx.read(&editor, |e| (e.doc.text(), e.doc.model().version()));
        let dirty = version != saved;
        let disk_text = match disk {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(t) => Some(t),
                Err(_) => {
                    self.say(format!("{id} changed on disk and is not UTF-8 text"));
                    return;
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return,
        };
        match disk_text {
            Some(t) if t == text => {
                // Disk and buffer agree: nothing to load, and no conflict any more.
                if let Some(b) = self.buffer_mut(id) {
                    b.saved = version;
                    b.conflict = false;
                    b.deleted = false;
                    b.changed_by_agent = None;
                    b.disk = crate::autosave::text_hash(&t);
                    b.checked_version = version;
                }
            }
            Some(t) if crate::autosave::text_hash(&t) == known_disk => {
                // The disk holds what this app last read or wrote: the echo of its own save, seen
                // after the person typed on. Not an outside change, so no reload and no conflict.
                if let Some(b) = self.buffer_mut(id) {
                    b.conflict = false;
                    b.deleted = false;
                }
            }
            Some(t) if !dirty => {
                self.load_into(cx, id, &t);
                if let Some(b) = self.buffer_mut(id) {
                    b.deleted = false;
                }
                self.say(format!("{id} changed on disk and was reloaded"));
            }
            other => {
                let was_deleted = self.live().and_then(|l| l.buffer(id)).is_some_and(|b| b.deleted);
                let gone = other.is_none();
                if !was_conflict && !(gone && was_deleted) {
                    let what = if other.is_some() { "changed" } else { "was deleted" };
                    self.say(format!("{id} {what} on disk and the buffer is kept: save twice to overwrite"));
                }
                if let Some(b) = self.buffer_mut(id) {
                    b.conflict = true;
                    b.deleted = gone;
                }
                cx.notify();
            }
        }
    }

    pub(crate) fn buffer_mut(&mut self, id: &str) -> Option<&mut crate::app::Buffer> {
        self.live_mut()?.buffers.iter_mut().find(|b| b.id == id)
    }

    pub(crate) fn load_into(&mut self, cx: &mut Cx, id: &str, text: &str) {
        let Some(buffer) = self.live().and_then(|l| l.buffer(id)) else { return };
        let editor = buffer.editor;
        let version = cx.update(&editor, |e, _| {
            e.doc.set_text(text);
            e.doc.model().version()
        });
        if let Some(b) = self.buffer_mut(id) {
            b.saved = version;
            b.conflict = false;
            b.changed_by_agent = None;
            b.disk = crate::autosave::text_hash(text);
            b.checked_version = version;
        }
    }

    /// "File: Reload from disk": takes the disk's text and drops the unsaved changes.
    pub(crate) fn reload_buffer(&mut self, cx: &mut Cx, id: &str) {
        let Some(slot) = self.slots.get(self.active) else { return };
        if self.live().and_then(|l| l.buffer(id)).is_none_or(|b| b.kind != BufferKind::File) {
            self.say("Only files of the workspace can be reloaded");
            return;
        }
        match slot.ws.read(Path::new(id)).map(String::from_utf8) {
            Ok(Ok(text)) => {
                self.load_into(cx, id, &text);
                self.say(format!("Reloaded {id} from disk"));
            }
            Ok(Err(_)) => self.say(format!("{id} is not UTF-8 text")),
            Err(e) => self.say(format!("Cannot reload {id}: {e}")),
        }
    }
}
