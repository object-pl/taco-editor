//! The agents panel (spec 9, phase 8): the agents of every node of the group in one list, the
//! approval inbox, starting an agent, and the review of an agent's branch in the diff view.
//!
//! The editor never runs an agent itself. It talks to the hosts on the nodes through
//! [`AgentsConnector`], which the host application provides (`taco_node_runner` over iroh, or
//! hosts in the same process in tests). Every call blocks, so each runs on a thread of its own
//! and puts an [`Event`] on a channel that [`App::pump_agents`] reads once a frame.
//!
//! - Polling: once a second the panel asks every node that hosts agents for its agents and its
//!   pending requests. A request that is new raises a line in the status stream and the badge in
//!   the status bar; the platform has no notification service yet.
//! - Approvals: Allow once and Reject sign the decision with this device's key and send it to
//!   the node. The node checks the signature against the group's device list.
//! - Review: the agent's branch against its base, file by file, in the diff widget. "Accept
//!   changes" asks for a second press and then merges the branch into the branch checked out in
//!   the node's repository; closing the review keeps the branch.
//! - A proposed edit of a waiting request opens in the same view, without the accept button.

use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use taco_agents::model::OptionKind;
use taco_agents::review::ReviewSummary;
use taco_agents::{
    AgentRequest, AgentResponse, AgentSnapshot, AgentStatus, AgentsConnector, NodeInfo, Outcome, PendingView, StartSpec,
};
use taco_identity::DeviceKey;
use taco_ui::widgets::{
    ButtonKind, DiffHandles, DiffModel, InputHooks, InputState, ListState, PanelHeader, RowContent, button, diff_view,
    input, list,
};
use taco_ui::{Access, Cx, Element, Entity, Id, Role, div, text};

use crate::app::{App, Msg, send};
use crate::features::spans_of;
use crate::icons::{ExtraIcon, Icon, SIZE_SMALL, extra_icon_sized, icon_sized};
use crate::panels::Panel;

/// How often the nodes are asked.
const POLL: f64 = 1.0;
const ACTIVITY_SHOWN: usize = 16;

/// What a widget of the panel asks of the application.
#[derive(Clone, Debug)]
pub enum AgentsMsg {
    Decide { node: String, id: u64, allow: bool },
    Proposal { node: String, id: u64 },
    ToggleCreate,
    CycleNode,
    CycleKind,
    CycleRepo,
    Start,
    Prompt,
    Cancel,
    Stop,
    Review,
    CloseReview,
    Accept,
}

/// What one node told at the last poll.
#[derive(Clone, Debug, Default)]
struct NodeView {
    name: String,
    info: Option<NodeInfo>,
    agents: Vec<AgentSnapshot>,
    pending: Vec<PendingView>,
    error: Option<String>,
}

/// What a worker thread sends back.
enum Event {
    Polled {
        nodes: Vec<NodeView>,
        activity: Option<(String, String, Vec<String>, u64)>,
        present: crate::present::PresentPollResult,
    },
    /// The outcome of an action, in words; the next frame polls again.
    Done {
        said: Result<String, String>,
        close_review: bool,
    },
    ReviewOpened {
        node: String,
        agent: String,
        summary: ReviewSummary,
    },
    ReviewFile {
        index: usize,
        old: Option<String>,
        new: Option<String>,
    },
}

struct Widgets {
    name: Entity<InputState>,
    task: Entity<InputState>,
    prompt: Entity<InputState>,
    list: Entity<ListState>,
    requests: Entity<f32>,
    /// The element that had focus when the inbox last looked, so that only a focus that moved
    /// scrolls a row into view and the wheel is not pulled back to the focused button.
    focus_seen: Entity<Option<Id>>,
}

struct ReviewItem {
    path: String,
    kind: String,
    model: Option<(Rc<DiffModel>, DiffHandles)>,
}

struct Review {
    node: String,
    agent: String,
    title: String,
    /// The branch the work would be merged into; `None` for the proposed edit of a request.
    into: Option<String>,
    armed: bool,
    files: Vec<ReviewItem>,
    list: Entity<ListState>,
}

/// The choices of the start row.
#[derive(Default)]
struct StartForm {
    /// `None` lets the group choose by bidding.
    node: Option<String>,
    kind: usize,
    repo: usize,
}

pub(crate) struct AgentsPanel {
    connector: Option<Arc<dyn AgentsConnector>>,
    widgets: Option<Widgets>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    polling: bool,
    next_poll: f64,
    nodes: Vec<NodeView>,
    known_requests: BTreeSet<(String, u64)>,
    form: StartForm,
    message: Option<(String, bool)>,
    /// The agent whose activity is fetched: node, name, next line number, the lines.
    activity: Option<(String, String, u64, Vec<String>)>,
    review: Option<Review>,
    /// The panel was open when a review took its room; it comes back when the review closes.
    reopen: bool,
    /// Whether the "+ New" creation bar is expanded while agents are already running.
    creating: bool,
}

impl Default for AgentsPanel {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            connector: None,
            widgets: None,
            tx,
            rx,
            polling: false,
            next_poll: 0.0,
            nodes: Vec::new(),
            known_requests: BTreeSet::new(),
            form: StartForm::default(),
            message: None,
            activity: None,
            review: None,
            reopen: false,
            creating: false,
        }
    }
}

fn status_word(s: &AgentStatus) -> String {
    match s {
        AgentStatus::Starting => "starting".into(),
        AgentStatus::Idle => "idle".into(),
        AgentStatus::Working => "working".into(),
        AgentStatus::WaitingForApproval => "waiting for approval".into(),
        AgentStatus::Error(e) => format!("error: {e}"),
        AgentStatus::Stopped => "stopped".into(),
    }
}

fn text_of(cx: &Cx, state: &Entity<InputState>) -> String {
    cx.read(state, |s| s.text.trim().to_owned())
}

fn clear(cx: &mut Cx, state: &Entity<InputState>) {
    cx.update(state, |s, _| *s = InputState::new(""));
}

fn short(text: &str, chars: usize) -> String {
    let line = text.lines().next().unwrap_or("");
    if line.chars().count() <= chars {
        line.to_owned()
    } else {
        format!("{}...", line.chars().take(chars).collect::<String>())
    }
}

impl AgentsPanel {
    /// The agents of all nodes, one row each, in the order the list shows them.
    fn rows(&self) -> Vec<(String, AgentSnapshot)> {
        self.nodes.iter().flat_map(|n| n.agents.iter().map(|a| (n.name.clone(), a.clone()))).collect()
    }

    fn pending(&self) -> Vec<(String, PendingView)> {
        self.nodes.iter().flat_map(|n| n.pending.iter().map(|p| (n.name.clone(), p.clone()))).collect()
    }

    /// The kinds and repositories the start row can name: those of the pinned node, or of all.
    fn choices(&self) -> (Vec<String>, Vec<String>) {
        let mut kinds = BTreeSet::new();
        let mut repos = BTreeSet::new();
        for n in &self.nodes {
            if self.form.node.as_ref().is_some_and(|f| f != &n.name) {
                continue;
            }
            if let Some(info) = &n.info {
                kinds.extend(info.kinds.iter().cloned());
                repos.extend(info.repos.iter().cloned());
            }
        }
        (kinds.into_iter().collect(), repos.into_iter().collect())
    }

    fn spawn(&self, work: impl FnOnce(&dyn AgentsConnector) -> Event + Send + 'static) {
        let Some(connector) = self.connector.clone() else { return };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work(connector.as_ref()));
        });
    }

    fn selected(&self, cx: &Cx) -> Option<(String, AgentSnapshot)> {
        let w = self.widgets.as_ref()?;
        let i = cx.read(&w.list, |l| l.selected)?;
        self.rows().into_iter().nth(i)
    }
}

/// One poll of every node.
fn poll(
    conn: &dyn AgentsConnector,
    watch: Option<(String, String, u64)>,
    present_req: crate::present::PresentPollRequest,
) -> Event {
    let mut nodes = Vec::new();
    for name in conn.nodes() {
        let mut view = NodeView { name: name.clone(), ..NodeView::default() };
        match conn.call(&name, &AgentRequest::Info) {
            Ok(AgentResponse::Info(info)) => view.info = Some(info),
            Ok(AgentResponse::Error(e)) | Err(e) => view.error = Some(e),
            Ok(_) => view.error = Some("the node answered something else".into()),
        }
        if view.error.is_none() {
            if let Ok(AgentResponse::Agents(a)) = conn.call(&name, &AgentRequest::List) {
                view.agents = a;
            }
            if let Ok(AgentResponse::Approvals(p)) = conn.call(&name, &AgentRequest::Approvals) {
                view.pending = p;
            }
        }
        nodes.push(view);
    }
    let activity = watch.and_then(|(node, agent, since)| {
        match conn.call(&node, &AgentRequest::Activity { agent: agent.clone(), since }) {
            Ok(AgentResponse::Activity { lines, next }) => Some((node, agent, lines, next)),
            _ => None,
        }
    });
    let present = crate::present::poll_present(conn, present_req);
    Event::Polled { nodes, activity, present }
}

fn said(
    result: Result<AgentResponse, String>,
    ok: impl FnOnce(AgentResponse) -> Option<String>,
) -> Result<String, String> {
    match result {
        Ok(AgentResponse::Error(e)) | Err(e) => Err(e),
        Ok(other) => ok(other).ok_or_else(|| "the node answered something else".to_owned()),
    }
}

impl App {
    /// Gives the panel the way to the agents of the group. Without one, the panel says so.
    pub fn set_agents_connector(&mut self, connector: Arc<dyn AgentsConnector>) {
        self.agents.connector = Some(connector);
    }

    pub(crate) fn selected_agent_key(&self, cx: &Cx) -> Option<(String, String)> {
        self.agents.selected(cx).map(|(n, a)| (n, a.name))
    }

    pub(crate) fn all_agent_keys(&self) -> Vec<(String, String)> {
        self.agents.rows().into_iter().map(|(n, a)| (n, a.name)).collect()
    }

    pub(crate) fn agents_review_open(&self) -> bool {
        self.agents.review.is_some()
    }

    pub(crate) fn request_agents_poll_now(&mut self) {
        self.agents.next_poll = 0.0;
    }

    fn agents_say(&mut self, text: impl Into<String>, error: bool) {
        let text = text.into();
        self.say(format!("Agents: {text}"));
        self.agents.message = Some((text, error));
    }

    fn ensure_agent_widgets(&mut self, cx: &mut Cx) {
        if self.agents.widgets.is_none() {
            self.agents.widgets = Some(Widgets {
                name: cx.new_entity(InputState::new("")),
                task: cx.new_entity(InputState::new("")),
                prompt: cx.new_entity(InputState::new("")),
                list: cx.new_entity(ListState { selected: Some(0), ..ListState::default() }),
                requests: cx.new_entity(0.0f32),
                focus_seen: cx.new_entity(None),
            });
        }
    }

    // ---- every frame ----

    /// Reads what the workers sent and starts the next poll. Called with the platform's services,
    /// before the view is built.
    pub(crate) fn pump_agents(&mut self, cx: &mut Cx) {
        if self.agents.connector.is_none() {
            return;
        }
        self.ensure_agent_widgets(cx);
        while let Ok(event) = self.agents.rx.try_recv() {
            self.on_agents_event(cx, event);
        }
        let now = cx.now();
        if !self.agents.polling && now >= self.agents.next_poll {
            self.agents.polling = true;
            self.agents.next_poll = now + POLL;
            let watch = self.agents.activity.as_ref().map(|(n, a, next, _)| (n.clone(), a.clone(), *next));
            let watch = watch.or_else(|| self.agents.selected(cx).map(|(n, a)| (n, a.name, 0)));
            let present_req = self.present_poll_request(cx);
            self.agents.spawn(move |conn| poll(conn, watch, present_req));
        }
        cx.request_frame_at(now + 0.25);
    }

    fn on_agents_event(&mut self, cx: &mut Cx, event: Event) {
        match event {
            Event::Polled { nodes, activity, present } => {
                self.agents.polling = false;
                let mut fresh = Vec::new();
                for n in &nodes {
                    for p in &n.pending {
                        if self.agents.known_requests.insert((n.name.clone(), p.id)) {
                            fresh.push(format!("{} asks: {}", p.agent, p.title));
                        }
                    }
                }
                let old = std::mem::take(&mut self.agents.nodes);
                self.agents.nodes = nodes;
                if old.iter().map(|n| (&n.name, n.agents.len())).ne(self
                    .agents
                    .nodes
                    .iter()
                    .map(|n| (&n.name, n.agents.len())))
                    || !fresh.is_empty()
                {
                    cx.notify();
                }
                for line in fresh {
                    // The status line is read aloud by assistive technology and shown in the bar.
                    self.say(format!("Agent request: {line}"));
                }
                if let Some((node, agent, lines, next)) = activity {
                    let same = self.agents.activity.as_ref().is_some_and(|(n, a, _, _)| n == &node && a == &agent);
                    if !same {
                        self.agents.activity = Some((node, agent, 0, Vec::new()));
                    }
                    if let Some(a) = self.agents.activity.as_mut() {
                        a.2 = next;
                        a.3.extend(lines);
                        let excess = a.3.len().saturating_sub(50);
                        a.3.drain(..excess);
                    }
                }
                // A selection that moved to another agent starts its activity over.
                if let Some((node, snap)) = self.agents.selected(cx)
                    && self.agents.activity.as_ref().is_none_or(|(n, a, _, _)| n != &node || a != &snap.name)
                {
                    self.agents.activity = Some((node, snap.name, 0, Vec::new()));
                }
                self.on_present_polled(cx, present);
                if self.needs_initial_present_poll(cx) {
                    self.agents.next_poll = 0.0;
                }
                cx.notify();
            }
            Event::Done { said, close_review } => {
                match said {
                    Ok(m) => self.agents_say(m, false),
                    Err(e) => self.agents_say(e, true),
                }
                if close_review {
                    self.close_review(cx);
                }
                self.agents.next_poll = 0.0;
                cx.notify();
            }
            Event::ReviewOpened { node, agent, summary } => {
                let list = cx.new_entity(ListState { selected: Some(0), ..ListState::default() });
                let title = format!(
                    "Review {} against {} ({}), {} files",
                    summary.branch,
                    summary.into,
                    summary.base,
                    summary.files.len()
                );
                let files: Vec<ReviewItem> = summary
                    .files
                    .iter()
                    .map(|f| ReviewItem { path: f.path.clone(), kind: f.kind.as_str().to_owned(), model: None })
                    .collect();
                let paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
                self.close_review(cx);
                // The review gets the room of the panel; closing it brings the panel back.
                self.agents.reopen = self.panel_open(cx, Panel::Agents);
                if self.agents.reopen {
                    self.hide_panel(cx, Panel::Agents);
                }
                self.agents.review = Some(Review {
                    node: node.clone(),
                    agent: agent.clone(),
                    title,
                    into: Some(summary.into),
                    armed: false,
                    files,
                    list,
                });
                for (index, path) in paths.into_iter().enumerate() {
                    let (node, agent) = (node.clone(), agent.clone());
                    self.agents.spawn(move |conn| match conn.call(&node, &AgentRequest::ReviewFile { agent, path }) {
                        Ok(AgentResponse::File(sides)) => Event::ReviewFile { index, old: sides.old, new: sides.new },
                        Ok(AgentResponse::Error(e)) | Err(e) => Event::Done { said: Err(e), close_review: false },
                        Ok(_) => Event::Done { said: Err("unexpected answer".into()), close_review: false },
                    });
                }
                cx.notify();
            }
            Event::ReviewFile { index, old, new } => {
                let Some(review) = self.agents.review.as_ref() else { return };
                let Some(item) = review.files.get(index) else { return };
                let path = item.path.clone();
                let model = build_model(cx, &path, old.as_deref().unwrap_or(""), new.as_deref().unwrap_or(""));
                let handles = DiffHandles::new(cx);
                if let Some(item) = self.agents.review.as_mut().and_then(|r| r.files.get_mut(index)) {
                    item.model = Some((model, handles));
                }
                cx.notify();
            }
        }
    }

    // ---- messages ----

    pub(crate) fn agents_action(&mut self, cx: &mut Cx, msg: AgentsMsg) {
        self.ensure_agent_widgets(cx);
        match msg {
            AgentsMsg::Decide { node, id, allow } => self.decide(&node, id, allow),
            AgentsMsg::Proposal { node, id } => self.open_proposal(cx, &node, id),
            AgentsMsg::ToggleCreate => self.agents.creating = !self.agents.creating,
            AgentsMsg::CycleNode => {
                let names: Vec<String> = self.agents.nodes.iter().map(|n| n.name.clone()).collect();
                self.agents.form.node = match &self.agents.form.node {
                    None => names.first().cloned(),
                    Some(cur) => names.iter().position(|n| n == cur).and_then(|i| names.get(i + 1).cloned()),
                };
                self.agents.form.kind = 0;
                self.agents.form.repo = 0;
            }
            AgentsMsg::CycleKind => self.agents.form.kind += 1,
            AgentsMsg::CycleRepo => self.agents.form.repo += 1,
            AgentsMsg::Start => self.start_agent(cx),
            AgentsMsg::Prompt => self.prompt_agent(cx),
            AgentsMsg::Cancel => {
                self.simple_agent_action(cx, "cancelled the turn of", |agent| AgentRequest::Cancel { agent })
            }
            AgentsMsg::Stop => self.simple_agent_action(cx, "stopped", |agent| AgentRequest::Stop { agent }),
            AgentsMsg::Review => self.open_review(cx),
            AgentsMsg::CloseReview => self.close_review(cx),
            AgentsMsg::Accept => self.accept_review(),
        }
        cx.notify();
    }

    /// The commands of the table that belong here. `true` when `id` was one of them.
    pub(crate) fn agents_command(&mut self, cx: &mut Cx, id: &str) -> bool {
        match id {
            "view.agents" => {
                if self.panel_open(cx, Panel::Agents) {
                    self.hide_panel(cx, Panel::Agents);
                } else {
                    self.show_agents(cx);
                }
            }
            "agents.review" => {
                self.show_agents(cx);
                self.agents_action(cx, AgentsMsg::Review);
            }
            _ => return false,
        }
        true
    }

    /// Shows the panel and moves the focus into it.
    pub(crate) fn show_agents(&mut self, cx: &mut Cx) {
        self.show_panel(cx, Panel::Agents);
        self.focus_panel(cx, Panel::Agents);
        self.ensure_agent_widgets(cx);
        self.agents.next_poll = 0.0;
    }

    fn device_key(&mut self) -> Result<DeviceKey, String> {
        let dir =
            self.host.identity.clone().ok_or("this device has no identity folder, so it cannot sign decisions")?;
        if self.identity.is_none() {
            self.identity = Some(crate::identity::GroupDir::new(dir).load().map_err(|e| e.to_string())?);
        }
        Ok(self.identity.as_ref().expect("loaded above").device_key())
    }

    fn decide(&mut self, node: &str, id: u64, allow: bool) {
        let Some(view) = self
            .agents
            .nodes
            .iter()
            .find(|n| n.name == node)
            .and_then(|n| n.pending.iter().find(|p| p.id == id))
            .cloned()
        else {
            self.agents_say("that request is gone", true);
            return;
        };
        let key = match self.device_key() {
            Ok(k) => k,
            Err(e) => return self.agents_say(e, true),
        };
        let wanted = if allow { OptionKind::AllowOnce } else { OptionKind::RejectOnce };
        let outcome = match view.option(wanted) {
            Some(o) => Outcome::Selected(o.id.clone()),
            // An agent that offers no such option gets the protocol's own answer for "no".
            None if !allow => Outcome::Cancelled,
            None => return self.agents_say(format!("{} offers no way to allow this once", view.agent), true),
        };
        let signed = match view.sign(&key, outcome) {
            Ok(s) => s,
            Err(e) => return self.agents_say(e.to_string(), true),
        };
        let node = node.to_owned();
        let what = if allow { "allowed" } else { "rejected" };
        let (agent, title) = (view.agent.clone(), view.title.clone());
        self.agents.known_requests.insert((node.clone(), id));
        // The row goes away at once; the next poll confirms.
        if let Some(n) = self.agents.nodes.iter_mut().find(|n| n.name == node) {
            n.pending.retain(|p| p.id != id);
        }
        self.agents.spawn(move |conn| Event::Done {
            said: said(conn.call(&node, &AgentRequest::Decide { signed }), |_| {
                Some(format!("{what}: {agent} {title}"))
            }),
            close_review: false,
        });
    }

    fn open_proposal(&mut self, cx: &mut Cx, node: &str, id: u64) {
        let Some(view) = self
            .agents
            .nodes
            .iter()
            .find(|n| n.name == node)
            .and_then(|n| n.pending.iter().find(|p| p.id == id))
            .cloned()
        else {
            return;
        };
        if view.edits.is_empty() {
            self.agents_say(format!("{} did not send the edit with the request", view.agent), true);
            return;
        }
        self.close_review(cx);
        let list = cx.new_entity(ListState { selected: Some(0), ..ListState::default() });
        let files = view
            .edits
            .iter()
            .map(|e| {
                // The agent's paths are absolute in its worktree; the request already holds them relative, with `/`.
                // An agent on Windows writes the absolute path with `\`.
                let absolute = e.path.replace('\\', "/");
                let path = view
                    .paths
                    .iter()
                    .find(|p| absolute.ends_with(p.as_str()))
                    .cloned()
                    .unwrap_or_else(|| e.path.clone());
                let model = build_model(cx, &path, e.old.as_deref().unwrap_or(""), &e.new);
                let handles = DiffHandles::new(cx);
                ReviewItem {
                    path,
                    kind: if e.old.is_none() { "added" } else { "modified" }.to_owned(),
                    model: Some((model, handles)),
                }
            })
            .collect();
        self.agents.review = Some(Review {
            node: node.to_owned(),
            agent: view.agent.clone(),
            title: format!("Proposed edit of {}: {}", view.agent, view.title),
            into: None,
            armed: false,
            files,
            list,
        });
    }

    fn start_agent(&mut self, cx: &mut Cx) {
        let Some((name_state, task_state)) = self.agents.widgets.as_ref().map(|w| (w.name, w.task)) else { return };
        let (name, task) = (text_of(cx, &name_state), text_of(cx, &task_state));
        if name.is_empty() {
            return self.agents_say("give the agent a name first", true);
        }
        let (kinds, repos) = self.agents.choices();
        let (Some(kind), Some(repo)) = (
            kinds.get(self.agents.form.kind % kinds.len().max(1)).cloned(),
            repos.get(self.agents.form.repo % repos.len().max(1)).cloned(),
        ) else {
            return self.agents_say("no node offers an agent and a repository yet", true);
        };
        let pinned = self.agents.form.node.clone();
        let spec = StartSpec { name: name.clone(), kind, repo: repo.clone(), base: String::new(), task };
        clear(cx, &name_state);
        clear(cx, &task_state);
        self.agents.creating = false;
        self.agents_say(format!("starting {name} in {repo}..."), false);
        self.agents.spawn(move |conn| {
            let node = match pinned {
                Some(n) => n,
                None => match conn.place(&spec.repo) {
                    Ok(n) => n,
                    Err(e) => return Event::Done { said: Err(e), close_review: false },
                },
            };
            let agent = spec.name.clone();
            Event::Done {
                said: said(conn.call(&node, &AgentRequest::Start(spec)), |_| {
                    Some(format!("started {agent} on {node}"))
                }),
                close_review: false,
            }
        });
    }

    fn prompt_agent(&mut self, cx: &mut Cx) {
        let Some((node, snap)) = self.agents.selected(cx) else {
            return self.agents_say("select an agent first", true);
        };
        let Some(state) = self.agents.widgets.as_ref().map(|w| w.prompt) else { return };
        let prompt = text_of(cx, &state);
        if prompt.is_empty() {
            return;
        }
        clear(cx, &state);
        let name = snap.name.clone();
        self.agents.spawn(move |conn| Event::Done {
            said: said(conn.call(&node, &AgentRequest::Prompt { agent: name.clone(), text: prompt }), |_| {
                Some(format!("sent a prompt to {name}"))
            }),
            close_review: false,
        });
    }

    fn simple_agent_action(&mut self, cx: &mut Cx, past: &'static str, request: impl FnOnce(String) -> AgentRequest) {
        let Some((node, snap)) = self.agents.selected(cx) else {
            return self.agents_say("select an agent first", true);
        };
        let name = snap.name;
        let request = request(name.clone());
        self.agents.spawn(move |conn| Event::Done {
            said: said(conn.call(&node, &request), |_| Some(format!("{past} {name}"))),
            close_review: false,
        });
    }

    fn open_review(&mut self, cx: &mut Cx) {
        let Some((node, snap)) = self.agents.selected(cx) else {
            return self.agents_say("select an agent first", true);
        };
        let agent = snap.name;
        self.agents.spawn(move |conn| match conn.call(&node, &AgentRequest::Review { agent: agent.clone() }) {
            Ok(AgentResponse::Review(summary)) if summary.files.is_empty() => Event::Done {
                said: Err(format!("{agent} has no changes against {}", summary.into)),
                close_review: false,
            },
            Ok(AgentResponse::Review(summary)) => Event::ReviewOpened { node, agent, summary },
            Ok(AgentResponse::Error(e)) | Err(e) => Event::Done { said: Err(e), close_review: false },
            Ok(_) => Event::Done { said: Err("unexpected answer".into()), close_review: false },
        });
    }

    fn close_review(&mut self, cx: &mut Cx) {
        if let Some(review) = self.agents.review.take() {
            for item in review.files {
                if let Some((_, handles)) = item.model {
                    handles.release(cx);
                }
            }
            cx.remove(review.list);
            if std::mem::take(&mut self.agents.reopen) && !self.panel_open(cx, Panel::Agents) {
                self.show_panel(cx, Panel::Agents);
            }
        }
    }

    /// The first press arms the button, the second one merges.
    fn accept_review(&mut self) {
        let Some(review) = self.agents.review.as_mut() else { return };
        let Some(into) = review.into.clone() else { return };
        if !review.armed {
            review.armed = true;
            return;
        }
        review.armed = false;
        let (node, agent) = (review.node.clone(), review.agent.clone());
        let message = format!("Work of agent {agent}");
        self.agents_say(format!("merging {agent} into {into}..."), false);
        self.agents.spawn(move |conn| Event::Done {
            said: said(conn.call(&node, &AgentRequest::Accept { agent: agent.clone(), message }), |r| match r {
                AgentResponse::Accepted(a) => {
                    Some(format!("accepted: merged agent/{agent} into {} as {} ({} files)", a.into, a.commit, a.files))
                }
                _ => None,
            }),
            close_review: true,
        });
    }

    // ---- view ----

    pub(crate) fn pending_approvals_count(&self) -> usize {
        self.agents.nodes.iter().map(|n| n.pending.len()).sum()
    }

    pub(crate) fn agents_counter(&self) -> Option<String> {
        let n = self.pending_approvals_count();
        (n > 0).then(|| format!("{n} to answer"))
    }

    /// The badge in the status bar: waiting requests first, then the agents at work.
    pub(crate) fn agents_line(&self) -> Option<String> {
        let waiting: usize = self.agents.nodes.iter().map(|n| n.pending.len()).sum();
        if waiting > 0 {
            return Some(format!("Agents: {waiting} {} to answer", if waiting == 1 { "request" } else { "requests" }));
        }
        let working = self.agents.rows().iter().filter(|(_, a)| a.status == AgentStatus::Working).count();
        (working > 0).then(|| format!("Agents: {working} working"))
    }

    pub(crate) fn agents_parts(&self, cx: &mut Cx) -> (PanelHeader, Element) {
        let t = cx.theme.clone();
        let q = self.queue;
        let mut header = PanelHeader::new("Agents").icon(icon_sized(Icon::Agents, t.text, SIZE_SMALL));
        if let Some(c) = self.agents_counter() {
            header = header.counter(c);
        }
        if self.agents.connector.is_some() && !self.agents.rows().is_empty() {
            let label = if self.agents.creating { "Close new" } else { "+ New" };
            let kind = if self.agents.creating { ButtonKind::Ghost } else { ButtonKind::Secondary };
            let toggle = button(cx, Id::new("agent-new-toggle"), label, kind, move |cx| {
                send(cx, q, Msg::Agents(AgentsMsg::ToggleCreate))
            });
            header = header.action(toggle);
        }
        (header, self.agents_body(cx))
    }

    pub(crate) fn agents_body(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let muted = |s: &str| div().col().p(12.0).child(text(s, t.ui_text(), t.text_muted).wrapped());
        if self.agents.connector.is_none() {
            return muted(
                "This device has no connection to the group's nodes, so there are no agents to show. \
                 Agents run on a node and are reached from a device that is in the group.",
            );
        }
        let Some(w) = self.agents.widgets.as_ref() else { return div() };
        let row = |h: f32| div().row().items_center().gap(8.0).px(12.0).h(h).no_shrink();
        let control = t.control_height();
        let rows = Rc::new(self.agents.rows());
        let msg = |m: AgentsMsg| move |cx: &mut Cx| send(cx, q, Msg::Agents(m.clone()));
        let narrow_phone = self.phone.on && cx.rect_of(Id::new("app")).is_some_and(|r| r.w < 640.0);

        let mut col =
            div().col().gap(if rows.is_empty() { 4.0 } else { 0.0 }).py(if rows.is_empty() { 4.0 } else { 0.0 });

        // The start row: always open while no agent runs, collapsible behind "+ New" once agents exist.
        if rows.is_empty() || self.agents.creating {
            let (kinds, repos) = self.agents.choices();
            let kind = kinds.get(self.agents.form.kind % kinds.len().max(1)).cloned().unwrap_or_else(|| "none".into());
            let repo = repos.get(self.agents.form.repo % repos.len().max(1)).cloned().unwrap_or_else(|| "none".into());
            let node = self.agents.form.node.clone().unwrap_or_else(|| "auto".into());
            let on_start = InputHooks {
                on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Agents(AgentsMsg::Start)))),
                ..InputHooks::default()
            };
            let name_in = input(cx, Id::new("agent-name"), "Agent name", "Name", &w.name, InputHooks::default());
            let task_in =
                input(cx, Id::new("agent-task"), "Task for the agent", "Task for the agent", &w.task, on_start);
            let node_btn = button(
                cx,
                Id::new("agent-node"),
                &format!("Node: {node}"),
                ButtonKind::Secondary,
                msg(AgentsMsg::CycleNode),
            );
            let kind_btn = button(
                cx,
                Id::new("agent-kind"),
                &format!("Agent: {kind}"),
                ButtonKind::Secondary,
                msg(AgentsMsg::CycleKind),
            );
            let repo_btn = button(
                cx,
                Id::new("agent-repo"),
                &format!("Repository: {repo}"),
                ButtonKind::Secondary,
                msg(AgentsMsg::CycleRepo),
            );
            let start_btn =
                button(cx, Id::new("agent-start"), "Start agent", ButtonKind::Primary, msg(AgentsMsg::Start));
            let start = if narrow_phone {
                div()
                    .col()
                    .gap(6.0)
                    .px(10.0)
                    .py(6.0)
                    .no_shrink()
                    .child(
                        div()
                            .row()
                            .items_center()
                            .gap(6.0)
                            .child(div().w(110.0).no_shrink().child(name_in))
                            .child(div().grow(1.0).child(task_in)),
                    )
                    .child(
                        div()
                            .row()
                            .items_center()
                            .gap(4.0)
                            .child(node_btn)
                            .child(kind_btn)
                            .child(repo_btn)
                            .child(div().grow(1.0))
                            .child(start_btn),
                    )
            } else {
                row(control + 8.0)
                    .child(div().w(140.0).no_shrink().child(name_in))
                    .child(div().grow(1.0).child(task_in))
                    .child(node_btn)
                    .child(kind_btn)
                    .child(repo_btn)
                    .child(start_btn)
            };
            col = col.child(start);
            if !rows.is_empty() {
                col = col.child(div().h(1.0).bg(t.line).no_shrink());
            }
        }

        // The approval inbox: what waits for a person, most useful first. Every request has its
        // row, built even when clipped; more than three scroll with the wheel or a finger.
        let pending = Rc::new(self.agents.pending());
        if !pending.is_empty() {
            const SHOWN: usize = 3;
            let row_h = if narrow_phone { control * 2.0 + 18.0 } else { control + 12.0 };
            let (content, view) = (row_h * pending.len() as f32, row_h * pending.len().min(SHOWN) as f32);
            let max_offset = (content - view).max(0.0);
            let mut offset = cx.read(&w.requests, |o| *o).clamp(0.0, max_offset);
            // Tab reaches the buttons of a clipped row: scroll that row into view, once per
            // move of the focus.
            let focused = cx.focused_id();
            if cx.read(&w.focus_seen, |s| *s) != focused {
                cx.update(&w.focus_seen, |s, _| *s = focused);
                let owner = pending.iter().position(|(_, p)| {
                    ["req-diff", "req-allow", "req-reject"].iter().any(|b| Some(Id::new(b).with(p.id)) == focused)
                });
                if let Some(i) = owner {
                    let top = i as f32 * row_h;
                    if top < offset {
                        offset = top;
                    } else if top + row_h > offset + view {
                        offset = top + row_h - view;
                    }
                    offset = offset.clamp(0.0, max_offset);
                    cx.update(&w.requests, |o, _| *o = offset);
                }
            }
            let requests = pending.clone();
            let req_rows = (0..pending.len()).map(|i| {
                let (node, p) = &requests[i];
                let what =
                    if p.paths.is_empty() { p.title.clone() } else { format!("{} ({})", p.title, p.paths.join(", ")) };
                let warning = if p.outside_worktree { " Touches files outside the agent's worktree." } else { "" };
                let label = format!("Approval request: {} asks {}.{warning}", p.agent, what);
                let (n1, n2, n3) = (node.clone(), node.clone(), node.clone());
                let id = p.id;
                let diff_btn = (!p.edits.is_empty()).then(|| {
                    button(cx, Id::new("req-diff").with(id), "Show diff", ButtonKind::Ghost, move |cx| {
                        send(cx, q, Msg::Agents(AgentsMsg::Proposal { node: n3.clone(), id }))
                    })
                });
                let allow_btn =
                    button(cx, Id::new("req-allow").with(id), "Allow once", ButtonKind::Primary, move |cx| {
                        send(cx, q, Msg::Agents(AgentsMsg::Decide { node: n1.clone(), id, allow: true }))
                    });
                let reject_btn =
                    button(cx, Id::new("req-reject").with(id), "Reject", ButtonKind::Secondary, move |cx| {
                        send(cx, q, Msg::Agents(AgentsMsg::Decide { node: n2.clone(), id, allow: false }))
                    });
                let item = if narrow_phone {
                    let mut btns = div().row().items_center().justify_end().gap(6.0);
                    if let Some(d) = diff_btn {
                        btns = btns.child(d);
                    }
                    btns = btns.child(allow_btn).child(reject_btn);
                    div()
                        .col()
                        .w_full()
                        .gap(4.0)
                        .px(10.0)
                        .py(6.0)
                        .bg(t.selection)
                        .child(
                            div()
                                .row()
                                .items_center()
                                .gap(6.0)
                                .clip()
                                .child(extra_icon_sized(ExtraIcon::Warning, t.accent, SIZE_SMALL))
                                .child(text(&p.agent, t.ui_text().weight(600), t.text).no_shrink())
                                .child(
                                    text(
                                        format!("asks: {what}{warning}"),
                                        t.ui_text(),
                                        if p.outside_worktree { t.note } else { t.text },
                                    )
                                    .grow(1.0),
                                ),
                        )
                        .child(btns)
                        .access(Access::new(Role::Group).label(label))
                } else {
                    let mut line = row(control + 8.0)
                        .bg(t.selection)
                        .child(extra_icon_sized(ExtraIcon::Warning, t.accent, SIZE_SMALL))
                        .child(text(&p.agent, t.ui_text().weight(600), t.text).no_shrink())
                        .child(
                            text(
                                format!("asks: {what}{warning}"),
                                t.ui_text(),
                                if p.outside_worktree { t.note } else { t.text },
                            )
                            .grow(1.0),
                        );
                    if let Some(d) = diff_btn {
                        line = line.child(d);
                    }
                    line.child(allow_btn).child(reject_btn).access(Access::new(Role::Group).label(label))
                };
                div().h(row_h).no_shrink().child(item)
            });
            let scrolled = w.requests;
            let inbox = div()
                .col()
                .h(view)
                .no_shrink()
                .clip()
                .child(div().col().w_full().no_shrink().mt(-offset).children(req_rows))
                .on_scroll(move |cx, _dx, dy| {
                    cx.update(&scrolled, |o, _| *o = (*o + dy).clamp(0.0, (content - view).max(0.0)));
                });
            col = col.child(inbox);
            if !rows.is_empty() {
                col = col.child(div().h(1.0).bg(t.line).no_shrink());
            }
        }

        // Latest activity lines of the selected agent.
        let selected = self.agents.selected(cx);
        let mut lines: Vec<String> = Vec::new();
        if let (Some((node, snap)), Some((n, a, _, log))) = (&selected, &self.agents.activity)
            && n == node
            && a == &snap.name
        {
            let from = log.len().saturating_sub(ACTIVITY_SHOWN);
            lines.extend(log[from..].iter().map(|l| short(l, 160)));
        }
        if let Some((m, _)) = &self.agents.message {
            lines.push(m.clone());
        }
        let tone = if self.agents.message.as_ref().is_some_and(|(_, e)| *e) { t.note } else { t.text };

        let on_prompt = InputHooks {
            on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Agents(AgentsMsg::Prompt)))),
            ..InputHooks::default()
        };

        if rows.is_empty() {
            let why = match self.agents.nodes.iter().find_map(|n| n.error.clone()) {
                Some(e) => format!("A node did not answer: {e}"),
                None if self.agents.nodes.is_empty() => "No node of the group hosts agents yet.".to_owned(),
                None => "No agent runs. Name one above and start it.".to_owned(),
            };
            let empty = div().col().p(12.0).grow(1.0).child(text(why, t.ui_text(), t.text_muted).wrapped());
            let prompt_in = div().grow(1.0).child(input(
                cx,
                Id::new("agent-prompt"),
                "Prompt for the selected agent",
                "Prompt for the selected agent",
                &w.prompt,
                on_prompt,
            ));
            let send_btn =
                button(cx, Id::new("agent-send"), "Send prompt", ButtonKind::Secondary, msg(AgentsMsg::Prompt));
            let cancel_btn =
                button(cx, Id::new("agent-cancel"), "Cancel turn", ButtonKind::Ghost, msg(AgentsMsg::Cancel));
            let stop_btn = button(cx, Id::new("agent-stop"), "Stop agent", ButtonKind::Ghost, msg(AgentsMsg::Stop));
            let review_btn =
                button(cx, Id::new("agent-review"), "Review changes", ButtonKind::Secondary, msg(AgentsMsg::Review));
            let controls = if narrow_phone {
                div()
                    .col()
                    .gap(6.0)
                    .px(10.0)
                    .py(6.0)
                    .no_shrink()
                    .child(div().row().items_center().gap(6.0).child(prompt_in).child(send_btn))
                    .child(div().row().items_center().gap(4.0).child(cancel_btn).child(stop_btn).child(review_btn))
            } else {
                row(control + 8.0).child(prompt_in).child(send_btn).child(cancel_btn).child(stop_btn).child(review_btn)
            };
            let log = div()
                .col()
                .px(12.0)
                .no_shrink()
                .children(lines.iter().map(|l| text(l, t.code_text().line_height(16.0), tone)))
                .access(Access::new(Role::Status).label("Agent activity").value(lines.join(" | ")));
            return col.child(empty).child(controls).child(log);
        }

        // Master-detail split when agents are running: compact agent list alongside the selected
        // agent's header, scrollable activity feed and prompt composer.
        let wide = cx.rect_of(Panel::Agents.element()).is_none_or(|r| r.w >= 540.0);
        let source = rows.clone();
        let master = list(
            cx,
            Id::new("agents-list"),
            "Agents",
            &w.list,
            rows.len(),
            t.row_height() * 2.0,
            move |cx, i, _| {
                let t = &cx.theme;
                let (node, a) = &source[i];
                let status = status_word(&a.status);
                let badge = match &a.status {
                    AgentStatus::Working | AgentStatus::Starting => icon_sized(Icon::Connecting, t.accent, SIZE_SMALL),
                    AgentStatus::WaitingForApproval => extra_icon_sized(ExtraIcon::Warning, t.cue, SIZE_SMALL),
                    AgentStatus::Idle => icon_sized(Icon::Check, t.text_muted, SIZE_SMALL),
                    AgentStatus::Error(_) => icon_sized(Icon::Close, t.note, SIZE_SMALL),
                    AgentStatus::Stopped => icon_sized(Icon::Paused, t.disabled, SIZE_SMALL),
                };
                let summary = a.task.as_deref().map_or_else(|| status.clone(), |s| short(s, 34));
                let files_n = a.changed_files.len();
                RowContent {
                    element: div()
                        .col()
                        .px(10.0)
                        .grow(1.0)
                        .justify_center()
                        .gap(2.0)
                        .child(
                            div()
                                .row()
                                .items_center()
                                .justify_between()
                                .gap(6.0)
                                .child(div().row().items_center().gap(6.0).child(badge).child(text(
                                    &a.name,
                                    t.ui_text().weight(600),
                                    t.text,
                                )))
                                .child(text(format!("@{node}"), t.small_mono(), t.text_muted)),
                        )
                        .child(
                            div()
                                .row()
                                .items_center()
                                .justify_between()
                                .gap(6.0)
                                .pl(18.0)
                                .child(text(summary, t.ui_text(), t.text_muted))
                                .child(text(
                                    format!("±{files_n}"),
                                    t.small_mono(),
                                    if files_n > 0 { t.cue } else { t.text_muted },
                                )),
                        ),
                    label: format!("{} on {node}, {status}, {} changed files", a.name, files_n),
                }
            },
            None,
        );
        let master_pane = if wide {
            div().col().w(260.0).no_shrink().child(master.grow(1.0))
        } else {
            div().col().h(120.0).no_shrink().child(master.grow(1.0))
        };

        let mut meta = div().row().items_center().gap(8.0).clip();
        if let Some((node, snap)) = &selected {
            let waiting = snap.status == AgentStatus::WaitingForApproval;
            meta = meta
                .child(text(&snap.name, t.ui_text().weight(600), t.text).no_shrink())
                .child(
                    text(status_word(&snap.status), t.small_mono(), if waiting { t.cue } else { t.text_muted })
                        .no_shrink(),
                )
                .child(
                    div()
                        .row()
                        .items_center()
                        .gap(3.0)
                        .no_shrink()
                        .child(extra_icon_sized(ExtraIcon::GitBranch, t.text_muted, SIZE_SMALL))
                        .child(text(&snap.branch, t.small_mono(), t.text_muted)),
                )
                .child(text(format!("@{node}"), t.small_mono(), t.text_muted).no_shrink());
            if let Some(tok) = &snap.tokens {
                let tok_str = if tok.spent >= 1000 {
                    format!("{:.1}k tok", tok.spent as f64 / 1000.0)
                } else {
                    format!("{} tok", tok.spent)
                };
                meta = meta.child(text(tok_str, t.small_mono(), t.text_muted).no_shrink());
            }
        }
        let selected_key = selected.as_ref().map(|(n, s)| (n.clone(), s.name.clone()));
        let action_btns = div()
            .row()
            .items_center()
            .gap(4.0)
            .no_shrink()
            .children(self.present_header_controls(cx, selected_key.as_ref()))
            .child(button(cx, Id::new("agent-review"), "Review changes", ButtonKind::Secondary, msg(AgentsMsg::Review)))
            .child(button(cx, Id::new("agent-cancel"), "Cancel turn", ButtonKind::Ghost, msg(AgentsMsg::Cancel)))
            .child(button(cx, Id::new("agent-stop"), "Stop agent", ButtonKind::Ghost, msg(AgentsMsg::Stop)));
        let detail_bar = if wide {
            div()
                .row()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(10.0)
                .py(4.0)
                .bg(t.raised)
                .no_shrink()
                .child(meta.grow(1.0))
                .child(action_btns)
        } else {
            div().col().gap(4.0).px(10.0).py(4.0).bg(t.raised).no_shrink().child(meta).child(action_btns)
        };

        let feed_children: Vec<Element> = if lines.is_empty() {
            vec![text("No activity yet.", t.ui_text(), t.text_muted)]
        } else {
            lines
                .iter()
                .map(|l| {
                    div()
                        .row()
                        .gap(6.0)
                        .child(text("›", t.code_text().line_height(16.0), t.text_muted).no_shrink())
                        .child(text(l, t.code_text().line_height(16.0), tone))
                })
                .collect()
        };
        let log = div()
            .col()
            .gap(2.0)
            .px(10.0)
            .py(6.0)
            .grow(1.0)
            .clip()
            .children(feed_children)
            .access(Access::new(Role::Status).label("Agent activity").value(lines.join(" | ")));

        let prompt_bar = div()
            .row()
            .items_center()
            .gap(6.0)
            .px(8.0)
            .py(6.0)
            .no_shrink()
            .child(div().grow(1.0).child(input(
                cx,
                Id::new("agent-prompt"),
                "Prompt for the selected agent",
                "Prompt for the selected agent",
                &w.prompt,
                on_prompt,
            )))
            .child(button(cx, Id::new("agent-send"), "Send prompt", ButtonKind::Secondary, msg(AgentsMsg::Prompt)));

        let mut detail_pane = div().col().grow(1.0).child(detail_bar).child(div().h(1.0).bg(t.line).no_shrink());
        if let Some(strip) = self.present_marks_strip(cx, selected_key.as_ref()) {
            detail_pane = detail_pane.child(strip).child(div().h(1.0).bg(t.line).no_shrink());
        }
        let detail_pane = detail_pane.child(log).child(div().h(1.0).bg(t.line).no_shrink()).child(prompt_bar);

        let split = if wide {
            div().row().grow(1.0).child(master_pane).child(div().w(1.0).bg(t.line).no_shrink()).child(detail_pane)
        } else {
            div().col().grow(1.0).child(master_pane).child(div().h(1.0).bg(t.line).no_shrink()).child(detail_pane)
        };
        col.child(split)
    }

    /// The review of an agent's branch (or of a proposed edit) instead of the editor.
    pub(crate) fn review_area(&self, cx: &mut Cx) -> Option<(PanelHeader, Element)> {
        let r = self.agents.review.as_ref()?;
        let t = cx.theme.clone();
        let q = self.queue;
        let count = r.files.len();
        let items: Rc<Vec<(String, String)>> =
            Rc::new(r.files.iter().map(|f| (f.kind.clone(), f.path.clone())).collect());
        let source = items.clone();
        let files = list(
            cx,
            Id::new("review-files"),
            "Changed files",
            &r.list,
            count,
            t.row_height(),
            move |cx, i, _| {
                let t = &cx.theme;
                let (kind, path) = &source[i];
                RowContent {
                    element: div()
                        .row()
                        .items_center()
                        .gap(8.0)
                        .px(12.0)
                        .grow(1.0)
                        .child(text(kind, t.code_text().line_height(16.0), t.text_muted).w(64.0).no_shrink())
                        .child(text(path, t.ui_text(), t.text).grow(1.0)),
                    label: format!("{kind}: {path}"),
                }
            },
            None,
        )
        .w(300.0)
        .no_shrink();
        let selected = cx.read(&r.list, |l| l.selected).unwrap_or(0).min(count.saturating_sub(1));
        let diff = match r.files.get(selected) {
            Some(ReviewItem { path, model: Some((model, handles)), .. }) => {
                diff_view(cx, Id::new("review-diff").with(path), path, handles, model, &[])
            }
            _ => div().col().p(12.0).child(text("Loading the file...", t.ui_text(), t.text_muted)),
        };
        let mut actions = Vec::new();
        if let Some(into) = &r.into {
            let label = if r.armed { format!("Confirm merge into {into}") } else { "Accept changes".to_owned() };
            actions.push(button(cx, Id::new("review-accept"), &label, ButtonKind::Primary, move |cx| {
                send(cx, q, Msg::Agents(AgentsMsg::Accept))
            }));
        }
        let close = if r.into.is_some() { "Keep branch, close" } else { "Close proposal" };
        actions.push(button(cx, Id::new("review-close"), close, ButtonKind::Ghost, move |cx| {
            send(cx, q, Msg::Agents(AgentsMsg::CloseReview))
        }));
        let body = div().row().gap(4.0).child(files).child(diff.grow(1.0));
        let header = PanelHeader::new(&r.title).icon(icon_sized(Icon::Changes, t.text, SIZE_SMALL)).actions(actions);
        Some((header, body))
    }
}

fn build_model(cx: &Cx, path: &str, old: &str, new: &str) -> Rc<DiffModel> {
    let (old_spans, new_spans) = (spans_of(path, old, &cx.theme), spans_of(path, new, &cx.theme));
    Rc::new(DiffModel::new(old, new).with_spans(old_spans, new_spans))
}
