//! One agent: a child process speaking ACP on stdio, working in its own worktree.
//!
//! The agent is driven by its owner. [`Agent::pump`] takes one message from the process, updates
//! the status model and answers what needs an answer. Nothing runs in the background except the
//! thread that reads the pipe, so a node can run many agents from one loop. The agent keeps
//! running while no window is open: the node that owns the `Agent` is the only thing that has
//! to stay up.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use taco_policy::AgentPolicy;

use crate::dialect::{self, Dialect};
use crate::error::{AgentError, Result};
use crate::inbox::{Inbox, PermissionRequest, RequestId, ResolvedBy, Submitted};
use crate::model::*;
use crate::rpc::{self, Connection, Message};
use crate::status::{AgentEvent, AgentSnapshot, AgentStatus, Tokens};
use crate::worktree::{self, Worktree};

/// What to start and how to describe it in the panel.
#[derive(Clone, Debug)]
pub struct AgentSpec {
    /// Names the agent, its worktree directory and its branch `agent/<name>`.
    pub name: String,
    /// The ACP process, for example an adapter binary. `cwd` is ignored: the agent starts in
    /// its worktree.
    pub command: taco_exec::Command,
    /// Shown in the panel next to the status.
    pub node: String,
    pub repo: String,
    /// Human-readable session title (keeps Unicode / Polish characters).
    pub title: Option<String>,
}

const STDERR_LINES: usize = 20;
const LOG: usize = 2000;
const TASK_CHARS: usize = 120;

pub struct Agent {
    spec: AgentSpec,
    worktree: Worktree,
    policy: AgentPolicy,
    dialect: Box<dyn Dialect>,
    conn: Connection,
    child: Child,
    stderr: Arc<Mutex<VecDeque<String>>>,
    /// Signals when the stderr reader reached the end of the pipe.
    stderr_done: mpsc::Receiver<()>,
    session: String,
    alive: bool,
    stopping: bool,
    prompt: Option<u64>,
    /// Protocol requests waiting for an answer from the inbox: the JSON-RPC id to reply to.
    awaiting: BTreeMap<RequestId, Value>,
    status: AgentStatus,
    task: Option<String>,
    calls: BTreeMap<String, (ToolKind, ToolStatus, Vec<String>)>,
    git_files: BTreeSet<String>,
    tokens: Option<Tokens>,
    cost: Option<Cost>,
    log: VecDeque<(u64, AgentEvent)>,
    version: u64,
    /// The modes the agent offers that a device may choose.
    modes: Vec<SessionMode>,
    /// The ACP id of the mode the session is in, as far as the agent said.
    mode_id: Option<String>,
    /// The `session/set_mode` in flight and the mode id to go back to when the agent refuses it.
    mode_request: Option<(u64, Option<String>)>,
    /// When the turn the agent started without a prompt last showed activity; `None` outside
    /// such a turn.
    agent_turn: Option<Instant>,
    /// Notifications stashed during the handshake, which never start a turn of the agent.
    replayed: usize,
    /// Notifications stashed directly by `session/load` when its replay is kept.
    history: usize,
    /// Open message of the `session/load` history: `None` when no message is open, `Some(None)`
    /// for an open message without `messageId`, `Some(Some(id))` for one with `messageId`.
    history_message: Option<Option<String>>,
    /// Pending activity-message flushes for [`Agent::pump_step`] (before and after this step's events).
    replay_flush: (bool, bool),
}

pub(crate) struct PumpStep {
    pub events: Vec<AgentEvent>,
    pub received: bool,
    pub flush_before: bool,
    pub flush_after: bool,
}

/// Splits a path into components with `.` and `..` resolved, without touching the disk.
fn components(path: &str) -> Vec<String> {
    let path = path.strip_prefix("\\\\?\\UNC\\").or_else(|| path.strip_prefix("\\\\?\\")).unwrap_or(path);
    let mut out: Vec<String> = Vec::new();
    for part in path.replace('\\', "/").split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            p => out.push(p.to_owned()),
        }
    }
    out
}

pub(crate) fn is_absolute(path: &str) -> bool {
    let b = path.as_bytes();
    path.starts_with(['/', '\\']) || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

fn same_component(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// The path relative to the worktree with `/` separators (`.` for the worktree itself), or
/// `None` when it lies outside. The check is lexical: a symlink inside the worktree that points
/// out of it is not seen. That is acceptable here because the check only decides whether the
/// automatic policy may answer; the agent is not sandboxed by it.
pub fn relative_to_worktree(worktree: &Path, raw: &str) -> Option<String> {
    let base = components(&worktree.to_string_lossy());
    let full = if is_absolute(raw) { components(raw) } else { components(&format!("{}/{raw}", base.join("/"))) };
    if full.len() < base.len() || !base.iter().zip(&full).all(|(a, b)| same_component(a, b)) {
        return None;
    }
    let rest = &full[base.len()..];
    Some(if rest.is_empty() { ".".to_owned() } else { rest.join("/") })
}

fn first_line(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    line.chars().take(TASK_CHARS).collect()
}

/// How a resumed agent started its ACP session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeMode {
    /// Loaded the previous conversation through ACP `session/load`.
    Loaded,
    /// Started a fresh conversation because the adapter does not advertise `loadSession: true`.
    UnsupportedNewConversation,
    /// Started a fresh conversation (no prior ACP session ID or `session/load` failed).
    FreshConversation,
}

impl Agent {
    /// Starts the process in `worktree`, negotiates the protocol version and opens a session.
    /// The version the agent answers with must be one this build has a dialect for.
    pub fn start(
        spec: AgentSpec,
        worktree: Worktree,
        policy: AgentPolicy,
        handshake_timeout: Duration,
    ) -> Result<Self> {
        Self::start_with_mcp(spec, worktree, policy, handshake_timeout, None)
    }

    /// Like [`Agent::start`], advertising a per-session HTTP MCP presentation server to the agent
    /// both in ACP `session/new` (`mcpServers`) and in the `TACO_PRESENT_MCP_URL` environment
    /// variable.
    pub fn start_with_mcp(
        spec: AgentSpec,
        worktree: Worktree,
        policy: AgentPolicy,
        handshake_timeout: Duration,
        present_mcp_url: Option<&str>,
    ) -> Result<Self> {
        let (agent, _) = Self::launch(
            spec,
            worktree,
            policy,
            handshake_timeout,
            present_mcp_url,
            None,
            false,
            SessionMode::Default,
        )?;
        Ok(agent)
    }

    /// Starts the process in an existing `worktree` and attempts to load `previous_session` through
    /// ACP `session/load` when the agent advertises `loadSession: true`. Falls back to a new
    /// conversation in the same worktree otherwise. The session is put into `mode` when the agent
    /// offers it, and into `default` otherwise.
    #[allow(clippy::too_many_arguments)]
    pub fn resume_with_mcp(
        spec: AgentSpec,
        worktree: Worktree,
        policy: AgentPolicy,
        handshake_timeout: Duration,
        present_mcp_url: Option<&str>,
        previous_session: Option<&str>,
        discard_replay: bool,
        mode: SessionMode,
    ) -> Result<(Self, ResumeMode)> {
        Self::launch(spec, worktree, policy, handshake_timeout, present_mcp_url, previous_session, discard_replay, mode)
    }

    #[allow(clippy::too_many_arguments)]
    fn launch(
        spec: AgentSpec,
        worktree: Worktree,
        policy: AgentPolicy,
        handshake_timeout: Duration,
        present_mcp_url: Option<&str>,
        previous_session: Option<&str>,
        discard_replay: bool,
        initial_mode: SessionMode,
    ) -> Result<(Self, ResumeMode)> {
        let mut command = Command::new(&spec.command.program);
        command
            .args(&spec.command.args)
            .envs(spec.command.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&worktree.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(url) = present_mcp_url {
            command.env(crate::present_mcp::ENV_VAR, url);
            // Claude Code ends an MCP tool call after 60 s by default. A UI action can wait that
            // long for the person to approve it, so give the editor tools the same limit as the
            // node (`DEFAULT_ACTION_TIMEOUT`, 10 minutes) plus a margin, unless already set.
            if std::env::var_os(MCP_TOOL_TIMEOUT).is_none() {
                command.env(MCP_TOOL_TIMEOUT, MCP_TOOL_TIMEOUT_MS);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = command.spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| AgentError::Protocol("no stdin".into()))?;
        let stdout = child.stdout.take().ok_or_else(|| AgentError::Protocol("no stdout".into()))?;
        let stderr_pipe = child.stderr.take().ok_or_else(|| AgentError::Protocol("no stderr".into()))?;
        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        let sink = Arc::clone(&stderr);
        let (done_tx, stderr_done) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stderr_pipe).lines().map_while(std::result::Result::ok) {
                let mut lines = sink.lock().unwrap_or_else(|e| e.into_inner());
                lines.push_back(line);
                while lines.len() > STDERR_LINES {
                    lines.pop_front();
                }
            }
            let _ = done_tx.send(());
        });

        let mut conn = Connection::new(stdout, stdin);
        let proposed = dialect::proposed();
        let handshake = (|| {
            let answer = conn.call(proposed.methods().initialize, proposed.initialize_params(), handshake_timeout)?;
            let version = answer.get("protocolVersion").and_then(Value::as_u64).unwrap_or(0);
            let dialect = dialect::for_version(version)?;
            let cwd = std::path::absolute(&worktree.path)?.to_string_lossy().into_owned();
            let mcp_servers: Vec<Value> = present_mcp_url
                .map(|url| {
                    serde_json::json!({
                        "type": "http",
                        "name": crate::present_mcp::SERVER_NAME,
                        "url": url,
                        "headers": []
                    })
                })
                .into_iter()
                .collect();
            let supports_load = dialect.supports_load_session(&answer);
            let (session, mode_source, resume_mode, history) = if let Some(prev) =
                previous_session.filter(|s| !s.is_empty())
            {
                if supports_load {
                    match conn.call(
                        dialect.methods().load_session,
                        dialect.load_session_params(prev, &cwd, &mcp_servers),
                        handshake_timeout,
                    ) {
                        Ok(loaded) => {
                            let history = if discard_replay {
                                conn.discard_stashed_notifications(dialect.methods().update);
                                0
                            } else {
                                conn.stashed_notifications(dialect.methods().update)
                            };
                            (prev.to_owned(), loaded, ResumeMode::Loaded, history)
                        }
                        Err(_) => {
                            conn.discard_stashed_notifications(dialect.methods().update);
                            let created = conn.call(
                                dialect.methods().new_session,
                                dialect.new_session_params_with_mcp(&cwd, &mcp_servers),
                                handshake_timeout,
                            )?;
                            let session = dialect.session_id(&created)?;
                            (session, created, ResumeMode::FreshConversation, 0)
                        }
                    }
                } else {
                    let created = conn.call(
                        dialect.methods().new_session,
                        dialect.new_session_params_with_mcp(&cwd, &mcp_servers),
                        handshake_timeout,
                    )?;
                    let session = dialect.session_id(&created)?;
                    (session, created, ResumeMode::UnsupportedNewConversation, 0)
                }
            } else {
                let created = conn.call(
                    dialect.methods().new_session,
                    dialect.new_session_params_with_mcp(&cwd, &mcp_servers),
                    handshake_timeout,
                )?;
                let session = dialect.session_id(&created)?;
                let mode =
                    if supports_load { ResumeMode::FreshConversation } else { ResumeMode::UnsupportedNewConversation };
                (session, created, mode, 0)
            };
            // Best effort: an agent that refuses keeps its own mode, and whatever it asks still reaches the inbox.
            // A mode the agent does not offer (Plan of an agent without it) starts the session in `default`.
            let (modes, mut mode_id) = dialect.offered_modes(&mode_source);
            let wanted = if modes.contains(&initial_mode) { initial_mode } else { SessionMode::Default };
            if let Some(params) = dialect.mode_params(&mode_source, &session, wanted)
                && conn.call(dialect.methods().set_mode, params, handshake_timeout).is_ok()
            {
                mode_id = Some(wanted.acp_id().to_owned());
            }
            Ok::<_, AgentError>((dialect, session, resume_mode, modes, mode_id, history))
        })();
        let (dialect, session, resume_mode, modes, mode_id, history) = match handshake {
            Ok(ok) => ok,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                // Let the stderr reader deliver what the process said last.
                let _ = stderr_done.recv_timeout(STDERR_DRAIN);
                let tail = tail_of(&stderr);
                return Err(match e {
                    AgentError::Exited(_) => AgentError::Exited(tail),
                    other => other,
                });
            }
        };
        let replayed = conn.stashed_notifications(dialect.methods().update);
        let mut agent = Self {
            spec,
            worktree,
            policy,
            dialect,
            conn,
            child,
            stderr,
            stderr_done,
            session,
            alive: true,
            stopping: false,
            prompt: None,
            awaiting: BTreeMap::new(),
            status: AgentStatus::Starting,
            task: None,
            calls: BTreeMap::new(),
            git_files: BTreeSet::new(),
            tokens: None,
            cost: None,
            log: VecDeque::new(),
            version: 0,
            modes,
            mode_id,
            mode_request: None,
            agent_turn: None,
            replayed,
            history,
            history_message: None,
            replay_flush: (false, false),
        };
        agent.set_status(AgentStatus::Idle);
        Ok((agent, resume_mode))
    }

    pub fn name(&self) -> &str {
        &self.spec.name
    }

    pub fn session_id(&self) -> &str {
        &self.session
    }

    pub fn worktree(&self) -> &Worktree {
        &self.worktree
    }

    pub fn status(&self) -> &AgentStatus {
        &self.status
    }

    pub fn protocol_version(&self) -> u64 {
        self.dialect.version()
    }

    /// The last lines the process wrote to stderr.
    pub fn stderr_tail(&self) -> String {
        tail_of(&self.stderr)
    }

    pub fn snapshot(&self) -> AgentSnapshot {
        let mut files = self.git_files.clone();
        for (kind, status, paths) in self.calls.values() {
            if kind.writes() && *status != ToolStatus::Failed {
                files.extend(paths.iter().filter_map(|p| relative_to_worktree(&self.worktree.path, p)));
            }
        }
        AgentSnapshot {
            name: self.spec.name.clone(),
            node: self.spec.node.clone(),
            repo: self.spec.repo.clone(),
            branch: self.worktree.branch.clone(),
            status: self.status.clone(),
            task: self.task.clone(),
            changed_files: files.into_iter().collect(),
            tokens: self.tokens.clone(),
            cost: self.cost.clone(),
            pending_approvals: self.awaiting.len(),
            version: self.version,
            present_connected: false,
            title: self.spec.title.clone(),
            kind: None,
            mode: self.mode(),
            modes: self.modes.clone(),
        }
    }

    /// The mode the session is in, when it is one of [`SessionMode`].
    pub fn mode(&self) -> Option<SessionMode> {
        self.mode_id.as_deref().and_then(SessionMode::from_acp)
    }

    /// The modes the agent offers that a device may choose.
    pub fn modes(&self) -> &[SessionMode] {
        &self.modes
    }

    /// Asks the agent to switch the session to `mode`. The panel shows the new mode at once; an
    /// agent that refuses the switch puts the previous one back when its answer arrives.
    pub fn set_mode(&mut self, mode: SessionMode) -> Result<()> {
        if !self.alive {
            return Err(AgentError::NotRunning);
        }
        if !self.modes.contains(&mode) {
            return Err(AgentError::Protocol(format!("this agent does not offer the mode {}", mode.label())));
        }
        if self.mode() == Some(mode) {
            return Ok(());
        }
        let params = self.dialect.set_mode_params(&self.session, mode);
        let id = self.conn.request(self.dialect.methods().set_mode, params)?;
        let previous = self.mode_id.replace(mode.acp_id().to_owned());
        self.mode_request = Some((id, previous));
        self.emit(AgentEvent::ModeChanged(Some(mode)));
        Ok(())
    }

    /// Takes the changed files from git, which is the truth about finished work in the worktree.
    /// Finished tool calls are forgotten; calls that are still open stay until they or the turn end.
    pub fn refresh_changed_files(&mut self) -> Result<()> {
        self.git_files = worktree::changed_files(&self.worktree.path)?.into_iter().collect();
        self.calls.retain(|_, (_, status, _)| matches!(status, ToolStatus::Pending | ToolStatus::InProgress));
        Ok(())
    }

    /// Closes the calls that are still open when a turn ends: the end of an interrupted call may
    /// never be reported, and it must not reach into the next turn.
    fn close_calls(&mut self) {
        for (_, status, _) in self.calls.values_mut() {
            if matches!(status, ToolStatus::Pending | ToolStatus::InProgress) {
                *status = ToolStatus::Completed;
            }
        }
    }

    /// The version of the newest event; it grows with every event the agent reports.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Events after `version`, oldest first. Compare with `snapshot().version`.
    pub fn changes_since(&self, version: u64) -> Vec<(u64, AgentEvent)> {
        // The log is in version order: read only the newest entries, which is none for a quiet agent.
        let newer = self.log.iter().rev().take_while(|(v, _)| *v > version).count();
        self.log.iter().skip(self.log.len() - newer).cloned().collect()
    }

    fn emit(&mut self, event: AgentEvent) {
        self.version += 1;
        self.log.push_back((self.version, event));
        while self.log.len() > LOG {
            self.log.pop_front();
        }
    }

    fn set_status(&mut self, status: AgentStatus) {
        if self.status != status {
            self.status = status.clone();
            self.emit(AgentEvent::Status(status));
        }
    }

    /// Sends a prompt. The turn runs in the background of the process; call [`pump`](Self::pump)
    /// until the status is `Idle` again.
    pub fn prompt(&mut self, text: &str) -> Result<()> {
        if !self.alive {
            return Err(AgentError::NotRunning);
        }
        if self.prompt.is_some() {
            return Err(AgentError::Busy);
        }
        let methods = self.dialect.methods();
        let params = self.dialect.prompt_params(&self.session, text);
        self.prompt = Some(self.conn.request(methods.prompt, params)?);
        // A prompt written during a turn the agent started itself joins that turn.
        self.agent_turn = None;
        self.task = Some(first_line(text));
        self.set_status(AgentStatus::Working);
        Ok(())
    }

    /// Asks the agent to stop the turn. Requests still waiting for a person are answered as
    /// cancelled, as the protocol requires.
    /// A turn the agent started on its own is cancelled the same way and ends at once.
    pub fn cancel(&mut self, inbox: &mut Inbox, now: u64) -> Result<()> {
        if !self.alive || (self.prompt.is_none() && self.agent_turn.is_none()) {
            return Ok(());
        }
        let methods = self.dialect.methods();
        let params = self.dialect.cancel_params(&self.session);
        self.conn.notify(methods.cancel, params)?;
        self.answer_all_cancelled(inbox, now)?;
        if self.prompt.is_none() && self.agent_turn.take().is_some() {
            self.close_calls();
            self.emit(AgentEvent::TurnEnded(StopReason::Cancelled));
            self.set_status(AgentStatus::Idle);
        }
        Ok(())
    }

    fn answer_all_cancelled(&mut self, inbox: &mut Inbox, now: u64) -> Result<()> {
        inbox.cancel_agent(&self.spec.name, now);
        let awaiting = std::mem::take(&mut self.awaiting);
        for (id, rpc_id) in awaiting {
            let outcome = self.dialect.encode_outcome(&Outcome::Cancelled);
            self.conn.respond(&rpc_id, outcome)?;
            self.emit(AgentEvent::PermissionAnswered { id: Some(id), by: ResolvedBy::Cancelled });
        }
        if self.status == AgentStatus::WaitingForApproval {
            self.set_status(AgentStatus::Working);
        }
        Ok(())
    }

    /// Waits up to `timeout` for one message from the agent and handles it. Answers from the
    /// inbox are delivered first, so a decision made on a tablet reaches the agent on the next
    /// call. Returns the events this call produced.
    pub fn pump(&mut self, inbox: &mut Inbox, now: u64, timeout: Duration) -> Result<Vec<AgentEvent>> {
        self.pump_step(inbox, now, timeout).map(|step| step.events)
    }

    /// Like [`Agent::pump`], also reporting whether a protocol message was received (even if it
    /// produced no `AgentEvent`, e.g. `available_commands_update` or auth status notifications)
    /// and whether replayed history crossed a turn boundary or ended.
    pub(crate) fn pump_step(&mut self, inbox: &mut Inbox, now: u64, timeout: Duration) -> Result<PumpStep> {
        let before = self.version;
        self.replay_flush = (false, false);
        self.deliver(inbox)?;
        let mut received = false;
        if self.alive
            && let Some(message) = self.conn.recv(timeout)
        {
            received = true;
            self.handle(message, inbox, now)?;
        }
        self.end_quiet_agent_turn();
        let (flush_before, flush_after) = std::mem::take(&mut self.replay_flush);
        Ok(PumpStep {
            events: self.changes_since(before).into_iter().map(|(_, e)| e).collect(),
            received,
            flush_before,
            flush_after,
        })
    }

    fn deliver(&mut self, inbox: &mut Inbox) -> Result<()> {
        for resolution in inbox.take_resolved(&self.spec.name) {
            if let Some(rpc_id) = self.awaiting.remove(&resolution.id) {
                let outcome = self.dialect.encode_outcome(&resolution.outcome);
                self.conn.respond(&rpc_id, outcome)?;
                self.emit(AgentEvent::PermissionAnswered { id: Some(resolution.id), by: resolution.by });
            }
        }
        if self.awaiting.is_empty() && self.status == AgentStatus::WaitingForApproval {
            self.set_status(AgentStatus::Working);
        }
        Ok(())
    }

    fn handle(&mut self, message: Message, inbox: &mut Inbox, now: u64) -> Result<()> {
        let methods = self.dialect.methods();
        match message {
            Message::Notification { method, params } if method == methods.update => {
                let replay = self.replayed > 0;
                self.replayed = self.replayed.saturating_sub(1);
                let in_history = self.history > 0;
                self.history = self.history.saturating_sub(1);
                if in_history && self.dialect.is_user_message(&params) {
                    self.history_message = None;
                    self.replay_flush.0 = true;
                }
                if let Some(update) = self.dialect.decode_update(&params) {
                    if in_history {
                        match &update {
                            Update::Message(t) if !t.is_empty() => {
                                let msg_id = self.dialect.message_id(&params);
                                if let Some(open) = &self.history_message
                                    && open.as_deref() != msg_id
                                {
                                    self.replay_flush.0 = true;
                                }
                                self.history_message = Some(msg_id.map(str::to_owned));
                            }
                            Update::ToolCall(_) => {
                                self.history_message = None;
                                self.replay_flush.0 = true;
                            }
                            Update::ToolUpdate(up)
                                if matches!(up.status, Some(ToolStatus::Completed | ToolStatus::Failed)) =>
                            {
                                self.history_message = None;
                                self.replay_flush.0 = true;
                            }
                            Update::Plan(entries) if !entries.is_empty() => {
                                self.history_message = None;
                                self.replay_flush.0 = true;
                            }
                            Update::Message(_)
                            | Update::Thought(_)
                            | Update::ToolUpdate(_)
                            | Update::Plan(_)
                            | Update::Usage(_)
                            | Update::Mode(_) => {}
                        }
                    } else if !replay && update.is_activity() {
                        self.note_agent_activity();
                    }
                    self.apply(update, in_history);
                }
                if in_history && self.history == 0 {
                    self.history_message = None;
                    self.replay_flush.1 = true;
                }
            }
            Message::Notification { .. } => {}
            Message::Request { id, method, params } if method == methods.request_permission => {
                self.note_agent_activity();
                self.permission(id, &params, inbox, now)?;
            }
            Message::Request { id, method, .. } => {
                self.conn.respond_error(
                    &id,
                    rpc::METHOD_NOT_FOUND,
                    &format!("{method} is not offered by this client"),
                )?;
            }
            Message::Response { id, result } if Some(&id) == self.prompt.map(Value::from).as_ref() => {
                self.prompt = None;
                self.task = None;
                self.close_calls();
                match result {
                    Ok(value) => {
                        let done = self.dialect.decode_prompt_result(&value);
                        self.add_usage(done.usage);
                        self.emit(AgentEvent::TurnEnded(done.stop));
                        self.set_status(AgentStatus::Idle);
                    }
                    Err(e) => self.set_status(AgentStatus::Error(format!("prompt failed ({}): {}", e.code, e.message))),
                }
            }
            Message::Response { id, result } => {
                if let Some((sent, previous)) = self.mode_request.take() {
                    if Some(&id) != Some(&Value::from(sent)) {
                        self.mode_request = Some((sent, previous));
                    } else if result.is_err() {
                        self.mode_id = previous;
                        self.emit(AgentEvent::ModeChanged(self.mode()));
                    }
                }
            }
            Message::Closed(why) => {
                self.alive = false;
                self.agent_turn = None;
                self.prompt = None;
                self.task = None;
                self.close_calls();
                self.answer_all_cancelled(inbox, now).ok();
                let status = if self.stopping {
                    AgentStatus::Stopped
                } else {
                    // stdout can close before the stderr reader has read the last lines:
                    // wait for the process, then for the end of its stderr.
                    let _ = self.child.wait();
                    let _ = self.stderr_done.recv_timeout(STDERR_DRAIN);
                    let tail = self.stderr_tail();
                    let detail = if tail.is_empty() { why } else { format!("{why}; stderr: {tail}") };
                    AgentStatus::Error(format!("process ended: {detail}"))
                };
                self.set_status(status);
                let _ = self.child.wait();
            }
        }
        Ok(())
    }

    fn permission(&mut self, rpc_id: Value, params: &Value, inbox: &mut Inbox, now: u64) -> Result<()> {
        let raw = match self.dialect.decode_permission(params) {
            Ok(raw) if raw.session == self.session => raw,
            Ok(_) => {
                self.conn.respond_error(&rpc_id, rpc::INVALID_PARAMS, "unknown session")?;
                return Ok(());
            }
            Err(e) => {
                self.conn.respond_error(&rpc_id, rpc::INVALID_PARAMS, &e.to_string())?;
                return Ok(());
            }
        };
        let mut outside = false;
        let mut paths = Vec::new();
        for raw_path in &raw.tool.paths {
            match relative_to_worktree(&self.worktree.path, raw_path) {
                Some(p) => paths.push(p),
                None => {
                    outside = true;
                    paths.push(raw_path.clone());
                }
            }
        }
        let request = PermissionRequest {
            agent: self.spec.name.clone(),
            session: raw.session,
            tool: raw.tool,
            options: raw.options,
            paths,
            outside_worktree: outside,
            edits: raw.edits,
            meta_tool_name: raw.meta_tool_name,
            command: raw.command,
        };
        match inbox.submit_in_mode(&self.policy, request, now, self.mode().unwrap_or_default()) {
            Submitted::Decided(outcome, by) => {
                let answer = self.dialect.encode_outcome(&outcome);
                self.conn.respond(&rpc_id, answer)?;
                self.emit(AgentEvent::PermissionAnswered { id: None, by });
            }
            Submitted::Pending(id) => {
                self.awaiting.insert(id, rpc_id);
                self.emit(AgentEvent::PermissionRequested(id));
                self.set_status(AgentStatus::WaitingForApproval);
            }
        }
        Ok(())
    }

    fn apply(&mut self, update: Update, in_history: bool) {
        match update {
            Update::Message(t) => self.emit(AgentEvent::Message(t)),
            Update::Thought(t) => self.emit(AgentEvent::Thought(t)),
            Update::ToolCall(call) => {
                if !in_history {
                    self.calls.insert(call.id.clone(), (call.kind, call.status, call.paths.clone()));
                }
                self.emit(AgentEvent::ToolCall(call));
            }
            Update::ToolUpdate(up) => {
                if !in_history {
                    let entry =
                        self.calls.entry(up.id.clone()).or_insert((ToolKind::Other, ToolStatus::Pending, Vec::new()));
                    if let Some(kind) = up.kind {
                        entry.0 = kind;
                    }
                    if let Some(status) = up.status {
                        entry.1 = status;
                    }
                    if !up.paths.is_empty() {
                        entry.2 = up.paths.clone();
                    }
                }
                self.emit(AgentEvent::ToolUpdate(up));
            }
            Update::Plan(entries) => self.emit(AgentEvent::Plan(entries)),
            Update::Usage(report) => self.add_usage(report),
            Update::Mode(id) => {
                if !in_history && self.mode_id.as_deref() != Some(id.as_str()) {
                    self.mode_id = Some(id);
                    self.emit(AgentEvent::ModeChanged(self.mode()));
                }
            }
        }
    }

    /// Output or a request from the agent. Outside a prompted turn it is a turn the agent started
    /// on its own: Claude Code does that when a background command or a monitor it started ends,
    /// and the adapter sends that turn's updates with no prompt open and no signal of its start
    /// or end. The panel shows such a turn as working until the agent has been quiet a while.
    fn note_agent_activity(&mut self) {
        if !self.alive || self.stopping || self.prompt.is_some() {
            return;
        }
        if self.agent_turn.is_none() {
            self.emit(AgentEvent::AgentTurnStarted);
            self.set_status(AgentStatus::Working);
        }
        self.agent_turn = Some(Instant::now());
    }

    /// Ends the agent's own turn after [`AGENT_TURN_QUIET`] without output, once no tool call
    /// runs and no request waits.
    fn end_quiet_agent_turn(&mut self) {
        let Some(last) = self.agent_turn else { return };
        let quiet = last.elapsed();
        let running =
            self.calls.values().any(|(_, status, _)| matches!(status, ToolStatus::Pending | ToolStatus::InProgress));
        // A tool call whose end never came must not keep the session working for ever.
        if quiet < AGENT_TURN_QUIET || (running && quiet < AGENT_TURN_STALE) || !self.awaiting.is_empty() {
            return;
        }
        self.agent_turn = None;
        self.close_calls();
        self.emit(AgentEvent::TurnEnded(StopReason::EndTurn));
        if self.status == AgentStatus::Working {
            self.set_status(AgentStatus::Idle);
        }
    }

    fn add_usage(&mut self, report: UsageReport) {
        if report == UsageReport::default() {
            return;
        }
        let tokens = self.tokens.get_or_insert_with(Tokens::default);
        tokens.spent += report.turn_tokens.unwrap_or(0);
        if report.context_used.is_some() {
            tokens.context_used = report.context_used;
        }
        if report.context_size.is_some() {
            tokens.context_size = report.context_size;
        }
        if report.cost.is_some() {
            self.cost = report.cost;
        }
        self.emit(AgentEvent::UsageChanged);
    }

    /// Ends the session: pending requests are cancelled, the input is closed so a well-behaved
    /// agent exits, and a process that is still there after `grace` is killed.
    pub fn stop(&mut self, inbox: &mut Inbox, now: u64, grace: Duration) -> Result<()> {
        self.stopping = true;
        let _ = self.answer_all_cancelled(inbox, now);
        self.conn.close_writer();
        let deadline = Instant::now() + grace;
        while self.child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        self.alive = false;
        self.agent_turn = None;
        self.prompt = None;
        self.task = None;
        self.set_status(AgentStatus::Stopped);
        Ok(())
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// How long a turn the agent started without a prompt may stay quiet before the panel shows the
/// session idle again. The adapter does not say when such a turn ends.
const AGENT_TURN_QUIET: Duration = Duration::from_secs(3);
/// The same with a tool call that has not ended.
const AGENT_TURN_STALE: Duration = Duration::from_secs(120);

/// How long to wait for the rest of a finished process's stderr; a grandchild that keeps
/// the pipe open must not hang the agent.
const STDERR_DRAIN: Duration = Duration::from_millis(500);

fn tail_of(stderr: &Mutex<VecDeque<String>>) -> String {
    let lines = stderr.lock().unwrap_or_else(|e| e.into_inner());
    lines.iter().map(String::as_str).collect::<Vec<_>>().join(" | ")
}

/// Claude Code reads its MCP tool call timeout (milliseconds) from this variable.
const MCP_TOOL_TIMEOUT: &str = "MCP_TOOL_TIMEOUT";
const MCP_TOOL_TIMEOUT_MS: &str = "660000";

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn base() -> PathBuf {
        if cfg!(windows) { PathBuf::from("C:\\work\\wt\\a1") } else { PathBuf::from("/work/wt/a1") }
    }

    #[test]
    fn paths_inside_the_worktree_become_relative() {
        let b = base();
        let abs = |p: &str| if cfg!(windows) { format!("C:\\work\\wt\\a1\\{p}") } else { format!("/work/wt/a1/{p}") };
        assert_eq!(relative_to_worktree(&b, &abs("src/a.rs")).as_deref(), Some("src/a.rs"));
        assert_eq!(relative_to_worktree(&b, &abs("src\\b.rs")).as_deref(), Some("src/b.rs"));
        assert_eq!(relative_to_worktree(&b, "src/c.rs").as_deref(), Some("src/c.rs"));
        assert_eq!(relative_to_worktree(&b, "./x/../y.rs").as_deref(), Some("y.rs"));
        assert_eq!(relative_to_worktree(&b, &abs("")).as_deref(), Some("."));
    }

    #[test]
    fn paths_that_escape_are_outside() {
        let b = base();
        assert_eq!(relative_to_worktree(&b, "../a2/x.rs"), None);
        assert_eq!(relative_to_worktree(&b, "src/../../a2/x.rs"), None);
        let sibling = if cfg!(windows) { "C:\\work\\wt\\a10\\x" } else { "/work/wt/a10/x" };
        assert_eq!(relative_to_worktree(&b, sibling), None);
        let elsewhere = if cfg!(windows) { "D:\\a1\\x" } else { "/etc/passwd" };
        assert_eq!(relative_to_worktree(&b, elsewhere), None);
        let traversal = if cfg!(windows) { "C:\\work\\wt\\a1\\..\\..\\secret" } else { "/work/wt/a1/../../secret" };
        assert_eq!(relative_to_worktree(&b, traversal), None);
    }

    #[test]
    fn the_task_is_the_first_line() {
        assert_eq!(first_line("\n  Fix the bug\nmore"), "Fix the bug");
        assert_eq!(first_line(&"x".repeat(500)).len(), TASK_CHARS);
    }

    #[test]
    fn relative_to_worktree_strips_windows_verbatim_prefixes() {
        let verbatim = PathBuf::from(r"\\?\D:\a\taco-editor\wt\controller");
        assert_eq!(
            relative_to_worktree(&verbatim, r"D:\a\taco-editor\wt\controller\README.md").as_deref(),
            Some("README.md")
        );
        assert_eq!(relative_to_worktree(&verbatim, "README.md").as_deref(), Some("README.md"));
        assert_eq!(
            relative_to_worktree(&verbatim, r"\\?\D:\a\taco-editor\wt\controller\src\main.rs").as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(relative_to_worktree(&verbatim, r"D:\a\taco-editor\other\README.md"), None);

        let unc_verbatim = PathBuf::from(r"\\?\UNC\fileserver\share\wt\controller");
        assert_eq!(
            relative_to_worktree(&unc_verbatim, r"\\fileserver\share\wt\controller\README.md").as_deref(),
            Some("README.md")
        );
    }
}
