//! Interactive shells for other devices of the group (`taco/shell/1`): the node starts the user's
//! shell on a PTY and carries its bytes over the encrypted node-to-node transport.
//!
//! - Only admitted devices reach this service (the transport admits group members), and a session
//!   belongs to the device that opened it: another device naming its number is refused.
//! - The owner can refuse: `[[exclude]] kind = "shell"` in `machine.toml` (for every project, or
//!   for one project, which then refuses a shell for that project), and a paused node takes no
//!   new shell. A refusal is the error of `Open`, with its reason, and a line in the node log.
//! - The client names no program and no folder. The node starts the shell of this machine
//!   (the `[shell] program` of `machine.toml`, else `$SHELL`, else `sh`; PowerShell on Windows) in the warm worktree of the project when the
//!   node has one, else in the home folder.
//! - At most [`MAX_SESSIONS`] shells run at a time, and a shell whose client has not called for
//!   [`IDLE_END`] is ended, so a device that vanished does not leave a shell behind.
//!
//! What the person types and what the shell writes is never logged.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use std::sync::mpsc::{Sender, channel};

use taco_exec::pty::{Interrupter, PtyRun, RunEvent};
use taco_exec::{Command, WorkKind};
use taco_identity::DeviceId;
use taco_net::error::NetError;
use taco_net::shell::{OpenSpec, ShellRequest, ShellResponse, decode_request, encode_response};
use taco_net::transport::Handler;
use taco_node::bid::NodeAgent;
use tokio::sync::Notify;

use crate::log::Logger;
use crate::worktree::WarmWorktrees;

/// Shells that may run at once on one node.
pub const MAX_SESSIONS: usize = 8;

/// A shell whose client has not called for this long is ended.
pub const IDLE_END: Duration = Duration::from_secs(90);

/// The most output kept for a client that is slow to ask; older bytes are dropped.
const OUTBOX_MAX: usize = 4 * 1024 * 1024;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum PtyCommand {
    Write(Vec<u8>),
    Resize(u16, u16),
}

/// The bytes the shell wrote, from `base` on, and how it ended.
#[derive(Default)]
struct Outbox {
    base: u64,
    bytes: VecDeque<u8>,
    exit: Option<i32>,
}

struct Session {
    owner: DeviceId,
    project: String,
    /// What the thread that owns the PTY is asked to do (a `PtyRun` cannot be shared between threads).
    commands: Mutex<Sender<PtyCommand>>,
    killer: Interrupter,
    outbox: Arc<Mutex<Outbox>>,
    wake: Arc<Notify>,
    /// Bytes of the client's stream the node has written to the shell.
    received: Mutex<u64>,
    last_call: Mutex<Instant>,
}

/// The shells this node hosts.
pub struct ShellHost {
    agent: Arc<Mutex<NodeAgent>>,
    worktrees: Arc<WarmWorktrees>,
    log: Logger,
    sessions: Mutex<BTreeMap<u64, Arc<Session>>>,
    next: AtomicU64,
}

/// The program for a shell on this machine: the owner's setting, else the shell of the user.
fn shell_program(setting: Option<&str>) -> String {
    if let Some(p) = setting.map(str::trim).filter(|p| !p.is_empty()) {
        return p.to_owned();
    }
    if cfg!(windows) {
        return "powershell.exe".to_owned();
    }
    std::env::var("SHELL").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "sh".to_owned())
}

fn home_dir() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"].iter().find_map(|k| std::env::var_os(k)).map(PathBuf::from).filter(|p| p.is_dir())
}

impl ShellHost {
    pub fn new(agent: Arc<Mutex<NodeAgent>>, worktrees: Arc<WarmWorktrees>, log: Logger) -> Arc<Self> {
        Arc::new(Self { agent, worktrees, log, sessions: Mutex::new(BTreeMap::new()), next: AtomicU64::new(1) })
    }

    /// How many shells run now.
    pub fn count(&self) -> usize {
        lock(&self.sessions).len()
    }

    /// Why this node refuses a shell for `project`, if it does.
    pub fn refusal(&self, project: &str) -> Option<String> {
        let agent = lock(&self.agent);
        if agent.paused {
            return Some("this node is paused by its owner and takes no new shells".to_owned());
        }
        let excluded = agent.settings.exclusions.iter().any(|e| {
            e.kind == WorkKind::Shell && e.project.as_deref().is_none_or(|p| !project.is_empty() && p == project)
        });
        excluded.then(|| "the owner of this machine excludes shells (`kind = \"shell\"` in machine.toml)".to_owned())
    }

    fn open(&self, from: DeviceId, spec: OpenSpec) -> Result<ShellResponse, String> {
        self.reap();
        if let Some(why) = self.refusal(&spec.project) {
            self.log.say(format!("shell: refused for {}: {why}", from.short()));
            return Err(why);
        }
        if lock(&self.sessions).len() >= MAX_SESSIONS {
            return Err(format!("this node already runs {MAX_SESSIONS} shells"));
        }
        let project_dir = Some(spec.project.as_str())
            .filter(|p| !p.is_empty())
            .map(|p| self.worktrees.path_of(p))
            .filter(|d| d.is_dir());
        let cwd = project_dir
            .or_else(home_dir)
            .or_else(|| std::env::current_dir().ok())
            .ok_or("this node has no folder to start a shell in")?;
        let program = shell_program(lock(&self.agent).settings.shell.program.as_deref());
        let mut command = Command::new(&program, &[]);
        command.env.push(("TERM".to_owned(), "xterm-256color".to_owned()));
        let rows = spec.rows.clamp(2, 500);
        let cols = spec.cols.clamp(10, 1000);
        let run =
            PtyRun::spawn_sized(&command, &cwd, rows, cols).map_err(|e| format!("cannot start `{program}`: {e}"))?;
        let outbox = Arc::new(Mutex::new(Outbox::default()));
        let wake = Arc::new(Notify::new());
        let (commands, commands_rx) = channel::<PtyCommand>();
        let session = Arc::new(Session {
            owner: from,
            project: spec.project.clone(),
            commands: Mutex::new(commands),
            killer: run.interrupter(),
            outbox: outbox.clone(),
            wake: wake.clone(),
            received: Mutex::new(0),
            last_call: Mutex::new(Instant::now()),
        });
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        lock(&self.sessions).insert(id, session.clone());
        // This thread owns the PTY: it moves the shell's output into the outbox until the shell exits
        // and does what the sessions ask of it (input, resize).
        std::thread::spawn(move || {
            loop {
                while let Ok(command) = commands_rx.try_recv() {
                    match command {
                        PtyCommand::Write(bytes) => {
                            let _ = run.write_input(&bytes);
                        }
                        PtyCommand::Resize(rows, cols) => {
                            let _ = run.resize(rows, cols);
                        }
                    }
                }
                match run.recv_timeout(Duration::from_millis(10)) {
                    Ok(Some(RunEvent::Output(bytes))) => {
                        let mut o = lock(&outbox);
                        o.bytes.extend(bytes);
                        let excess = o.bytes.len().saturating_sub(OUTBOX_MAX);
                        if excess > 0 {
                            o.bytes.drain(..excess);
                            o.base += excess as u64;
                        }
                        drop(o);
                        wake.notify_waiters();
                    }
                    Ok(Some(RunEvent::Exit(e))) => {
                        lock(&outbox).exit = Some(e.code);
                        wake.notify_waiters();
                        break;
                    }
                    Ok(None) => {}
                    Err(_) => {
                        let mut o = lock(&outbox);
                        o.exit.get_or_insert(-1);
                        drop(o);
                        wake.notify_waiters();
                        break;
                    }
                }
            }
        });
        self.log.say(format!(
            "shell: opened {id} for {} in {} ({program}{})",
            from.short(),
            cwd.display(),
            if spec.project.is_empty() { String::new() } else { format!(", project {}", spec.project) }
        ));
        Ok(ShellResponse::Opened { session: id, cwd: cwd.display().to_string(), shell: program })
    }

    /// The session, if `from` owns it.
    fn session(&self, from: DeviceId, id: u64) -> Result<Arc<Session>, String> {
        let s = lock(&self.sessions).get(&id).cloned().ok_or("there is no such shell")?;
        if s.owner != from {
            // The same words as an unknown number: another device learns nothing.
            return Err("there is no such shell".to_owned());
        }
        *lock(&s.last_call) = Instant::now();
        Ok(s)
    }

    fn send(&self, from: DeviceId, id: u64, offset: u64, bytes: Vec<u8>) -> Result<ShellResponse, String> {
        let s = self.session(from, id)?;
        let mut received = lock(&s.received);
        // A repeated call (its answer was lost) starts before what the node already wrote.
        let skip = received.saturating_sub(offset) as usize;
        if offset > *received {
            return Err("the client's stream has a gap".to_owned());
        }
        if skip < bytes.len() {
            lock(&s.commands)
                .send(PtyCommand::Write(bytes[skip..].to_vec()))
                .map_err(|_| "the shell has ended".to_owned())?;
            *received += (bytes.len() - skip) as u64;
        }
        Ok(ShellResponse::Received(*received))
    }

    async fn poll(&self, from: DeviceId, id: u64, acked: u64, wait: Duration) -> Result<ShellResponse, String> {
        let s = self.session(from, id)?;
        let deadline = tokio::time::Instant::now() + wait.min(Duration::from_secs(10));
        loop {
            let notified = s.wake.notified();
            tokio::pin!(notified);
            // Register before looking, so output that arrives in between wakes the wait.
            notified.as_mut().enable();
            {
                let mut o = lock(&s.outbox);
                // What the client acknowledged is dropped.
                let drop_to = acked.saturating_sub(o.base).min(o.bytes.len() as u64) as usize;
                o.bytes.drain(..drop_to);
                o.base += drop_to as u64;
                let start = acked.max(o.base);
                let from_index = (start - o.base) as usize;
                let mut data: Vec<u8> = o.bytes.iter().skip(from_index).take(256 * 1024).copied().collect();
                let all_taken = from_index + data.len() >= o.bytes.len();
                if !data.is_empty() || (o.exit.is_some() && all_taken) {
                    let exit = if all_taken { o.exit } else { None };
                    return Ok(ShellResponse::Data { offset: start, bytes: std::mem::take(&mut data), exit });
                }
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return Ok(ShellResponse::Data { offset: acked, bytes: Vec::new(), exit: None });
            }
        }
    }

    fn resize(&self, from: DeviceId, id: u64, rows: u16, cols: u16) -> Result<ShellResponse, String> {
        let s = self.session(from, id)?;
        lock(&s.commands)
            .send(PtyCommand::Resize(rows.clamp(2, 500), cols.clamp(10, 1000)))
            .map_err(|_| "the shell has ended".to_owned())?;
        Ok(ShellResponse::Resized)
    }

    fn close(&self, from: DeviceId, id: u64) {
        let Ok(s) = self.session(from, id) else { return };
        lock(&self.sessions).remove(&id);
        self.log.say(format!("shell: closed {id} (project {:?})", s.project));
        // Dropping the last reference kills the shell.
        let _ = s.killer.kill();
    }

    /// Ends the shells whose client went quiet.
    fn reap(&self) {
        let gone: Vec<(u64, Arc<Session>)> = lock(&self.sessions)
            .iter()
            .filter(|(_, s)| lock(&s.last_call).elapsed() > IDLE_END)
            .map(|(id, s)| (*id, s.clone()))
            .collect();
        for (id, s) in gone {
            lock(&self.sessions).remove(&id);
            self.log.say(format!("shell: ended {id}, its client went quiet"));
            let _ = s.killer.kill();
        }
    }

    /// Ends every shell (the node stops).
    pub fn stop_all(&self) {
        let all: Vec<Arc<Session>> = std::mem::take(&mut *lock(&self.sessions)).into_values().collect();
        for s in all {
            let _ = s.killer.kill();
        }
    }
}

impl Handler for ShellHost {
    async fn handle(&self, from: DeviceId, request: Vec<u8>) -> taco_net::error::Result<Vec<u8>> {
        let request = decode_request(&request)?;
        let answer = match request {
            ShellRequest::Open(spec) => {
                // The shell starts a process: that blocks.
                tokio::task::block_in_place(|| self.open(from, spec))
            }
            ShellRequest::Send { session, offset, bytes } => self.send(from, session, offset, bytes),
            ShellRequest::Poll { session, acked, wait_ms } => {
                self.poll(from, session, acked, Duration::from_millis(u64::from(wait_ms))).await
            }
            ShellRequest::Resize { session, rows, cols } => self.resize(from, session, rows, cols),
            ShellRequest::Close { session } => {
                self.close(from, session);
                Ok(ShellResponse::Closed)
            }
        };
        match answer {
            Ok(response) => encode_response(&response),
            Err(message) => Err(NetError::Remote(message)),
        }
    }
}
