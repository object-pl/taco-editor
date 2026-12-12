//! The application's side of sessions (spec 6): what the editor tells the coordinator, what it does
//! with the answers, and the dialogs for "wait or take", a cut-off device and pairing.
//!
//! What goes to the coordinator each frame (`sync_session`): the text of every unsaved buffer that
//! changed, `Saved` for one that was saved or discarded, and the UI state (tabs in order, carets,
//! selections, scroll, the layout of the panels) when it changed. A save also asks for a snapshot
//! at once; the lifecycle (`Paused`: focus lost, Android's `onPause`) does too. The 1.5 s idle
//! snapshot is the coordinator's own policy, run by its thread's tick.
//!
//! What comes back (`pump_session`): the outcome of an open (the restored state is applied to the
//! tabs: files already written to disk, unsaved buffers as modified buffers, tabs, carets, scroll),
//! the lease changes (a device that was cut turns read-only, saves its work on a `fork/` branch
//! and carries on there) and the status for the status bar.
//!
//! A restore that met this device's own change to a file gives the session's version as a buffer
//! marked "changed on disk", and the text on disk as a read-only buffer next to it, to compare.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use web_time::Instant;

use taco_platform::{Lifecycle, Platform, QrScan};
use taco_render::Rect;
use taco_session::session_doc::{FoldRange, Pos, Scroll, Selection as UiSelection, UiTab};
use taco_session::{BusyInfo, LeaseState, LifecycleEvent, RestoredSession, Status, StatusEvent, UiState};
use taco_ui::widgets::{ButtonKind, InputHooks, InputState, button, input};
use taco_ui::{Access, Cx, Element, Entity, Id, Role, canvas, div, text};

use crate::app::{App, Buffer, BufferKind, Msg, send};
use crate::identity::{GroupDir, Identity, device_name};
use crate::pair::{self, Joined, PairHost, ReplaceQuestion};
use crate::panels::Panel;
use crate::session::{Command, Event, SessionClient, SessionConfig};

/// How often the UI state is looked at for changes, in seconds.
const UI_CHECK: f64 = 0.2;
/// How often a waiting device asks again whether the session is free, in seconds.
const WAIT_RETRY: f64 = 2.0;
const DIALOG_WIDTH: f32 = 480.0;
/// Characters of the pairing code per line in the dialog.
const CODE_LINE: usize = 28;

/// Where the session of a workspace stands, as far as the UI tells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The thread is working on the open.
    Opening,
    /// The session is open here (the lease state says how: held, cut or forked).
    Open,
    /// Another device holds it.
    Busy(BusyInfo),
    /// The remote cannot be reached; nothing was opened.
    Offline(String),
    /// This device handed the lease back and is read-only until it opens again.
    Released,
    /// The session cannot be used here at all (not a git checkout, a bad remote).
    Failed(String),
}

/// What an open brought back, for the status line and for tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestoreSummary {
    pub files_written: usize,
    pub files_deleted: usize,
    pub unsaved_buffers: usize,
    pub tabs: usize,
    pub conflicts: Vec<String>,
}

/// The session of one workspace.
pub struct SessionSlot {
    pub client: SessionClient,
    pub phase: Phase,
    pub status: Option<Status>,
    /// Unix seconds of the last snapshot that reached the remote.
    pub last_pushed: Option<u64>,
    pub fork: Option<String>,
    pub restored: Option<RestoreSummary>,
    /// From the open command to the restored state on screen.
    pub opened_after: Option<Duration>,
    /// Warnings and other lines of the coordinator's log, for the info dialog.
    pub log: Vec<String>,
    asked_at: Instant,
    sent: HashMap<String, u64>,
    sent_ui: Option<UiState>,
    ui_checked: f64,
    waiting: Option<f64>,
    /// UI clock time of the last `SnapshotNow` a save asked for.
    snapshot_asked: f64,
}

impl SessionSlot {
    fn new(client: SessionClient) -> SessionSlot {
        SessionSlot {
            client,
            phase: Phase::Opening,
            status: None,
            last_pushed: None,
            fork: None,
            restored: None,
            opened_after: None,
            log: Vec::new(),
            asked_at: Instant::now(),
            sent: HashMap::new(),
            sent_ui: None,
            ui_checked: f64::NEG_INFINITY,
            waiting: None,
            snapshot_asked: f64::NEG_INFINITY,
        }
    }

    /// True when edits must be refused: the device was cut off, or it released the session.
    pub fn read_only(&self) -> bool {
        match self.phase {
            Phase::Released => true,
            Phase::Open => self.status.as_ref().is_some_and(|s| s.read_only),
            _ => false,
        }
    }

    /// The lease state while the session is open here.
    pub fn lease(&self) -> Option<LeaseState> {
        (self.phase == Phase::Open).then(|| self.status.as_ref().map(|s| s.state)).flatten()
    }

    /// True when the coordinator takes edits (held, or on a fork).
    pub fn writable(&self) -> bool {
        matches!(self.lease(), Some(LeaseState::Held | LeaseState::Forked))
    }
}

/// What a button of a dialog asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionAction {
    /// Keep asking until the session is free.
    Wait,
    TakeOver,
    Fork,
    Retry,
    Close,
    JoinSubmit,
    /// The device that joins replaces the earlier entry of the same machine (the old key is revoked).
    ReplaceOld,
    /// The device that joins is added as a new one, and the earlier entry stays.
    AddAsNew,
    /// Open the camera to read the pairing code from a QR code.
    ScanQr,
    /// Put the pairing code on the clipboard.
    CopyCode,
    /// Leave the group (the confirmation of the dialog).
    LeaveConfirm,
    /// Rename this device (the button of the rename dialog).
    RenameSubmit,
    /// Remove the device the dialog names from the group (the confirmation of the dialog).
    RemoveConfirm,
}

/// "Remove from group": the device it names and what the panel last knew about it.
pub struct RemoveDialog {
    /// The whole id of the device, as the node takes it.
    pub device: String,
    pub name: String,
    /// The first characters of the id, as the panel shows them.
    pub short: String,
    /// "online now", "last seen 3 min ago", ...
    pub seen: String,
    pub pending: Option<Receiver<Result<String, String>>>,
    pub error: Option<String>,
}

pub struct RenameDialog {
    pub input: Entity<InputState>,
    pub pending: Option<Receiver<Result<(), String>>>,
    /// The name that was sent, for the line that says it is done.
    pub sent: String,
    pub error: Option<String>,
}

pub struct LeaveDialog {
    /// The devices that stay in the group; zero when this device is alone in it.
    pub others: usize,
    pub pending: Option<Receiver<Result<(), String>>>,
    pub error: Option<String>,
}

/// What the pairing dialog says while its host starts.
pub const PREPARING: &str = "Preparing the code...";

/// The host of the pairing dialog: starting, running, or failed to start.
pub enum PairState {
    /// The endpoint and the port start on a thread of their own (binding, waiting for the addresses
    /// takes up to a second, more for the nearest public relay); the dialog says "Preparing the
    /// code...". Closing the dialog drops the receiver, and the thread then drops the host it
    /// started, which closes its endpoint and its port.
    Preparing(Receiver<Result<PairHost, String>>),
    /// Boxed: the host holds the listener, the endpoint and the code, far more than the others.
    Ready(Box<PairHost>),
    Failed(String),
}

impl PairState {
    /// The host, once it runs.
    pub fn ready(&self) -> Option<&PairHost> {
        match self {
            PairState::Ready(h) => Some(h.as_ref()),
            _ => None,
        }
    }
}

/// Starts the host of "Pair a device", on the thread of the dialog: `PairHost::start_with` unless a
/// test gives another ([`App::set_pair_starter`]).
pub type PairStarter = Arc<dyn Fn(&Identity, &pair::HostOptions) -> std::io::Result<PairHost> + Send + Sync>;

pub struct PairDialog {
    pub host: PairState,
    pub joined: Option<Joined>,
    /// A device that joins looks like an earlier member (same machine, new key); it waits for the
    /// answer of the buttons "Replace" and "Add as new device".
    pub question: Option<ReplaceQuestion>,
    /// The code as a picture, made once when the dialog opens.
    pub qr: Option<taco_render::Image>,
    /// The code was copied to the clipboard.
    pub copied: bool,
}

pub struct JoinDialog {
    pub input: Entity<InputState>,
    pub pending: Option<Receiver<Result<usize, String>>>,
    pub error: Option<String>,
}

pub enum Dialog {
    /// The session is held elsewhere, or the remote cannot be reached.
    Choice,
    /// A message and a Close button.
    Notice(String),
    /// The state of the session in words.
    Info,
    /// Boxed: it holds the listener and the code, far more than the other dialogs.
    Pair(Box<PairDialog>),
    Join(JoinDialog),
    Leave(LeaveDialog),
    Rename(RenameDialog),
    /// Remove another device from the group, after the person confirms.
    Remove(RemoveDialog),
}

fn unix_now() -> u64 {
    crate::identity::unix_now()
}

fn ago(secs: u64) -> String {
    match secs {
        0..=1 => "just now".into(),
        2..=59 => format!("{secs} s ago"),
        60..=3599 => format!("{} min ago", secs / 60),
        _ => format!("{} h ago", secs / 3600),
    }
}

impl App {
    // ---- starting ----

    /// Starts the session of the active workspace when the settings name a remote and the device is
    /// in a group. Does nothing when the workspace has one already, or is remote.
    pub(crate) fn ensure_session(&mut self) {
        let index = self.active;
        let Some(slot) = self.slots.get(index) else { return };
        if slot.session.is_some() {
            return;
        }
        let (Some(root), Some(remote)) = (slot.root.clone(), self.settings.session_remote.clone()) else { return };
        let Some(dir) = self.host.identity.clone() else {
            self.say("Session: no identity folder is configured on this device");
            return;
        };
        if self.identity.is_none() {
            match GroupDir::new(dir).load() {
                Ok(i) => self.identity = Some(i),
                Err(e) => {
                    self.say(format!(
                        "Session is off: {e}. Run \"Pair a device\" on the first device, or \"Join a group\""
                    ));
                    return;
                }
            }
        }
        let identity = self.identity.as_ref().expect("loaded above");
        let token = self.settings.session_token();
        let config = SessionConfig {
            workdir: root,
            remote,
            adapter: self.settings.session_adapter,
            token,
            crypto: identity.crypto(),
        };
        match SessionClient::start(config) {
            Ok(client) => {
                client.send(Command::Open);
                self.slots[index].session = Some(SessionSlot::new(client));
                self.say("Session: opening");
            }
            Err(e) => self.say(format!("Session: cannot start: {e}")),
        }
    }

    pub fn session(&self) -> Option<&SessionSlot> {
        self.active_slot()?.session.as_ref()
    }

    fn session_mut(&mut self) -> Option<&mut SessionSlot> {
        self.slots.get_mut(self.active)?.session.as_mut()
    }

    // ---- every frame ----

    /// Reads what the session thread sent and keeps the thread's picture of the editor current.
    /// Called with the platform's services, before the view is built.
    pub(crate) fn pump_session(&mut self, cx: &mut Cx) {
        self.pump_pairing(cx);
        let Some(slot) = self.session_mut() else { return };
        let events = slot.client.poll();
        for event in events {
            self.on_session_event(cx, event);
        }
        let now = cx.now();
        if let Some(slot) = self.session_mut()
            && let Some(at) = slot.waiting
            && matches!(slot.phase, Phase::Busy(_))
            && now >= at
        {
            slot.waiting = Some(now + WAIT_RETRY);
            slot.client.send(Command::Open);
        }
        self.sync_session(cx);
        self.apply_read_only(cx);
        if self.session().is_some() {
            cx.request_frame_at(now + 0.25);
        }
    }

    fn on_session_event(&mut self, cx: &mut Cx, event: Event) {
        log::info!("session event at {} ms: {}", crate::session::epoch_ms(), event_name(&event));
        match event {
            Event::Opened(restored) => {
                let summary = self.apply_restore(cx, &restored);
                let said = format!(
                    "Session open: {} files restored, {} unsaved buffers, {} tabs",
                    summary.files_written + summary.files_deleted,
                    summary.unsaved_buffers,
                    summary.tabs
                );
                if let Some(slot) = self.session_mut() {
                    slot.phase = Phase::Open;
                    slot.waiting = None;
                    slot.opened_after = Some(slot.asked_at.elapsed());
                    slot.restored = Some(summary);
                }
                if matches!(self.dialog, Some(Dialog::Choice)) {
                    self.close_dialog(cx);
                }
                self.say(said);
            }
            Event::Busy(info) => {
                let waiting = self.session().is_some_and(|s| s.waiting.is_some());
                if let Some(slot) = self.session_mut() {
                    slot.phase = Phase::Busy(info);
                }
                if !waiting && self.dialog.is_none() {
                    self.dialog = Some(Dialog::Choice);
                    cx.notify();
                }
            }
            Event::Unreachable(why) => {
                if let Some(slot) = self.session_mut() {
                    slot.phase = Phase::Offline(why.clone());
                    slot.waiting = None;
                }
                if self.dialog.is_none() {
                    self.dialog = Some(Dialog::Choice);
                    cx.notify();
                }
                self.say(format!("Session: the remote cannot be reached ({why})"));
            }
            Event::Failed(why) => {
                if let Some(slot) = self.session_mut()
                    && matches!(slot.phase, Phase::Opening)
                {
                    slot.phase = Phase::Failed(why.clone());
                }
                self.say(format!("Session: {why}"));
            }
            Event::Forked(branch) => {
                if let Some(slot) = self.session_mut() {
                    slot.phase = Phase::Open;
                    slot.fork = Some(branch.clone());
                }
                if matches!(self.dialog, Some(Dialog::Choice)) {
                    self.close_dialog(cx);
                }
                self.say(format!("Session: working on the branch {branch}"));
            }
            Event::Released(Ok(())) => {
                if let Some(slot) = self.session_mut() {
                    slot.phase = Phase::Released;
                }
                self.say("Session released: another device can open it");
            }
            Event::Released(Err(e)) => self.say(format!("Session not released: {e}")),
            Event::Snapshot(result) => self.tasks_snapshot(cx, result),
            Event::Log(entry) => self.on_log(cx, entry),
            Event::Status(status) => {
                if let Some(slot) = self.session_mut() {
                    slot.fork = status.fork_branch.clone().or(slot.fork.take());
                    slot.status = Some(*status);
                }
            }
        }
        cx.notify();
    }

    fn on_log(&mut self, cx: &mut Cx, entry: StatusEvent) {
        let line = match &entry {
            StatusEvent::Pushed { .. } => {
                if let Some(slot) = self.session_mut() {
                    slot.last_pushed = Some(unix_now());
                }
                return;
            }
            StatusEvent::Cut { by, generation } => {
                self.dialog = Some(Dialog::Notice(format!(
                    "Device {} took the session (generation {generation}). This device is read-only; its \
                     unsaved work is being saved on a branch fork/..., and the editor carries on there.",
                    by.short()
                )));
                cx.notify();
                format!("Session cut off by device {}", by.short())
            }
            StatusEvent::ForkSaved { branch } => format!("Work saved on the branch {branch}"),
            StatusEvent::Warning(w) => w.clone(),
            StatusEvent::Queued { reason } => format!("Session offline, snapshots wait in the queue ({reason})"),
            StatusEvent::Lease(_)
            | StatusEvent::Opened { .. }
            | StatusEvent::Busy(_)
            | StatusEvent::SnapshotTaken { .. }
            | StatusEvent::Released => return,
        };
        if let Some(slot) = self.session_mut() {
            slot.log.push(line.clone());
            if slot.log.len() > 50 {
                slot.log.remove(0);
            }
        }
        self.say(line);
    }

    /// Editors of a device without the lease take no input.
    fn apply_read_only(&mut self, cx: &mut Cx) {
        let ro = self.session().is_some_and(|s| s.read_only());
        let Some(live) = self.live() else { return };
        for b in live.buffers.iter().filter(|b| b.kind == BufferKind::File) {
            if cx.read(&b.editor, |e| e.read_only) != ro {
                cx.update(&b.editor, |e, _| e.read_only = ro);
            }
        }
    }

    // ---- editor to coordinator ----

    fn sync_session(&mut self, cx: &mut Cx) {
        if !self.session().is_some_and(|s| s.writable()) {
            return;
        }
        let Some(live) = self.live() else { return };
        let mut edits = Vec::new();
        let mut cleaned = Vec::new();
        let slot = self.session().expect("checked");
        for b in live.buffers.iter().filter(|b| b.kind == BufferKind::File) {
            let version = cx.read(&b.editor, |e| e.doc.model().version());
            if version != b.saved {
                if slot.sent.get(&b.id) != Some(&version) {
                    let text = cx.read(&b.editor, |e| e.doc.text());
                    edits.push((b.id.clone(), version, text.into_bytes()));
                }
            } else if slot.sent.contains_key(&b.id) {
                cleaned.push(b.id.clone());
            }
        }
        // Buffers closed with their changes discarded.
        let gone: Vec<String> = slot.sent.keys().filter(|id| live.buffer(id).is_none()).cloned().collect();
        let now = cx.now();
        let check_ui = now - slot.ui_checked >= UI_CHECK;
        let ui = check_ui.then(|| self.ui_state(cx));
        let slot = self.session_mut().expect("checked");
        for (id, version, bytes) in edits {
            slot.sent.insert(id.clone(), version);
            slot.client.send(Command::Edit(id, bytes));
        }
        for id in cleaned.into_iter().chain(gone) {
            slot.sent.remove(&id);
            slot.client.send(Command::Saved(id));
        }
        if let Some(ui) = ui {
            slot.ui_checked = now;
            if slot.sent_ui.as_ref() != Some(&ui) {
                slot.sent_ui = Some(ui.clone());
                slot.client.send(Command::Ui(Box::new(ui)));
            }
        }
    }

    /// The tabs, carets, scroll and panels as the session stores them.
    pub fn ui_state(&self, cx: &Cx) -> UiState {
        let Some(live) = self.live() else { return UiState::default() };
        // The files in the order of the editor panels, each once; a file in two panels has one
        // entry (its carets are the ones of the panel the keys act on).
        let mut files: Vec<&Buffer> = Vec::new();
        for pane in &live.panes {
            for id in &pane.files {
                if let Some(b) = live.buffer(id).filter(|b| b.kind == BufferKind::File)
                    && !files.iter().any(|f| f.id == b.id)
                {
                    files.push(b);
                }
            }
        }
        for b in live.buffers.iter().filter(|b| b.kind == BufferKind::File) {
            if !files.iter().any(|f| f.id == b.id) {
                files.push(b);
            }
        }
        let tabs = files
            .iter()
            .map(|b| {
                cx.read(&b.editor, |e| {
                    let rope = e.doc.rope();
                    let pos = |c: usize| {
                        let c = c.min(rope.len_chars());
                        let line = rope.char_to_line(c);
                        Pos { line: line as u32, col: (c - rope.line_to_char(line)) as u32 }
                    };
                    let sels = e.doc.selections();
                    let m = e.view.metrics;
                    UiTab {
                        path: b.id.clone(),
                        cursors: sels.iter().map(|s| pos(s.head)).collect(),
                        selections: sels
                            .iter()
                            .map(|s| UiSelection { anchor: pos(s.anchor), head: pos(s.head) })
                            .collect(),
                        scroll: Scroll {
                            top_line: (e.view.scroll_top() / m.line_height as f64).round() as u32,
                            left_col: (e.view.scroll_left() / m.char_width).round() as u32,
                        },
                        folds: Vec::<FoldRange>::new(),
                        pinned: live.panes.iter().any(|p| p.is_pinned(&b.id)),
                    }
                })
            })
            .collect();
        let active = self.active_buffer_id(cx);
        let active_tab = active.and_then(|a| files.iter().position(|b| b.id == a));
        // The lists of references and changes are results of a request, not layout to restore. Where the
        // panels sit is the business of each device (`layout.json`); what is open is part of the session.
        let open: Vec<&str> = Panel::ALL
            .into_iter()
            .filter(|p| !matches!(p, Panel::References | Panel::Changes | Panel::Web) && self.dock_open(cx, *p))
            .map(Panel::id)
            .collect();
        // The editor panels and what is open in each. A session from before editor panels has no
        // "editors" and comes back as one.
        let editors: Vec<serde_json::Value> = live
            .panes
            .iter()
            .map(|p| {
                let tabs: Vec<&str> =
                    p.files.iter().filter(|f| files.iter().any(|b| b.id == **f)).map(String::as_str).collect();
                let open = live.pane_buffer(cx, &p.id).filter(|b| tabs.contains(&b.as_str()));
                let pinned: Vec<&str> = p
                    .files
                    .iter()
                    .filter(|f| p.is_pinned(f) && tabs.contains(&f.as_str()))
                    .map(String::as_str)
                    .collect();
                let mut e = serde_json::json!({ "id": p.id, "tabs": tabs, "active": open });
                if !pinned.is_empty() {
                    e["pinned"] = serde_json::json!(pinned);
                }
                if let Some((of, side)) = &p.split {
                    e["of"] = serde_json::json!(of);
                    e["side"] = serde_json::json!(crate::editors::side_name(*side));
                }
                e
            })
            .collect();
        let layout = serde_json::json!({
            "open_panels": open,
            "editors": editors,
            "active_editor": live.active().id,
        });
        UiState { tabs, active_tab, layout }
    }

    /// Called after a file was saved: it is on disk, so the buffer is no longer unsaved, and a
    /// save is a moment for a snapshot.
    pub(crate) fn session_saved(&mut self, id: &str, snapshot: bool, now: f64) {
        let Some(slot) = self.session_mut() else { return };
        if !slot.writable() {
            return;
        }
        slot.sent.remove(id);
        slot.client.send(Command::Saved(id.to_owned()));
        // An auto save comes every pause in typing; a snapshot (a commit pushed to the remote)
        // for each of them would flood it, so those ask at most once in a while.
        let due = snapshot || now - slot.snapshot_asked >= crate::autosave::SNAPSHOT_EVERY;
        if due {
            slot.snapshot_asked = now;
            slot.client.send(Command::SnapshotNow);
        }
    }

    /// The platform's lifecycle: a pause (focus lost, Android's `onPause`) takes a snapshot.
    pub(crate) fn session_lifecycle(&mut self, state: Lifecycle) {
        let Some(slot) = self.session_mut() else { return };
        if state == Lifecycle::Paused && slot.writable() {
            slot.client.send(Command::Notify(LifecycleEvent::Pause));
        }
    }

    // ---- coordinator to editor ----

    /// Puts what an open brought back on screen.
    fn apply_restore(&mut self, cx: &mut Cx, restored: &RestoredSession) -> RestoreSummary {
        let mut summary = RestoreSummary {
            files_written: restored.written.len(),
            files_deleted: restored.deleted.len(),
            unsaved_buffers: restored.buffers.len(),
            conflicts: restored.conflicts.clone(),
            ..RestoreSummary::default()
        };
        if self.live().is_none() {
            return summary;
        }
        // Files the coordinator wrote or removed: the tree and the open buffers follow the disk.
        self.rescan(cx);
        let touched: Vec<String> = restored.written.iter().chain(&restored.deleted).cloned().collect();
        for path in touched {
            if self.live().is_some_and(|l| l.buffer(&path).is_some()) {
                self.check_buffer(cx, &path);
            }
        }
        // Unsaved buffers come back as modified buffers.
        for (path, bytes) in &restored.buffers {
            let text = String::from_utf8_lossy(bytes).into_owned();
            let conflict = restored.conflicts.contains(path);
            let disk = conflict.then(|| self.slots[self.active].ws.read(std::path::Path::new(path)).ok()).flatten();
            if self.live().is_some_and(|l| l.buffer(path).is_some()) {
                self.load_into(cx, path, &text);
            } else {
                let label = path.rsplit('/').next().unwrap_or(path).to_owned();
                let buffer = self.make_buffer(cx, path, &label, BufferKind::File, &text);
                self.live_mut().expect("live").buffers.push(buffer);
            }
            if let Some(b) = self.buffer_mut(path) {
                // The buffer is not what is on disk: it starts out modified.
                b.saved = u64::MAX;
                b.conflict = conflict;
            }
            if let Some(disk) = disk {
                let id = format!("compare:{path}");
                let label = format!("{} (on this device)", path.rsplit('/').next().unwrap_or(path));
                let disk_text = String::from_utf8_lossy(&disk).into_owned();
                if self.live().is_some_and(|l| l.buffer(&id).is_none()) {
                    let buffer = self.make_buffer(cx, &id, &label, BufferKind::Compare, &disk_text);
                    cx.update(&buffer.editor, |e, _| e.read_only = true);
                    self.live_mut().expect("live").buffers.push(buffer);
                }
            }
        }
        if let Some(ui) = &restored.ui {
            summary.tabs = self.apply_ui(cx, ui);
        }
        // What the session already has needs no second trip.
        let versions: Vec<(String, u64)> = self
            .live()
            .map(|l| {
                l.buffers
                    .iter()
                    .filter(|b| b.kind == BufferKind::File && b.saved == u64::MAX)
                    .map(|b| (b.id.clone(), cx.read(&b.editor, |e| e.doc.model().version())))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(slot) = self.session_mut() {
            slot.sent.extend(versions);
            slot.sent_ui = restored.ui.clone();
        }
        summary
    }

    /// What an open does with the UI state of a session: tabs, editor panels, carets, scroll and panels.
    /// Public so a host or a test can apply a state it holds.
    pub fn apply_ui_state(&mut self, cx: &mut Cx, ui: &UiState) -> usize {
        self.apply_ui(cx, ui)
    }

    /// Opens the tabs of `ui` in order and puts carets, selections and scroll back. Returns how
    /// many tabs came back; a file that is gone is left out.
    fn apply_ui(&mut self, cx: &mut Cx, ui: &UiState) -> usize {
        let mut restored = 0;
        let mut order: Vec<String> = Vec::new();
        let mut pinned_all: Vec<String> = Vec::new();
        for tab in &ui.tabs {
            if self.live().is_some_and(|l| l.buffer(&tab.path).is_none()) {
                self.open_file(cx, &tab.path);
            }
            let Some(buffer) = self.live().and_then(|l| l.buffer(&tab.path)) else { continue };
            let editor = buffer.editor;
            cx.update(&editor, |e, _| apply_tab(e, tab));
            order.push(tab.path.clone());
            if tab.pinned {
                pinned_all.push(tab.path.clone());
            }
            restored += 1;
        }
        let layout = ui.layout.as_object();
        let active = ui.active_tab.and_then(|i| ui.tabs.get(i)).map(|t| t.path.clone());
        self.apply_editors(
            cx,
            &order,
            &pinned_all,
            active,
            layout.and_then(|l| l.get("editors")),
            layout.and_then(|l| l.get("active_editor")),
        );
        if let Some(open) = layout.and_then(|l| l.get("open_panels")).and_then(|v| v.as_array()) {
            let open: Vec<&str> = open.iter().filter_map(|v| v.as_str()).collect();
            for p in Panel::ALL {
                if !matches!(p, Panel::References | Panel::Changes | Panel::Web) {
                    cx.update(&self.dock, |d, _| if open.contains(&p.id()) { d.show(p.id()) } else { d.hide(p.id()) });
                }
            }
        } else if let Some(open) = layout.and_then(|l| l.get("side_open")).and_then(|v| v.as_bool()) {
            // A snapshot of an older version: the side bar was the explorer.
            cx.update(&self.dock, |d, _| if open { d.show("explorer") } else { d.hide("explorer") });
        }
        restored
    }

    /// Puts the tabs of the session in the editor panels: the panels it names (made beside the
    /// panel they were split from when this device's layout lacks them), each with its tabs in
    /// order. A session without panels is one editor with all its tabs. The carets of a file come
    /// from the session's entry for it and are the same in every panel that shows it.
    fn apply_editors(
        &mut self,
        cx: &mut Cx,
        order: &[String],
        pinned_all: &[String],
        active: Option<String>,
        editors: Option<&serde_json::Value>,
        active_editor: Option<&serde_json::Value>,
    ) {
        use taco_ui::dock::DockSide;
        struct Spec {
            id: String,
            of: Option<String>,
            side: DockSide,
            tabs: Vec<String>,
            pinned: Vec<String>,
            open: Option<String>,
        }
        let mut specs: Vec<Spec> = Vec::new();
        for e in editors.and_then(|e| e.as_array()).into_iter().flatten() {
            let Some(id) = e.get("id").and_then(|v| v.as_str()).filter(|id| crate::panels::editor_number(id).is_some())
            else {
                continue;
            };
            if specs.iter().any(|s| s.id == id) {
                continue;
            }
            specs.push(Spec {
                id: id.to_owned(),
                of: e.get("of").and_then(|v| v.as_str()).map(str::to_owned),
                side: e
                    .get("side")
                    .and_then(|v| v.as_str())
                    .and_then(crate::editors::side_from)
                    .unwrap_or(DockSide::Right),
                tabs: e
                    .get("tabs")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default(),
                pinned: e
                    .get("pinned")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default(),
                open: e.get("active").and_then(|v| v.as_str()).map(str::to_owned),
            });
        }
        if !specs.iter().any(|s| s.id == "editor") {
            // Without the first editor in it the session is the old format: everything is in it.
            specs.clear();
            specs.push(Spec {
                id: "editor".into(),
                of: None,
                side: DockSide::Right,
                tabs: order.to_vec(),
                pinned: pinned_all.to_vec(),
                open: active.clone(),
            });
        }
        specs.sort_by_key(|s| crate::panels::editor_number(&s.id));
        specs.truncate(crate::panels::MOST_EDITORS);
        // The panels this device's layout lacks.
        for s in specs.iter().filter(|s| s.id != "editor") {
            let known = cx.read(&self.dock, |d| d.layout.panel_ids());
            if known.contains(&s.id) {
                continue;
            }
            let of = s.of.clone().filter(|o| known.contains(o)).unwrap_or_else(|| "editor".to_owned());
            cx.update(&self.dock, |d, _| d.add_panel(&s.id, &of, s.side));
        }
        self.sync_panes(cx);
        let Some(live) = self.live_mut() else { return };
        let exists = |live: &crate::app::Live, id: &String| live.buffer(id).is_some();
        let claimed: Vec<String> =
            specs.iter().flat_map(|s| s.tabs.iter().cloned()).filter(|t| exists(live, t)).collect();
        let mut tabs_to_set: Vec<(taco_ui::Entity<taco_ui::widgets::TabsState>, String)> = Vec::new();
        for pane in &mut live.panes {
            match specs.iter().find(|s| s.id == pane.id) {
                Some(s) => {
                    // What the pane keeps that is not a file (a diff) stays after its files.
                    let others: Vec<String> =
                        pane.files.iter().filter(|f| !order.contains(f) && !claimed.contains(f)).cloned().collect();
                    pane.files = s.tabs.iter().filter(|t| live.buffers.iter().any(|b| &b.id == *t)).cloned().collect();
                    pane.files.extend(others.into_iter().filter(|f| !live.buffers.iter().any(|b| &b.id == f)));
                    pane.pinned = s.pinned.iter().filter(|t| pane.files.contains(t)).cloned().collect();
                    pane.normalize_tab_order();
                    let open =
                        s.open.clone().filter(|o| pane.files.contains(o)).or_else(|| pane.files.first().cloned());
                    tabs_to_set.push((pane.tabs, open.unwrap_or_default()));
                }
                None => pane.files.retain(|f| !claimed.contains(f)),
            }
        }
        for (tabs, open) in tabs_to_set {
            cx.update(&tabs, |t, _| t.active = open);
        }
        // A panel of this device that the session does not have and nothing is left in goes.
        let empty: Vec<String> = self
            .live()
            .map(|l| l.panes.iter().filter(|p| p.id != "editor" && p.files.is_empty()).map(|p| p.id.clone()).collect())
            .unwrap_or_default();
        for id in empty {
            if !specs.iter().any(|s| s.id == id) {
                cx.update(&self.dock, |d, _| d.remove_panel(&id));
            }
        }
        self.sync_panes(cx);
        // Every view of a file starts at the carets and scroll the session stored for it.
        let views: Vec<(taco_ui::Entity<taco_ui::RustacoEditor>, Vec<taco_ui::Entity<taco_ui::widgets::ViewSlot>>)> =
            self.live()
                .map(|l| {
                    l.buffers
                        .iter()
                        .map(|b| (b.editor, l.panes.iter().filter_map(|p| p.view(&b.id)).collect::<Vec<_>>()))
                        .collect()
                })
                .unwrap_or_default();
        for (editor, slots) in views {
            let state = cx.read(&editor, |e| e.view_state());
            for v in slots {
                cx.update(&v, |m, _| m.state = state.clone());
            }
        }
        let wanted = active_editor.and_then(|v| v.as_str()).map(str::to_owned);
        let pane =
            wanted.filter(|w| self.live().is_some_and(|l| l.pane(w).is_some())).unwrap_or_else(|| "editor".to_owned());
        self.activate_pane(cx, &pane);
    }

    // ---- commands ----

    /// The session and pairing commands of the palette. True when `id` was one of them.
    pub(crate) fn session_command(&mut self, cx: &mut Cx, id: &str) -> bool {
        match id {
            "session.open" => self.session_ask(cx, Command::Open, "Opening the session"),
            "session.take" => {
                if matches!(self.session().map(|s| &s.phase), Some(Phase::Busy(_))) {
                    self.session_ask(cx, Command::TakeOver, "Taking the session over");
                } else {
                    self.say("There is no session held elsewhere to take over");
                }
            }
            "session.release" => {
                match self.session() {
                    Some(s) if s.writable() => {
                        // Unsaved buffers go out with the last snapshot.
                        self.sync_session(cx);
                        if let Some(s) = self.session_mut() {
                            s.client.send(Command::Release);
                        }
                        self.say("Releasing the session");
                    }
                    Some(_) => self.say("This device does not hold the session"),
                    None => self.say("Sessions are off: set session.remote in the settings"),
                }
            }
            "session.fork" => self.session_ask(cx, Command::OpenFork, "Opening a fork"),
            "session.snapshot" => self.session_ask(cx, Command::SnapshotNow, "Taking a snapshot"),
            "session.info" => {
                if self.session().is_some() {
                    self.dialog = Some(Dialog::Info);
                } else {
                    self.say("Sessions are off: set session.remote in the settings");
                }
            }
            "device.pair" => self.open_pair_dialog(cx),
            "device.join" => self.open_join_dialog(cx),
            "group.leave" => self.open_leave_dialog(cx),
            "group.remove" => self.open_remove_dialog(cx),
            "device.rename" => self.open_rename_dialog(cx),
            _ => return false,
        }
        true
    }

    fn session_ask(&mut self, _cx: &mut Cx, command: Command, said: &str) {
        let Some(slot) = self.session_mut() else {
            self.say("Sessions are off: set session.remote in the settings");
            return;
        };
        if matches!(command, Command::Open | Command::TakeOver) {
            slot.asked_at = Instant::now();
        }
        slot.client.send(command);
        self.say(said);
    }

    pub(crate) fn session_action(&mut self, cx: &mut Cx, action: SessionAction) {
        match action {
            SessionAction::Wait => {
                let now = cx.now();
                if let Some(slot) = self.session_mut() {
                    slot.waiting = Some(now + WAIT_RETRY);
                }
                self.close_dialog(cx);
                self.say("Waiting for the other device to release the session");
            }
            SessionAction::TakeOver => {
                self.close_dialog(cx);
                self.session_command(cx, "session.take");
            }
            SessionAction::Fork => {
                self.close_dialog(cx);
                self.session_command(cx, "session.fork");
            }
            SessionAction::Retry => {
                self.close_dialog(cx);
                self.session_command(cx, "session.open");
            }
            SessionAction::Close => self.close_dialog(cx),
            SessionAction::JoinSubmit => self.submit_join(cx),
            SessionAction::ReplaceOld => self.answer_replace(cx, true),
            SessionAction::AddAsNew => self.answer_replace(cx, false),
            SessionAction::ScanQr => {
                if self.services.scanning.is_none() {
                    self.services.want_scan = true;
                    if let Some(Dialog::Join(j)) = &mut self.dialog {
                        j.error = None;
                    }
                    cx.notify();
                }
            }
            SessionAction::LeaveConfirm => self.confirm_leave(cx),
            SessionAction::RemoveConfirm => self.confirm_remove(cx),
            SessionAction::RenameSubmit => self.submit_rename(cx),
            SessionAction::CopyCode => {
                if let Some(Dialog::Pair(p)) = &mut self.dialog
                    && let Some(h) = p.host.ready()
                {
                    cx.set_clipboard(h.code().to_owned());
                    p.copied = true;
                    cx.notify();
                }
            }
        }
    }

    pub(crate) fn close_dialog(&mut self, cx: &mut Cx) {
        match self.dialog.take() {
            Some(Dialog::Join(j)) => cx.remove(j.input),
            Some(Dialog::Rename(r)) => cx.remove(r.input),
            _ => {}
        }
        cx.notify();
    }

    // ---- renaming this device ----

    /// The name of this device as the group panel shows it now, if the panel has read the group.
    fn own_group_name(&self) -> Option<String> {
        let view = self.group.view.as_ref()?;
        view.devices.iter().find(|d| d.this).map(|d| d.name.clone())
    }

    fn open_rename_dialog(&mut self, cx: &mut Cx) {
        if self.group_connector().is_none() || self.group_size().is_none() {
            self.say("This device is not in a group, so there is no name to change");
            return;
        }
        let current = self.own_group_name().unwrap_or_default();
        let input = cx.new_entity(InputState::new(&current));
        self.dialog = Some(Dialog::Rename(RenameDialog { input, pending: None, sent: String::new(), error: None }));
        cx.request_focus(Id::new("rename-name"));
        cx.notify();
    }

    fn submit_rename(&mut self, cx: &mut Cx) {
        let Some(connector) = self.group_connector() else { return };
        let Some(Dialog::Rename(r)) = &mut self.dialog else { return };
        if r.pending.is_some() {
            return;
        }
        let name = taco_identity::clean_name(&cx.read(&r.input, |i| i.text.clone()));
        if name.is_empty() {
            r.error = Some("Type a name first".into());
            cx.notify();
            return;
        }
        let (tx, rx) = mpsc::channel();
        r.pending = Some(rx);
        r.sent = name.clone();
        r.error = None;
        std::thread::spawn(move || {
            let _ = tx.send(connector.rename(&name));
        });
        cx.notify();
    }

    // ---- pairing ----

    fn open_pair_dialog(&mut self, cx: &mut Cx) {
        let Some(dir) = self.host.identity.clone() else {
            self.say("No identity folder is configured on this device");
            return;
        };
        let dir = GroupDir::new(dir);
        if !dir.has_group() {
            if let Err(e) = dir.create_group(&device_name()) {
                self.say(format!("Could not create the device group: {e}"));
                return;
            }
            self.identity = None;
            self.say("Created a device group with this device in it");
        }
        if self.identity.is_none() {
            match dir.load() {
                Ok(i) => self.identity = Some(i),
                Err(e) => {
                    self.say(format!("Cannot load the device group: {e}"));
                    return;
                }
            }
        }
        let identity = self.identity.clone().expect("loaded");
        // TACO_PAIR_PORT fixes the port, for a device behind a port forward (the Windows VM check).
        let port = std::env::var("TACO_PAIR_PORT").ok().and_then(|p| p.trim().parse().ok()).unwrap_or(0);
        // The code is served through the relay and on the local network at once: the relay needs
        // no open port, the local network works without the internet.
        let options =
            pair::HostOptions::everywhere(pair::lan_address(), port, pair::CODE_TTL_SECS, self.relay_setting());
        // Starting the relay endpoint takes a moment: not on this thread. The dialog shows at once.
        let starter = self.pair_starter.clone();
        let (tx, rx) = mpsc::channel();
        let started = std::thread::Builder::new().name("taco-pair-start".into()).spawn(move || {
            let host = match starter {
                Some(start) => start(&identity, &options),
                None => PairHost::start_with(&identity, &options),
            };
            // A dialog closed meanwhile has dropped the receiver: the host is dropped here, and its
            // endpoint and port close with it.
            let _ = tx.send(host.map_err(|e| e.to_string()));
        });
        let host = match started {
            Ok(_) => PairState::Preparing(rx),
            Err(e) => PairState::Failed(format!("the pairing could not start a thread: {e}")),
        };
        self.dialog =
            Some(Dialog::Pair(Box::new(PairDialog { qr: None, host, joined: None, question: None, copied: false })));
        cx.notify();
        // A device that was waiting for a group can start its session now.
        self.ensure_session();
    }

    /// Gives "Pair a device" another way to start its host, for a test that holds the start back.
    pub fn set_pair_starter(&mut self, starter: PairStarter) {
        self.pair_starter = Some(starter);
    }

    /// The host of the dialog has started: the code, the QR code and the question about earlier devices.
    fn pair_host_ready(p: &mut PairDialog, host: PairHost) {
        for why in host.unavailable() {
            log::warn!("pairing: a path is not offered, {why}");
        }
        if let Some(path) = std::env::var_os("TACO_PAIR_CODE_FILE") {
            // For scripts and device checks: the one-time code as a file, while the dialog is open.
            let _ = std::fs::write(path, host.code());
        }
        // This dialog is watched, so it can ask about a device that is an earlier member again.
        host.ask_to_replace(true);
        p.qr = host.qr().and_then(pair::qr_image);
        p.host = PairState::Ready(Box::new(host));
    }

    /// The buttons of the question "this looks like an earlier device: replace it?".
    fn answer_replace(&mut self, cx: &mut Cx, replace: bool) {
        if let Some(Dialog::Pair(p)) = &mut self.dialog
            && p.question.take().is_some()
            && let Some(h) = p.host.ready()
        {
            h.answer(replace);
            cx.notify();
        }
    }

    /// How long ago the group panel last heard from the device the question names, if it knows.
    fn last_heard(&self, device: &taco_identity::DeviceId) -> Option<u64> {
        let hex = device.to_hex();
        let view = self.group.view.as_ref()?;
        view.devices.iter().find(|d| !d.this && hex.starts_with(&d.id)).and_then(|d| d.last_seen_secs)
    }

    fn open_join_dialog(&mut self, cx: &mut Cx) {
        if self.host.identity.is_none() {
            self.say("No identity folder is configured on this device");
            return;
        }
        let input = cx.new_entity(InputState::new(""));
        self.dialog = Some(Dialog::Join(JoinDialog { input, pending: None, error: None }));
        cx.request_focus(Id::new("join-code"));
        cx.notify();
    }

    fn submit_join(&mut self, cx: &mut Cx) {
        let Some(path) = self.host.identity.clone() else { return };
        let Some(Dialog::Join(j)) = &mut self.dialog else { return };
        if j.pending.is_some() {
            return;
        }
        let code = cx.read(&j.input, |i| i.text.trim().to_owned());
        if code.is_empty() {
            j.error = Some("Paste the pairing code first".into());
            cx.notify();
            return;
        }
        let (tx, rx) = mpsc::channel();
        j.pending = Some(rx);
        j.error = None;
        let name = device_name();
        let options = pair::JoinOptions {
            net: Some(pair::NetPaths { relay: self.relay_setting(), ..pair::NetPaths::default() }),
            ..pair::JoinOptions::default()
        };
        std::thread::spawn(move || {
            let result = pair::join_with(&GroupDir::new(path), &code, &name, &options, taco_pair::machine::hint);
            if let Err(e) = &result {
                log::warn!("joining a group failed: {e}");
            }
            let _ = tx.send(result.map_err(|e| e.to_string()));
        });
        cx.notify();
    }

    /// The relay this device uses: the file `relay` in the node's folder, else `network.relay` of the
    /// settings, as the node of the app reads it. `None` is the default, `public`.
    fn relay_setting(&self) -> Option<String> {
        let from_file = self
            .host
            .identity
            .as_ref()
            // An empty file is `public`, and it wins over the settings, as for the node.
            .and_then(|dir| std::fs::read_to_string(dir.join("relay")).ok());
        from_file.or_else(|| self.settings.network_relay.clone())
    }

    // ---- leaving the group ----

    fn open_leave_dialog(&mut self, cx: &mut Cx) {
        if self.group_connector().is_none() {
            self.say("This device has no Taco node, so it has no group to leave");
            return;
        }
        let Some(size) = self.group_size() else {
            self.say("This device is not in a group");
            return;
        };
        self.dialog = Some(Dialog::Leave(LeaveDialog { others: size - 1, pending: None, error: None }));
        cx.notify();
    }

    /// Stops the node and removes the membership files, on a thread of its own (the node takes a
    /// moment to stop); `pump_pairing` reads the answer.
    fn confirm_leave(&mut self, cx: &mut Cx) {
        let Some(connector) = self.group_connector() else { return };
        let Some(Dialog::Leave(l)) = &mut self.dialog else { return };
        if l.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        l.pending = Some(rx);
        l.error = None;
        std::thread::spawn(move || {
            let _ = tx.send(connector.leave());
        });
        cx.notify();
    }

    // ---- removing another device ----

    /// "Remove from group..." for the device selected in the group panel. This device is not
    /// removed this way (it leaves), and a device the list does not hold cannot be removed.
    fn open_remove_dialog(&mut self, cx: &mut Cx) {
        if self.group_connector().is_none() || self.group_size().is_none() {
            self.say("This device is not in a group, so there is no device to remove");
            return;
        }
        let Some(d) = self.selected_device(cx) else {
            self.say("Select another device in the Group panel first");
            return;
        };
        if d.this {
            self.say("This device is not removed, it leaves: use Leave this group");
            return;
        }
        if d.device.is_empty() {
            self.say(format!("{} is not in the device list of this group, so it cannot be removed", d.name));
            return;
        }
        let seen = if d.online {
            if d.idle { "online, idle".to_owned() } else { "online now".to_owned() }
        } else {
            match d.last_seen_secs {
                Some(s) => format!("last seen {}", crate::group_panel::ago(s)),
                None => "not seen since this device's node started".to_owned(),
            }
        };
        self.dialog = Some(Dialog::Remove(RemoveDialog {
            device: d.device.clone(),
            name: d.name.clone(),
            short: d.id.clone(),
            seen,
            pending: None,
            error: None,
        }));
        // Enter is not a removal: the focus starts on Cancel.
        cx.request_focus(Id::new("session-close"));
        cx.notify();
    }

    /// Signs the revocation through the node, on a thread of its own; `pump_pairing` reads the answer.
    fn confirm_remove(&mut self, cx: &mut Cx) {
        let Some(connector) = self.group_connector() else { return };
        let Some(Dialog::Remove(r)) = &mut self.dialog else { return };
        if r.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        r.pending = Some(rx);
        r.error = None;
        let device = r.device.clone();
        std::thread::spawn(move || {
            let _ = tx.send(connector.remove(&device));
        });
        cx.notify();
    }

    /// The device is out of its group: nothing of the old one is kept running or shown.
    fn left_group(&mut self, cx: &mut Cx) {
        self.dialog = None;
        for slot in &mut self.slots {
            slot.session = None;
        }
        self.identity = None;
        self.forget_group();
        self.say("Left the group. This device keeps its key; Pair a device creates a group, Join a group joins one");
        cx.notify();
    }

    /// Every frame, with the platform: opens the camera scanner when asked and reads its answer. A
    /// code that was read is typed into the field and joined like a typed one.
    pub(crate) fn scan_service(&mut self, cx: &mut Cx, platform: &mut dyn Platform) {
        let can = platform.can_scan_qr();
        if can != self.services.can_scan {
            self.services.can_scan = can;
            cx.notify();
        }
        if std::mem::take(&mut self.services.want_scan) && self.services.scanning.is_none() {
            match platform.scan_qr() {
                Ok(rx) => self.services.scanning = Some(rx),
                Err(e) => self.join_error(cx, format!("The camera cannot be opened: {e}. Type the code instead.")),
            }
        }
        let Some(rx) = &self.services.scanning else { return };
        let answer = match rx.try_recv() {
            Ok(answer) => answer,
            Err(mpsc::TryRecvError::Empty) => {
                let at = cx.now() + 0.25;
                cx.request_frame_at(at);
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => QrScan::Failed("the scanner stopped without an answer".into()),
        };
        self.services.scanning = None;
        match answer {
            QrScan::Code(code) => {
                if let Some(Dialog::Join(j)) = &self.dialog {
                    let input = j.input;
                    cx.update(&input, |i, _| *i = InputState::new(&code));
                    self.submit_join(cx);
                }
            }
            QrScan::Cancelled => cx.notify(),
            QrScan::NoCamera => self.join_error(cx, "This device has no camera. Type the code instead.".into()),
            QrScan::PermissionDenied => self.join_error(
                cx,
                "Camera access is denied. Allow it for Taco in the Android settings, or type the code.".into(),
            ),
            QrScan::Failed(why) => {
                self.join_error(cx, format!("The camera did not work: {why}. Type the code instead."))
            }
        }
    }

    /// One line under the code field; in the status bar when the dialog is gone.
    fn join_error(&mut self, cx: &mut Cx, line: String) {
        match &mut self.dialog {
            Some(Dialog::Join(j)) => {
                j.error = Some(line);
                cx.notify();
            }
            _ => self.say(line),
        }
    }

    fn pump_pairing(&mut self, cx: &mut Cx) {
        let mut joined_here = false;
        let mut left_here = false;
        match &mut self.dialog {
            Some(Dialog::Pair(p)) => {
                if let PairState::Preparing(rx) = &p.host {
                    match rx.try_recv() {
                        Ok(Ok(host)) => {
                            Self::pair_host_ready(p, host);
                            cx.notify();
                        }
                        Ok(Err(e)) => {
                            p.host = PairState::Failed(e);
                            cx.notify();
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            let at = cx.now() + 0.05;
                            cx.request_frame_at(at);
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            p.host = PairState::Failed("the pairing stopped while it started".into());
                            cx.notify();
                        }
                    }
                }
                if let Some(h) = p.host.ready()
                    && let Some(j) = h.joined()
                {
                    p.joined = Some(j);
                    p.question = None;
                    cx.notify();
                }
                if let Some(h) = p.host.ready()
                    && p.joined.is_none()
                    && let Some(q) = h.question()
                {
                    p.question = Some(q);
                    // Enter answers the question the way the dialog suggests: replace.
                    cx.request_focus(Id::new("pair-replace"));
                    cx.notify();
                }
                let now = unix_now();
                if let Some(h) = p.host.ready() {
                    // The countdown on the dialog, and a look for the question a few times a second.
                    if now <= h.expires_at() {
                        let at = cx.now() + 0.25;
                        cx.request_frame_at(at);
                    }
                }
            }
            Some(Dialog::Leave(l)) => {
                if let Some(rx) = &l.pending {
                    match rx.try_recv() {
                        Ok(Ok(())) => left_here = true,
                        Ok(Err(e)) => {
                            l.pending = None;
                            l.error = Some(format!("Leaving failed: {e}"));
                            cx.notify();
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            let at = cx.now() + 0.1;
                            cx.request_frame_at(at);
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            l.pending = None;
                            l.error = Some("Leaving stopped without an answer".into());
                            cx.notify();
                        }
                    }
                }
            }
            Some(Dialog::Remove(r)) => {
                if let Some(rx) = &r.pending {
                    match rx.try_recv() {
                        Ok(Ok(name)) => {
                            let name = if name.is_empty() { r.name.clone() } else { name };
                            let device = r.device.clone();
                            self.close_dialog(cx);
                            self.forget_device(&device);
                            self.say(format!(
                                "Removed {name} from the group. It can come back only by pairing again with a new code"
                            ));
                        }
                        Ok(Err(e)) => {
                            r.pending = None;
                            r.error = Some(format!("Removing failed: {e}"));
                            cx.notify();
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            let at = cx.now() + 0.1;
                            cx.request_frame_at(at);
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            r.pending = None;
                            r.error = Some("Removing stopped without an answer".into());
                            cx.notify();
                        }
                    }
                }
            }
            Some(Dialog::Rename(r)) => {
                if let Some(rx) = &r.pending {
                    match rx.try_recv() {
                        Ok(Ok(())) => {
                            let msg = format!("This device is called \"{}\" in the group now", r.sent);
                            self.close_dialog(cx);
                            self.say(msg);
                            self.group.next_poll = 0.0;
                        }
                        Ok(Err(e)) => {
                            r.pending = None;
                            r.error = Some(format!("Renaming failed: {e}"));
                            cx.notify();
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            let at = cx.now() + 0.1;
                            cx.request_frame_at(at);
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            r.pending = None;
                            r.error = Some("Renaming stopped without an answer".into());
                            cx.notify();
                        }
                    }
                }
            }
            Some(Dialog::Join(j)) => {
                if let Some(rx) = &j.pending {
                    match rx.try_recv() {
                        Ok(Ok(members)) => {
                            joined_here = true;
                            let msg = format!("Joined the group; it has {members} devices now");
                            self.close_dialog(cx);
                            self.say(msg);
                        }
                        Ok(Err(e)) => {
                            j.pending = None;
                            j.error = Some(e);
                            cx.notify();
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            let at = cx.now() + 0.1;
                            cx.request_frame_at(at);
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            j.pending = None;
                            j.error = Some("the join stopped without an answer".into());
                        }
                    }
                }
            }
            _ => {}
        }
        if joined_here {
            self.identity = None;
            self.ensure_session();
        }
        if left_here {
            self.left_group(cx);
        }
    }

    // ---- the status bar ----

    /// The session's part of the status bar, empty when sessions are off here.
    pub fn session_line(&self) -> Option<String> {
        let s = self.session()?;
        let mut line = match &s.phase {
            Phase::Opening => "Session: opening".to_owned(),
            Phase::Busy(_) => "Session: held on another device".to_owned(),
            Phase::Offline(_) => "Session: offline".to_owned(),
            Phase::Released => "Session: released".to_owned(),
            Phase::Failed(_) => "Session: unavailable".to_owned(),
            Phase::Open => match s.status.as_ref().map(|st| st.state) {
                Some(LeaseState::Held) => "Session: held".to_owned(),
                Some(LeaseState::Cut) => "Session: cut off, read-only".to_owned(),
                Some(LeaseState::Forked) => {
                    format!("Session: on {}", s.fork.as_deref().unwrap_or("a fork branch"))
                }
                Some(LeaseState::Released) | None => "Session: released".to_owned(),
            },
        };
        if let Some(st) = &s.status
            && s.phase == Phase::Open
        {
            if !st.online {
                line.push_str(", offline");
            }
            if st.unpushed {
                line.push_str(", unpushed");
            }
            if let Some(at) = s.last_pushed {
                line.push_str(&format!(", snapshot {}", ago(unix_now().saturating_sub(at))));
            }
        }
        Some(line)
    }

    // ---- dialogs ----

    pub(crate) fn dialog_popup(&self, cx: &mut Cx) -> Option<Element> {
        let dialog = self.dialog.as_ref()?;
        let t = cx.theme.clone();
        let q = self.queue;
        let act = move |a: SessionAction| move |cx: &mut Cx| send(cx, q, Msg::Session(a));
        // Every sentence of a dialog is in the accessibility tree: what it says as a label, and what
        // changes while it is open (progress, a failure) as a status that a screen reader reads out.
        let line = |s: String| text(&s, t.ui_text(), t.text).wrapped().access(Access::new(Role::Label).label(&s));
        let muted =
            |s: String| text(&s, t.ui_text(), t.text_muted).wrapped().access(Access::new(Role::Label).label(&s));
        let status = |s: String, color| {
            div()
                .child(text(&s, t.ui_text(), color).wrapped())
                .access(Access::new(Role::Status).label(&s).live(taco_ui::Live::Polite))
        };
        let width = crate::view::modal_width(cx, DIALOG_WIDTH);
        let mut body = div().col().gap(12.0).p(16.0).w(width);
        let mut buttons: Vec<Element> = Vec::new();
        let title: &str;
        match dialog {
            Dialog::Choice => {
                let phase = self.session().map(|s| s.phase.clone());
                match phase {
                    Some(Phase::Busy(info)) => {
                        title = "The session is open on another device";
                        let seen = ago(unix_now().saturating_sub(info.last_seen.max(0) as u64));
                        body = body
                            .child(line(format!("Device {} holds it, last seen {seen}.", info.holder.short())))
                            .child(muted(
                                "Wait until it releases the session, take it over (that device turns read-only and \
                                 saves its work on a fork branch), or open a fork and leave the session alone."
                                    .into(),
                            ));
                        let wait = Id::new("session-wait");
                        buttons.push(button(cx, wait, "Wait", ButtonKind::Secondary, act(SessionAction::Wait)));
                        buttons.push(button(
                            cx,
                            Id::new("session-take"),
                            "Take session",
                            ButtonKind::Primary,
                            act(SessionAction::TakeOver),
                        ));
                        buttons.push(button(
                            cx,
                            Id::new("session-fork"),
                            "Open fork",
                            ButtonKind::Secondary,
                            act(SessionAction::Fork),
                        ));
                    }
                    Some(Phase::Offline(why)) => {
                        title = "The session remote cannot be reached";
                        body = body.child(line(why)).child(muted(
                            "Retry when the network is back, or open a fork: the work is saved on a branch and \
                             pushed when the remote answers."
                                .into(),
                        ));
                        let retry = Id::new("session-retry");
                        buttons.push(button(cx, retry, "Retry", ButtonKind::Primary, act(SessionAction::Retry)));
                        buttons.push(button(
                            cx,
                            Id::new("session-fork"),
                            "Open fork",
                            ButtonKind::Secondary,
                            act(SessionAction::Fork),
                        ));
                    }
                    _ => title = "Session",
                }
                buttons.push(button(
                    cx,
                    Id::new("session-close"),
                    "Close",
                    ButtonKind::Ghost,
                    act(SessionAction::Close),
                ));
            }
            Dialog::Notice(message) => {
                title = "Session";
                body = body.child(line(message.clone()));
                let close = Id::new("session-close");
                buttons.push(button(cx, close, "Close", ButtonKind::Primary, act(SessionAction::Close)));
            }
            Dialog::Info => {
                title = "Session";
                if let Some(s) = self.session() {
                    body = body.child(line(self.session_line().unwrap_or_default()));
                    if let Some(st) = &s.status {
                        body = body.child(muted(format!(
                            "Generation {}, {}, {}.",
                            st.generation,
                            if st.online { "online" } else { "offline" },
                            if st.unpushed { "something waits to be pushed" } else { "everything is pushed" }
                        )));
                    }
                    if let Some(branch) = &s.fork {
                        body = body.child(muted(format!("Fork branch: {branch}")));
                    }
                    for entry in s.log.iter().rev().take(5) {
                        body = body.child(muted(entry.clone()));
                    }
                }
                let close = Id::new("session-close");
                buttons.push(button(cx, close, "Close", ButtonKind::Primary, act(SessionAction::Close)));
            }
            Dialog::Pair(p) => {
                title = "Pair a device";
                match &p.host {
                    PairState::Ready(host) => {
                        if let Some(j) = &p.joined {
                            let mut said = format!("Device {} joined the group as \"{}\".", j.device.short(), j.name);
                            if let Some(old) = &j.replaced {
                                said.push_str(&format!(" It replaced \"{}\", whose key is revoked.", old.name));
                            }
                            body = body.child(line(said));
                        } else if let Some(q) = &p.question {
                            let seen = self
                                .last_heard(&q.old.id)
                                .map(|secs| format!(" (last seen {})", ago(secs)))
                                .unwrap_or_default();
                            body = body
                                .child(line(format!(
                                    "This looks like \"{}\"{seen}, which was in the group before.",
                                    q.old.name
                                )))
                                .child(muted(format!(
                                    "The device that joins is called \"{}\" and is on the same machine. Replace revokes \
                                     the old key and keeps the name \"{}\". Add as new device keeps both.",
                                    q.new_name, q.old.name
                                )));
                        } else {
                            let left = host.expires_at().saturating_sub(unix_now());
                            body = body.child(muted(format!(
                                "On the other device run \"Join a group\" and scan the QR code or enter the one-time \
                                 code below (expires in {} min {} s).",
                                left / 60,
                                left % 60
                            )));
                            let stack = width < 430.0;
                            let mut side_by_side = if stack {
                                div().col().items_center().gap(12.0)
                            } else {
                                div().row().items_center().gap(14.0)
                            };
                            if let Some(image) = &p.qr {
                                let image = image.clone();
                                side_by_side = side_by_side.child(
                                    div().border(t.line).no_shrink().child(
                                        canvas(move |rect: Rect, scene, _| scene.image(rect, &image))
                                            .size(144.0, 144.0)
                                            .no_shrink()
                                            .access(Access::new(Role::Image).label("Pairing QR code")),
                                    ),
                                );
                            }
                            let code = host.code();
                            let mut block = div()
                                .col()
                                .gap(2.0)
                                .p(10.0)
                                .bg(t.raised)
                                .border(t.line)
                                .child(text("ONE-TIME CODE", t.label_text(), t.text_muted))
                                .child(div().h(2.0))
                                .access(Access::new(Role::Group).label("Pairing code").value(code.to_owned()));
                            if stack {
                                block = block.w_full();
                            } else {
                                block = block.grow(1.0);
                            }
                            let chars: Vec<char> = code.chars().collect();
                            for chunk in chars.chunks(CODE_LINE) {
                                block = block.child(text(chunk.iter().collect::<String>(), t.small_mono(), t.text));
                            }
                            side_by_side = side_by_side.child(block);
                            body = body.child(side_by_side);
                        }
                    }
                    PairState::Preparing(_) => {
                        body = body.child(
                            div()
                                .child(muted(PREPARING.to_owned()))
                                .access(Access::new(Role::Status).label(PREPARING).live(taco_ui::Live::Polite)),
                        );
                    }
                    PairState::Failed(e) => body = body.child(status(format!("Cannot start pairing: {e}"), t.note)),
                }
                let ready = p.host.ready().is_some();
                if ready && p.joined.is_none() && p.question.is_some() {
                    buttons.push(button(
                        cx,
                        Id::new("pair-replace"),
                        "Replace",
                        ButtonKind::Primary,
                        act(SessionAction::ReplaceOld),
                    ));
                    buttons.push(button(
                        cx,
                        Id::new("pair-add-new"),
                        "Add as new device",
                        ButtonKind::Secondary,
                        act(SessionAction::AddAsNew),
                    ));
                } else if ready && p.joined.is_none() {
                    let label = if p.copied { "Copied" } else { "Copy code" };
                    buttons.push(button(
                        cx,
                        Id::new("pair-copy"),
                        label,
                        ButtonKind::Secondary,
                        act(SessionAction::CopyCode),
                    ));
                }
                let close = Id::new("session-close");
                // While the question waits, Replace is the main button; closing cancels the pairing.
                let kind = if p.question.is_some() { ButtonKind::Ghost } else { ButtonKind::Primary };
                // The header has the "Close" of the kit; this one says what closing does here.
                let label = if p.joined.is_some() {
                    "Done"
                } else if matches!(p.host, PairState::Failed(_)) {
                    "OK"
                } else {
                    "Stop pairing"
                };
                buttons.push(button(cx, close, label, kind, act(SessionAction::Close)));
            }
            Dialog::Leave(l) => {
                title = "Leave this group";
                let what = if l.others == 0 {
                    "This device is the only one in the group. Leaving deletes the group: the group key is removed \
                     from this device and no other device holds it. The device key stays."
                        .to_owned()
                } else {
                    format!(
                        "The node of this device stops and the device forgets the group key and the device list. \
                         The device key stays. The {} other {} keep the group and show this device as offline \
                         until one of them removes it.",
                        l.others,
                        if l.others == 1 { "device" } else { "devices" }
                    )
                };
                body = body.child(muted(what));
                if l.pending.is_some() {
                    body = body.child(status("Leaving...".into(), t.text_muted));
                } else {
                    buttons.push(button(
                        cx,
                        Id::new("leave-confirm"),
                        "Leave this group",
                        ButtonKind::Primary,
                        act(SessionAction::LeaveConfirm),
                    ));
                    buttons.push(button(
                        cx,
                        Id::new("session-close"),
                        "Cancel",
                        ButtonKind::Ghost,
                        act(SessionAction::Close),
                    ));
                }
                if let Some(e) = &l.error {
                    body = body.child(status(e.clone(), t.note));
                }
            }
            Dialog::Rename(r) => {
                title = "Rename this device";
                body = body.child(muted(
                    "The new name is shown for this device on every device of the group. Other devices cannot change it."
                        .into(),
                ));
                let hooks = InputHooks {
                    on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Session(SessionAction::RenameSubmit)))),
                    on_escape: Some(Rc::new(move |cx| send(cx, q, Msg::Session(SessionAction::Close)))),
                    ..InputHooks::default()
                };
                body = body.child(input(cx, Id::new("rename-name"), "Device name", "Device name", &r.input, hooks));
                if r.pending.is_some() {
                    body = body.child(status("Renaming...".into(), t.text_muted));
                }
                if let Some(e) = &r.error {
                    body = body.child(status(e.clone(), t.note));
                }
                buttons.push(button(
                    cx,
                    Id::new("rename-submit"),
                    "Rename",
                    ButtonKind::Primary,
                    act(SessionAction::RenameSubmit),
                ));
                buttons.push(button(
                    cx,
                    Id::new("session-close"),
                    "Cancel",
                    ButtonKind::Ghost,
                    act(SessionAction::Close),
                ));
            }
            Dialog::Join(j) => {
                title = "Join a group";
                body = body.child(muted(
                    (if self.services.can_scan {
                        "Scan the QR code shown by \"Pair a device\" on the other device, or type or paste the code."
                    } else {
                        "Type or paste the pairing code shown by \"Pair a device\" on the other device."
                    })
                    .into(),
                ));
                let hooks = InputHooks {
                    on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Session(SessionAction::JoinSubmit)))),
                    on_escape: Some(Rc::new(move |cx| send(cx, q, Msg::Session(SessionAction::Close)))),
                    ..InputHooks::default()
                };
                body = body.child(input(cx, Id::new("join-code"), "Pairing code", "taco-pair:1:...", &j.input, hooks));
                if j.pending.is_some() {
                    body = body.child(status("Joining...".into(), t.text_muted));
                }
                if let Some(e) = &j.error {
                    // What to check first; the technical detail (each path and its error) below it.
                    let (first, detail) = e.split_once('\n').unwrap_or((e.as_str(), ""));
                    body = body.child(status(first.to_owned(), t.note));
                    if !detail.is_empty() {
                        body = body.child(muted(detail.to_owned()));
                    }
                }
                buttons.push(button(
                    cx,
                    Id::new("join-submit"),
                    "Join",
                    ButtonKind::Primary,
                    act(SessionAction::JoinSubmit),
                ));
                if self.services.can_scan {
                    buttons.push(button(
                        cx,
                        Id::new("join-scan"),
                        "Scan QR code",
                        ButtonKind::Secondary,
                        act(SessionAction::ScanQr),
                    ));
                }
                buttons.push(button(
                    cx,
                    Id::new("session-close"),
                    "Cancel",
                    ButtonKind::Ghost,
                    act(SessionAction::Close),
                ));
            }
            Dialog::Remove(r) => {
                title = "Remove a device from the group";
                body = body.child(line(format!("Remove \"{}\" (id {}), {}?", r.name, r.short, r.seen))).child(muted(
                    format!(
                        "{name} loses access to the sessions, the agents and the tasks of the group, and to the \
                         address list on the remote: this device signs a revocation, the other devices take it \
                         over when they next hear from this one, and every node closes the connections {name} \
                         has open. The group key is replaced in the same step and the other devices take the new \
                         one over by themselves, so the key {name} holds stops counting. What {name} already \
                         holds stays there, such as the files it synchronised. To bring it back, pair it again \
                         with a new code; its old key stays out for good.",
                        name = r.name
                    ),
                ));
                if r.pending.is_some() {
                    body = body.child(status("Removing...".into(), t.text_muted));
                } else {
                    buttons.push(button(
                        cx,
                        Id::new("remove-confirm"),
                        "Remove from group",
                        ButtonKind::Primary,
                        act(SessionAction::RemoveConfirm),
                    ));
                    buttons.push(button(
                        cx,
                        Id::new("session-close"),
                        "Cancel",
                        ButtonKind::Ghost,
                        act(SessionAction::Close),
                    ));
                }
                if let Some(e) = &r.error {
                    body = body.child(status(e.clone(), t.note));
                }
            }
        }
        // The kit's dialog: a header with the title and a close button, centred in the window.
        let content =
            div().col().w(width).child(body).child(div().h(1.0).bg(t.line).no_shrink()).child(
                div().row().items_center().justify_end().gap(8.0).px(16.0).py(10.0).bg(t.raised).children(buttons),
            );
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Session(SessionAction::Close)));
        Some(taco_ui::widgets::dialog(cx, Id::new("session-dialog"), title, dismiss, content))
    }
}

/// Puts the carets, selections and scroll of a restored tab into an editor.
fn apply_tab(e: &mut taco_ui::RustacoEditor, tab: &UiTab) {
    let rope = e.doc.rope().clone();
    let to_char = |p: Pos| {
        let line = (p.line as usize).min(rope.len_lines().saturating_sub(1));
        let start = rope.line_to_char(line);
        let slice = rope.line(line);
        let len = slice.len_chars();
        let ends_with_newline = len > 0 && slice.get_char(len - 1) == Some('\n');
        start + (p.col as usize).min(len - usize::from(ends_with_newline))
    };
    let ranges: Vec<rustaco_core::Selection> = if !tab.selections.is_empty() {
        tab.selections.iter().map(|s| rustaco_core::Selection::new(to_char(s.anchor), to_char(s.head))).collect()
    } else {
        tab.cursors.iter().map(|c| rustaco_core::Selection::cursor(to_char(*c))).collect()
    };
    if !ranges.is_empty() {
        e.doc.set_selections(rustaco_core::Selections::new(ranges, 0));
    }
    let m = e.view.metrics;
    e.view.scroll_to(
        e.doc.rope(),
        tab.scroll.top_line as f64 * m.line_height as f64,
        tab.scroll.left_col as f32 * m.char_width,
    );
}

/// What a log line says about an event: the kind, never the text of a buffer.
fn event_name(event: &Event) -> String {
    match event {
        Event::Opened(r) => format!(
            "opened ({} files written, {} unsaved buffers, {} conflicts)",
            r.written.len(),
            r.buffers.len(),
            r.conflicts.len()
        ),
        Event::Busy(i) => format!("busy (held by {}, generation {})", i.holder.short(), i.generation),
        Event::Unreachable(w) => format!("unreachable ({w})"),
        Event::Failed(w) => format!("failed ({w})"),
        Event::Forked(b) => format!("forked on {b}"),
        Event::Released(r) => format!("released ({})", if r.is_ok() { "ok" } else { "failed" }),
        Event::Snapshot(r) => format!("snapshot ({})", if r.is_ok() { "ok" } else { "failed" }),
        Event::Log(e) => format!("log {}", format!("{e:?}").chars().take(120).collect::<String>()),
        Event::Status(s) => format!("status {:?} online={} unpushed={}", s.state, s.online, s.unpushed),
    }
}
