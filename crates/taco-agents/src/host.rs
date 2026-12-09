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
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use taco_identity::{GroupState, Signed};
use taco_policy::{AgentPolicy, ProjectPolicy};

use crate::agent::{Agent, AgentSpec};
use crate::error::{AgentError, Result};
use crate::inbox::{ApprovalDecision, Inbox, ResolvedBy};
use crate::model::ToolStatus;
use crate::present::{PRESENT_PROTOCOL_VERSION, PresentHub};
use crate::present_mcp::PresentMcpServer;
use crate::review;
use crate::status::{AgentEvent, AgentStatus, derive_session_title};
use crate::wire::{
    ActivityEntry, AgentRequest, AgentResponse, DeleteInfo, Deleted, NodeInfo, PendingView, StartSpec, decode_request,
    encode_response,
};
use crate::worktree::{WorktreeManager, validate_name};

const HANDSHAKE: Duration = Duration::from_secs(60);
const STOP_GRACE: Duration = Duration::from_secs(3);
const PUMP: Duration = Duration::from_millis(5);
const FILES_EVERY: Duration = Duration::from_secs(1);
const ACTIVITY_LINES: usize = 400;
const LINE_CHARS: usize = 2000;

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
        }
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

/// The last lines of what an agent said and did, numbered so a client asks for what is new.
#[derive(Default)]
struct Activity {
    first: u64,
    entries: VecDeque<ActivityEntry>,
    open_message: bool,
    /// Tool call id -> human title, so `ToolUpdate` completion lines use the title instead of raw ids.
    tool_titles: HashMap<String, String>,
}

impl Activity {
    fn push(&mut self, at: u64, line: String) {
        self.open_message = false;
        self.entries.push_back(ActivityEntry { at, text: line.chars().take(LINE_CHARS).collect() });
        while self.entries.len() > ACTIVITY_LINES {
            self.entries.pop_front();
            self.first += 1;
        }
    }

    fn message(&mut self, at: u64, text: &str) {
        if self.open_message
            && let Some(last) = self.entries.back_mut()
        {
            if last.text.chars().count() < LINE_CHARS {
                last.text.push_str(text);
            }
            return;
        }
        self.push(at, format!("agent: {text}"));
        self.open_message = true;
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
}

struct Slot {
    agent: Agent,
    repo: PathBuf,
    repo_name: String,
    base: String,
    activity: Activity,
    refreshed: Instant,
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

fn describe(event: &AgentEvent, activity: &mut Activity, now: u64) {
    match event {
        AgentEvent::Message(t) => activity.message(now, t),
        AgentEvent::ToolCall(c) => {
            if !c.title.trim().is_empty() {
                activity.tool_titles.insert(c.id.clone(), c.title.clone());
            }
            activity.push(now, format!("tool {}: {}", c.kind.as_str(), c.title));
        }
        AgentEvent::ToolUpdate(u) => {
            if let Some(title) = u.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                activity.tool_titles.insert(u.id.clone(), title.to_owned());
            }
            let title = u
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| activity.tool_titles.get(&u.id).map(String::as_str));
            match u.status {
                Some(ToolStatus::Completed) => {
                    if let Some(title) = title {
                        activity.push(now, format!("tool done: {title}"));
                    } else {
                        activity.push(now, "tool done".to_owned());
                    }
                }
                Some(ToolStatus::Failed) => {
                    if let Some(title) = title {
                        activity.push(now, format!("tool failed: {title}"));
                    } else {
                        activity.push(now, "tool failed".to_owned());
                    }
                }
                _ => {}
            }
        }
        AgentEvent::PermissionRequested(id) => activity.push(now, format!("waiting for approval {id}")),
        AgentEvent::PermissionAnswered { by, .. } => activity.push(
            now,
            match by {
                ResolvedBy::Policy(_) => "approval answered by the project's policy".to_owned(),
                ResolvedBy::Device(id) => format!("approval answered by device {}", id.short()),
                ResolvedBy::Cancelled => "approval cancelled".to_owned(),
            },
        ),
        AgentEvent::Plan(entries) => {
            for e in entries {
                activity.push(now, format!("plan [{}]: {}", e.status, e.content));
            }
        }
        AgentEvent::TurnEnded(stop) => activity.push(now, format!("turn ended: {stop:?}")),
        AgentEvent::Status(AgentStatus::Error(e)) => activity.push(now, format!("error: {e}")),
        AgentEvent::Status(AgentStatus::Stopped) => activity.push(now, "stopped".to_owned()),
        _ => {}
    }
}

impl AgentHost {
    /// Creates the host and starts the thread that drives its agents.
    pub fn start(config: HostConfig) -> Arc<AgentHost> {
        let present = Arc::new(PresentHub::new());
        let present_mcp = PresentMcpServer::start(present.clone()).ok();
        let shared = Arc::new(Shared {
            config,
            state: Mutex::new(State { slots: BTreeMap::new(), inbox: Inbox::new() }),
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

    /// Ends every agent's session, for a node that is shutting down. The worktrees and branches stay: the
    /// work of an agent is never thrown away by a restart.
    pub fn shutdown(&self) {
        let now = (self.shared.config.clock)();
        let mut state = lock(&self.shared.state);
        let State { slots, inbox } = &mut *state;
        for slot in slots.values_mut() {
            let _ = slot.agent.stop(inbox, now, Duration::from_millis(500));
        }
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
                state.slots.retain(|_, s| {
                    let ended = matches!(s.agent.status(), AgentStatus::Stopped | AgentStatus::Error(_));
                    !(ended && !s.agent.worktree().path.exists())
                });
                let mut out = Vec::new();
                for slot in state.slots.values_mut() {
                    if slot.refreshed.elapsed() >= FILES_EVERY {
                        let _ = slot.agent.refresh_changed_files();
                        slot.refreshed = Instant::now();
                    }
                    let mut snap = slot.agent.snapshot();
                    snap.present_connected = self.shared.present.is_mcp_connected(&snap.name);
                    out.push(snap);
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
                slot.agent.stop(inbox, now, STOP_GRACE)?;
                let _ = slot.agent.refresh_changed_files();
                self.shared.present.unregister(&agent);
                Ok(AgentResponse::Done)
            }
            AgentRequest::Prompt { agent, text } => {
                let mut state = lock(&self.shared.state);
                let slot = state.slots.get_mut(&agent).ok_or_else(|| unknown(&agent))?;
                slot.agent.prompt(&text)?;
                slot.activity.push(now, format!("you: {}", text.lines().next().unwrap_or("")));
                Ok(AgentResponse::Done)
            }
            AgentRequest::Cancel { agent } => {
                let mut state = lock(&self.shared.state);
                let State { slots, inbox } = &mut *state;
                let slot = slots.get_mut(&agent).ok_or_else(|| unknown(&agent))?;
                slot.agent.cancel(inbox, now)?;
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
                    if matches!(slot.agent.status(), AgentStatus::Working | AgentStatus::WaitingForApproval) {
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
                    let _ = slot.agent.refresh_changed_files();
                    slot.activity.push(now, format!("accepted into {} as {}", done.into, done.commit));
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
        }
    }

    fn delete_info(&self, agent: &str) -> Result<DeleteInfo> {
        let (repo, repo_name, branch, base, running) = {
            let state = lock(&self.shared.state);
            let slot = state.slots.get(agent).ok_or_else(|| unknown(agent))?;
            let running = matches!(
                slot.agent.status(),
                AgentStatus::Starting | AgentStatus::Working | AgentStatus::WaitingForApproval
            );
            (
                slot.repo.clone(),
                slot.repo_name.clone(),
                slot.agent.worktree().branch.clone(),
                slot.base.clone(),
                running,
            )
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
                slot.agent.worktree().path.clone(),
                slot.agent.worktree().branch.clone(),
                slot.base.clone(),
            )
        };
        let manager = WorktreeManager::new(&repo, self.shared.config.worktrees.join(&repo_name));
        // Validate worktree confinement before stopping the agent or touching disk.
        manager.verify_inside_root(&worktree_path)?;
        {
            let mut state = lock(&self.shared.state);
            let State { slots, inbox } = &mut *state;
            if let Some(slot) = slots.get_mut(agent) {
                let _ = slot.agent.stop(inbox, now, STOP_GRACE);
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
        }
        Ok(Deleted { agent: agent.to_owned(), branch, branch_deleted })
    }

    fn paths_of(&self, agent: &str) -> Result<(PathBuf, PathBuf, String)> {
        let state = lock(&self.shared.state);
        let slot = state.slots.get(agent).ok_or_else(|| unknown(agent))?;
        let wt = slot.agent.worktree();
        Ok((slot.repo.clone(), wt.path.clone(), wt.branch.clone()))
    }

    fn start_agent(&self, spec: StartSpec) -> Result<()> {
        let config = &self.shared.config;
        validate_name(&spec.name)?;
        let command = config
            .kinds
            .get(&spec.kind)
            .ok_or_else(|| AgentError::Protocol(format!("this node does not run an agent named `{}`", spec.kind)))?
            .clone();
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
                if !matches!(slot.agent.status(), AgentStatus::Stopped | AgentStatus::Error(_)) {
                    return Err(AgentError::Protocol(format!("an agent named `{}` is already running", spec.name)));
                }
                state.slots.remove(&spec.name);
            }
        }
        let base = if spec.base.is_empty() { review::current_branch(&repo)? } else { spec.base.clone() };
        let manager = WorktreeManager::new(&repo, config.worktrees.join(&spec.repo));
        let worktree = manager.create(&spec.name, &base)?;
        let policy = read_policy(&repo);
        let title = spec.title.as_deref().and_then(derive_session_title).or_else(|| derive_session_title(&spec.task));
        let agent_spec =
            AgentSpec { name: spec.name.clone(), command, node: config.node.clone(), repo: spec.repo.clone(), title };
        let token =
            self.shared.present.register(&spec.name, repo.clone(), worktree.path.clone(), worktree.branch.clone());
        let mcp_url = self.shared.present_mcp.as_ref().map(|s| s.url(&token));
        // The handshake can take seconds with a real adapter: not under the lock.
        let mut agent = match Agent::start_with_mcp(agent_spec, worktree, policy, HANDSHAKE, mcp_url.as_deref()) {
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
        let mut state = lock(&self.shared.state);
        if state.slots.contains_key(&spec.name) {
            return Err(AgentError::Protocol(format!("an agent named `{}` is already running", spec.name)));
        }
        state
            .slots
            .insert(spec.name, Slot { agent, repo, repo_name: spec.repo, base, activity, refreshed: Instant::now() });
        Ok(())
    }
}

impl Drop for AgentHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
        // The slots go with the shared state; every agent kills its process when dropped.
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

/// The thread of the host: pumps every agent in turn and sleeps when nothing happened.
fn drive(shared: &Shared, stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        let mut busy = false;
        {
            let now = (shared.config.clock)();
            let mut state = lock(&shared.state);
            let State { slots, inbox } = &mut *state;
            for slot in slots.values_mut() {
                match slot.agent.pump(inbox, now, PUMP) {
                    Ok(events) => {
                        for event in &events {
                            busy = true;
                            describe(event, &mut slot.activity, now);
                            if matches!(event, AgentEvent::TurnEnded(_)) {
                                let _ = slot.agent.refresh_changed_files();
                                slot.refreshed = Instant::now();
                            }
                        }
                    }
                    Err(e) => {
                        let line = format!("error: {e}");
                        if slot.activity.entries.back().map(|e| e.text.as_str()) != Some(line.as_str()) {
                            slot.activity.push(now, line);
                        }
                    }
                }
            }
        }
        if !busy {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
