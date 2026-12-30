//! A command in a pseudo-terminal: a PTY on Unix, ConPTY on Windows (spec 8). Output is a
//! stream of byte chunks on a channel, Ctrl+C is the byte 0x03 written to the terminal, and the
//! end of the run is an exit code.

#[cfg(not(target_arch = "wasm32"))]
use std::io::{self, Read, Write};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::{self, JoinHandle};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

#[cfg(not(target_arch = "wasm32"))]
use crate::task::Command;

/// How a run ended. `code` is the process exit code; a process killed by a signal reports the
/// code the PTY layer gives (non-zero).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitInfo {
    pub code: i32,
}

impl ExitInfo {
    pub fn success(self) -> bool {
        self.code == 0
    }
}

#[derive(Debug)]
pub enum RunEvent {
    /// A chunk of terminal output, bytes as the program wrote them (including `\r\n`).
    Output(Vec<u8>),
    /// The last event: the process ended and all its output was delivered.
    Exit(ExitInfo),
}

#[cfg(not(target_arch = "wasm32"))]
/// A handle that interrupts or kills a run from another thread while the owner waits for its
/// output.
pub struct Interrupter {
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Interrupter {
    /// Ctrl+C: see [`PtyRun::ctrl_c`].
    pub fn ctrl_c(&self) -> io::Result<()> {
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        w.write_all(&[0x03])?;
        w.flush()
    }

    /// Ends the process without giving it a chance to clean up.
    pub fn kill(&self) -> io::Result<()> {
        self.killer.lock().unwrap_or_else(|e| e.into_inner()).kill()
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub struct PtyRun {
    events: Receiver<RunEvent>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    /// Taken by the waiter thread when the run ends.
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    waiter: Option<JoinHandle<()>>,
    /// The child's process group (its pid), ended with the run when the run is dropped.
    #[cfg_attr(not(unix), allow(dead_code))]
    group: Option<u32>,
}

/// The result of [`PtyRun::collect`].
#[derive(Debug)]
pub struct Collected {
    pub output: Vec<u8>,
    pub exit: ExitInfo,
}

impl Collected {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.output).into_owned()
    }
}

/// Columns of the terminal a task runs in. ConPTY redraws a screen buffer and ends every row at
/// its width with a line break, so a JSON line of `cargo test -- --format json` (a failed test
/// with its message and backtrace) longer than the width arrives split, and the test explorer
/// loses the failure. A Windows task gets the widest buffer ConPTY allows; the terminal that
/// shows the stream wraps it at its own width. Other systems pass long lines through whole.
#[cfg(windows)]
const TASK_COLS: u16 = 32_000;
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
const TASK_COLS: u16 = 200;

/// After the process ends, how long the reader may go on draining output before the run ends
/// without it (on Unix, where a process left behind can hold the terminal open).
#[cfg(not(target_arch = "wasm32"))]
const READER_GRACE: Duration = Duration::from_secs(3);
/// The reader is not waited for once the terminal has been quiet this long after the process ended.
#[cfg(not(target_arch = "wasm32"))]
const READER_QUIET: Duration = Duration::from_millis(500);
/// How long dropping a run waits for its threads before leaving them to finish.
#[cfg(not(target_arch = "wasm32"))]
const DROP_JOIN_LIMIT: Duration = Duration::from_secs(5);

#[cfg(not(target_arch = "wasm32"))]
impl PtyRun {
    /// Starts `command` with `cwd` resolved against `worktree`.
    pub fn spawn(command: &Command, worktree: &Path) -> io::Result<PtyRun> {
        PtyRun::spawn_sized(command, worktree, 40, TASK_COLS)
    }

    /// Starts `command` in a terminal of `rows` by `cols` cells (an interactive terminal panel
    /// sizes it to its view and calls [`resize`](Self::resize) when the view changes).
    pub fn spawn_sized(command: &Command, worktree: &Path, rows: u16, cols: u16) -> io::Result<PtyRun> {
        let pair =
            native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).map_err(to_io)?;

        let mut builder = CommandBuilder::new(&command.program);
        builder.args(&command.args);
        builder.cwd(worktree.join(&command.cwd));
        for (k, v) in &command.env {
            builder.env(k, v);
        }

        let mut child = pair.slave.spawn_command(builder).map_err(to_io)?;
        drop(pair.slave);
        let killer = child.clone_killer();
        // portable-pty starts the child with `setsid`, so its pid is also its process group.
        let group = child.process_id();
        let mut reader = pair.master.try_clone_reader().map_err(to_io)?;
        let writer = Arc::new(Mutex::new(pair.master.take_writer().map_err(to_io)?));
        let master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>> = Arc::new(Mutex::new(Some(pair.master)));
        let waiter_master = Arc::clone(&master);

        let (tx, rx) = mpsc::channel();
        let reader_tx = tx.clone();
        let reply = Arc::clone(&writer);
        // Milliseconds since `epoch` at which the reader last got output.
        let epoch = Instant::now();
        let last_read = Arc::new(AtomicU64::new(0));
        let last_read_reader = Arc::clone(&last_read);
        let (reader_done_tx, reader_done) = mpsc::channel::<()>();
        let reader_thread = thread::spawn(move || {
            // Dropped when the thread ends, however it ends: the waiter sees the channel close.
            let _done = reader_done_tx;
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        last_read_reader.store(epoch.elapsed().as_millis() as u64, Ordering::SeqCst);
                        // ConPTY asks where the cursor is (`ESC [ 6 n`) and does not start the
                        // program until it gets an answer, so the terminal side answers.
                        if buf[..n].windows(4).any(|w| w == b"[6n") {
                            let mut w = reply.lock().unwrap_or_else(|e| e.into_inner());
                            let _ = w.write_all(b"[1;1R");
                            let _ = w.flush();
                        }
                        if reader_tx.send(RunEvent::Output(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let waiter = thread::spawn(move || {
            let code = match child.wait() {
                Ok(status) => status.exit_code() as i32,
                Err(_) => -1,
            };
            // ConPTY keeps the output pipe open until the pseudo console is closed, so on
            // Windows the master is dropped first and the reader then sees the end. On Unix the
            // reader ends by itself once the buffered output is drained, and dropping the master
            // earlier would discard that output.
            if cfg!(windows) {
                // Output the child wrote just before exiting may still be in the pipe, and
                // closing the console at once can drop it. Wait until the reader has seen
                // nothing for a moment (at most three seconds).
                let waited = Instant::now();
                while waited.elapsed() < Duration::from_secs(3) {
                    let idle = (epoch.elapsed().as_millis() as u64).saturating_sub(last_read.load(Ordering::SeqCst));
                    if idle >= 250 {
                        break;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                waiter_master.lock().unwrap_or_else(|e| e.into_inner()).take();
                let _ = reader_thread.join();
            } else {
                // The reader ends when every holder of the terminal has closed it. A process the
                // child left behind (a language server, a daemon in its own session) can hold it
                // for hours, so the reader gets the time to drain the output and is then left
                // to end on its own; the run still ends.
                let waited = Instant::now();
                let ended = loop {
                    match reader_done.recv_timeout(Duration::from_millis(25)) {
                        Err(RecvTimeoutError::Timeout) => {}
                        _ => break true,
                    }
                    let idle = (epoch.elapsed().as_millis() as u64).saturating_sub(last_read.load(Ordering::SeqCst));
                    let elapsed = waited.elapsed();
                    if elapsed >= READER_GRACE || (elapsed >= READER_QUIET && idle >= READER_QUIET.as_millis() as u64) {
                        break false;
                    }
                };
                if ended {
                    let _ = reader_thread.join();
                }
                waiter_master.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
            let _ = tx.send(RunEvent::Exit(ExitInfo { code }));
        });

        Ok(PtyRun { events: rx, writer, killer, master, waiter: Some(waiter), group })
    }

    /// The next event, waiting at most `timeout`. `Ok(None)` is a timeout. `Exit` is the last
    /// event; after it the channel is closed and this returns an error, unless a process the
    /// child left behind still holds the terminal (then it times out until that one ends).
    pub fn recv_timeout(&self, timeout: Duration) -> io::Result<Option<RunEvent>> {
        match self.events.recv_timeout(timeout) {
            Ok(e) => Ok(Some(e)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(io::Error::new(io::ErrorKind::BrokenPipe, "the run has ended")),
        }
    }

    pub fn recv(&self) -> Option<RunEvent> {
        self.events.recv().ok()
    }

    /// A handle for interrupting this run from another thread.
    pub fn interrupter(&self) -> Interrupter {
        Interrupter { writer: Arc::clone(&self.writer), killer: Mutex::new(self.killer.clone_killer()) }
    }

    /// Writes to the program's standard input.
    pub fn write_input(&self, bytes: &[u8]) -> io::Result<()> {
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        w.write_all(bytes)?;
        w.flush()
    }

    /// Ctrl+C: the byte 0x03, which the terminal turns into an interrupt for the foreground
    /// process (SIGINT on Unix). Under ConPTY on Windows the byte is delivered, but whether the
    /// child receives a console control event depends on how the parent was started (a parent
    /// that ignores Ctrl+C passes that on), so callers that need the process gone follow with
    /// [`kill`](Self::kill) after a grace period.
    pub fn ctrl_c(&self) -> io::Result<()> {
        self.write_input(&[0x03])
    }

    /// Tells the terminal its new size; the program gets the window-size signal.
    pub fn resize(&self, rows: u16, cols: u16) -> io::Result<()> {
        let guard = self.master.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(m) => m.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).map_err(to_io),
            None => Ok(()),
        }
    }

    /// Ends the process without giving it a chance to clean up.
    pub fn kill(&mut self) -> io::Result<()> {
        self.killer.kill()
    }

    /// Reads until the process ends and returns everything it wrote.
    pub fn collect(self) -> Collected {
        let mut output = Vec::new();
        let mut exit = ExitInfo { code: -1 };
        while let Some(event) = self.recv() {
            match event {
                RunEvent::Output(chunk) => output.extend_from_slice(&chunk),
                RunEvent::Exit(e) => {
                    exit = e;
                    break;
                }
            }
        }
        Collected { output, exit }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PtyRun {
    fn drop(&mut self) {
        let Some(w) = self.waiter.take() else { return };
        if !w.is_finished() {
            // A run dropped while still going is ended with everything it started in its
            // process group, so no grandchild keeps the terminal open.
            #[cfg(unix)]
            if let Some(group) = self.group.and_then(|g| libc::pid_t::try_from(g).ok()) {
                // SAFETY: `killpg` only sends a signal; the group is the child's own session.
                unsafe { libc::killpg(group, libc::SIGHUP) };
            }
            let _ = self.killer.kill();
            #[cfg(unix)]
            if let Some(group) = self.group.and_then(|g| libc::pid_t::try_from(g).ok()) {
                // SAFETY: as above; what ignored the hangup is killed.
                unsafe { libc::killpg(group, libc::SIGKILL) };
            }
        }
        self.master.lock().unwrap_or_else(|e| e.into_inner()).take();
        // The waiter is bounded (the process is gone, the reader gets `READER_GRACE`), but a
        // drop on the UI thread must never hang: past the limit the thread is left to finish.
        let waited = Instant::now();
        while !w.is_finished() && waited.elapsed() < DROP_JOIN_LIMIT {
            thread::sleep(Duration::from_millis(5));
        }
        if w.is_finished() {
            let _ = w.join();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn to_io<E: std::fmt::Display>(e: E) -> io::Error {
    io::Error::other(e.to_string())
}

/// The browser runs no programs. These stand in for the PTY types so the crates above still
/// compile for `wasm32-unknown-unknown`; every start fails with `Unsupported`.
#[cfg(target_arch = "wasm32")]
mod unsupported {
    use super::{Collected, ExitInfo, RunEvent};
    use crate::task::Command;
    use std::io;
    use std::path::Path;
    use std::time::Duration;

    pub struct Interrupter;

    impl Interrupter {
        pub fn ctrl_c(&self) -> io::Result<()> {
            Err(no_pty())
        }

        pub fn kill(&self) -> io::Result<()> {
            Err(no_pty())
        }
    }

    pub struct PtyRun;

    impl PtyRun {
        pub fn spawn(_: &Command, _: &Path) -> io::Result<PtyRun> {
            Err(no_pty())
        }

        pub fn spawn_sized(_: &Command, _: &Path, _: u16, _: u16) -> io::Result<PtyRun> {
            Err(no_pty())
        }

        pub fn recv_timeout(&self, _: Duration) -> io::Result<Option<RunEvent>> {
            Err(no_pty())
        }

        pub fn recv(&self) -> Option<RunEvent> {
            None
        }

        pub fn interrupter(&self) -> Interrupter {
            Interrupter
        }

        pub fn write_input(&self, _: &[u8]) -> io::Result<()> {
            Err(no_pty())
        }

        pub fn ctrl_c(&self) -> io::Result<()> {
            Err(no_pty())
        }

        pub fn resize(&self, _: u16, _: u16) -> io::Result<()> {
            Err(no_pty())
        }

        pub fn kill(&mut self) -> io::Result<()> {
            Err(no_pty())
        }

        pub fn collect(self) -> Collected {
            Collected { output: Vec::new(), exit: ExitInfo { code: 1 } }
        }
    }

    fn no_pty() -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, "a PTY is not available in the browser")
    }
}

#[cfg(target_arch = "wasm32")]
pub use unsupported::{Interrupter, PtyRun};

/// Splits a byte stream into lines on `\n`, dropping `\r`, so structured output can be parsed
/// line by line from PTY chunks.
#[derive(Default)]
pub struct LineBuffer {
    pending: Vec<u8>,
}

impl LineBuffer {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for &b in chunk {
            if b == b'\n' {
                lines.push(self.take_line());
            } else {
                self.pending.push(b);
            }
        }
        lines
    }

    /// The unterminated rest, at the end of the stream.
    pub fn finish(&mut self) -> Option<String> {
        if self.pending.is_empty() { None } else { Some(self.take_line()) }
    }

    fn take_line(&mut self) -> String {
        if self.pending.last() == Some(&b'\r') {
            self.pending.pop();
        }
        let line = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_buffer_joins_chunks_and_drops_carriage_returns() {
        let mut b = LineBuffer::default();
        assert!(b.push(b"ab").is_empty());
        assert_eq!(b.push(b"c\r\nsecond\nthi"), vec!["abc", "second"]);
        assert_eq!(b.finish().as_deref(), Some("thi"));
        assert_eq!(b.finish(), None);
    }
}
