//! Runs awarded tasks on this node: fetches the snapshot into the warm worktree of the project,
//! starts the command in a PTY (ConPTY on Windows), hands every chunk of output to the caller
//! as it comes, cancels on request (Ctrl+C, then a kill after a grace period) and returns the
//! report with the exit code.
//!
//! The bytes are the terminal's, escape sequences included. What to do with them is up to the
//! client (the UI feeds them to the vte model of `taco-term`; the node binary writes them to
//! its own terminal).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use taco_exec::pty::Interrupter;
use taco_exec::run::{TaskEvent, TaskRun};
use taco_exec::{Task, TaskId};
use taco_net::contract::{Tail, TaskReport};
use taco_policy::NodeId;

use crate::worktree::WarmWorktrees;

/// How long a task has to end after Ctrl+C before it is killed.
pub const DEFAULT_GRACE: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Slot {
    interrupter: Option<Arc<Interrupter>>,
    cancelled: bool,
    ended: Arc<AtomicBool>,
}

pub struct Executor {
    node: NodeId,
    cores: u32,
    worktrees: Arc<WarmWorktrees>,
    grace: Duration,
    sccache: bool,
    running: Mutex<HashMap<TaskId, Slot>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether `sccache` is on the `PATH`.
pub fn sccache_on_path() -> bool {
    let names: &[&str] = if cfg!(windows) { &["sccache.exe"] } else { &["sccache"] };
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| names.iter().any(|n| dir.join(n).is_file())))
        .unwrap_or(false)
}

impl Executor {
    pub fn new(node: NodeId, cores: u32, worktrees: Arc<WarmWorktrees>) -> Arc<Self> {
        Arc::new(Self {
            node,
            cores,
            worktrees,
            grace: DEFAULT_GRACE,
            sccache: sccache_on_path(),
            running: Mutex::new(HashMap::new()),
        })
    }

    /// Like [`new`](Self::new) with explicit grace period and sccache choice (for tests).
    pub fn with_options(
        node: NodeId,
        cores: u32,
        worktrees: Arc<WarmWorktrees>,
        grace: Duration,
        sccache: bool,
    ) -> Arc<Self> {
        Arc::new(Self { node, cores, worktrees, grace, sccache, running: Mutex::new(HashMap::new()) })
    }

    pub fn is_running(&self, task: TaskId) -> bool {
        lock(&self.running).contains_key(&task)
    }

    /// Interrupts `task` if it runs here: Ctrl+C now, a kill if it is still alive after the
    /// grace period. A task still being fetched is stopped before it starts.
    pub fn cancel(&self, task: TaskId) {
        let mut running = lock(&self.running);
        let Some(slot) = running.get_mut(&task) else { return };
        slot.cancelled = true;
        if let Some(interrupter) = slot.interrupter.clone() {
            self.interrupt(interrupter, slot.ended.clone());
        }
    }

    fn interrupt(&self, interrupter: Arc<Interrupter>, ended: Arc<AtomicBool>) {
        let _ = interrupter.ctrl_c();
        let grace = self.grace;
        std::thread::spawn(move || {
            let until = Instant::now() + grace;
            while Instant::now() < until {
                if ended.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if !ended.load(Ordering::SeqCst) {
                let _ = interrupter.kill();
            }
        });
    }

    /// Runs `task` to its end and reports. `out` receives the output as it is produced. Blocking:
    /// call from a thread that may block.
    pub fn run(&self, task: &Task, out: &mut dyn FnMut(&[u8])) -> TaskReport {
        let ended = {
            let mut running = lock(&self.running);
            let slot = running.entry(task.id).or_default();
            slot.ended.clone()
        };
        let report = self.run_inner(task, out, &ended);
        ended.store(true, Ordering::SeqCst);
        lock(&self.running).remove(&task.id);
        report
    }

    fn report(
        &self,
        task: &Task,
        started: Instant,
        exit_code: i32,
        tail: &Tail,
        cancelled: bool,
        warm: bool,
    ) -> TaskReport {
        TaskReport {
            task: task.id,
            node: self.node.clone(),
            kind: task.kind,
            elapsed_ms: started.elapsed().as_millis() as u64,
            exit_code,
            tail: tail.text(),
            cancelled,
            warm,
            cores: self.cores,
        }
    }

    fn was_cancelled(&self, task: &Task) -> bool {
        lock(&self.running).get(&task.id).is_some_and(|s| s.cancelled)
    }

    fn run_inner(&self, task: &Task, out: &mut dyn FnMut(&[u8]), ended: &Arc<AtomicBool>) -> TaskReport {
        let started = Instant::now();
        let mut tail = Tail::default();
        let say = |text: String, tail: &mut Tail, out: &mut dyn FnMut(&[u8])| {
            let line = format!("taco-node: {text}\r\n");
            tail.push(line.as_bytes());
            out(line.as_bytes());
        };

        let prepared = match self.worktrees.prepare(task) {
            Ok(p) => p,
            Err(e) => {
                say(format!("cannot prepare the snapshot: {e}"), &mut tail, out);
                return self.report(task, started, -1, &tail, false, false);
            }
        };
        say(
            format!(
                "{} {} ({}, {} worktree)",
                prepared.note,
                &task.snapshot.0[..task.snapshot.0.len().min(12)],
                task.project,
                if prepared.warm { "warm" } else { "cold" }
            ),
            &mut tail,
            out,
        );
        if self.was_cancelled(task) {
            say("cancelled before the task started".into(), &mut tail, out);
            return self.report(task, started, 130, &tail, true, prepared.warm);
        }

        // The time of the command itself: fetching the snapshot is a cost of its own.
        let started = Instant::now();
        let mut task = task.clone();
        if self.sccache
            && std::env::var_os("RUSTC_WRAPPER").is_none()
            && !task.command.env.iter().any(|(k, _)| k == "RUSTC_WRAPPER")
        {
            task.command.env.push(("RUSTC_WRAPPER".into(), "sccache".into()));
        }
        let mut run = match TaskRun::start(&task, &prepared.path) {
            Ok(r) => r,
            Err(e) => {
                say(format!("cannot start `{}`: {e}", task.command.program), &mut tail, out);
                return self.report(&task, started, -1, &tail, false, prepared.warm);
            }
        };
        {
            let interrupter = Arc::new(run.interrupter());
            let mut running = lock(&self.running);
            if let Some(slot) = running.get_mut(&task.id) {
                slot.interrupter = Some(interrupter.clone());
                if slot.cancelled {
                    self.interrupt(interrupter, ended.clone());
                }
            }
        }
        let mut exit_code = -1;
        while let Some(event) = run.next_event() {
            match event {
                TaskEvent::Output(chunk) => {
                    tail.push(&chunk);
                    out(&chunk);
                }
                TaskEvent::Exit(info) => exit_code = info.code,
                TaskEvent::Test(_) | TaskEvent::Diagnostic(_) => {}
            }
        }
        let cancelled = self.was_cancelled(&task);
        self.report(&task, started, exit_code, &tail, cancelled, prepared.warm)
    }
}
