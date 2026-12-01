//! Hosts the session coordinator on its own thread and keeps its pushes going.
//!
//! The coordinator is synchronous and does git I/O, so it lives on a thread of its own. The
//! thread calls `tick` a few times a second (the snapshot policy and the retry of a queued
//! push) and writes the coordinator's status events to the log. Callers talk to it through a
//! channel; there is no shared state.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use taco_session::git::{Auth, GitCliStore};
use taco_session::{Coordinator, GroupCrypto, LifecycleEvent, OpenOutcome, Settings, SystemClock};

const TICK: Duration = Duration::from_millis(250);

enum Command {
    SnapshotNow,
    Stop,
}

pub struct SessionConfig {
    /// The working tree of the project.
    pub workdir: PathBuf,
    /// The git remote that holds `refs/taco/<group>/...`.
    pub remote: String,
    /// The git directory the store stages objects in. A snapshot commit has the project's `HEAD`
    /// as its parent, so the objects of the project must be in it: use [`project_git_dir`], not a
    /// separate bare repository.
    pub git_dir: PathBuf,
    /// A token for the remote, sent as the password of HTTP Basic. Never logged.
    pub token: Option<String>,
}

/// The git directory of the project checkout at `workdir` (`.git`, or what a linked worktree
/// points at), or `fallback` if `workdir` is not a git checkout.
pub fn project_git_dir(workdir: &std::path::Path, fallback: PathBuf) -> PathBuf {
    std::process::Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or(fallback)
}

pub struct SessionHost {
    tx: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl SessionHost {
    /// Starts the thread. `log` receives one line per event, from that thread.
    pub fn start(
        crypto: Arc<dyn GroupCrypto>,
        config: SessionConfig,
        log: impl Fn(String) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new().name("taco-session".into()).spawn(move || {
            let auth = config.token.map_or(Auth::None, |t| Auth::basic("taco", t));
            let store = match GitCliStore::new(config.remote, auth, &config.git_dir) {
                Ok(s) => s,
                Err(e) => return log(format!("session: no store: {e}")),
            };
            let mut coordinator = match Coordinator::new(
                Box::new(store),
                crypto,
                Arc::new(SystemClock),
                Settings::new(&config.workdir),
            ) {
                Ok(c) => c,
                Err(e) => return log(format!("session: cannot start: {e}")),
            };
            match coordinator.open() {
                Ok(OpenOutcome::Opened(restored)) => {
                    log(format!("session: open, {} file(s) restored", restored.written.len()))
                }
                Ok(OpenOutcome::Busy(info)) => log(format!(
                    "session: held by device {} (generation {}); not taking over",
                    info.holder, info.generation
                )),
                Ok(OpenOutcome::Unreachable(why)) => log(format!("session: remote unreachable: {why}")),
                Err(e) => log(format!("session: cannot open: {e}")),
            }
            let mut seen = 0;
            loop {
                match rx.recv_timeout(TICK) {
                    Ok(Command::SnapshotNow) => match coordinator.snapshot_now() {
                        Ok(Some(info)) => {
                            log(format!("session: snapshot {} ({} changed)", info.commit.to_hex(), info.changed))
                        }
                        Ok(None) => log("session: nothing changed since the last snapshot".into()),
                        Err(e) => log(format!("session: snapshot failed: {e}")),
                    },
                    Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => {
                        let _ = coordinator.notify(LifecycleEvent::Close);
                        match coordinator.release() {
                            Ok(()) => log("session: lease released".into()),
                            Err(e) => log(format!("session: not released: {e}")),
                        }
                        return;
                    }
                    Err(RecvTimeoutError::Timeout) => coordinator.tick(),
                }
                let changes = coordinator.changes_since(seen);
                seen = changes.version;
                for (_, event) in changes.events {
                    log(format!("session: {event:?}"));
                }
            }
        })?;
        Ok(Self { tx, thread: Some(thread) })
    }

    pub fn snapshot_now(&self) {
        let _ = self.tx.send(Command::SnapshotNow);
    }

    /// Releases the lease and waits for the thread.
    pub fn stop(mut self) {
        let _ = self.tx.send(Command::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
