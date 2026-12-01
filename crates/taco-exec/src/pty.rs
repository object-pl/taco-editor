//! A command in a pseudo-terminal: a PTY on Unix, ConPTY on Windows (spec 8). Output is a
//! stream of byte chunks on a channel, Ctrl+C is the byte 0x03 written to the terminal, and the
//! end of the run is an exit code.

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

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

/// A handle that interrupts or kills a run from another thread while the owner waits for its
/// output.
pub struct Interrupter {
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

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

pub struct PtyRun {
    events: Receiver<RunEvent>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    /// Taken by the waiter thread when the run ends.
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    waiter: Option<JoinHandle<()>>,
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

impl PtyRun {
    /// Starts `command` with `cwd` resolved against `worktree`.
    pub fn spawn(command: &Command, worktree: &Path) -> io::Result<PtyRun> {
        PtyRun::spawn_sized(command, worktree, 40, 200)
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
        let reader_thread = thread::spawn(move || {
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
                let _ = reader_thread.join();
                waiter_master.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
            let _ = tx.send(RunEvent::Exit(ExitInfo { code }));
        });

        Ok(PtyRun { events: rx, writer, killer, master, waiter: Some(waiter) })
    }

    /// The next event, waiting at most `timeout`. `Ok(None)` is a timeout; after the `Exit`
    /// event the channel is closed and this returns an error.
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

impl Drop for PtyRun {
    fn drop(&mut self) {
        if let Some(w) = self.waiter.take() {
            // The waiter ends when the process does; a run dropped while still going is killed
            // so the thread does not outlive it.
            let _ = self.killer.kill();
            let _ = w.join();
        }
    }
}

fn to_io<E: std::fmt::Display>(e: E) -> io::Error {
    io::Error::other(e.to_string())
}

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
