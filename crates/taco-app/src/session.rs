//! The coordinator of one workspace's session on a thread of its own.
//!
//! `taco_session::Coordinator` is synchronous and does network I/O, so it never runs on the UI
//! thread. [`SessionClient`] owns the thread and speaks to it through two channels: the UI sends
//! [`Command`]s (an edited buffer, the UI state, a lifecycle event, "release") and reads
//! [`Event`]s (the outcome of an open, the coordinator's status log, a changed status). There is no
//! shared state. The thread calls `tick` about four times a second, which is what takes a snapshot
//! after 1.5 s without typing and retries a push that waits in the offline queue.
//!
//! Edits are coalesced: the thread drains its queue before it works, so ten keystrokes that arrived
//! while a push was running reach the coordinator as one buffer.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use taco_session::config::RemoteSpec;
use taco_session::git::Auth;
use taco_session::{
    BusyInfo, Coordinator, GroupCrypto, LifecycleEvent, OpenOutcome, RestoredSession, SessionError, Settings,
    SnapshotInfo, Status, StatusEvent, SystemClock, UiState,
};

const TICK: Duration = Duration::from_millis(250);
/// How long dropping a client waits for the final snapshot and the release.
const STOP_WAIT: Duration = Duration::from_secs(20);

/// Which adapter talks to the remote (decision D2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Adapter {
    /// Smart HTTP written by hand; no git binary. The default, and the only one on Android.
    #[default]
    Http,
    /// The `git` command line, for desktops that have it.
    GitCli,
}

/// What the thread needs to build its coordinator.
pub struct SessionConfig {
    /// The working tree of the project.
    pub workdir: PathBuf,
    pub remote: String,
    pub adapter: Adapter,
    /// A token for the remote, sent as the password of HTTP Basic. Never logged or shown.
    pub token: Option<String>,
    pub crypto: Arc<dyn GroupCrypto>,
}

/// What the UI asks of the coordinator.
#[derive(Debug)]
pub enum Command {
    /// An unsaved buffer changed.
    Edit(String, Vec<u8>),
    /// The buffer was saved or discarded: the disk holds its content.
    Saved(String),
    Ui(Box<UiState>),
    Notify(LifecycleEvent),
    SnapshotNow,
    Open,
    TakeOver,
    OpenFork,
    Release,
}

/// What the thread tells the UI.
#[derive(Debug)]
pub enum Event {
    Opened(Box<RestoredSession>),
    Busy(BusyInfo),
    Unreachable(String),
    /// The remote or the repository could not be used; the message is for the user.
    Failed(String),
    Forked(String),
    Released(Result<(), String>),
    Snapshot(Result<Option<SnapshotInfo>, String>),
    /// An entry of the coordinator's status log.
    Log(StatusEvent),
    /// The status changed.
    Status(Box<Status>),
}

enum Wire {
    Command(Command),
    Stop,
}

/// The thread and its two channels. Dropping it takes a last snapshot and releases the lease.
pub struct SessionClient {
    tx: Sender<Wire>,
    rx: Receiver<Event>,
    done: Receiver<()>,
    closed: AtomicBool,
    thread: Option<JoinHandle<()>>,
}

impl SessionClient {
    pub fn start(config: SessionConfig) -> std::io::Result<SessionClient> {
        let (tx, commands) = mpsc::channel();
        let (events, rx) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let thread = std::thread::Builder::new().name("taco-session".into()).spawn(move || {
            run(config, commands, events);
            let _ = finished.send(());
        })?;
        Ok(SessionClient { tx, rx, done, closed: AtomicBool::new(false), thread: Some(thread) })
    }

    pub fn send(&self, command: Command) {
        if self.tx.send(Wire::Command(command)).is_err() {
            self.closed.store(true, Ordering::Relaxed);
        }
    }

    /// Everything that arrived since the last call. Notes when the session thread has exited.
    pub fn poll(&self) -> Vec<Event> {
        let mut out = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(event) => out.push(event),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.closed.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
        out
    }

    /// True once the session thread has disconnected either channel.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

impl Drop for SessionClient {
    fn drop(&mut self) {
        let _ = self.tx.send(Wire::Stop);
        if self.done.recv_timeout(STOP_WAIT).is_ok()
            && let Some(t) = self.thread.take()
        {
            let _ = t.join();
        }
    }
}

/// Milliseconds since the unix epoch, for the log lines that device checks compare across machines.
pub fn epoch_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn build(config: SessionConfig) -> Result<Coordinator, String> {
    let auth = config.token.map_or(Auth::None, |t| Auth::basic("taco", t));
    let spec = match config.adapter {
        Adapter::Http => RemoteSpec::http(config.remote, auth),
        Adapter::GitCli => {
            let git_dir = project_git_dir(&config.workdir);
            RemoteSpec::git_cli(config.remote, auth, git_dir)
        }
    };
    let store = spec.open().map_err(|e| e.to_string())?;
    Coordinator::new(store, config.crypto, Arc::new(SystemClock), Settings::new(&config.workdir))
        .map_err(|e| e.to_string())
}

/// The git directory of the checkout at `workdir`: what `git rev-parse` says, or `.git`.
fn project_git_dir(workdir: &std::path::Path) -> PathBuf {
    std::process::Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or_else(|| workdir.join(".git"))
}

fn run(config: SessionConfig, commands: Receiver<Wire>, events: Sender<Event>) {
    let mut coordinator = match build(config) {
        Ok(c) => c,
        Err(e) => {
            let _ = events.send(Event::Failed(e));
            return;
        }
    };
    let mut seen = 0;
    let mut last_status: Option<Status> = None;
    let mut next_tick = Instant::now() + TICK;
    let mut stopping = false;
    while !stopping {
        let wait = next_tick.saturating_duration_since(Instant::now());
        let mut batch = Vec::new();
        match commands.recv_timeout(wait) {
            Ok(w) => batch.push(w),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => stopping = true,
        }
        batch.extend(commands.try_iter());
        for command in coalesce(batch) {
            match command {
                Wire::Command(c) => handle(&mut coordinator, c, &events),
                Wire::Stop => stopping = true,
            }
        }
        if Instant::now() >= next_tick {
            coordinator.tick();
            next_tick = Instant::now() + TICK;
        }
        publish(&coordinator, &mut seen, &mut last_status, &events);
    }
    let _ = coordinator.notify(LifecycleEvent::Close);
    let released = coordinator.release();
    log::info!(
        "session thread: final release {} at {} ms",
        if released.is_ok() { "done" } else { "failed" },
        epoch_ms()
    );
    publish(&coordinator, &mut seen, &mut last_status, &events);
}

/// Keeps the last edit of each buffer and everything else in order. An edit that a later
/// `Saved` of the same buffer cancels is dropped, and the other way round.
fn coalesce(batch: Vec<Wire>) -> Vec<Wire> {
    let mut last_edit: BTreeMap<String, usize> = BTreeMap::new();
    let mut last_ui = None;
    for (i, w) in batch.iter().enumerate() {
        match w {
            Wire::Command(Command::Edit(p, _) | Command::Saved(p)) => {
                last_edit.insert(p.clone(), i);
            }
            Wire::Command(Command::Ui(_)) => last_ui = Some(i),
            _ => {}
        }
    }
    batch
        .into_iter()
        .enumerate()
        .filter(|(i, w)| match w {
            Wire::Command(Command::Edit(p, _) | Command::Saved(p)) => last_edit.get(p) == Some(i),
            Wire::Command(Command::Ui(_)) => last_ui == Some(*i),
            _ => true,
        })
        .map(|(_, w)| w)
        .collect()
}

fn handle(c: &mut Coordinator, command: Command, events: &Sender<Event>) {
    let outcome = |r: Result<OpenOutcome, SessionError>| match r {
        Ok(OpenOutcome::Opened(restored)) => Event::Opened(restored),
        Ok(OpenOutcome::Busy(info)) => Event::Busy(info),
        Ok(OpenOutcome::Unreachable(why)) => Event::Unreachable(why),
        Err(e) => Event::Failed(e.to_string()),
    };
    // Edits to a session that is not writable are refused by the coordinator; the UI shows the
    // read-only state, so the refusal needs no message of its own.
    match command {
        Command::Edit(path, content) => {
            let _ = c.record_edit(&path, content);
        }
        Command::Saved(path) => {
            let _ = c.buffer_saved(&path);
        }
        Command::Ui(ui) => {
            let _ = c.set_ui_state(*ui);
        }
        Command::Notify(e) => {
            if let Err(e) = c.notify(e) {
                let _ = events.send(Event::Failed(e.to_string()));
            }
        }
        Command::SnapshotNow => {
            let _ = events.send(Event::Snapshot(c.snapshot_now().map_err(|e| e.to_string())));
        }
        Command::Open => {
            let _ = events.send(outcome(c.open()));
        }
        Command::TakeOver => {
            let _ = events.send(outcome(c.take_over()));
        }
        Command::OpenFork => {
            let _ = events.send(match c.open_fork() {
                Ok(branch) => Event::Forked(branch),
                Err(e) => Event::Failed(e.to_string()),
            });
        }
        Command::Release => {
            let _ = events.send(Event::Released(c.release().map_err(|e| e.to_string())));
        }
    }
}

fn publish(c: &Coordinator, seen: &mut u64, last: &mut Option<Status>, events: &Sender<Event>) {
    let changes = c.changes_since(*seen);
    *seen = changes.version;
    for (_, e) in changes.events {
        let _ = events.send(Event::Log(e));
    }
    let status = c.status();
    if last.as_ref() != Some(&status) {
        *last = Some(status.clone());
        let _ = events.send(Event::Status(Box::new(status)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(p: &str, text: &str) -> Wire {
        Wire::Command(Command::Edit(p.into(), text.as_bytes().to_vec()))
    }

    #[test]
    fn coalescing_keeps_the_last_edit_per_buffer_and_the_order_of_the_rest() {
        let batch = vec![
            edit("a", "1"),
            edit("b", "1"),
            Wire::Command(Command::SnapshotNow),
            edit("a", "2"),
            Wire::Command(Command::Saved("b".into())),
            Wire::Command(Command::Ui(Box::default())),
            Wire::Command(Command::Ui(Box::default())),
        ];
        let kept = coalesce(batch);
        let names: Vec<String> = kept
            .iter()
            .map(|w| match w {
                Wire::Command(Command::Edit(p, t)) => format!("edit {p} {}", String::from_utf8_lossy(t)),
                Wire::Command(Command::Saved(p)) => format!("saved {p}"),
                Wire::Command(Command::SnapshotNow) => "snapshot".into(),
                Wire::Command(Command::Ui(_)) => "ui".into(),
                _ => "other".into(),
            })
            .collect();
        assert_eq!(names, ["snapshot", "edit a 2", "saved b", "ui"]);
    }
}
