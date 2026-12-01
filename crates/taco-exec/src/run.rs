//! Running a [`Task`] in a worktree: the PTY stream, test events, diagnostics, and artifacts,
//! as one stream of events for the node that asked (spec 8). To the asker a remote run looks
//! like a local one.

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::artifacts::{self, Collection};
use crate::diagnostics::{self, Diagnostic, PathRewriter};
use crate::pty::{ExitInfo, Interrupter, LineBuffer, PtyRun, RunEvent};
use crate::task::Task;
use crate::testevents::{self, TestEvent};

#[derive(Debug)]
pub enum TaskEvent {
    /// A chunk of terminal output.
    Output(Vec<u8>),
    Test(TestEvent),
    Diagnostic(Diagnostic),
    Exit(ExitInfo),
}

/// What the run produced, once it ended.
#[derive(Debug)]
pub struct TaskResult {
    pub exit: ExitInfo,
    pub elapsed: Duration,
    pub artifacts: Collection,
}

/// Limit on one artifact file, so a task cannot flood the asker.
pub const MAX_ARTIFACT_BYTES: u64 = 64 * 1024 * 1024;

pub struct TaskRun {
    pty: PtyRun,
    worktree: PathBuf,
    task: Task,
    started: Instant,
    lines: LineBuffer,
    rewriter: PathRewriter,
    queue: VecDeque<TaskEvent>,
    exit: Option<ExitInfo>,
    ended: bool,
}

impl TaskRun {
    pub fn start(task: &Task, worktree: &Path) -> io::Result<TaskRun> {
        let pty = PtyRun::spawn(&task.command, worktree)?;
        Ok(TaskRun {
            pty,
            worktree: worktree.to_owned(),
            task: task.clone(),
            started: Instant::now(),
            lines: LineBuffer::default(),
            rewriter: PathRewriter::new(&worktree.to_string_lossy()),
            queue: VecDeque::new(),
            exit: None,
            ended: false,
        })
    }

    pub fn ctrl_c(&self) -> io::Result<()> {
        self.pty.ctrl_c()
    }

    /// A handle that cancels the run from another thread while this one reads its events.
    pub fn interrupter(&self) -> Interrupter {
        self.pty.interrupter()
    }

    pub fn kill(&mut self) -> io::Result<()> {
        self.pty.kill()
    }

    /// The next event, in order: output chunks first, then the structured events found in the
    /// lines they completed, and `Exit` last. `None` after `Exit`.
    pub fn next_event(&mut self) -> Option<TaskEvent> {
        loop {
            if let Some(e) = self.queue.pop_front() {
                return Some(e);
            }
            if self.ended {
                return None;
            }
            match self.pty.recv() {
                Some(RunEvent::Output(chunk)) => {
                    self.queue.push_back(TaskEvent::Output(chunk.clone()));
                    for line in self.lines.push(&chunk) {
                        self.structured(&line);
                    }
                }
                Some(RunEvent::Exit(exit)) => {
                    if let Some(line) = self.lines.finish() {
                        self.structured(&line);
                    }
                    self.exit = Some(exit);
                    self.ended = true;
                    self.queue.push_back(TaskEvent::Exit(exit));
                }
                None => {
                    self.ended = true;
                    return None;
                }
            }
        }
    }

    fn structured(&mut self, line: &str) {
        if let Some(t) = testevents::parse_cargo_json_line(line) {
            self.queue.push_back(TaskEvent::Test(t));
        } else if let Some(d) = diagnostics::parse_cargo_message_line(line, &self.rewriter) {
            self.queue.push_back(TaskEvent::Diagnostic(d));
        }
    }

    /// Drains the remaining events, calling `on_event` for each, and collects the artifacts.
    pub fn finish(mut self, mut on_event: impl FnMut(TaskEvent)) -> io::Result<TaskResult> {
        while let Some(e) = self.next_event() {
            on_event(e);
        }
        let exit = self.exit.ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "run ended without a status"))?;
        let artifacts = artifacts::collect(&self.worktree, &self.task.artifacts, MAX_ARTIFACT_BYTES);
        Ok(TaskResult { exit, elapsed: self.started.elapsed(), artifacts })
    }
}
