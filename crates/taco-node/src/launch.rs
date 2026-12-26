//! The port between the editor and the place where a task runs (spec 7.3, roadmap phase 7 and
//! 4b): the editor asks a [`TaskLauncher`] to run a command for the open project and reads
//! [`LaunchEvent`]s: where the task was placed and why, the output as the raw bytes of a
//! terminal, and the end.
//!
//! Two implementations: [`LocalLauncher`] runs the command in the project folder of this device
//! (a desktop without a group), and `taco_node_runner::launch::NodeLauncher` announces it to the
//! group through the node of the app, which bids for it and runs it on the chosen node on a
//! snapshot of the project. A device that has neither (a tablet without a node) shows the task
//! panel with a message instead.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use taco_exec::pty::Interrupter;
use taco_exec::run::{TaskEvent, TaskRun};
use taco_exec::{Command, Task, WorkKind};

/// The project state a task runs on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Snapshot {
    /// `HEAD` of the project folder (needs a git program on the announcing device).
    Head,
    /// A commit, with the ref on the remote that holds it when it is the tip of one (the
    /// session's `refs/taco/<group>/wip/<branch>`).
    Commit { id: String, refname: Option<String> },
}

/// A task to run for the open project.
#[derive(Clone)]
pub struct LaunchSpec {
    /// The project's name for per-project rules and warm worktrees.
    pub project: String,
    pub kind: WorkKind,
    pub command: Command,
    /// The project folder on this device.
    pub root: PathBuf,
    pub snapshot: Snapshot,
    /// The git remote the snapshot is fetched from (the session remote).
    pub remote: Option<String>,
    /// A token for the remote. Never logged.
    pub token: Option<String>,
    /// Run only on this node.
    pub pin: Option<String>,
}

impl std::fmt::Debug for LaunchSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchSpec")
            .field("project", &self.project)
            .field("kind", &self.kind)
            .field("command", &self.command)
            .field("snapshot", &self.snapshot)
            .field("remote", &self.remote)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED_SECRET]"))
            .field("pin", &self.pin)
            .finish()
    }
}

/// How a launched task ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunReport {
    pub exit_code: i32,
    /// The user asked it to stop.
    pub cancelled: bool,
    pub elapsed_ms: u64,
    /// The node that ran it; `None` when none did.
    pub node: Option<String>,
    /// The "why here" record, with any later announcements.
    pub why_here: String,
    /// Why nothing ran, when nothing did.
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchEvent {
    /// A node was chosen (or announced again after one disappeared): where, and the record of why.
    Placed { node: Option<String>, why_here: String },
    /// A chunk of the task's terminal output, escape sequences included.
    Output(Vec<u8>),
    /// The end. Always the last event.
    Done(RunReport),
}

/// A task in flight: its events and a way to stop it.
pub struct LaunchHandle {
    pub events: Receiver<LaunchEvent>,
    cancel: Arc<dyn Fn() + Send + Sync>,
}

impl LaunchHandle {
    pub fn new(events: Receiver<LaunchEvent>, cancel: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { events, cancel }
    }

    /// Ctrl+C for the task: it is asked to end, and killed if it does not.
    pub fn cancel(&self) {
        (self.cancel)();
    }

    /// A handle that ends at once with `error`, for a task that could not be started.
    pub fn failed(error: impl Into<String>) -> Self {
        let (tx, rx) = channel();
        let _ = tx.send(LaunchEvent::Done(RunReport {
            exit_code: -1,
            cancelled: false,
            elapsed_ms: 0,
            node: None,
            why_here: String::new(),
            error: Some(error.into()),
        }));
        Self { events: rx, cancel: Arc::new(|| {}) }
    }
}

/// How many tasks the editor runs at the same time when the launcher does not ask for fewer.
pub const MAX_PARALLEL: usize = 4;

pub trait TaskLauncher: Send + Sync {
    /// Where tasks of this launcher run, for the panel: "this device" or "the group".
    fn place(&self) -> String;

    /// Whether the task runs on a snapshot of the project fetched elsewhere (the editor then asks
    /// its session for one first) rather than in the project folder as it is.
    fn needs_snapshot(&self) -> bool {
        true
    }

    /// How many tasks this launcher runs at once; any further runs wait in the editor's queue.
    fn max_parallel(&self) -> usize {
        MAX_PARALLEL
    }

    fn launch(&self, spec: LaunchSpec) -> io::Result<LaunchHandle>;
}

/// Runs the command in the project folder of this device, on a PTY.
pub struct LocalLauncher {
    /// Time a task has to end after Ctrl+C before it is killed.
    pub grace: Duration,
    device: String,
}

impl LocalLauncher {
    pub fn new(device: &str) -> Self {
        Self { grace: Duration::from_secs(5), device: device.to_owned() }
    }
}

impl TaskLauncher for LocalLauncher {
    fn place(&self) -> String {
        format!("{} (this device)", self.device)
    }

    fn needs_snapshot(&self) -> bool {
        false
    }

    fn launch(&self, spec: LaunchSpec) -> io::Result<LaunchHandle> {
        let id = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let task = Task::new(id, &spec.project, "local", spec.kind, spec.command.clone());
        let mut run = TaskRun::start(&task, &spec.root)?;
        let interrupter: Arc<Interrupter> = Arc::new(run.interrupter());
        let (tx, rx) = channel();
        let device = self.device.clone();
        let why = format!("{device}: this device has no group to bid with, so the task runs here\n");
        let _ = tx.send(LaunchEvent::Placed { node: Some(device.clone()), why_here: why.clone() });
        let (cancelled, ended) =
            (Arc::new(std::sync::atomic::AtomicBool::new(false)), Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let grace = self.grace;
        let cancel = {
            let (interrupter, cancelled, ended) = (interrupter.clone(), cancelled.clone(), ended.clone());
            Arc::new(move || {
                use std::sync::atomic::Ordering::SeqCst;
                if cancelled.swap(true, SeqCst) {
                    return;
                }
                let _ = interrupter.ctrl_c();
                let (interrupter, ended) = (interrupter.clone(), ended.clone());
                std::thread::spawn(move || {
                    let until = Instant::now() + grace;
                    while Instant::now() < until {
                        if ended.load(SeqCst) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    if !ended.load(SeqCst) {
                        let _ = interrupter.kill();
                    }
                });
            }) as Arc<dyn Fn() + Send + Sync>
        };
        std::thread::Builder::new().name("taco-local-task".into()).spawn(move || {
            let started = Instant::now();
            let send = |tx: &Sender<LaunchEvent>, e| tx.send(e).is_ok();
            let mut code = -1;
            while let Some(event) = run.next_event() {
                match event {
                    TaskEvent::Output(bytes) => {
                        if !send(&tx, LaunchEvent::Output(bytes)) {
                            // Nobody reads any more: stop the process.
                            let _ = run.kill();
                        }
                    }
                    TaskEvent::Exit(exit) => code = exit.code,
                    // The reader parses what it needs from the bytes it gets.
                    TaskEvent::Test(_) | TaskEvent::Diagnostic(_) => {}
                }
            }
            ended.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = tx.send(LaunchEvent::Done(RunReport {
                exit_code: code,
                cancelled: cancelled.load(std::sync::atomic::Ordering::SeqCst),
                elapsed_ms: started.elapsed().as_millis() as u64,
                node: Some(device),
                why_here: why,
                error: None,
            }));
        })?;
        Ok(LaunchHandle::new(rx, cancel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(handle: &LaunchHandle) -> (String, RunReport) {
        let mut out = Vec::new();
        loop {
            match handle.events.recv_timeout(Duration::from_secs(30)).expect("an event") {
                LaunchEvent::Output(b) => out.extend_from_slice(&b),
                LaunchEvent::Placed { .. } => {}
                LaunchEvent::Done(r) => return (String::from_utf8_lossy(&out).into_owned(), r),
            }
        }
    }

    fn spec(program: &str, args: &[&str]) -> LaunchSpec {
        LaunchSpec {
            project: "demo".into(),
            kind: WorkKind::Build,
            command: Command::new(program, args),
            root: std::env::temp_dir(),
            snapshot: Snapshot::Head,
            remote: None,
            token: None,
            pin: None,
        }
    }

    #[test]
    fn a_local_task_streams_its_output_and_reports_the_exit_code() {
        let launcher = LocalLauncher::new("here");
        let handle = if cfg!(windows) {
            launcher.launch(spec("cmd", &["/c", "echo hello-taco & exit 3"]))
        } else {
            launcher.launch(spec("sh", &["-c", "echo hello-taco; exit 3"]))
        }
        .expect("starts");
        let (text, report) = collect(&handle);
        assert!(text.contains("hello-taco"), "{text:?}");
        assert_eq!((report.exit_code, report.cancelled, report.node.as_deref()), (3, false, Some("here")));
    }

    #[cfg(unix)]
    #[test]
    fn cancel_interrupts_a_local_task_and_says_so() {
        let launcher = LocalLauncher::new("here");
        let handle = launcher.launch(spec("sh", &["-c", "echo started; sleep 30"])).expect("starts");
        let first = handle.events.recv_timeout(Duration::from_secs(10));
        assert!(first.is_ok());
        let began = Instant::now();
        handle.cancel();
        let (_, report) = collect(&handle);
        assert!(report.cancelled && report.exit_code != 0, "{report:?}");
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_failed_handle_ends_at_once_and_the_token_never_shows_in_debug() {
        let handle = LaunchHandle::failed("no node");
        let (_, report) = collect(&handle);
        assert_eq!(report.error.as_deref(), Some("no node"));
        let mut s = spec("x", &[]);
        s.token = Some("hunter2".into());
        assert!(!format!("{s:?}").contains("hunter2"));
    }
}
