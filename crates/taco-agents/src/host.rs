//! Agents on a node, independent of any editor window (spec 9). [`AgentHost`] owns the agent
//! processes, their worktrees on `agent/<name>`, the approvals inbox and a thread that drives
//! all of them; devices talk to it through [`crate::wire`] requests. When no window is open
//! the host keeps running, and a permission request waits in the inbox until a device of the
//! group answers it.
//!
//! What a device may ask is closed: it names an agent *kind* and a *repository*, and the node
//! maps them to the program and the directory its owner configured. A device never sends a
//! program, an argument or a path.
//!
//! The host is synchronous on purpose. [`AgentHost::handle`] takes a request and answers it, so
//! the iroh service (`apps/taco-node`) and the in-process connector of the tests call the same
//! function. One mutex guards the state; the driving thread holds it for at most one short
//! `pump` per agent at a time.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use taco_identity::{GroupState, Signed};
use taco_policy::{AgentPolicy, ProjectPolicy};

use crate::agent::{Agent, AgentSpec, ResumeMode};
use crate::error::{AgentError, Result};
use crate::inbox::{ApprovalDecision, Inbox, ResolvedBy};
use crate::model::{SessionMode, ToolStatus};
use crate::present::{PRESENT_PROTOCOL_VERSION, PresentHub};
use crate::present_mcp::PresentMcpServer;
use crate::publish;
use crate::review;
use crate::status::{AgentEvent, AgentSnapshot, AgentStatus, derive_session_title};
use crate::wire::{
    ActivityEntry, AgentRequest, AgentResponse, DeleteInfo, Deleted, NodeInfo, PendingView, StartSpec, decode_request,
    encode_response,
};
use crate::worktree::{self, Worktree, WorktreeManager, validate_name};

const HANDSHAKE: Duration = Duration::from_secs(60);
const STOP_GRACE: Duration = Duration::from_secs(3);
const PUMP: Duration = Duration::from_millis(5);
/// How often a `List` reads the changed files of a session whose agent reported something since
/// the last read.
const FILES_EVERY: Duration = Duration::from_secs(1);
/// How often it reads them for a session that is stopped or whose agent has been quiet: a person
/// may still change the worktree by hand. Each read is a `git status` of the whole worktree.
const FILES_IDLE_EVERY: Duration = Duration::from_secs(30);
const ACTIVITY_LINES: usize = 400;
const LINE_CHARS: usize = 2000;
const STORE_FILE: &str = "sessions.json";

pub struct HostConfig {
    /// The node's name, shown next to every agent.
    pub node: String,
    /// The repositories agents may work in: name to the directory of a checkout.
    pub repos: BTreeMap<String, PathBuf>,
    /// The agents a device may start: name to the process. `cwd` of the command is ignored.
    pub kinds: BTreeMap<String, taco_exec::Command>,
    /// Where the worktrees go, one directory per repository.
    pub worktrees: PathBuf,
    /// The current group state, read for every decision.
    pub group: Arc<dyn Fn() -> GroupState + Send + Sync>,
    /// Unix seconds.
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// The GitHub CLI for pull requests; `None` looks for `gh` in `PATH`. A path that does not
    /// exist means the node has no `gh`.
    pub gh: Option<PathBuf>,
    /// How long `git push` and `gh pr create` may run; past it they are killed and the review
    /// lock is released.
    pub publish_timeout: Duration,
    /// Whether the agents of one repository share a Cargo target directory,
    /// `<worktrees>/.cargo-target/<repo>`, through `CARGO_TARGET_DIR` (see [`cargo_target_dir`]).
    pub shared_cargo_target: bool,
    /// `auto_allow_read_only` of `machine.toml`, merged with the project's own setting for every
    /// session (see [`AgentPolicy::with_machine_read_only`]).
    pub auto_allow_read_only: Option<bool>,
    /// A line for the node's log; the node passes its logger, a host without one drops the line.
    pub log: Arc<dyn Fn(&str) + Send + Sync>,
}

impl HostConfig {
    pub fn new(node: &str, worktrees: impl Into<PathBuf>, group: Arc<dyn Fn() -> GroupState + Send + Sync>) -> Self {
        Self {
            node: node.to_owned(),
            repos: BTreeMap::new(),
            kinds: BTreeMap::new(),
            worktrees: worktrees.into(),
            group,
            clock: Arc::new(|| {
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
            }),
            gh: None,
            publish_timeout: publish::DEFAULT_TIMEOUT,
            shared_cargo_target: true,
            auto_allow_read_only: None,
            log: Arc::new(|_| {}),
        }
    }

    /// The project's `[agents]` policy of `repo` with `auto_allow_read_only` decided by this
    /// machine. A project that asks for `true` gets a line in the node's log, because only
    /// `machine.toml` may switch it on.
    fn session_policy(&self, repo_name: &str, repo: &Path) -> AgentPolicy {
        let policy = read_policy(repo);
        if policy.ignores_project_read_only() {
            (self.log)(&format!(
                "agents: auto_allow_read_only = true in .taco/policy.toml of `{repo_name}` is ignored; only machine.toml can switch it on"
            ));
        }
        policy.with_machine_read_only(self.auto_allow_read_only)
    }

    /// The command that starts an agent of `kind` in a worktree of `repo`: the kind's command,
    /// with `CARGO_TARGET_DIR` set to the repository's shared target directory unless the kind
    /// sets it already or sharing is off.
    fn agent_command(&self, kind: &taco_exec::Command, repo: &str) -> taco_exec::Command {
        let mut command = kind.clone();
        if self.shared_cargo_target && !command.env.iter().any(|(k, _)| k == CARGO_TARGET_DIR) {
            let dir = cargo_target_dir(&self.worktrees, repo);
            command.env.push((CARGO_TARGET_DIR.to_owned(), dir.to_string_lossy().into_owned()));
        }
        command
    }

    /// Uses `program` as the GitHub CLI instead of `gh` from `PATH`.
    pub fn gh(mut self, program: impl Into<PathBuf>) -> Self {
        self.gh = Some(program.into());
        self
    }

    pub fn repo(mut self, name: &str, path: impl Into<PathBuf>) -> Self {
        self.repos.insert(name.to_owned(), path.into());
        self
    }

    pub fn kind(mut self, name: &str, command: taco_exec::Command) -> Self {
        self.kinds.insert(name.to_owned(), command);
        self
    }
}

const CARGO_TARGET_DIR: &str = "CARGO_TARGET_DIR";

/// The Cargo target directory that the sessions of `repo` share: `<worktrees>/.cargo-target/<repo>`,
/// absolute so that it does not depend on the worktree the agent starts in. One build of the
/// dependencies serves every session instead of a `target` of many gigabytes in each worktree.
pub fn cargo_target_dir(worktrees: &Path, repo: &str) -> PathBuf {
    let dir = worktrees.join(".cargo-target").join(repo);
    std::path::absolute(&dir).unwrap_or(dir)
}

/// The last lines of what an agent said and did, numbered so a client asks for what is new.
///
/// Committed `entries` are strictly append-only and never mutated in place: streaming
/// `agent_message_chunk` fragments accumulate in `pending_message` until a newline, length
/// limit or any non-message event commits the completed line. That way incremental pollers
/// using `Activity` / `ActivityLog` (`since` -> `next`) never lose chunks that arrive after a
/// mid-stream poll, and separate lines (such as a startup notice followed by a reply) are never
/// merged into one entry.
#[derive(Default)]
struct Activity {
    first: u64,
    entries: VecDeque<ActivityEntry>,
    pending_message: Option<(u64, String)>,
    /// Tool call id -> human title, so `ToolUpdate` completion lines use the title instead of raw ids.
    tool_titles: HashMap<String, String>,
    /// Recent tool call ids whose terminal (`Completed` / `Failed`) line was already logged, oldest first.
    tool_finished: VecDeque<String>,
}

impl Activity {
    fn push_committed(&mut self, at: u64, line: String) {
        self.entries.push_back(ActivityEntry { at, text: line.chars().take(LINE_CHARS).collect() });
        while self.entries.len() > ACTIVITY_LINES {
            self.entries.pop_front();
            self.first += 1;
        }
    }

    fn flush_message(&mut self) {
        if let Some((at, raw)) = self.pending_message.take() {
            let trimmed = raw.trim_end_matches('\r');
            if !trimmed.is_empty() {
                self.push_committed(at, format!("agent: {trimmed}"));
            }
        }
    }

    fn push(&mut self, at: u64, line: String) {
        self.flush_message();
        self.push_committed(at, line);
    }

    fn message(&mut self, at: u64, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut parts = text.split('\n').peekable();
        while let Some(part) = parts.next() {
            let ended_with_newline = parts.peek().is_some();
            if !part.is_empty() {
                let (_, buf) = self.pending_message.get_or_insert_with(|| (at, String::new()));
                let room = LINE_CHARS.saturating_sub(buf.chars().count());
                if room > 0 {
                    buf.extend(part.chars().take(room));
                }
                if buf.chars().count() >= LINE_CHARS && !ended_with_newline {
                    self.flush_message();
                }
            }
            if ended_with_newline {
                self.flush_message();
            }
        }
    }

    fn next(&self) -> u64 {
        self.first + self.entries.len() as u64
    }

    fn since(&self, since: u64) -> (Vec<String>, u64) {
        let skip = since.saturating_sub(self.first) as usize;
        (self.entries.iter().skip(skip).map(|e| e.text.clone()).collect(), self.next())
    }

    fn since_entries(&self, since: u64) -> (Vec<ActivityEntry>, u64) {
        let skip = since.saturating_sub(self.first) as usize;
        (self.entries.iter().skip(skip).cloned().collect(), self.next())
    }

    fn from_entries(mut entries: Vec<ActivityEntry>) -> Self {
        if entries.len() > ACTIVITY_LINES {
            let drain = entries.len() - ACTIVITY_LINES;
            entries.drain(..drain);
        }
        Self {
            first: 0,
            entries: entries.into(),
            pending_message: None,
            tool_titles: HashMap::new(),
            tool_finished: VecDeque::new(),
        }
    }

    fn all_entries(&self) -> Vec<ActivityEntry> {
        let mut out: Vec<ActivityEntry> = self.entries.iter().cloned().collect();
        if let Some((at, raw)) = &self.pending_message {
            let trimmed = raw.trim_end_matches('\r');
            if !trimmed.is_empty() {
                out.push(ActivityEntry {
                    at: *at,
                    text: format!("agent: {trimmed}").chars().take(LINE_CHARS).collect(),
                });
            }
        }
        out
    }
}

/// Persisted session metadata saved in `<worktrees>/sessions.json` so sessions survive node restarts.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedStore {
    #[serde(default)]
    sessions: BTreeMap<String, PersistedSession>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedSession {
    name: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    kind: String,
    repo: String,
    #[serde(default)]
    base: String,
    #[serde(default)]
    created_at: u64,
    #[serde(default)]
    last_status: String,
    #[serde(default)]
    acp_session_id: Option<String>,
    #[serde(default)]
    task: Option<String>,
    #[serde(default)]
    activity: Vec<ActivityEntry>,
    /// The ACP id of the session mode chosen on a device; `default` when absent.
    #[serde(default)]
    mode: Option<String>,
}

fn status_tag(status: &AgentStatus) -> String {
    match status {
        AgentStatus::Starting => "starting".into(),
        AgentStatus::Idle => "idle".into(),
        AgentStatus::Working => "working".into(),
        AgentStatus::WaitingForApproval => "waiting_for_approval".into(),
        AgentStatus::Error(e) => format!("error: {e}"),
        AgentStatus::Stopped => "stopped".into(),
    }
}

fn load_store(worktrees: &Path) -> PersistedStore {
    let path = worktrees.join(STORE_FILE);
    std::fs::read_to_string(&path).ok().and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
}

fn save_store(worktrees: &Path, slots: &BTreeMap<String, Slot>) {
    let mut store = PersistedStore::default();
    for slot in slots.values() {
        store.sessions.insert(slot.name.clone(), slot.to_persisted());
    }
    let Ok(bytes) = serde_json::to_vec_pretty(&store) else { return };
    if std::fs::create_dir_all(worktrees).is_err() {
        return;
    }
    let path = worktrees.join(STORE_FILE);
    let tmp = worktrees.join(format!("{STORE_FILE}.tmp"));
    if std::fs::write(&tmp, bytes).is_err() {
        return;
    }
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::rename(&tmp, &path);
    }
}

struct Slot {
    name: String,
    title: Option<String>,
    kind: String,
    repo: PathBuf,
    repo_name: String,
    base: String,
    worktree: Worktree,
    created_at: u64,
    acp_session_id: Option<String>,
    /// The mode chosen on a device, or the last one the agent switched to; a resume starts in it.
    mode: SessionMode,
    /// Live child process; `None` when stopped or restored across a node restart.
    agent: Option<Agent>,
    status: AgentStatus,
    task: Option<String>,
    changed_files: Vec<String>,
    activity: Activity,
    /// When the changed files were last read from git, and the agent's event version then.
    refreshed: Instant,
    refreshed_version: u64,
    /// Prompts that arrived while a turn was running, oldest first. The driving thread sends
    /// the first one when the turn ends; a stop or a failed agent drops them with a line in
    /// the activity. Kept in memory only: a node restart stops the session anyway.
    queued: VecDeque<String>,
}

impl Slot {
    fn status(&self) -> AgentStatus {
        match &self.agent {
            Some(a) => a.status().clone(),
            None => self.status.clone(),
        }
    }

    fn snapshot(&self, node: &str, present_connected: bool) -> AgentSnapshot {
        let kind = (!self.kind.is_empty()).then(|| self.kind.clone());
        match &self.agent {
            Some(a) => {
                let mut snap = a.snapshot();
                snap.present_connected = present_connected;
                snap.kind = kind;
                snap
            }
            None => AgentSnapshot {
                name: self.name.clone(),
                node: node.to_owned(),
                repo: self.repo_name.clone(),
                branch: self.worktree.branch.clone(),
                status: self.status.clone(),
                task: self.task.clone(),
                changed_files: self.changed_files.clone(),
                tokens: None,
                cost: None,
                pending_approvals: 0,
                version: 0,
                present_connected: false,
                title: self.title.clone(),
                kind,
                mode: None,
                modes: Vec::new(),
            },
        }
    }

    /// The agent's event version, or 0 without a running agent.
    fn version(&self) -> u64 {
        self.agent.as_ref().map_or(0, Agent::version)
    }

    /// Records that the changed files were just read.
    fn mark_refreshed(&mut self) {
        self.refreshed = Instant::now();
        self.refreshed_version = self.version();
    }

    fn refresh_changed_files(&mut self) -> Result<()> {
        match &mut self.agent {
            Some(a) => a.refresh_changed_files(),
            None => {
                self.changed_files = worktree::changed_files(&self.worktree.path)?;
                Ok(())
            }
        }
    }

    fn to_persisted(&self) -> PersistedSession {
        let status = self.status();
        let task = self.agent.as_ref().and_then(|a| a.snapshot().task).or_else(|| self.task.clone());
        PersistedSession {
            name: self.name.clone(),
            title: self.title.clone(),
            kind: self.kind.clone(),
            repo: self.repo_name.clone(),
            base: self.base.clone(),
            created_at: self.created_at,
            last_status: status_tag(&status),
            acp_session_id: self.acp_session_id.clone(),
            task,
            activity: self.activity.all_entries(),
            mode: Some(self.mode.acp_id().to_owned()),
        }
    }
}

/// Rebuilds the host's sessions on start from git worktrees inside `config.worktrees` paired with
/// saved session metadata in `sessions.json`. Restored sessions start as `AgentStatus::Stopped`.
fn restore_slots(config: &HostConfig) -> BTreeMap<String, Slot> {
    let store = load_store(&config.worktrees);
    let mut slots = BTreeMap::new();
    let default_kind = config.kinds.keys().next().cloned().unwrap_or_default();
    for (repo_name, repo_path) in &config.repos {
        let root = config.worktrees.join(repo_name);
        let manager = WorktreeManager::new(repo_path, &root);
        let Ok(worktrees) = manager.list() else { continue };
        let current_base = review::current_branch(repo_path).unwrap_or_else(|_| "HEAD".into());
        for wt in worktrees {
            if validate_name(&wt.name).is_err() || !wt.path.is_dir() || manager.verify_inside_root(&wt.path).is_err() {
                continue;
            }
            if slots.contains_key(&wt.name) {
                continue;
            }
            let saved = store.sessions.get(&wt.name).filter(|s| s.repo == *repo_name);
            let base = saved.map(|s| s.base.clone()).filter(|b| !b.is_empty()).unwrap_or_else(|| current_base.clone());
            let kind = saved.map(|s| s.kind.clone()).filter(|k| !k.is_empty()).unwrap_or_else(|| default_kind.clone());
            let title = saved.and_then(|s| s.title.clone());
            let created_at = saved.map_or(0, |s| s.created_at);
            let acp_session_id = saved.and_then(|s| s.acp_session_id.clone());
            let task = saved.and_then(|s| s.task.clone());
            let mode = saved.and_then(|s| s.mode.as_deref()).and_then(SessionMode::from_acp).unwrap_or_default();
            let activity = Activity::from_entries(saved.map(|s| s.activity.clone()).unwrap_or_default());
            let changed_files = worktree::changed_files(&wt.path).unwrap_or_default();
            slots.insert(
                wt.name.clone(),
                Slot {
                    name: wt.name.clone(),
                    title,
                    kind,
                    repo: repo_path.clone(),
                    repo_name: repo_name.clone(),
                    base,
                    worktree: wt,
                    created_at,
                    acp_session_id,
                    mode,
                    agent: None,
                    status: AgentStatus::Stopped,
                    task,
                    changed_files,
                    activity,
                    refreshed: Instant::now(),
                    refreshed_version: 0,
                    queued: VecDeque::new(),
                },
            );
        }
    }
    slots
}

struct State {
    slots: BTreeMap<String, Slot>,
    inbox: Inbox,
}

struct Shared {
    config: HostConfig,
    state: Mutex<State>,
    /// One git operation on a worktree at a time: `git add -A` of two requests would fight over the index lock.
    review: Mutex<()>,
    /// Per-session presentation queues, tokens, and latest UI snapshots.
    present: Arc<PresentHub>,
    /// Loopback HTTP MCP server for agent presentation tools.
    present_mcp: Option<PresentMcpServer>,
}

pub struct AgentHost {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

fn log_tool_end(activity: &mut Activity, now: u64, id: &str, status: ToolStatus, title: Option<&str>) {
    let verb = match status {
        ToolStatus::Completed => "done",
        ToolStatus::Failed => "failed",
        ToolStatus::Pending | ToolStatus::InProgress => return,
    };
    activity.tool_titles.remove(id);
    if activity.tool_finished.iter().any(|done| done == id) {
        return;
    }
    activity.tool_finished.push_back(id.to_owned());
    while activity.tool_finished.len() > ACTIVITY_LINES {
        activity.tool_finished.pop_front();
    }
    match title {
        Some(title) => activity.push(now, format!("tool {verb}: {title}")),
        None => activity.push(now, format!("tool {verb}")),
    }
}

fn describe(event: &AgentEvent, activity: &mut Activity, now: u64) {
    match event {
        AgentEvent::Message(t) => activity.message(now, t),
        AgentEvent::ToolCall(c) => {
            activity.tool_finished.retain(|done| done != &c.id);
            let trimmed = Some(c.title.trim()).filter(|s| !s.is_empty());
            match trimmed {
                Some(title) => {
                    activity.tool_titles.insert(c.id.clone(), title.to_owned());
                }
                None => {
                    activity.tool_titles.remove(&c.id);
                }
            }
            activity.push(now, format!("tool {}: {}", c.kind.as_str(), c.title));
            log_tool_end(activity, now, &c.id, c.status, trimmed);
        }
        AgentEvent::ToolUpdate(u) => {
            let fresh = u.title.as_deref().map(str::trim).filter(|s| !s.is_empty());
            match u.status {
                Some(status @ (ToolStatus::Completed | ToolStatus::Failed)) => {
                    let saved = activity.tool_titles.remove(&u.id);
                    let title = fresh.or(saved.as_deref());
                    log_tool_end(activity, now, &u.id, status, title);
                }
                Some(ToolStatus::Pending | ToolStatus::InProgress) => {
                    activity.tool_finished.retain(|done| done != &u.id);
                    if let Some(title) = fresh {
                        activity.tool_titles.insert(u.id.clone(), title.to_owned());
                    }
                }
                None => {
                    if let Some(title) = fresh
                        && !activity.tool_finished.iter().any(|done| done == &u.id)
                    {
                        activity.tool_titles.insert(u.id.clone(), title.to_owned());
                    }
                }
            }
        }
        AgentEvent::PermissionRequested(id) => activity.push(now, format!("waiting for approval {id}")),
        AgentEvent::PermissionAnswered { by, .. } => activity.push(
            now,
            match by {
                ResolvedBy::Policy(_) => "approval answered by the project's policy".to_owned(),
                ResolvedBy::Device(id) => format!("approval answered by device {}", id.short()),
                ResolvedBy::Cancelled => "approval cancelled".to_owned(),
                ResolvedBy::SessionMode => "edit allowed by the session mode Accept edits".to_owned(),
                ResolvedBy::ReadOnly => "read-only command allowed by agents.auto_allow_read_only".to_owned(),
            },
        ),
        AgentEvent::Plan(entries) => {
            for e in entries {
                activity.push(now, format!("plan [{}]: {}", e.status, e.content));
            }
        }
        AgentEvent::TurnEnded(stop) => activity.push(now, format!("turn ended: {stop:?}")),
        AgentEvent::AgentTurnStarted => activity.push(now, "the agent started a turn on its own".to_owned()),
        AgentEvent::ModeChanged(Some(mode)) => activity.push(now, format!("mode: {}", mode.label())),
        AgentEvent::Status(AgentStatus::Idle) => activity.flush_message(),
        AgentEvent::Status(AgentStatus::Error(e)) => activity.push(now, format!("error: {e}")),
        AgentEvent::Status(AgentStatus::Stopped) => activity.push(now, "stopped".to_owned()),
        _ => {}
    }
}

impl AgentHost {
    /// Creates the host, restores any owned sessions from disk, and starts the driving thread.
    pub fn start(config: HostConfig) -> Arc<AgentHost> {
        let present = Arc::new(PresentHub::new());
        let present_mcp = PresentMcpServer::start(present.clone()).ok();
        let restored = restore_slots(&config);
        let shared = Arc::new(Shared {
            config,
            state: Mutex::new(State { slots: restored, inbox: Inbox::new() }),
            review: Mutex::new(()),
            present,
            present_mcp,
        });
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (shared, stop) = (shared.clone(), stop.clone());
            std::thread::Builder::new()
                .name("taco-agents".into())
                .spawn(move || drive(&shared, &stop))
                .expect("a thread for the agents")
        };
        Arc::new(AgentHost { shared, stop, thread: Mutex::new(Some(thread)) })
    }

    pub fn node(&self) -> &str {
        &self.shared.config.node
    }

    /// Loopback presentation MCP URL of a running agent on this node (local diagnostics/tests).
    pub fn present_mcp_url(&self, agent: &str) -> Option<String> {
        let server = self.shared.present_mcp.as_ref()?;
        let token = self.shared.present.token_of(agent)?;
        Some(server.url(&token))
    }

    /// Ends every agent's session, for a node that is shutting down. The worktrees, branches and
    /// session state stay: the work of an agent is never thrown away by a restart.
    pub fn shutdown(&self) {
        let now = (self.shared.config.clock)();
        let mut state = lock(&self.shared.state);
        let State { slots, inbox } = &mut *state;
        for slot in slots.values_mut() {
            slot.activity.flush_message();
            drop_queued(slot, now);
            if let Some(mut agent) = slot.agent.take() {
                let _ = agent.stop(inbox, now, Duration::from_millis(500));
                let _ = agent.refresh_changed_files();
                slot.changed_files = agent.snapshot().changed_files;
                slot.status = AgentStatus::Stopped;
            }
        }
        save_store(&self.shared.config.worktrees, slots);
    }

    /// Answers one request. Never panics on a bad one; the answer is `Error` with the reason.
    pub fn handle(&self, request: AgentRequest) -> AgentResponse {
        match self.run(request) {
            Ok(answer) => answer,
            Err(e) => AgentResponse::Error(plain(&e)),
        }
    }

    /// The same for the bytes of the service: a request that does not decode is answered too.
    pub fn handle_bytes(&self, bytes: &[u8]) -> Vec<u8> {
        let answer = match decode_request(bytes) {
            Ok(request) => self.handle(request),
            Err(e) => AgentResponse::Error(plain(&e)),
        };
        encode_response(&answer).unwrap_or_default()
    }

    fn run(&self, request: AgentRequest) -> Result<AgentResponse> {
        let config = &self.shared.config;
        let now = (config.clock)();
        match request {
            AgentRequest::Info => Ok(AgentResponse::Info(NodeInfo {
                node: config.node.clone(),
                repos: config.repos.keys().cloned().collect(),
                kinds: config.kinds.keys().cloned().collect(),
            })),
            AgentRequest::List => {
                let mut state = lock(&self.shared.state);
                // An agent that has ended and whose worktree was removed is not listed any more.
                let before = state.slots.len();
                state.slots.retain(|_, s| {
                    let ended = matches!(s.status(), AgentStatus::Stopped | AgentStatus::Error(_));
                    !(ended && !s.worktree.path.exists())
                });
                if state.slots.len() != before {
                    save_store(&config.worktrees, &state.slots);
                }
                let mut out = Vec::new();
                for slot in state.slots.values_mut() {
                    if files_due(slot.refreshed.elapsed(), slot.version() != slot.refreshed_version) {
                        let _ = slot.refresh_changed_files();
                        slot.mark_refreshed();
                    }
                    let present_connected = self.shared.present.is_mcp_connected(&slot.name);
                    out.push(slot.snapshot(&config.node, present_connected));
                }
                Ok(AgentResponse::Agents(out))
            }
            AgentRequest::Activity { agent, since } => {
                let state = lock(&self.shared.state);
                let slot = state.slots.get(&agent).ok_or_else(|| unknown(&agent))?;
                let (lines, next) = slot.activity.since(since);
                Ok(AgentResponse::Activity { lines, next })
            }
            AgentRequest::ActivityLog { agent, since } => {
                let state = lock(&self.shared.state);
                let slot = state.slots.get(&agent).ok_or_else(|| unknown(&agent))?;
                let (entries, next) = slot.activity.since_entries(since);
                Ok(AgentResponse::ActivityLog { entries, next })
            }
            AgentRequest::Approvals => {
                let state = lock(&self.shared.state);
                Ok(AgentResponse::Approvals(state.inbox.pending().into_iter().map(PendingView::of).collect()))
            }
            AgentRequest::Start(spec) => self.start_agent(spec).map(|()| AgentResponse::Done),
            AgentRequest::Stop { agent } => {
                let mut state = lock(&self.shared.state);
                let State { slots, inbox } = &mut *state;
                let slot = slots.get_mut(&agent).ok_or_else(|| unknown(&agent))?;
                if let Some(mut live) = slot.agent.take() {
                    live.stop(inbox, now, STOP_GRACE)?;
                    let _ = live.refresh_changed_files();
                    slot.changed_files = live.snapshot().changed_files;
                }
                slot.activity.flush_message();
                drop_queued(slot, now);
                slot.status = AgentStatus::Stopped;
                let _ = slot.refresh_changed_files();
                self.shared.present.unregister(&agent);
                save_store(&config.worktrees, slots);
                Ok(AgentResponse::Done)
            }
            AgentRequest::Prompt { agent, text } => {
                let mut state = lock(&self.shared.state);
                let slot = state.slots.get_mut(&agent).ok_or_else(|| unknown(&agent))?;
                let live = slot
                    .agent
                    .as_mut()
                    .ok_or_else(|| AgentError::Protocol(format!("{agent} is stopped; resume it first")))?;
                // A prompt during a turn waits for the turn to end; one that arrives while
                // others wait goes behind them, so the agent reads them in the order written.
                let result = if slot.queued.is_empty() { live.prompt(&text) } else { Err(AgentError::Busy) };
                match result {
                    Ok(()) => {
                        slot.task = live.snapshot().task;
                        slot.status = live.status().clone();
                        slot.activity.push(now, format!("you: {}", first_line(&text)));
                    }
                    Err(AgentError::Busy) => {
                        slot.activity.push(now, format!("queued: {}", first_line(&text)));
                        slot.queued.push_back(text);
                    }
                    Err(e) => return Err(e),
                }
                save_store(&config.worktrees, &state.slots);
                Ok(AgentResponse::Done)
            }
            AgentRequest::SetMode { agent, mode } => {
                let mut state = lock(&self.shared.state);
                let slot = state.slots.get_mut(&agent).ok_or_else(|| unknown(&agent))?;
                let live = slot
                    .agent
                    .as_mut()
                    .ok_or_else(|| AgentError::Protocol(format!("{agent} is stopped; resume it first")))?;
                if live.mode() != Some(mode) {
                    live.set_mode(mode)?;
                    slot.activity.push(now, format!("mode: {}", mode.label()));
                }
                slot.mode = mode;
                save_store(&config.worktrees, &state.slots);
                Ok(AgentResponse::Done)
            }
            AgentRequest::Cancel { agent } => {
                let mut state = lock(&self.shared.state);
                let State { slots, inbox } = &mut *state;
                let slot = slots.get_mut(&agent).ok_or_else(|| unknown(&agent))?;
                if let Some(live) = slot.agent.as_mut() {
                    live.cancel(inbox, now)?;
                }
                self.shared.present.cancel_pending(&agent);
                Ok(AgentResponse::Done)
            }
            AgentRequest::Decide { signed } => {
                let signed = Signed::<ApprovalDecision>::from_bytes(&signed)
                    .map_err(|e| AgentError::Protocol(format!("the decision does not decode: {e}")))?;
                let group = (config.group)();
                let mut state = lock(&self.shared.state);
                let id = state.inbox.approve(&group, &signed, now).map_err(|e| AgentError::Protocol(e.to_string()))?;
                Ok(AgentResponse::Decided(id.0))
            }
            AgentRequest::Review { agent } => {
                let _one = self.shared.review.lock().unwrap_or_else(|e| e.into_inner());
                let (repo, worktree, branch) = self.paths_of(&agent)?;
                Ok(AgentResponse::Review(review::summary(&repo, &worktree, &branch)?))
            }
            AgentRequest::ReviewFile { agent, path } => {
                let _one = self.shared.review.lock().unwrap_or_else(|e| e.into_inner());
                let (repo, worktree, branch) = self.paths_of(&agent)?;
                Ok(AgentResponse::File(review::sides(&repo, &worktree, &branch, &path)?))
            }
            AgentRequest::Accept { agent, message } => {
                {
                    let state = lock(&self.shared.state);
                    let slot = state.slots.get(&agent).ok_or_else(|| unknown(&agent))?;
                    if matches!(slot.status(), AgentStatus::Working | AgentStatus::WaitingForApproval) {
                        return Err(AgentError::Protocol(format!(
                            "{agent} is still working; cancel its turn or wait before accepting"
                        )));
                    }
                }
                let (repo, worktree, branch) = self.paths_of(&agent)?;
                let _one = self.shared.review.lock().unwrap_or_else(|e| e.into_inner());
                let message = if message.trim().is_empty() { format!("Work of agent {agent}") } else { message };
                let done = review::accept(&repo, &worktree, &branch, &message)?;
                let mut state = lock(&self.shared.state);
                if let Some(slot) = state.slots.get_mut(&agent) {
                    let _ = slot.refresh_changed_files();
                    slot.activity.push(now, format!("accepted into {} as {}", done.into, done.commit));
                    save_store(&config.worktrees, &state.slots);
                }
                Ok(AgentResponse::Accepted(done))
            }
            AgentRequest::PresentSync { version, agent, since, ui } => {
                if version != PRESENT_PROTOCOL_VERSION {
                    return Ok(AgentResponse::PresentSync {
                        version: PRESENT_PROTOCOL_VERSION,
                        commands: Vec::new(),
                        next: since,
                    });
                }
                let (commands, next) =
                    self.shared.present.sync(&agent, since, ui.map(|b| *b)).map_err(AgentError::Protocol)?;
                Ok(AgentResponse::PresentSync { version: PRESENT_PROTOCOL_VERSION, commands, next })
            }
            AgentRequest::DeleteInfo { agent } => self.delete_info(&agent).map(AgentResponse::DeleteInfo),
            AgentRequest::Delete { agent, delete_branch } => {
                self.delete_agent(&agent, delete_branch, now).map(AgentResponse::Deleted)
            }
            AgentRequest::Resume { agent, kind } => self
                .resume_agent(&agent, kind, now)
                .map(|loaded| AgentResponse::Resumed { loaded_conversation: loaded }),
            AgentRequest::PublishInfo { agent, remote } => {
                let s = self.publish_session(&agent, false)?;
                let _one = self.shared.review.lock().unwrap_or_else(|e| e.into_inner());
                let info = publish::info(&s.borrow(), remote.as_deref(), config.gh.as_deref())?;
                Ok(AgentResponse::PublishInfo(info))
            }
            AgentRequest::Push { agent, remote } => {
                let s = self.publish_session(&agent, true)?;
                let _one = self.shared.review.lock().unwrap_or_else(|e| e.into_inner());
                let pushed =
                    publish::push(&s.borrow(), &remote, &format!("Work of agent {agent}"), config.publish_timeout)?;
                let mut state = lock(&self.shared.state);
                if let Some(slot) = state.slots.get_mut(&agent) {
                    let _ = slot.refresh_changed_files();
                    slot.activity
                        .push(now, format!("pushed {} to {} at {}", pushed.branch, pushed.remote, pushed.commit));
                    save_store(&config.worktrees, &state.slots);
                }
                Ok(AgentResponse::Pushed(pushed))
            }
            AgentRequest::OpenPullRequest { agent, remote } => {
                let s = self.publish_session(&agent, true)?;
                let _one = self.shared.review.lock().unwrap_or_else(|e| e.into_inner());
                let pr =
                    publish::open_pull_request(&s.borrow(), &remote, config.gh.as_deref(), config.publish_timeout)?;
                let mut state = lock(&self.shared.state);
                if let Some(slot) = state.slots.get_mut(&agent) {
                    slot.activity.push(now, format!("opened pull request {} into {}", pr.url, pr.base));
                    save_store(&config.worktrees, &state.slots);
                }
                Ok(AgentResponse::PullRequest(pr))
            }
        }
    }

    fn delete_info(&self, agent: &str) -> Result<DeleteInfo> {
        let (repo, repo_name, branch, base, running) = {
            let state = lock(&self.shared.state);
            let slot = state.slots.get(agent).ok_or_else(|| unknown(agent))?;
            let running =
                matches!(slot.status(), AgentStatus::Starting | AgentStatus::Working | AgentStatus::WaitingForApproval);
            (slot.repo.clone(), slot.repo_name.clone(), slot.worktree.branch.clone(), slot.base.clone(), running)
        };
        let _one = self.shared.review.lock().unwrap_or_else(|e| e.into_inner());
        let base_ref = review::current_branch(&repo).unwrap_or(base);
        let manager = WorktreeManager::new(&repo, self.shared.config.worktrees.join(&repo_name));
        let unmerged_commits = manager.unmerged_commits(agent, &base_ref)?;
        Ok(DeleteInfo { agent: agent.to_owned(), branch, base: base_ref, unmerged_commits, running })
    }

    fn delete_agent(&self, agent: &str, delete_branch: bool, now: u64) -> Result<Deleted> {
        validate_name(agent)?;
        let (repo, repo_name, worktree_path, branch, base) = {
            let state = lock(&self.shared.state);
            let slot = state.slots.get(agent).ok_or_else(|| unknown(agent))?;
            (
                slot.repo.clone(),
                slot.repo_name.clone(),
                slot.worktree.path.clone(),
                slot.worktree.branch.clone(),
                slot.base.clone(),
            )
        };
        let manager = WorktreeManager::new(&repo, self.shared.config.worktrees.join(&repo_name));
        // Validate worktree confinement before stopping the agent or touching disk.
        manager.verify_inside_root(&worktree_path)?;
        {
            let mut state = lock(&self.shared.state);
            let State { slots, inbox } = &mut *state;
            if let Some(slot) = slots.get_mut(agent)
                && let Some(mut live) = slot.agent.take()
            {
                let _ = live.stop(inbox, now, STOP_GRACE);
                slot.status = AgentStatus::Stopped;
            }
            if let Some(slot) = slots.get_mut(agent) {
                drop_queued(slot, now);
            }
            inbox.cancel_agent(agent, now);
            self.shared.present.unregister(agent);
        }
        let _one = self.shared.review.lock().unwrap_or_else(|e| e.into_inner());
        let base_ref = review::current_branch(&repo).unwrap_or(base);
        let unmerged = manager.unmerged_commits(agent, &base_ref)?;
        let should_delete_branch = delete_branch || unmerged == 0;
        let branch_deleted = manager.safe_remove(agent, &worktree_path, should_delete_branch)?;
        {
            let mut state = lock(&self.shared.state);
            state.slots.remove(agent);
            state.inbox.cancel_agent(agent, now);
            save_store(&self.shared.config.worktrees, &state.slots);
        }
        Ok(Deleted { agent: agent.to_owned(), branch, branch_deleted })
    }

    /// The paths and names of a session for [`publish`]. With `idle`, refuses while the agent is
    /// in a turn, as Accept does, so a push never catches a half-written file.
    fn publish_session(&self, agent: &str, idle: bool) -> Result<PublishSession> {
        let state = lock(&self.shared.state);
        let slot = state.slots.get(agent).ok_or_else(|| unknown(agent))?;
        if idle && matches!(slot.status(), AgentStatus::Working | AgentStatus::WaitingForApproval) {
            return Err(AgentError::Protocol(format!(
                "{agent} is still working; cancel its turn or wait before publishing"
            )));
        }
        Ok(PublishSession {
            agent: agent.to_owned(),
            title: slot
                .title
                .clone()
                .or_else(|| slot.task.as_deref().and_then(derive_session_title))
                .unwrap_or_default(),
            repo: slot.repo.clone(),
            worktree: slot.worktree.path.clone(),
            branch: slot.worktree.branch.clone(),
            started_from: slot.base.clone(),
        })
    }

    fn paths_of(&self, agent: &str) -> Result<(PathBuf, PathBuf, String)> {
        let state = lock(&self.shared.state);
        let slot = state.slots.get(agent).ok_or_else(|| unknown(agent))?;
        Ok((slot.repo.clone(), slot.worktree.path.clone(), slot.worktree.branch.clone()))
    }

    fn resume_agent(&self, name: &str, kind_override: Option<String>, now: u64) -> Result<bool> {
        let config = &self.shared.config;
        validate_name(name)?;
        let (repo, repo_name, base, worktree, title, saved_kind, prev_session, has_transcript, mode) = {
            let state = lock(&self.shared.state);
            let slot = state.slots.get(name).ok_or_else(|| unknown(name))?;
            if !matches!(slot.status(), AgentStatus::Stopped | AgentStatus::Error(_)) {
                return Err(AgentError::Protocol(format!("an agent named `{name}` is already running")));
            }
            (
                slot.repo.clone(),
                slot.repo_name.clone(),
                slot.base.clone(),
                slot.worktree.clone(),
                slot.title.clone(),
                slot.kind.clone(),
                slot.acp_session_id.clone(),
                !slot.activity.entries.is_empty(),
                slot.mode,
            )
        };
        let kind = kind_override
            .filter(|k| !k.is_empty())
            .or_else(|| (!saved_kind.is_empty()).then_some(saved_kind))
            .or_else(|| config.kinds.keys().next().cloned())
            .ok_or_else(|| AgentError::Protocol("this node has no agent kind configured".into()))?;
        let command = config.agent_command(
            config
                .kinds
                .get(&kind)
                .ok_or_else(|| AgentError::Protocol(format!("this node does not run an agent named `{kind}`")))?,
            &repo_name,
        );
        let manager = WorktreeManager::new(&repo, config.worktrees.join(&repo_name));
        let worktree = if worktree.path.is_dir() { worktree } else { manager.create(name, &base)? };
        let policy = config.session_policy(&repo_name, &repo);
        let agent_spec =
            AgentSpec { name: name.to_owned(), command, node: config.node.clone(), repo: repo_name, title };
        let token = self.shared.present.register(name, repo.clone(), worktree.path.clone(), worktree.branch.clone());
        let mcp_url = self.shared.present_mcp.as_ref().map(|s| s.url(&token));
        let (agent, mode) = match Agent::resume_with_mcp(
            agent_spec,
            worktree,
            policy,
            HANDSHAKE,
            mcp_url.as_deref(),
            prev_session.as_deref(),
            has_transcript,
            mode,
        ) {
            Ok(ok) => ok,
            Err(e) => {
                self.shared.present.unregister(name);
                return Err(e);
            }
        };
        let loaded = mode == ResumeMode::Loaded;
        let new_session_id = agent.session_id().to_owned();
        let mut state = lock(&self.shared.state);
        let slot = state.slots.get_mut(name).ok_or_else(|| unknown(name))?;
        if !matches!(slot.status(), AgentStatus::Stopped | AgentStatus::Error(_)) {
            self.shared.present.unregister(name);
            return Err(AgentError::Protocol(format!("an agent named `{name}` is already running")));
        }
        slot.kind = kind;
        slot.acp_session_id = Some(new_session_id);
        slot.mode = agent.mode().unwrap_or_default();
        slot.status = agent.status().clone();
        slot.worktree = agent.worktree().clone();
        slot.agent = Some(agent);
        let _ = slot.refresh_changed_files();
        slot.mark_refreshed();
        let notice = match mode {
            ResumeMode::Loaded => format!("resumed session on {}", slot.worktree.branch),
            ResumeMode::UnsupportedNewConversation => format!(
                "resumed on {} with a new conversation (this agent does not support loading a previous conversation)",
                slot.worktree.branch
            ),
            ResumeMode::FreshConversation => {
                format!("resumed on {} with a new conversation", slot.worktree.branch)
            }
        };
        slot.activity.push(now, notice);
        save_store(&config.worktrees, &state.slots);
        Ok(loaded)
    }

    fn start_agent(&self, spec: StartSpec) -> Result<()> {
        let config = &self.shared.config;
        validate_name(&spec.name)?;
        let command = config.agent_command(
            config.kinds.get(&spec.kind).ok_or_else(|| {
                AgentError::Protocol(format!("this node does not run an agent named `{}`", spec.kind))
            })?,
            &spec.repo,
        );
        let repo = config
            .repos
            .get(&spec.repo)
            .ok_or_else(|| AgentError::Protocol(format!("this node has no repository named `{}`", spec.repo)))?
            .clone();
        if spec.base.starts_with('-') {
            return Err(AgentError::Protocol(format!("`{}` is not a branch or commit", spec.base)));
        }
        {
            let mut state = lock(&self.shared.state);
            if let Some(slot) = state.slots.get(&spec.name) {
                if !matches!(slot.status(), AgentStatus::Stopped | AgentStatus::Error(_)) {
                    return Err(AgentError::Protocol(format!("an agent named `{}` is already running", spec.name)));
                }
                state.slots.remove(&spec.name);
            }
        }
        let base = if spec.base.is_empty() { review::current_branch(&repo)? } else { spec.base.clone() };
        let manager = WorktreeManager::new(&repo, config.worktrees.join(&spec.repo));
        let worktree = manager.create(&spec.name, &base)?;
        let policy = config.session_policy(&spec.repo, &repo);
        let title = spec.title.as_deref().and_then(derive_session_title).or_else(|| derive_session_title(&spec.task));
        let agent_spec = AgentSpec {
            name: spec.name.clone(),
            command,
            node: config.node.clone(),
            repo: spec.repo.clone(),
            title: title.clone(),
        };
        let token =
            self.shared.present.register(&spec.name, repo.clone(), worktree.path.clone(), worktree.branch.clone());
        let mcp_url = self.shared.present_mcp.as_ref().map(|s| s.url(&token));
        // The handshake can take seconds with a real adapter: not under the lock.
        let mut agent = match Agent::start_with_mcp(agent_spec, worktree.clone(), policy, HANDSHAKE, mcp_url.as_deref())
        {
            Ok(agent) => agent,
            Err(e) => {
                self.shared.present.unregister(&spec.name);
                return Err(e);
            }
        };
        let now = (config.clock)();
        let mut activity = Activity::default();
        activity.push(now, format!("started on {} in {}", agent.worktree().branch, spec.repo));
        if !spec.task.trim().is_empty() {
            agent.prompt(&spec.task)?;
            activity.push(now, format!("you: {}", spec.task.lines().next().unwrap_or("")));
        }
        let session_id = agent.session_id().to_owned();
        let status = agent.status().clone();
        let task = agent.snapshot().task;
        let mut state = lock(&self.shared.state);
        if state.slots.contains_key(&spec.name) {
            return Err(AgentError::Protocol(format!("an agent named `{}` is already running", spec.name)));
        }
        state.slots.insert(
            spec.name.clone(),
            Slot {
                name: spec.name,
                title,
                kind: spec.kind,
                repo,
                repo_name: spec.repo,
                base,
                worktree,
                created_at: now,
                acp_session_id: Some(session_id),
                mode: agent.mode().unwrap_or_default(),
                agent: Some(agent),
                status,
                task,
                changed_files: Vec::new(),
                activity,
                refreshed: Instant::now(),
                refreshed_version: 0,
                queued: VecDeque::new(),
            },
        );
        save_store(&config.worktrees, &state.slots);
        Ok(())
    }
}

impl Drop for AgentHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
        let state = lock(&self.shared.state);
        if !state.slots.is_empty() {
            save_store(&self.shared.config.worktrees, &state.slots);
        }
        // The slots go with the shared state; every agent kills its process when dropped.
    }
}

/// The first line of a prompt, for the activity log.
fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("")
}

/// Forgets the prompts that waited for a turn that will not end normally, and says so.
fn drop_queued(slot: &mut Slot, now: u64) {
    match slot.queued.len() {
        0 => {}
        1 => slot.activity.push(now, "queued message dropped: the session ended".to_owned()),
        n => slot.activity.push(now, format!("{n} queued messages dropped: the session ended")),
    }
    slot.queued.clear();
}

/// Sends the oldest waiting prompt once the agent's turn has ended. `true` when one was sent.
fn send_queued(slot: &mut Slot, now: u64) -> bool {
    let Some(status) = slot.agent.as_ref().map(|a| a.status().clone()) else { return false };
    match status {
        AgentStatus::Idle => {}
        AgentStatus::Stopped | AgentStatus::Error(_) => {
            drop_queued(slot, now);
            return true;
        }
        _ => return false,
    }
    let Some(text) = slot.queued.pop_front() else { return false };
    let Some(live) = slot.agent.as_mut() else { return false };
    match live.prompt(&text) {
        Ok(()) => {
            slot.task = live.snapshot().task;
            slot.status = live.status().clone();
            slot.activity.push(now, format!("you: {}", first_line(&text)));
            true
        }
        Err(AgentError::Busy) => {
            slot.queued.push_front(text);
            false
        }
        Err(e) => {
            slot.activity.push(now, format!("error: the queued message was not sent: {e}"));
            drop_queued(slot, now);
            true
        }
    }
}

/// An owned [`publish::Session`], taken out of the state lock.
struct PublishSession {
    agent: String,
    title: String,
    repo: PathBuf,
    worktree: PathBuf,
    branch: String,
    started_from: String,
}

impl PublishSession {
    fn borrow(&self) -> publish::Session<'_> {
        publish::Session {
            agent: &self.agent,
            title: &self.title,
            repo: &self.repo,
            worktree: &self.worktree,
            branch: &self.branch,
            started_from: &self.started_from,
        }
    }
}

fn unknown(agent: &str) -> AgentError {
    AgentError::Protocol(format!("no agent named `{agent}` on this node"))
}

/// The text for a person: the protocol errors already are; others get their own message.
fn plain(e: &AgentError) -> String {
    match e {
        AgentError::Protocol(m) => m.clone(),
        other => other.to_string(),
    }
}

/// The `[agents]` rules of the repository's `.taco/policy.toml`; without a readable file the
/// automatic policy asks about everything.
fn read_policy(repo: &std::path::Path) -> AgentPolicy {
    std::fs::read_to_string(repo.join(".taco").join("policy.toml"))
        .ok()
        .and_then(|text| ProjectPolicy::from_toml(&text).ok())
        .map(|p| p.agents)
        .unwrap_or_default()
}

/// Whether a `List` reads the changed files of a session again: after [`FILES_EVERY`] when its agent
/// reported something since the last read, after [`FILES_IDLE_EVERY`] otherwise.
fn files_due(elapsed: Duration, agent_reported: bool) -> bool {
    elapsed >= if agent_reported { FILES_EVERY } else { FILES_IDLE_EVERY }
}

/// The thread of the host: pumps every agent in turn and sleeps when nothing happened.
fn drive(shared: &Shared, stop: &AtomicBool) {
    let mut last_busy = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let mut busy = false;
        let mut live_agents = 0;
        {
            let now = (shared.config.clock)();
            let mut state = lock(&shared.state);
            let mut dirty = false;
            let State { slots, inbox } = &mut *state;
            for slot in slots.values_mut() {
                let Some(live) = slot.agent.as_mut() else { continue };
                live_agents += 1;
                // Drain already-buffered protocol messages in one tick (bounded so one chatty
                // adapter never starves other slots), even when intermediate notifications such as
                // `available_commands_update` or auth status produce zero `AgentEvent`s.
                for step in 0..64 {
                    let wait = if step == 0 { PUMP } else { Duration::ZERO };
                    match live.pump_step(inbox, now, wait) {
                        Ok(pumped) => {
                            if pumped.received {
                                busy = true;
                            }
                            if pumped.flush_before {
                                slot.activity.flush_message();
                            }
                            for event in &pumped.events {
                                busy = true;
                                describe(event, &mut slot.activity, now);
                                match event {
                                    AgentEvent::TurnEnded(_) => {
                                        let _ = live.refresh_changed_files();
                                        slot.changed_files = live.snapshot().changed_files;
                                        slot.refreshed = Instant::now();
                                        slot.refreshed_version = live.version();
                                        dirty = true;
                                    }
                                    AgentEvent::ModeChanged(Some(mode)) => {
                                        slot.mode = *mode;
                                        dirty = true;
                                    }
                                    AgentEvent::Status(status) => {
                                        slot.status = status.clone();
                                        if matches!(status, AgentStatus::Stopped | AgentStatus::Error(_)) {
                                            dirty = true;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            if pumped.flush_after {
                                slot.activity.flush_message();
                                dirty = true;
                            }
                            if !pumped.received {
                                break;
                            }
                        }
                        Err(e) => {
                            let line = format!("error: {e}");
                            if slot.activity.entries.back().map(|e| e.text.as_str()) != Some(line.as_str()) {
                                slot.activity.push(now, line);
                                dirty = true;
                            }
                            break;
                        }
                    }
                }
                if !slot.queued.is_empty() && send_queued(slot, now) {
                    busy = true;
                    dirty = true;
                }
            }
            if dirty {
                save_store(&shared.config.worktrees, slots);
            }
        }
        if busy {
            last_busy = Instant::now();
        } else {
            std::thread::sleep(idle_pause(live_agents, last_busy.elapsed()));
        }
    }
}

/// How long the driving thread sleeps after a round in which nothing happened: 10 ms while an
/// agent was active in the last two seconds, 50 ms once all agents are quiet, 200 ms when no agent
/// runs. A message from a quiet agent waits at most that long; one that runs keeps it at 10 ms.
fn idle_pause(live_agents: usize, since_busy: Duration) -> Duration {
    if live_agents == 0 {
        Duration::from_millis(200)
    } else if since_busy < Duration::from_secs(2) {
        Duration::from_millis(10)
    } else {
        Duration::from_millis(50)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_or_stopped_session_reads_its_changed_files_every_thirty_seconds() {
        let s = Duration::from_secs;
        // An agent that reported something: once a second, as before.
        assert!(!files_due(Duration::from_millis(900), true));
        assert!(files_due(s(1), true));
        // Nothing reported (an idle agent, or a stopped session): no `git status` for 30 s.
        assert!(!files_due(s(1), false));
        assert!(!files_due(s(29), false));
        assert!(files_due(s(30), false));
    }

    #[test]
    fn the_driving_thread_sleeps_longer_when_the_agents_are_quiet_or_gone() {
        let ms = Duration::from_millis;
        assert_eq!(idle_pause(0, ms(0)), ms(200));
        assert_eq!(idle_pause(1, ms(500)), ms(10));
        assert_eq!(idle_pause(3, ms(2500)), ms(50));
    }

    #[test]
    fn agents_of_a_repository_share_one_cargo_target_unless_the_kind_or_the_machine_says_otherwise() {
        let state =
            GroupState::create(&taco_identity::RecoveryKey::generate(), &taco_identity::DeviceKey::generate(), "n", 1)
                .unwrap();
        let mut config = HostConfig::new("n", "/srv/agents", Arc::new(move || state.clone()));
        let plain = taco_exec::Command::new("agent", &[]);
        let target = |c: &taco_exec::Command| c.env.iter().find(|(k, _)| k == CARGO_TARGET_DIR).map(|(_, v)| v.clone());
        let shared = cargo_target_dir(Path::new("/srv/agents"), "demo");
        assert!(shared.ends_with(Path::new(".cargo-target").join("demo")), "{shared:?}");
        assert!(shared.is_absolute());
        assert_eq!(target(&config.agent_command(&plain, "demo")), Some(shared.to_string_lossy().into_owned()));
        assert_ne!(target(&config.agent_command(&plain, "demo")), target(&config.agent_command(&plain, "tools")));

        let mut own = plain.clone();
        own.env.push((CARGO_TARGET_DIR.into(), "/fast/target".into()));
        assert_eq!(target(&config.agent_command(&own, "demo")).as_deref(), Some("/fast/target"));
        assert_eq!(config.agent_command(&own, "demo").env.len(), 1);

        config.shared_cargo_target = false;
        assert_eq!(target(&config.agent_command(&plain, "demo")), None);
    }

    #[test]
    fn only_the_machine_switches_on_read_only_commands_and_a_project_that_asks_is_logged() {
        let repo = std::env::temp_dir().join(format!("taco-read-only-policy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(repo.join(".taco")).unwrap();
        let state =
            GroupState::create(&taco_identity::RecoveryKey::generate(), &taco_identity::DeviceKey::generate(), "n", 1)
                .unwrap();
        let mut config = HostConfig::new("n", "/srv/agents", Arc::new(move || state.clone()));
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        config.log = {
            let lines = lines.clone();
            Arc::new(move |line| lines.lock().unwrap().push(line.to_owned()))
        };
        let write = |text: &str| std::fs::write(repo.join(".taco/policy.toml"), text).unwrap();

        // The project says true, the machine says nothing: off, and the node's log says why.
        write("[agents]\nauto_allow_read_only = true\n");
        assert!(!config.session_policy("demo", &repo).allows_read_only_commands());
        assert_eq!(
            *lines.lock().unwrap(),
            [
                "agents: auto_allow_read_only = true in .taco/policy.toml of `demo` is ignored; only machine.toml can switch it on"
            ]
        );
        // The machine says true: on.
        config.auto_allow_read_only = Some(true);
        assert!(config.session_policy("demo", &repo).allows_read_only_commands());
        // The project can still switch it off, and that is not logged.
        lines.lock().unwrap().clear();
        write("[agents]\nauto_allow_read_only = false\n");
        assert!(!config.session_policy("demo", &repo).allows_read_only_commands());
        write("");
        assert!(config.session_policy("demo", &repo).allows_read_only_commands());
        assert!(lines.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn incremental_activity_polling_never_loses_streamed_message_chunks() {
        let mut activity = Activity::default();
        let mut cursor = 0u64;
        let mut seen = Vec::new();
        let mut poll = |a: &Activity| {
            let (entries, next) = a.since_entries(cursor);
            cursor = next;
            seen.extend(entries.into_iter().map(|e| e.text));
        };

        activity.push(10, "you: co napisałeś?".into());
        poll(&activity);

        // Stream a leading notice line and then a multi-chunk Polish reply, polling between chunks.
        activity.message(11, "");
        poll(&activity);
        activity.message(11, "Session s-1 starts without MCP server taco-present: disableSideloadFlags.\n\n");
        poll(&activity);
        activity.message(12, "Napisałem ");
        poll(&activity);
        activity.message(12, "słowo ");
        poll(&activity);
        activity.message(12, "„banan”.");
        poll(&activity);
        activity.push(13, "turn ended: EndTurn".into());
        poll(&activity);

        assert_eq!(
            seen,
            vec![
                "you: co napisałeś?",
                "agent: Session s-1 starts without MCP server taco-present: disableSideloadFlags.",
                "agent: Napisałem słowo „banan”.",
                "turn ended: EndTurn",
            ]
        );
    }

    #[test]
    fn completed_and_failed_tool_calls_log_their_end_once() {
        use crate::model::{ToolCall, ToolKind, ToolUpdate};

        let mut activity = Activity::default();

        // A ToolCall that arrives already completed logs "tool done" right away, before any update,
        // drops its title from tool_titles, and ignores a repeated completed update without title.
        describe(
            &AgentEvent::ToolCall(ToolCall {
                id: "c-done".into(),
                title: "Read src/lib.rs".into(),
                kind: ToolKind::Read,
                status: ToolStatus::Completed,
                paths: vec!["src/lib.rs".into()],
            }),
            &mut activity,
            10,
        );
        assert_eq!(activity.since(0).0, vec!["tool read: Read src/lib.rs", "tool done: Read src/lib.rs"]);
        assert!(!activity.tool_titles.contains_key("c-done"));
        describe(
            &AgentEvent::ToolUpdate(ToolUpdate {
                id: "c-done".into(),
                title: None,
                kind: None,
                status: Some(ToolStatus::Completed),
                paths: Vec::new(),
            }),
            &mut activity,
            11,
        );

        // The same for a ToolCall that arrives already failed.
        describe(
            &AgentEvent::ToolCall(ToolCall {
                id: "c-fail".into(),
                title: "Run cargo test".into(),
                kind: ToolKind::Execute,
                status: ToolStatus::Failed,
                paths: Vec::new(),
            }),
            &mut activity,
            12,
        );
        assert_eq!(
            activity.since(0).0,
            vec![
                "tool read: Read src/lib.rs",
                "tool done: Read src/lib.rs",
                "tool execute: Run cargo test",
                "tool failed: Run cargo test",
            ]
        );
        assert!(!activity.tool_titles.contains_key("c-fail"));
        describe(
            &AgentEvent::ToolUpdate(ToolUpdate {
                id: "c-fail".into(),
                title: None,
                kind: None,
                status: Some(ToolStatus::Failed),
                paths: Vec::new(),
            }),
            &mut activity,
            13,
        );

        // A live call stores its trimmed title, logs once when completed, drops its title, and a
        // second completed update without title logs nothing.
        describe(
            &AgentEvent::ToolCall(ToolCall {
                id: "c-live".into(),
                title: "  Edit src/lib.rs  ".into(),
                kind: ToolKind::Edit,
                status: ToolStatus::InProgress,
                paths: vec!["src/lib.rs".into()],
            }),
            &mut activity,
            14,
        );
        assert_eq!(activity.tool_titles.get("c-live").map(String::as_str), Some("Edit src/lib.rs"));
        describe(
            &AgentEvent::ToolUpdate(ToolUpdate {
                id: "c-live".into(),
                title: None,
                kind: None,
                status: Some(ToolStatus::Completed),
                paths: Vec::new(),
            }),
            &mut activity,
            15,
        );
        assert!(!activity.tool_titles.contains_key("c-live"));
        describe(
            &AgentEvent::ToolUpdate(ToolUpdate {
                id: "c-live".into(),
                title: None,
                kind: None,
                status: Some(ToolStatus::Completed),
                paths: Vec::new(),
            }),
            &mut activity,
            16,
        );

        let (lines, _) = activity.since(0);
        assert_eq!(
            lines,
            vec![
                "tool read: Read src/lib.rs",
                "tool done: Read src/lib.rs",
                "tool execute: Run cargo test",
                "tool failed: Run cargo test",
                "tool edit:   Edit src/lib.rs  ",
                "tool done: Edit src/lib.rs",
            ]
        );
    }

    #[test]
    fn reused_tool_call_ids_log_again_without_stale_titles_and_stay_bounded() {
        use crate::model::{ToolCall, ToolKind, ToolUpdate};

        let mut activity = Activity::default();

        // A reused id starts a new call: both finished calls log their end.
        for title in ["First", "Second"] {
            describe(
                &AgentEvent::ToolCall(ToolCall {
                    id: "call-1".into(),
                    title: title.into(),
                    kind: ToolKind::Read,
                    status: ToolStatus::Completed,
                    paths: Vec::new(),
                }),
                &mut activity,
                20,
            );
        }
        assert_eq!(
            activity.since(0).0,
            vec!["tool read: First", "tool done: First", "tool read: Second", "tool done: Second"]
        );

        // Reusing an unfinished id with an empty title forgets the old title.
        describe(
            &AgentEvent::ToolCall(ToolCall {
                id: "call-2".into(),
                title: "  Stale title  ".into(),
                kind: ToolKind::Edit,
                status: ToolStatus::InProgress,
                paths: Vec::new(),
            }),
            &mut activity,
            21,
        );
        assert_eq!(activity.tool_titles.get("call-2").map(String::as_str), Some("Stale title"));
        describe(
            &AgentEvent::ToolCall(ToolCall {
                id: "call-2".into(),
                title: "   ".into(),
                kind: ToolKind::Edit,
                status: ToolStatus::InProgress,
                paths: Vec::new(),
            }),
            &mut activity,
            22,
        );
        assert!(!activity.tool_titles.contains_key("call-2"));
        describe(
            &AgentEvent::ToolUpdate(ToolUpdate {
                id: "call-2".into(),
                title: None,
                kind: None,
                status: Some(ToolStatus::Completed),
                paths: Vec::new(),
            }),
            &mut activity,
            23,
        );
        assert_eq!(activity.since(0).0.last().map(String::as_str), Some("tool done"));

        // Finishing more than ACTIVITY_LINES calls drops every title and evicts the oldest ids.
        for i in 0..(ACTIVITY_LINES + 25) {
            describe(
                &AgentEvent::ToolCall(ToolCall {
                    id: format!("bounded-{i}"),
                    title: format!("Task {i}"),
                    kind: ToolKind::Other,
                    status: ToolStatus::Completed,
                    paths: Vec::new(),
                }),
                &mut activity,
                30,
            );
        }
        assert!(activity.tool_titles.is_empty());
        assert_eq!(activity.tool_finished.len(), ACTIVITY_LINES);
        assert!(!activity.tool_finished.iter().any(|id| id == "bounded-0"));
        assert!(activity.tool_finished.iter().any(|id| id == &format!("bounded-{}", ACTIVITY_LINES + 24)));
    }
}
