//! The Agent sessions panel and the Agents chat panel:
//! - `Panel::AgentSessions` ("Agent sessions") lists every session across the group's nodes with
//!   its machine badge, status line, approvals badge and "New session" action.
//! - `Panel::Agents` ("Agents") shows the chat of one session, with a session dropdown at the top
//!   that lists the same sessions (plus "New session..."), inline approval requests, compact chat
//!   actions, and a new-session composer.
//!
//! The editor never runs an agent itself. It talks to the hosts on the nodes through
//! [`AgentsConnector`], which the host application provides (`taco_node_runner` over iroh, or
//! hosts in the same process in tests). Every call blocks, so each runs on a thread of its own
//! and puts an [`Event`] on a channel that [`App::pump_agents`] reads once a frame.
//!
//! - Polling: once a second the panel asks every node that hosts agents for its agents and its
//!   pending requests. A request that is new raises a line in the status stream and the badge in
//!   the top bar / status line.
//! - Approvals: Allow once and Reject appear inline in the agent's chat, sign the decision with
//!   this device's key and send it to the node.
//! - Review: the agent's branch against its base, file by file, in the diff view. "Accept
//!   changes" asks for a second press and then merges the branch into the branch checked out in
//!   the node's repository; closing the review keeps the branch.
//! - A proposed edit of a waiting request opens in the same view, without the accept button.
//! - Push branch and Open pull request in the review: see [`publish`].

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use taco_agents::model::{OptionKind, SessionMode};
use taco_agents::review::ReviewSummary;
use taco_agents::{
    ActivityEntry, AgentRequest, AgentResponse, AgentSnapshot, AgentStatus, AgentsConnector, DeleteInfo, NodeInfo,
    Outcome, PendingView, StartSpec, derive_session_title, worktree,
};
use taco_identity::DeviceKey;
use taco_render::{Color, Rect};
use taco_ui::tokens::layout;
use taco_ui::widgets::{
    ButtonKind, InputHooks, InputState, ListState, MenuItem, MenuState, PanelHeader, RowContent, button, dialog,
    icon_button, input, list, menu,
};
use taco_ui::{Access, Button, Cx, Element, Entity, Id, Live, PointerPhase, Role, Side, TouchPhase, div, text};

use crate::app::{App, Msg, send};
use crate::chat_text::{
    ChatSelection, MessageSegment, SelectableHooks, parse_message_segments, selectable_markdown, selectable_text,
};
use crate::chat_time::ChatClock;
use crate::diff_widget::{DiffHandles, DiffModel, diff_view};
use crate::features::spans_of;
use crate::icons::{ExtraIcon, Icon, SIZE_SMALL, extra_icon_sized, icon_sized};
use crate::panels::Panel;
use crate::ui_control::UiActionLogEntry;
use crate::view::modal_width;

mod publish;
pub use publish::PublishAction;
use publish::PublishDialog;

/// Touch hold duration before a session row opens its context menu.
const ROW_LONG_PRESS_SECS: f64 = 0.45;
const ROW_HOLD_SLOP: f32 = 10.0;

/// How often the nodes are asked when idle.
const POLL: f64 = 1.0;
/// How often the nodes are asked while the Agents panel is closed and no session works or asks.
/// The answer is read when the next poll is due, so a new request shows within two intervals.
const HIDDEN_POLL: f64 = 2.0;
/// Faster poll interval while an agent is active or waiting on a UI action reply.
const FAST_POLL: f64 = 0.15;

/// Faster polling cadence while a previously reachable node is offline or restarting.
const RECONNECT_POLL: f64 = 0.25;

/// Compact width threshold below which Agents chat header actions shorten their labels.
const COMPACT_CHAT: f32 = 480.0;
/// Narrowest the session button gets in the chat header: the node, the caret and the start of
/// the title stay readable and clickable.
const PICKER_MIN_W: f32 = 160.0;
/// Agents panel width from which the chat header shows its buttons with words and the branch.
const WIDE_CHAT_HEADER: f32 = 640.0;
/// The group of the session button, the status and the branch in the chat header.
const CHAT_HEADER_LEFT: &str = "agent-chat-header-left";
/// Side of the square that stands for the status in a chat header too narrow for a word.
const STATUS_DOT: f32 = 6.0;

/// Documentation section explaining how to enable `taco-present` under managed `disableSideloadFlags`.
pub const PRESENT_MCP_DOCS_URL: &str = "https://github.com/object-pl/taco-editor/blob/develop/docs/agents.md#editor-tools-when-the-organization-blocks-client-mcp-servers";

/// Which dropdown picker is open in the Agents panel or new-session composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentPicker {
    Session,
    Kind,
    Node,
    Repo,
    /// The working mode of the selected session.
    Mode,
}

impl AgentPicker {
    fn label(self) -> &'static str {
        match self {
            AgentPicker::Session => "Session",
            AgentPicker::Kind => "Model",
            AgentPicker::Node => "Machine",
            AgentPicker::Repo => "Repository",
            AgentPicker::Mode => "Session mode",
        }
    }
}

/// What a widget of the panel asks of the application.
#[derive(Clone, Debug)]
pub enum AgentsMsg {
    Select(usize),
    /// Selects a session by its node and name. A menu sends this rather than a row index, because
    /// the list can change between the frame that built the menu and the click.
    SelectSession {
        node: String,
        agent: String,
    },
    Highlight(usize),
    OpenPending,
    Decide {
        node: String,
        id: u64,
        allow: bool,
    },
    /// Opens the reason field of a request's card; Reject then sends the reason to the agent.
    AskRejectReason {
        node: String,
        id: u64,
    },
    /// Rejects the request with the text of the reason field.
    RejectWithReason {
        node: String,
        id: u64,
    },
    CancelRejectReason,
    Proposal {
        node: String,
        id: u64,
    },
    ToggleCreate,
    StartNew,
    CancelCreate,
    ToggleMore,
    OpenPicker(AgentPicker, Rect),
    /// Switches the selected session to this mode.
    SetMode(SessionMode),
    ClosePicker,
    PickNode(Option<String>),
    PickKind(String),
    PickRepo(String),
    Start,
    Resume {
        node: String,
        agent: String,
    },
    Prompt,
    Cancel,
    Stop,
    Review,
    CloseReview,
    Accept,
    CopyText {
        text: String,
        notice: &'static str,
    },
    OpenChatMenu {
        anchor: Rect,
        selected_text: Option<String>,
        full_message: String,
        target_id: Id,
        text_len: usize,
    },
    CloseChatMenu,
    SelectAllChat {
        target_id: Id,
        text_len: usize,
    },
    OpenPresentMcpDocs,
    OpenRowMenu {
        index: usize,
        anchor: Rect,
    },
    OpenSessionsMenu(Rect),
    OpenChatHeaderMenu(Rect),
    CloseActionMenu,
    RequestDelete {
        node: String,
        agent: String,
    },
    RequestDeleteAllFinished,
    ToggleDeleteBranch,
    ConfirmDelete,
    CancelDelete,
    /// Opens the confirmation dialog of a push or a pull request for the open review.
    RequestPublish(PublishAction),
    PickPublishRemote(String),
    ConfirmPublish,
    CancelPublish,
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
        poll_gen: u64,
        nodes: Vec<NodeView>,
        activity: Option<(String, String, u64, Vec<ActivityEntry>, u64)>,
        present: crate::present::PresentPollResult,
    },
    /// The host answered a prompt/action saying this session is stopped (e.g., right after a node restart).
    SessionStopped {
        node: String,
        agent: String,
        error: String,
    },
    /// A node that does not queue prompts refused one because a turn was running; the text
    /// goes back into the prompt field so it is not lost.
    PromptRefused {
        node: String,
        agent: String,
        text: String,
        error: String,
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
    DeleteInfoLoaded {
        node: String,
        agent: String,
        info: DeleteInfo,
    },
    PublishInfoLoaded {
        node: String,
        agent: String,
        result: Result<taco_agents::publish::PublishInfo, String>,
    },
    Published {
        node: String,
        agent: String,
        said: Result<String, String>,
        pull_request: Option<taco_agents::publish::PullRequest>,
    },
}

/// Scroll state of the chat conversation stream.
#[derive(Clone, Copy, Debug)]
struct ChatScroll {
    offset: f32,
    content: f32,
    viewport: f32,
    pinned_bottom: bool,
}

impl Default for ChatScroll {
    fn default() -> Self {
        Self { offset: 0.0, content: 0.0, viewport: 0.0, pinned_bottom: true }
    }
}

impl ChatScroll {
    fn max(&self) -> f32 {
        (self.content - self.viewport).max(0.0)
    }

    fn effective(&self) -> f32 {
        let max = self.max();
        if self.pinned_bottom { max } else { self.offset.clamp(0.0, max) }
    }

    fn scroll_by(&mut self, dy: f32) {
        let max = self.max();
        let next = (self.effective() + dy).clamp(0.0, max);
        self.offset = next;
        self.pinned_bottom = next >= max - 2.0;
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct RowTouch {
    finger: Option<u64>,
    row: usize,
    start: (f32, f32),
    at: f64,
    moved: bool,
    fired: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionActionMenu {
    Row(usize),
    SessionsHeader,
    ChatHeader,
}

#[derive(Clone, Debug)]
enum DeleteDialog {
    Single {
        node: String,
        agent: String,
        display: String,
        branch: String,
        running: bool,
        branch_info: Option<(String, usize)>,
        delete_branch: bool,
    },
    AllFinished {
        targets: Vec<(String, String, String, String)>,
    },
}

struct Widgets {
    name: Entity<InputState>,
    task: Entity<InputState>,
    prompt: Entity<InputState>,
    /// The reason field of the request card whose "Reject with reason" is open.
    reject_reason: Entity<InputState>,
    list: Entity<ListState>,
    chat_scroll: Entity<ChatScroll>,
    chat_selection: Entity<ChatSelection>,
    chat_menu: Entity<MenuState>,
    picker_menu: Entity<MenuState>,
    action_menu: Entity<MenuState>,
    row_touch: Entity<RowTouch>,
    /// Index of the chat message timestamp currently under the pointer (shows full date & time).
    hovered_time: Entity<Option<usize>>,
    /// The element that had focus when the chat last looked, so only a moved focus scrolls a
    /// clipped inline approval button into view.
    focus_seen: Entity<Option<Id>>,
}

struct ChatContextMenu {
    anchor: Rect,
    selected_text: Option<String>,
    full_message: String,
    target_id: Id,
    text_len: usize,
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
    /// What the node said about pushing the branch; `None` until it answered, and for a proposal.
    publish: Option<taco_agents::publish::PublishInfo>,
}

/// The choices of the new-session form.
#[derive(Default)]
struct StartForm {
    /// `None` lets the group choose by bidding ("Auto").
    node: Option<String>,
    /// `None` uses the first offered kind.
    kind: Option<String>,
    /// `None` uses the first offered repository.
    repo: Option<String>,
    /// Whether the optional "More" controls (repository, session name) are shown.
    more: bool,
}

/// A session start requested before the first node poll has returned its offered kinds and repos.
struct PendingStart {
    custom_name: String,
    task: String,
    node: Option<String>,
    kind: Option<String>,
    repo: Option<String>,
}

pub(crate) struct AgentsPanel {
    connector: Option<Arc<dyn AgentsConnector>>,
    widgets: Option<Widgets>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    polling: bool,
    polled_once: bool,
    /// Monotonic generation of the latest requested poll; older in-flight polls are ignored when superseded.
    poll_gen: u64,
    next_poll: f64,
    /// Whether the Agents panel was open at the last pump, to poll at once when it opens.
    panel_was_open: bool,
    /// When the poll in flight started; its answer is read one interval later, in the frame that
    /// starts the next poll, so an idle panel costs one frame per interval.
    poll_started: f64,
    /// Worker threads that have not answered yet (polls and actions).
    in_flight: std::cell::Cell<usize>,
    nodes: Vec<NodeView>,
    /// Nodes that previously errored or disappeared and whose cached session transcripts should resync on reconnect.
    disconnected_nodes: BTreeSet<String>,
    known_requests: BTreeSet<(String, u64)>,
    form: StartForm,
    /// Open dropdown picker in the new-session form, anchored to its trigger button.
    open_picker: Option<(AgentPicker, Rect)>,
    picker_restore_focus: Option<Id>,
    /// Open right-click / long-press context menu on a chat transcript item.
    chat_menu: Option<ChatContextMenu>,
    /// Open row context menu, sessions header menu, or chat header action menu.
    action_menu: Option<(SessionActionMenu, Rect)>,
    /// Open delete confirmation dialog (single session or all finished sessions).
    delete_dialog: Option<DeleteDialog>,
    delete_restore_focus: Option<Id>,
    /// Open push / pull request confirmation dialog.
    publish_dialog: Option<PublishDialog>,
    publish_restore_focus: Option<Id>,
    message: Option<(String, bool)>,
    /// Wall clock for arrival timestamps and local date/time formatting (injectable in tests).
    clock: ChatClock,
    /// Per-session cached activity entries with Unix timestamps: `(node, agent) -> (next_seq, entries)`.
    /// Kept across session switches and panel reloads.
    activity_cache: BTreeMap<(String, String), (u64, Vec<ActivityEntry>)>,
    /// Currently watched session key `(node, agent)` for activity polling.
    watched: Option<(String, String)>,
    review: Option<Review>,
    /// The panel was open when a review took its room; it comes back when the review closes.
    reopen: bool,
    /// Whether the "New session" composer is open.
    creating: bool,
    /// Newly started session name to auto-select once it appears in the polled list.
    pending_select: Option<String>,
    /// The request `(node, id)` whose card shows the reason field for a rejection.
    reject_reason_for: Option<(String, u64)>,
    /// The session the person chose, `(node, agent)`. The list index follows it after every
    /// poll, so a session that appears above it, or a node that misses one poll, never moves
    /// the selection to another session.
    chosen: Option<(String, String)>,
    /// Start request queued while waiting for the first node info poll to arrive.
    pending_start: Option<PendingStart>,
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
            polled_once: false,
            poll_gen: 0,
            next_poll: 0.0,
            panel_was_open: false,
            poll_started: 0.0,
            in_flight: std::cell::Cell::new(0),
            nodes: Vec::new(),
            disconnected_nodes: BTreeSet::new(),
            known_requests: BTreeSet::new(),
            form: StartForm::default(),
            open_picker: None,
            picker_restore_focus: None,
            chat_menu: None,
            action_menu: None,
            delete_dialog: None,
            delete_restore_focus: None,
            publish_dialog: None,
            publish_restore_focus: None,
            message: None,
            clock: ChatClock::default(),
            activity_cache: BTreeMap::new(),
            watched: None,
            review: None,
            reopen: false,
            creating: false,
            pending_select: None,
            reject_reason_for: None,
            chosen: None,
            pending_start: None,
        }
    }
}

fn is_session_running(s: &AgentStatus) -> bool {
    matches!(s, AgentStatus::Starting | AgentStatus::Working | AgentStatus::WaitingForApproval)
}

/// What a mode lets the agent do, for the mode menu.
fn mode_hint(mode: SessionMode) -> &'static str {
    match mode {
        SessionMode::Default => "asks before edits and commands",
        SessionMode::AcceptEdits => "edits in the worktree without asking",
        SessionMode::Plan => "plans, does not edit",
    }
}

fn status_word(s: &AgentStatus) -> &'static str {
    match s {
        AgentStatus::Starting | AgentStatus::Working => "running",
        AgentStatus::WaitingForApproval => "waiting for approval",
        AgentStatus::Idle => "done",
        AgentStatus::Error(_) => "failed",
        AgentStatus::Stopped => "stopped",
    }
}

/// The status in four letters at most, for a narrow chat header.
fn status_short(s: &AgentStatus) -> &'static str {
    match s {
        AgentStatus::Starting | AgentStatus::Working => "run",
        AgentStatus::WaitingForApproval => "wait",
        AgentStatus::Idle => "done",
        AgentStatus::Error(_) => "fail",
        AgentStatus::Stopped => "stop",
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

/// Display title of a session: the human title (preserving Polish and other non-ASCII letters)
/// when present, falling back to the ASCII slug `snap.name`.
fn session_title(snap: &AgentSnapshot) -> &str {
    snap.title.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&snap.name)
}

/// The name a person and an automation tell a session by: its title with the branch, or its
/// name, and the node. A name is unique on its node, and so is the branch made from it.
fn session_label(snap: &AgentSnapshot, node: &str) -> String {
    let display = session_title(snap);
    if display != snap.name { format!("{display} ({}) on {node}", snap.branch) } else { format!("{display} on {node}") }
}

/// Transliterates common Latin-1 and Latin Extended-A letters (including Polish, German, Czech,
/// Slovak, French, Spanish, Nordic, Hungarian, Romanian, Baltic, and Croatian diacritics) into
/// lowercase ASCII for git-safe session slugs.
fn transliterate_char(ch: char) -> Option<&'static str> {
    match ch {
        // Polish
        'ą' | 'Ą' => Some("a"),
        'ć' | 'Ć' => Some("c"),
        'ę' | 'Ę' => Some("e"),
        'ł' | 'Ł' => Some("l"),
        'ń' | 'Ń' => Some("n"),
        'ó' | 'Ó' => Some("o"),
        'ś' | 'Ś' => Some("s"),
        'ź' | 'Ź' | 'ż' | 'Ż' => Some("z"),
        // German & ligatures
        'ä' | 'Ä' => Some("a"),
        'ö' | 'Ö' => Some("o"),
        'ü' | 'Ü' => Some("u"),
        'ß' | 'ẞ' => Some("ss"),
        'æ' | 'Æ' => Some("ae"),
        'œ' | 'Œ' => Some("oe"),
        // Latin-1 / French / Spanish / Portuguese / Italian / Nordic
        'à' | 'À' | 'á' | 'Á' | 'â' | 'Â' | 'ã' | 'Ã' | 'å' | 'Å' => Some("a"),
        'ç' | 'Ç' => Some("c"),
        'è' | 'È' | 'é' | 'É' | 'ê' | 'Ê' | 'ë' | 'Ë' => Some("e"),
        'ì' | 'Ì' | 'í' | 'Í' | 'î' | 'Î' | 'ï' | 'Ï' => Some("i"),
        'ñ' | 'Ñ' => Some("n"),
        'ò' | 'Ò' | 'ô' | 'Ô' | 'õ' | 'Õ' | 'ø' | 'Ø' => Some("o"),
        'ù' | 'Ù' | 'ú' | 'Ú' | 'û' | 'Û' => Some("u"),
        'ý' | 'Ý' | 'ÿ' | 'Ÿ' => Some("y"),
        'ð' | 'Ð' => Some("d"),
        'þ' | 'Þ' => Some("th"),
        // Czech / Slovak / Croatian / Hungarian / Romanian / Baltic / Turkish (Latin Extended-A)
        'ă' | 'Ă' | 'ā' | 'Ā' => Some("a"),
        'č' | 'Č' | 'ĉ' | 'Ĉ' | 'ċ' | 'Ċ' => Some("c"),
        'ď' | 'Ď' | 'đ' | 'Đ' => Some("d"),
        'ě' | 'Ě' | 'ē' | 'Ē' | 'ė' | 'Ė' | 'ĕ' | 'Ĕ' => Some("e"),
        'ğ' | 'Ğ' | 'ģ' | 'Ģ' | 'ĝ' | 'Ĝ' | 'ġ' | 'Ġ' => Some("g"),
        'ĥ' | 'Ĥ' | 'ħ' | 'Ħ' => Some("h"),
        'ī' | 'Ī' | 'į' | 'Į' | 'ĭ' | 'Ĭ' | 'ı' | 'İ' => Some("i"),
        'ĵ' | 'Ĵ' => Some("j"),
        'ķ' | 'Ķ' => Some("k"),
        'ĺ' | 'Ĺ' | 'ļ' | 'Ļ' | 'ľ' | 'Ľ' | 'ŀ' | 'Ŀ' => Some("l"),
        'ň' | 'Ň' | 'ņ' | 'Ņ' => Some("n"),
        'ő' | 'Ő' | 'ō' | 'Ō' | 'ŏ' | 'Ŏ' => Some("o"),
        'ŕ' | 'Ŕ' | 'ř' | 'Ř' | 'ŗ' | 'Ŗ' => Some("r"),
        'š' | 'Š' | 'ş' | 'Ş' | 'ș' | 'Ș' | 'ŝ' | 'Ŝ' => Some("s"),
        'ť' | 'Ť' | 'ţ' | 'Ţ' | 'ț' | 'Ț' | 'ŧ' | 'Ŧ' => Some("t"),
        'ů' | 'Ů' | 'ű' | 'Ű' | 'ū' | 'Ū' | 'ų' | 'Ų' | 'ŭ' | 'Ŭ' | 'ũ' | 'Ũ' => Some("u"),
        'ŵ' | 'Ŵ' => Some("w"),
        'ŷ' | 'Ŷ' => Some("y"),
        'ž' | 'Ž' => Some("z"),
        _ => None,
    }
}

fn is_combining_mark(ch: char) -> bool {
    matches!(ch as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

/// Derives a valid, unique git-branch-safe ASCII agent name from the first prompt (or a custom
/// name containing non-ASCII letters). Latin diacritics are transliterated; unmapped letters and
/// combining marks are dropped without splitting the word.
fn derive_session_name(prompt: &str, existing: &[String]) -> String {
    let mut parts = Vec::new();
    let mut current = String::new();
    for ch in prompt.chars() {
        if ch.is_ascii_alphanumeric() {
            current.push(ch.to_ascii_lowercase());
        } else if let Some(mapped) = transliterate_char(ch) {
            current.push_str(mapped);
        } else if ch.is_alphabetic() || ch.is_numeric() || is_combining_mark(ch) {
            // Unmapped letter or combining mark: drop without splitting the word.
        } else if !current.is_empty() {
            parts.push(std::mem::take(&mut current));
            if parts.len() >= 4 {
                break;
            }
        }
    }
    if !current.is_empty() && parts.len() < 4 {
        parts.push(current);
    }
    let mut base = parts.join("-");
    if base.len() > 32 {
        base.truncate(32);
        base = base.trim_end_matches('-').to_owned();
    }
    if base.is_empty() {
        base = "session".to_owned();
    }
    if !existing.iter().any(|e| e == &base) {
        return base;
    }
    for n in 2..=9999 {
        let candidate = format!("{base}-{n}");
        if !existing.iter().any(|e| e == &candidate) {
            return candidate;
        }
    }
    format!("{base}-next")
}

/// Structured item rendered inside the chat conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ChatItem {
    User(String),
    Assistant(String),
    Tool { summary: String, done: bool, failed: bool },
    Plan(Vec<String>),
    PresentMcpBlocked(String),
    System { text: String, error: bool },
    UiAction { agent: String, summary: String, ok: bool, seq: u64 },
}

fn split_blocked_present_mcp_line(line: &str) -> Option<(String, Option<String>)> {
    let s = line.strip_prefix("error: ").or_else(|| line.strip_prefix("agent: ")).unwrap_or(line).trim();
    if !(s.contains("taco-present")
        && (s.contains("disableSideloadFlags")
            || s.contains("starts without MCP server")
            || s.contains("failed to start")))
    {
        return None;
    }
    // If an adapter emitted the warning without a trailing newline right before the real reply,
    // keep the trailing reply text instead of hiding it along with the MCP notice.
    if let Some(pos) = s.find("approved.") {
        let end = pos + "approved.".len();
        let notice = s[..end].trim().to_owned();
        let rest = s[end..].trim();
        let trailing = (!rest.is_empty()).then(|| rest.to_owned());
        return Some((notice, trailing));
    }
    Some((s.to_owned(), None))
}

fn line_uses_present_tool(line: &str) -> bool {
    const TOOLS: [&str; 8] = [
        "mcp__taco-present__",
        "taco_ui_state",
        "taco_open_file",
        "taco_highlight",
        "taco_mark",
        "taco_show_diff",
        "taco_propose_url",
        "taco_clear",
    ];
    TOOLS.iter().any(|tool| line.contains(tool))
}

fn is_plan_line(line: &str) -> Option<String> {
    if let Some(rest) = line.strip_prefix("plan ") {
        return Some(rest.trim().to_owned());
    }
    if let Some(rest) = line.strip_prefix("plan:") {
        return Some(rest.trim().to_owned());
    }
    None
}

fn looks_like_raw_tool_id(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.contains(' ') {
        return false;
    }
    let has_prefix = t.starts_with("toolu_")
        || t.starts_with("call_")
        || t.starts_with("tool_")
        || t.starts_with("fc_")
        || t.starts_with("approval-");
    has_prefix && t.len() >= 10 && t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn is_tool_line(line: &str) -> Option<(String, bool, bool)> {
    if line == "tool done" {
        return Some(("Tool completed".to_owned(), true, false));
    }
    if line == "tool failed" {
        return Some(("Tool failed".to_owned(), false, true));
    }
    if let Some(rest) = line.strip_prefix("tool done: ") {
        let summary = if looks_like_raw_tool_id(rest) { "Tool completed".to_owned() } else { rest.to_owned() };
        return Some((summary, true, false));
    }
    if let Some(rest) = line.strip_prefix("tool failed: ") {
        let summary = if looks_like_raw_tool_id(rest) { "Tool failed".to_owned() } else { rest.to_owned() };
        return Some((summary, false, true));
    }
    if let Some(rest) = line.strip_prefix("tool ") {
        return Some((rest.to_owned(), false, false));
    }
    for prefix in ["Read ", "Edit ", "Write ", "Delete ", "Run ", "Search "] {
        if line.starts_with(prefix) {
            return Some((line.to_owned(), true, false));
        }
    }
    None
}

/// A structured chat item paired with its Unix timestamp in seconds and 1-based activity cursor
/// so UI action lines interleave chronologically even within the same second.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TimedChatItem {
    at: u64,
    activity_pos: usize,
    item: ChatItem,
}

fn chat_a11y_summary(items: &[TimedChatItem]) -> String {
    items
        .iter()
        .rev()
        .take(12)
        .rev()
        .map(|entry| match &entry.item {
            ChatItem::User(body) => format!("you: {body}"),
            ChatItem::Assistant(body) => body.clone(),
            ChatItem::Tool { summary, done, failed } => {
                if *failed {
                    format!("tool failed: {summary}")
                } else if *done {
                    format!("tool done: {summary}")
                } else {
                    format!("tool: {summary}")
                }
            }
            ChatItem::Plan(entries) => format!("plan: {}", entries.join("; ")),
            ChatItem::PresentMcpBlocked(_) => {
                "Editor tools (taco-present) blocked by organization policy (disableSideloadFlags).".to_owned()
            }
            ChatItem::System { text, .. } => text.clone(),
            ChatItem::UiAction { agent, summary, .. } => format!("UI action by {agent}: {summary}"),
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Merges device-side UI action log entries into the chat transcript in chronological order
/// (using `(at, activity_pos, is_ui, seq)` so actions land right between the tool/message lines
/// they occurred between, even when sharing the same second).
fn merge_ui_actions_into_chat(items: Vec<TimedChatItem>, ui_logs: &[&UiActionLogEntry]) -> Vec<TimedChatItem> {
    if ui_logs.is_empty() {
        return items;
    }
    let mut combined: Vec<((u64, usize, u8, u64), TimedChatItem)> = Vec::with_capacity(items.len() + ui_logs.len());
    for (idx, item) in items.into_iter().enumerate() {
        let key = (item.at, item.activity_pos, 0u8, idx as u64);
        combined.push((key, item));
    }
    for entry in ui_logs {
        let key = (entry.at, entry.after_activity, 1u8, entry.seq);
        combined.push((
            key,
            TimedChatItem {
                at: entry.at,
                activity_pos: entry.after_activity,
                item: ChatItem::UiAction {
                    agent: entry.agent.clone(),
                    summary: entry.summary.clone(),
                    ok: entry.ok,
                    seq: entry.seq,
                },
            },
        ));
    }
    combined.sort_by_key(|(k, _)| *k);
    combined.into_iter().map(|(_, item)| item).collect()
}

#[cfg(test)]
fn build_chat_items(
    task: Option<&str>,
    log: &[ActivityEntry],
    has_pending: bool,
    fallback_at: u64,
) -> Vec<TimedChatItem> {
    build_chat_items_with_ui_splits(task, log, has_pending, fallback_at, &[])
}

fn build_chat_items_with_ui_splits(
    task: Option<&str>,
    log: &[ActivityEntry],
    has_pending: bool,
    fallback_at: u64,
    ui_splits: &[(u64, usize)],
) -> Vec<TimedChatItem> {
    let mut items: Vec<TimedChatItem> = Vec::new();
    let has_user_line = log.iter().any(|e| e.text.starts_with("you: "));
    if !has_user_line && let Some(first) = task.map(str::trim).filter(|s| !s.is_empty()) {
        let at = log.first().map(|e| e.at).filter(|&t| t > 0).unwrap_or(fallback_at);
        items.push(TimedChatItem { at, activity_pos: 0, item: ChatItem::User(first.to_owned()) });
    }
    let mut in_code_fence = false;
    let push_assistant = |items: &mut Vec<TimedChatItem>, at: u64, pos: usize, text: &str| {
        let can_merge = items.last().is_some_and(|prev| {
            matches!(prev.item, ChatItem::Assistant(_))
                && !ui_splits.iter().any(|&(u_at, u_pos)| {
                    (prev.at < u_at && u_at <= at)
                        || (prev.at == u_at && u_at == at && prev.activity_pos <= u_pos && u_pos < pos)
                })
        });
        if can_merge && let Some(TimedChatItem { item: ChatItem::Assistant(prev), activity_pos, .. }) = items.last_mut()
        {
            prev.push('\n');
            prev.push_str(text);
            *activity_pos = pos;
        } else {
            items.push(TimedChatItem { at, activity_pos: pos, item: ChatItem::Assistant(text.to_owned()) });
        }
    };
    for (idx, entry) in log.iter().enumerate() {
        let pos = idx + 1;
        let raw = entry.text.as_str();
        let at = if entry.at > 0 { entry.at } else { fallback_at };
        if in_code_fence {
            let body = raw.strip_prefix("agent: ").unwrap_or(raw);
            let kept = body.trim_end_matches(['\r', '\n']);
            push_assistant(&mut items, at, pos, kept);
            if kept.trim_start().starts_with("```") {
                in_code_fence = false;
            }
            continue;
        }
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(body) = raw.strip_prefix("agent: ") {
            let trimmed = body.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with("```") {
                in_code_fence = true;
                push_assistant(&mut items, at, pos, trimmed);
                continue;
            }
            if let Some((detail, trailing)) = split_blocked_present_mcp_line(trimmed) {
                items.push(TimedChatItem { at, activity_pos: pos, item: ChatItem::PresentMcpBlocked(detail) });
                if let Some(rest) = trailing {
                    push_assistant(&mut items, at, pos, &rest);
                }
                continue;
            }
            push_assistant(&mut items, at, pos, body.trim_end());
            continue;
        }
        if line.starts_with("```") {
            in_code_fence = true;
            push_assistant(&mut items, at, pos, line);
            continue;
        }
        if let Some(prompt) = line.strip_prefix("you: ") {
            items.push(TimedChatItem { at, activity_pos: pos, item: ChatItem::User(prompt.to_owned()) });
            continue;
        }
        if let Some(prompt) = line.strip_prefix("queued: ") {
            items.push(TimedChatItem {
                at,
                activity_pos: pos,
                item: ChatItem::System { text: format!("Waits for the turn to end: {prompt}"), error: false },
            });
            continue;
        }
        if line.contains("queued message") && line.ends_with("dropped: the session ended") {
            items.push(TimedChatItem {
                at,
                activity_pos: pos,
                item: ChatItem::System { text: line.to_owned(), error: true },
            });
            continue;
        }
        if let Some(plan_line) = is_plan_line(line) {
            if let Some(TimedChatItem { item: ChatItem::Plan(entries), activity_pos, .. }) = items.last_mut() {
                entries.push(plan_line);
                *activity_pos = pos;
            } else {
                items.push(TimedChatItem { at, activity_pos: pos, item: ChatItem::Plan(vec![plan_line]) });
            }
            continue;
        }
        if let Some((summary, done, failed)) = is_tool_line(line) {
            items.push(TimedChatItem { at, activity_pos: pos, item: ChatItem::Tool { summary, done, failed } });
            continue;
        }
        if line.starts_with("waiting for approval") || line.starts_with("Waiting for approval") {
            if !has_pending {
                items.push(TimedChatItem {
                    at,
                    activity_pos: pos,
                    item: ChatItem::System { text: line.to_owned(), error: false },
                });
            }
            continue;
        }
        if let Some((detail, trailing)) = split_blocked_present_mcp_line(line) {
            items.push(TimedChatItem { at, activity_pos: pos, item: ChatItem::PresentMcpBlocked(detail) });
            if let Some(rest) = trailing {
                push_assistant(&mut items, at, pos, &rest);
            }
            continue;
        }
        if let Some(err) = line.strip_prefix("error: ") {
            items.push(TimedChatItem {
                at,
                activity_pos: pos,
                item: ChatItem::System { text: format!("Error: {err}"), error: true },
            });
            continue;
        }
        if line.starts_with("started on ")
            || line.starts_with("resumed ")
            || line.starts_with("approval answered")
            || line.starts_with("approval cancelled")
            || line.starts_with("turn ended:")
            || line.starts_with("mode: ")
            || line == "the agent started a turn on its own"
            || line == "edit allowed by the session mode Accept edits"
            || line == "read-only command allowed by agents.auto_allow_read_only"
            || (line.starts_with("pushed ") && line.contains(" to "))
            || line.starts_with("opened pull request ")
            || line.starts_with("accepted into ")
            || line == "stopped"
        {
            items.push(TimedChatItem {
                at,
                activity_pos: pos,
                item: ChatItem::System { text: line.to_owned(), error: false },
            });
            continue;
        }
        push_assistant(&mut items, at, pos, line);
    }
    items
}

/// Concise human-readable description of an approval request kind for the Agents panel header
/// status (keeps raw shell commands out of the header while the full command stays in chat).
fn approval_kind_summary(kind: &str) -> &'static str {
    match kind {
        "execute" => "run a shell command",
        "edit" => "edit files",
        "delete" => "delete files",
        "read" => "read files",
        "fetch" => "fetch a URL",
        "search" => "search files",
        "move" => "move files",
        "think" => "think",
        _ => "run a tool",
    }
}

impl AgentsPanel {
    pub(crate) fn close_picker(&mut self) {
        self.open_picker = None;
        self.picker_restore_focus = None;
        self.chat_menu = None;
        self.action_menu = None;
    }

    /// The agents of all nodes, one row each, in the order the list shows them.
    fn rows(&self) -> Vec<(String, AgentSnapshot)> {
        self.nodes.iter().flat_map(|n| n.agents.iter().map(|a| (n.name.clone(), a.clone()))).collect()
    }

    fn pending_for(&self, node: &str, agent: &str) -> Vec<PendingView> {
        self.nodes
            .iter()
            .filter(|n| n.name == node)
            .flat_map(|n| n.pending.iter().filter(|p| p.agent == agent).cloned())
            .collect()
    }

    fn node_names(&self) -> Vec<String> {
        self.nodes.iter().map(|n| n.name.clone()).collect()
    }

    /// The kinds and repositories the new-session form can offer: those of the pinned node, or of
    /// every node when "Auto" is chosen.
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

    fn chosen_kind(&self) -> Option<String> {
        let (kinds, _) = self.choices();
        if let Some(k) = &self.form.kind
            && kinds.iter().any(|x| x == k)
        {
            return Some(k.clone());
        }
        kinds.into_iter().next()
    }

    fn chosen_repo(&self) -> Option<String> {
        let (_, repos) = self.choices();
        if let Some(r) = &self.form.repo
            && repos.iter().any(|x| x == r)
        {
            return Some(r.clone());
        }
        repos.into_iter().next()
    }

    fn spawn(&self, work: impl FnOnce(&dyn AgentsConnector) -> Event + Send + 'static) {
        let Some(connector) = self.connector.clone() else { return };
        let tx = self.tx.clone();
        self.in_flight.set(self.in_flight.get() + 1);
        std::thread::spawn(move || {
            let _ = tx.send(work(connector.as_ref()));
        });
    }

    fn selected(&self, cx: &Cx) -> Option<(String, AgentSnapshot)> {
        let w = self.widgets.as_ref()?;
        let rows = self.rows();
        if let Some((node, agent)) = &self.chosen {
            // The chosen session or nothing: while its node does not answer, no other session
            // stands in for it, so a prompt never goes to a session the person did not pick.
            return rows.into_iter().find(|(n, a)| n == node && &a.name == agent);
        }
        if rows.is_empty() {
            return None;
        }
        let i = cx.read(&w.list, |l| l.selected).unwrap_or(0).min(rows.len() - 1);
        rows.into_iter().nth(i)
    }

    /// The chosen session when it is missing from the list because its node did not answer.
    fn chosen_unreachable(&self) -> Option<(&str, &str, Option<&str>)> {
        let (node, agent) = self.chosen.as_ref()?;
        if self.rows().iter().any(|(n, a)| n == node && &a.name == agent) {
            return None;
        }
        let error = self.nodes.iter().find(|n| &n.name == node).and_then(|n| n.error.as_deref());
        Some((node.as_str(), agent.as_str(), error))
    }

    /// Puts the list index on the chosen session after the list changed. The chosen session
    /// stays chosen while its node does not answer; it is forgotten only when its node answers
    /// without it (the session was deleted), and then the nearest row is chosen.
    fn follow_chosen(&mut self, cx: &mut Cx) {
        let Some(w) = self.widgets.as_ref() else { return };
        let list = w.list;
        let rows = self.rows();
        if let Some((node, agent)) = self.chosen.clone() {
            if let Some(idx) = rows.iter().position(|(n, a)| *n == node && a.name == agent) {
                cx.update(&list, |l, _| l.selected = Some(idx));
                return;
            }
            let answered = self.nodes.iter().any(|n| n.name == node && n.error.is_none());
            if !answered {
                cx.update(&list, |l, _| l.selected = None);
                return;
            }
            self.chosen = None;
        }
        let count = rows.len();
        let idx = cx.update(&list, |l, _| {
            l.selected = if count == 0 { None } else { Some(l.selected.unwrap_or(0).min(count - 1)) };
            l.selected
        });
        self.chosen = idx.and_then(|i| rows.get(i)).map(|(n, a)| (n.clone(), a.name.clone()));
    }
}

/// One poll of every node. Nodes are queried in parallel so a slow or restarting remote peer
/// never delays fresh status updates from the local node.
fn poll(
    poll_gen: u64,
    conn: &dyn AgentsConnector,
    watch: Option<(String, String, u64)>,
    present_req: crate::present::PresentPollRequest,
    clock: &ChatClock,
) -> Event {
    let names = conn.nodes();
    let poll_one = |name: String| {
        let mut view = NodeView { name: name.clone(), ..NodeView::default() };
        match conn.call(&name, &AgentRequest::Info) {
            Ok(AgentResponse::Info(info)) => view.info = Some(info),
            Ok(AgentResponse::Error(e)) | Err(e) => view.error = Some(e),
            Ok(_) => view.error = Some("the node answered something else".into()),
        }
        if view.error.is_none() {
            // A list that did not come (a timeout on a busy machine) is a node that did not
            // answer, not a node without sessions: an empty list would read as "the chosen
            // session was deleted" and move the selection to another session.
            match conn.call(&name, &AgentRequest::List) {
                Ok(AgentResponse::Agents(a)) => view.agents = a,
                Ok(AgentResponse::Error(e)) | Err(e) => view.error = Some(e),
                Ok(_) => view.error = Some("the node answered something else to List".into()),
            }
        }
        if view.error.is_none()
            && let Ok(AgentResponse::Approvals(p)) = conn.call(&name, &AgentRequest::Approvals)
        {
            view.pending = p;
        }
        view
    };
    let nodes: Vec<NodeView> = if names.len() <= 1 {
        names.into_iter().map(poll_one).collect()
    } else {
        std::thread::scope(|s| {
            let handles: Vec<_> = names.into_iter().map(|n| s.spawn(move || poll_one(n))).collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        })
    };
    let healthy: BTreeSet<&str> = nodes.iter().filter(|n| n.error.is_none()).map(|n| n.name.as_str()).collect();
    let activity = watch.and_then(|(node, agent, since)| {
        if !healthy.contains(node.as_str()) {
            return None;
        }
        match conn.call(&node, &AgentRequest::ActivityLog { agent: agent.clone(), since }) {
            Ok(AgentResponse::ActivityLog { mut entries, next }) => {
                let fallback = clock.now_unix();
                for e in &mut entries {
                    if e.at == 0 {
                        e.at = fallback;
                    }
                }
                return Some((node, agent, since, entries, next));
            }
            // Never double-wait on a transport/timeout error from a restarting node; only fall back
            // to legacy `Activity` when the node actually answered (e.g. an older node that does
            // not recognize `ActivityLog`).
            Err(_) => return None,
            Ok(_) => {}
        }
        match conn.call(&node, &AgentRequest::Activity { agent: agent.clone(), since }) {
            Ok(AgentResponse::Activity { lines, next }) => {
                let arrived = clock.now_unix();
                let entries = lines.into_iter().map(|text| ActivityEntry { at: arrived, text }).collect();
                Some((node, agent, since, entries, next))
            }
            _ => None,
        }
    });
    let mut present_req = present_req;
    present_req.targets.retain(|(node, _, _, _)| healthy.contains(node.as_str()));
    let present = crate::present::poll_present(conn, present_req);
    Event::Polled { poll_gen, nodes, activity, present }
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

    /// Overrides the wall clock (and optional UTC offset in seconds) used for agent chat timestamps.
    pub fn set_chat_clock(&mut self, now_fn: Arc<dyn Fn() -> u64 + Send + Sync>, tz_offset_secs: Option<i32>) {
        self.agents.clock = ChatClock::fixed(now_fn, tz_offset_secs);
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

    pub(crate) fn agents_delete_dialog_open(&self) -> bool {
        self.agents.delete_dialog.is_some()
    }

    pub(crate) fn agents_picker_open(&self) -> bool {
        self.agents.open_picker.is_some()
            || self.agents.chat_menu.is_some()
            || self.agents.action_menu.is_some()
            || self.agents.delete_dialog.is_some()
            || self.agents.publish_dialog.is_some()
    }

    pub(crate) fn request_agents_poll_now(&mut self) {
        self.agents.next_poll = 0.0;
    }

    /// Forces a fresh poll immediately, superseding any slow in-flight poll from before a node restart.
    fn force_agents_poll_now(&mut self) {
        self.agents.poll_gen = self.agents.poll_gen.wrapping_add(1);
        self.agents.polling = false;
        self.agents.next_poll = 0.0;
    }

    fn agents_say(&mut self, text: impl Into<String>, error: bool) {
        let text = text.into();
        self.say(format!("Agents: {text}"));
        self.agents.message = Some((text, error));
    }

    pub(crate) fn agents_now_unix(&self) -> u64 {
        self.agents.clock.now_unix()
    }

    pub(crate) fn agents_activity_count(&self, node: &str, agent: &str) -> usize {
        self.agents.activity_cache.get(&(node.to_owned(), agent.to_owned())).map_or(0, |(_, entries)| entries.len())
    }

    fn ensure_agent_widgets(&mut self, cx: &mut Cx) {
        if self.agents.widgets.is_none() {
            self.agents.widgets = Some(Widgets {
                name: cx.new_entity(InputState::new("")),
                task: cx.new_entity(InputState::new("")),
                prompt: cx.new_entity(InputState::new("")),
                reject_reason: cx.new_entity(InputState::new("")),
                list: cx.new_entity(ListState { selected: Some(0), ..ListState::default() }),
                chat_scroll: cx.new_entity(ChatScroll::default()),
                chat_selection: cx.new_entity(ChatSelection::default()),
                chat_menu: cx.new_entity(MenuState::default()),
                picker_menu: cx.new_entity(MenuState::default()),
                action_menu: cx.new_entity(MenuState::default()),
                row_touch: cx.new_entity(RowTouch::default()),
                hovered_time: cx.new_entity(None),
                focus_seen: cx.new_entity(None),
            });
        }
    }

    // ---- every frame ----

    fn next_poll_interval(&self, cx: &Cx) -> f64 {
        // Only the session whose chat is followed streams; any other session that works or asks
        // shows its new state within the idle interval.
        let active_watched = self.agents.watched.as_ref().is_some_and(|(node, agent)| {
            self.agents.nodes.iter().filter(|n| &n.name == node).flat_map(|n| n.agents.iter()).any(|a| {
                &a.name == agent
                    && matches!(
                        a.status,
                        AgentStatus::Working | AgentStatus::Starting | AgentStatus::WaitingForApproval
                    )
            })
        });
        if !self.agents.disconnected_nodes.is_empty() {
            RECONNECT_POLL.min(FAST_POLL)
        } else if active_watched || self.pending_ui_actions_count() > 0 {
            FAST_POLL
        } else if self.panel_open(cx, Panel::Agents) || self.any_session_active() {
            POLL
        } else {
            HIDDEN_POLL
        }
    }

    /// Whether a session of any node works, starts or waits for an approval.
    fn any_session_active(&self) -> bool {
        self.agents
            .nodes
            .iter()
            .flat_map(|n| n.agents.iter())
            .any(|a| matches!(a.status, AgentStatus::Working | AgentStatus::Starting | AgentStatus::WaitingForApproval))
    }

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
        // Check whether a touch hold on an Agent sessions row crossed the long-press threshold.
        if let Some(row_touch) = self.agents.widgets.as_ref().map(|w| w.row_touch) {
            let hold = cx.read(&row_touch, |t| t.finger.filter(|_| !t.moved && !t.fired).map(|_| (t.row, t.at)));
            if let Some((row, started)) = hold {
                if now - started >= ROW_LONG_PRESS_SECS {
                    cx.update(&row_touch, |t, _| t.fired = true);
                    let anchor = cx.rect_of(Id::new("agents-list").with(row)).unwrap_or_default();
                    let pos = Rect::new(anchor.x + 24.0, anchor.y + anchor.h * 0.5, 1.0, 1.0);
                    self.open_session_action_menu(cx, SessionActionMenu::Row(row), pos);
                } else {
                    cx.request_frame_at(started + ROW_LONG_PRESS_SECS);
                }
            }
        }
        if self.has_pending_ui_replies() {
            self.agents.next_poll = 0.0;
        }
        // A panel that was just opened does not wait for the slower poll of a closed one.
        let panel_open = self.panel_open(cx, Panel::Agents);
        if panel_open && !std::mem::replace(&mut self.agents.panel_was_open, panel_open) {
            self.force_agents_poll_now();
        }
        if !self.agents.polling && now >= self.agents.next_poll {
            self.agents.polling = true;
            self.agents.poll_started = now;
            self.agents.next_poll = now + self.next_poll_interval(cx);
            let poll_gen = self.agents.poll_gen;
            let watch_key = self.agents.watched.clone().or_else(|| self.agents.selected(cx).map(|(n, a)| (n, a.name)));
            let watch = watch_key.map(|(n, a)| {
                let since = self.agents.activity_cache.get(&(n.clone(), a.clone())).map_or(0, |(next, _)| *next);
                (n, a, since)
            });
            let present_req = self.present_poll_request(cx);
            let clock = self.agents.clock.clone();
            self.agents.spawn(move |conn| poll(poll_gen, conn, watch, present_req, &clock));
        }
        // Every wake-up is a whole frame, and a frame with a long chat is not cheap: wake for
        // what is awaited and not on a fixed beat. An action's answer is read soon, a poll's
        // answer when the next poll is due (later again when the node is slow), and an idle
        // panel only when the next poll is due.
        let actions_waiting = self.agents.in_flight.get() > usize::from(self.agents.polling);
        let wake = if self.has_pending_ui_replies() || actions_waiting {
            now + 0.05
        } else if self.agents.polling {
            let interval = self.next_poll_interval(cx);
            let due = self.agents.poll_started + interval;
            let due = if interval >= POLL { crate::services::on_beat(due) } else { due };
            if due > now { due } else { now + 0.1 }
        } else {
            crate::services::on_beat(self.agents.next_poll.max(now + 0.01))
        };
        cx.request_frame_at(wake);
    }

    fn on_agents_event(&mut self, cx: &mut Cx, event: Event) {
        self.agents.in_flight.set(self.agents.in_flight.get().saturating_sub(1));
        match event {
            Event::Polled { poll_gen, nodes, activity, present } => {
                if poll_gen < self.agents.poll_gen {
                    for (node, agent, ids) in present.delivered_replies {
                        self.ack_ui_action_replies(&node, &agent, &ids);
                    }
                    return;
                }
                self.agents.polling = false;
                self.agents.polled_once = true;
                // Detect nodes that went offline or restarted so their sessions immediately reflect
                // `Stopped` and their activity caches resync from the restarted host.
                let prev_live: BTreeSet<(String, String)> = self
                    .agents
                    .nodes
                    .iter()
                    .flat_map(|n| {
                        n.agents
                            .iter()
                            .filter(|a| a.status != AgentStatus::Stopped || a.version > 0)
                            .map(|a| (n.name.clone(), a.name.clone()))
                    })
                    .collect();
                let new_names: BTreeSet<String> = nodes.iter().map(|n| n.name.clone()).collect();
                for old in &self.agents.nodes {
                    if !new_names.contains(&old.name) {
                        self.agents.disconnected_nodes.insert(old.name.clone());
                    }
                }
                let mut resync_activity = false;
                for n in &nodes {
                    if n.error.is_some() {
                        self.agents.disconnected_nodes.insert(n.name.clone());
                        continue;
                    }
                    if self.agents.disconnected_nodes.remove(&n.name) {
                        self.agents.activity_cache.retain(|(node, _), _| node != &n.name);
                        resync_activity = true;
                    }
                    for a in &n.agents {
                        let key = (n.name.clone(), a.name.clone());
                        if a.status == AgentStatus::Stopped {
                            self.withdraw_all_ui_actions_for(cx, &n.name, &a.name);
                        }
                        if a.status == AgentStatus::Stopped && a.version == 0 && prev_live.contains(&key) {
                            self.agents.activity_cache.remove(&key);
                            resync_activity = true;
                        }
                    }
                }
                let mut fresh = Vec::new();
                for n in &nodes {
                    for p in &n.pending {
                        if self.agents.known_requests.insert((n.name.clone(), p.id)) {
                            fresh.push(format!("{} asks: {}", p.agent, p.title));
                        }
                    }
                }
                self.agents.nodes = nodes;
                if !self.agents.nodes.is_empty()
                    && let Some(pending) = self.agents.pending_start.take()
                {
                    self.launch_agent(pending);
                }
                for line in fresh {
                    // The status line is read aloud by assistive technology and shown in the top bar.
                    self.say(format!("Agent request: {line}"));
                }
                let rows = self.agents.rows();
                if let Some(target) = self.agents.pending_select.clone()
                    && let Some(idx) = rows.iter().position(|(_, a)| a.name == target)
                {
                    self.agents.pending_select = None;
                    if let Some(w) = &self.agents.widgets {
                        cx.update(&w.list, |l, _| l.selected = Some(idx));
                        cx.update(&w.chat_scroll, |s, _| *s = ChatScroll::default());
                    }
                    self.agents.chosen = rows.get(idx).map(|(n, a)| (n.clone(), a.name.clone()));
                    self.agents.creating = false;
                }
                // The selection follows the chosen session when sessions appear or disappear.
                self.agents.follow_chosen(cx);
                if !resync_activity && let Some((node, agent, since, entries, next)) = activity {
                    let slot = self.agents.activity_cache.entry((node, agent)).or_insert_with(|| (0, Vec::new()));
                    if next < slot.0 {
                        // The host restarted with a shorter activity log: reset and re-fetch from 0.
                        slot.0 = 0;
                        slot.1.clear();
                        resync_activity = true;
                    } else if since == slot.0 {
                        slot.0 = next;
                        slot.1.extend(entries);
                        let excess = slot.1.len().saturating_sub(200);
                        slot.1.drain(..excess);
                    } else {
                        // Cursor moved while this poll was in flight: trigger an immediate poll at the current cursor.
                        resync_activity = true;
                    }
                }
                // Keep the watched session aligned with the selected session while preserving cached entries.
                if let Some((node, snap)) = self.agents.selected(cx) {
                    self.agents.watched = Some((node, snap.name));
                } else {
                    self.agents.watched = None;
                }
                self.on_present_polled(cx, present);
                if resync_activity || self.needs_initial_present_poll(cx) || self.has_pending_ui_replies() {
                    self.agents.next_poll = 0.0;
                } else {
                    // One interval after this poll started: the frame that reads the answer
                    // starts the next poll as well.
                    self.agents.next_poll = self.agents.poll_started + self.next_poll_interval(cx);
                }
                cx.notify();
            }
            Event::SessionStopped { node, agent, error } => {
                if let Some(snap) = self
                    .agents
                    .nodes
                    .iter_mut()
                    .find(|n| n.name == node)
                    .and_then(|n| n.agents.iter_mut().find(|a| a.name == agent))
                {
                    snap.status = AgentStatus::Stopped;
                    snap.version = 0;
                }
                self.withdraw_all_ui_actions_for(cx, &node, &agent);
                self.agents.activity_cache.remove(&(node, agent));
                self.agents_say(error, true);
                self.force_agents_poll_now();
                cx.notify();
            }
            Event::PromptRefused { node, agent, text, error } => {
                // Only into an empty field of the same session: never over what was typed since.
                let same = self.agents.selected(cx).is_some_and(|(n, a)| n == node && a.name == agent);
                if same && let Some(state) = self.agents.widgets.as_ref().map(|w| w.prompt) {
                    if text_of(cx, &state).is_empty() {
                        cx.update(&state, |s, _| *s = InputState::new(&text));
                    }
                    self.agents_say(format!("{error}; the message stays in the field until the turn ends"), true);
                } else {
                    self.agents_say(format!("{error}; the message was not sent: {text}"), true);
                }
                self.force_agents_poll_now();
                cx.notify();
            }
            Event::Done { said, close_review } => {
                match said {
                    Ok(m) if !m.is_empty() => self.agents_say(m, false),
                    Ok(_) => {}
                    Err(e) => self.agents_say(e, true),
                }
                if close_review {
                    self.close_review(cx);
                }
                self.force_agents_poll_now();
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
                    publish: None,
                });
                self.request_publish_info(node.clone(), agent.clone(), None);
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
            Event::DeleteInfoLoaded { node, agent, info } => {
                if let Some(DeleteDialog::Single { node: d_node, agent: d_agent, branch, running, branch_info, .. }) =
                    &mut self.agents.delete_dialog
                    && *d_node == node
                    && *d_agent == agent
                {
                    *branch = info.branch;
                    *running = info.running;
                    *branch_info = Some((info.base, info.unmerged_commits));
                }
                cx.notify();
            }
            Event::PublishInfoLoaded { node, agent, result } => {
                self.on_publish_info(node, agent, result);
                cx.notify();
            }
            Event::Published { node, agent, said, pull_request } => {
                self.on_published(node, agent, said, pull_request);
                cx.notify();
            }
        }
    }

    // ---- messages ----

    pub(crate) fn agents_action(&mut self, cx: &mut Cx, msg: AgentsMsg) {
        self.ensure_agent_widgets(cx);
        match msg {
            AgentsMsg::SelectSession { node, agent } => {
                let row = self.agents.rows().iter().position(|(n, a)| *n == node && a.name == agent);
                match row {
                    Some(i) => self.agents_action(cx, AgentsMsg::Select(i)),
                    None => {
                        self.agents.close_picker();
                        self.agents.message = Some((format!("Session {agent} on {node} is gone"), true));
                    }
                }
            }
            AgentsMsg::Select(i) => {
                let restore = self.agents.picker_restore_focus.take();
                self.agents.open_picker = None;
                self.select_agent_index(cx, i);
                self.show_panel(cx, Panel::Agents);
                if let Some(id) = restore {
                    cx.request_focus(id);
                }
            }
            AgentsMsg::Highlight(i) => {
                self.agents.close_picker();
                self.select_agent_index(cx, i);
            }
            AgentsMsg::OpenPending => {
                self.show_agents(cx);
                self.agents.close_picker();
                self.agents.creating = false;
                let rows = self.agents.rows();
                let target = rows
                    .iter()
                    .position(|(node, snap)| {
                        !self.agents.pending_for(node, &snap.name).is_empty()
                            || !self.pending_ui_actions_for(node, &snap.name).is_empty()
                            || snap.status == AgentStatus::WaitingForApproval
                    })
                    .or_else(|| (!rows.is_empty()).then_some(0));
                if let Some(idx) = target {
                    self.select_agent_index(cx, idx);
                }
            }
            AgentsMsg::Decide { node, id, allow } => {
                if self.agents.reject_reason_for.as_ref().is_some_and(|(n, i)| *n == node && *i == id) {
                    self.agents.reject_reason_for = None;
                }
                self.decide(&node, id, allow, None);
            }
            AgentsMsg::AskRejectReason { node, id } => {
                if let Some(state) = self.agents.widgets.as_ref().map(|w| w.reject_reason) {
                    cx.update(&state, |s, _| *s = InputState::new(""));
                }
                self.agents.reject_reason_for = Some((node, id));
                cx.request_focus(Id::new("req-reason").with(id));
            }
            AgentsMsg::RejectWithReason { node, id } => {
                let reason = self.agents.widgets.as_ref().map(|w| w.reject_reason).map(|state| text_of(cx, &state));
                if let Some(state) = self.agents.widgets.as_ref().map(|w| w.reject_reason) {
                    cx.update(&state, |s, _| *s = InputState::new(""));
                }
                self.agents.reject_reason_for = None;
                self.decide(&node, id, false, reason);
            }
            AgentsMsg::CancelRejectReason => {
                if let Some((_, id)) = self.agents.reject_reason_for.take() {
                    cx.request_focus(Id::new("req-reject-why").with(id));
                }
            }
            AgentsMsg::Proposal { node, id } => self.open_proposal(cx, &node, id),
            AgentsMsg::ToggleCreate => {
                self.agents.close_picker();
                if self.agents.creating && self.panel_open(cx, Panel::Agents) {
                    self.agents.creating = false;
                } else {
                    self.agents.creating = true;
                    self.show_panel(cx, Panel::Agents);
                }
            }
            AgentsMsg::StartNew => {
                self.agents.close_picker();
                self.agents.creating = true;
                self.show_panel(cx, Panel::Agents);
                cx.request_focus(Id::new("agent-new-prompt"));
            }
            AgentsMsg::CancelCreate => {
                self.agents.close_picker();
                self.agents.creating = false;
            }
            AgentsMsg::ToggleMore => {
                self.agents.close_picker();
                self.agents.form.more = !self.agents.form.more;
            }
            AgentsMsg::OpenPicker(kind, anchor) => {
                self.menu = None;
                if self.agents.open_picker.is_some_and(|(k, _)| k == kind) {
                    self.agents.close_picker();
                } else {
                    if self.agents.open_picker.is_none() {
                        self.agents.picker_restore_focus = cx.focused_id();
                    }
                    self.agents.open_picker = Some((kind, anchor));
                    let now = cx.now();
                    if let Some(w) = &self.agents.widgets {
                        cx.update(&w.picker_menu, |m, _| *m = MenuState::opened(now));
                    }
                    cx.request_focus(Id::new("agents-picker-menu"));
                }
            }
            AgentsMsg::ClosePicker => {
                self.agents.open_picker = None;
                if let Some(id) = self.agents.picker_restore_focus.take() {
                    cx.request_focus(id);
                }
            }
            AgentsMsg::PickNode(node) => {
                self.agents.form.node = node;
                // Keep chosen kind/repo if still valid on the newly selected node, else default.
                self.agents.form.kind = self.agents.chosen_kind();
                self.agents.form.repo = self.agents.chosen_repo();
                self.agents.open_picker = None;
                if let Some(id) = self.agents.picker_restore_focus.take() {
                    cx.request_focus(id);
                }
            }
            AgentsMsg::PickKind(kind) => {
                self.agents.form.kind = Some(kind);
                self.agents.open_picker = None;
                if let Some(id) = self.agents.picker_restore_focus.take() {
                    cx.request_focus(id);
                }
            }
            AgentsMsg::PickRepo(repo) => {
                self.agents.form.repo = Some(repo);
                self.agents.open_picker = None;
                if let Some(id) = self.agents.picker_restore_focus.take() {
                    cx.request_focus(id);
                }
            }
            AgentsMsg::SetMode(mode) => {
                self.agents.open_picker = None;
                if let Some(id) = self.agents.picker_restore_focus.take() {
                    cx.request_focus(id);
                }
                self.set_agent_mode(cx, mode);
            }
            AgentsMsg::Start => self.start_agent(cx),
            AgentsMsg::Resume { node, agent } => self.resume_agent(cx, &node, &agent),
            AgentsMsg::Prompt => self.prompt_agent(cx),
            AgentsMsg::Cancel => {
                self.simple_agent_action(cx, "cancelled the turn of", |agent| AgentRequest::Cancel { agent })
            }
            AgentsMsg::Stop => self.simple_agent_action(cx, "stopped", |agent| AgentRequest::Stop { agent }),
            AgentsMsg::Review => self.open_review(cx),
            AgentsMsg::CloseReview => self.close_review(cx),
            AgentsMsg::Accept => self.accept_review(),
            AgentsMsg::CopyText { text, notice } => {
                cx.set_clipboard(text);
                self.say(notice);
            }
            AgentsMsg::OpenChatMenu { anchor, selected_text, full_message, target_id, text_len } => {
                self.menu = None;
                self.agents.open_picker = None;
                self.agents.picker_restore_focus = None;
                self.agents.chat_menu =
                    Some(ChatContextMenu { anchor, selected_text, full_message, target_id, text_len });
                let now = cx.now();
                if let Some(w) = &self.agents.widgets {
                    cx.update(&w.chat_menu, |m, _| *m = MenuState::opened(now));
                }
                cx.request_focus(Id::new("agent-chat-menu"));
            }
            AgentsMsg::CloseChatMenu => {
                if let Some(cm) = self.agents.chat_menu.take() {
                    cx.request_focus(cm.target_id);
                }
            }
            AgentsMsg::SelectAllChat { target_id, text_len } => {
                self.agents.chat_menu = None;
                if let Some(w) = &self.agents.widgets {
                    cx.update(&w.chat_selection, |s, _| s.select_all(target_id, text_len));
                }
                cx.request_focus(target_id);
            }
            AgentsMsg::OpenPresentMcpDocs => {
                self.open_present_mcp_docs(cx);
            }
            AgentsMsg::OpenRowMenu { index, anchor } => {
                self.open_session_action_menu(cx, SessionActionMenu::Row(index), anchor);
            }
            AgentsMsg::OpenSessionsMenu(anchor) => {
                self.open_session_action_menu(cx, SessionActionMenu::SessionsHeader, anchor);
            }
            AgentsMsg::OpenChatHeaderMenu(anchor) => {
                self.open_session_action_menu(cx, SessionActionMenu::ChatHeader, anchor);
            }
            AgentsMsg::CloseActionMenu => {
                self.agents.action_menu = None;
                if let Some(id) = self.agents.picker_restore_focus.take() {
                    cx.request_focus(id);
                }
            }
            AgentsMsg::RequestDelete { node, agent } => {
                self.open_delete_session_dialog(cx, &node, &agent);
            }
            AgentsMsg::RequestDeleteAllFinished => {
                self.open_delete_all_finished_dialog(cx);
            }
            AgentsMsg::ToggleDeleteBranch => {
                if let Some(DeleteDialog::Single { delete_branch, .. }) = &mut self.agents.delete_dialog {
                    *delete_branch = !*delete_branch;
                }
            }
            AgentsMsg::ConfirmDelete => {
                self.confirm_delete_sessions(cx);
            }
            AgentsMsg::CancelDelete => {
                self.agents.delete_dialog = None;
                if let Some(id) = self.agents.delete_restore_focus.take() {
                    cx.request_focus(id);
                }
            }
            AgentsMsg::RequestPublish(action) => self.open_publish_dialog(cx, action),
            AgentsMsg::PickPublishRemote(remote) => self.pick_publish_remote(remote),
            AgentsMsg::ConfirmPublish => self.confirm_publish(cx),
            AgentsMsg::CancelPublish => self.cancel_publish(cx),
        }
        cx.notify();
    }

    fn open_session_action_menu(&mut self, cx: &mut Cx, target: SessionActionMenu, anchor: Rect) {
        self.menu = None;
        self.agents.open_picker = None;
        self.agents.chat_menu = None;
        if self.agents.action_menu.is_none() {
            self.agents.picker_restore_focus = cx.focused_id();
        }
        self.agents.action_menu = Some((target, anchor));
        let now = cx.now();
        if let Some(w) = &self.agents.widgets {
            cx.update(&w.action_menu, |m, _| *m = MenuState::opened(now));
        }
        cx.request_focus(Id::new("agent-action-menu"));
    }

    fn open_delete_session_dialog(&mut self, cx: &mut Cx, node: &str, agent: &str) {
        self.agents.close_picker();
        let Some((_, snap)) = self.agents.rows().into_iter().find(|(n, a)| n == node && a.name == agent) else {
            return;
        };
        let display = session_title(&snap).to_owned();
        let running = is_session_running(&snap.status);
        self.agents.delete_restore_focus = cx.focused_id();
        self.agents.delete_dialog = Some(DeleteDialog::Single {
            node: node.to_owned(),
            agent: snap.name.clone(),
            display,
            branch: snap.branch.clone(),
            running,
            branch_info: None,
            delete_branch: false,
        });
        cx.request_focus(Id::new("agent-delete-cancel"));
        let (node_q, agent_q) = (node.to_owned(), snap.name);
        self.agents.spawn(move |conn| match conn.call(&node_q, &AgentRequest::DeleteInfo { agent: agent_q.clone() }) {
            Ok(AgentResponse::DeleteInfo(info)) => Event::DeleteInfoLoaded { node: node_q, agent: agent_q, info },
            _ => Event::Done { said: Ok(String::new()), close_review: false },
        });
    }

    fn open_delete_all_finished_dialog(&mut self, cx: &mut Cx) {
        self.agents.close_picker();
        let targets: Vec<(String, String, String, String)> = self
            .agents
            .rows()
            .into_iter()
            .filter(|(_, a)| !is_session_running(&a.status))
            .map(|(node, a)| {
                let display = session_title(&a).to_owned();
                (node, a.name, display, a.branch)
            })
            .collect();
        if targets.is_empty() {
            self.agents_say("no finished sessions to delete", false);
            return;
        }
        self.agents.delete_restore_focus = cx.focused_id();
        self.agents.delete_dialog = Some(DeleteDialog::AllFinished { targets });
        cx.request_focus(Id::new("agent-delete-cancel"));
    }

    fn confirm_delete_sessions(&mut self, cx: &mut Cx) {
        let Some(dlg) = self.agents.delete_dialog.take() else { return };
        if let Some(id) = self.agents.delete_restore_focus.take() {
            cx.request_focus(id);
        }
        match dlg {
            DeleteDialog::Single { node, agent, display, delete_branch, .. } => {
                self.agents.activity_cache.remove(&(node.clone(), agent.clone()));
                if self.agents.watched.as_ref() == Some(&(node.clone(), agent.clone())) {
                    self.agents.watched = None;
                }
                if self.agents.review.as_ref().is_some_and(|r| r.node == node && r.agent == agent) {
                    self.close_review(cx);
                }
                self.agents_say(format!("deleting {display}..."), false);
                self.agents.spawn(move |conn| Event::Done {
                    said: said(conn.call(&node, &AgentRequest::Delete { agent, delete_branch }), |r| match r {
                        AgentResponse::Deleted(d) => Some(if d.branch_deleted {
                            format!("deleted {display} and branch {}", d.branch)
                        } else {
                            format!("deleted {display} (kept branch {})", d.branch)
                        }),
                        AgentResponse::Done => Some(format!("deleted {display}")),
                        _ => None,
                    }),
                    close_review: false,
                });
            }
            DeleteDialog::AllFinished { targets } => {
                for (node, agent, _, _) in &targets {
                    self.agents.activity_cache.remove(&(node.clone(), agent.clone()));
                    if self.agents.watched.as_ref() == Some(&(node.clone(), agent.clone())) {
                        self.agents.watched = None;
                    }
                    if self.agents.review.as_ref().is_some_and(|r| r.node == *node && r.agent == *agent) {
                        self.close_review(cx);
                    }
                }
                let total = targets.len();
                self.agents_say(
                    format!("deleting {total} finished {}...", if total == 1 { "session" } else { "sessions" }),
                    false,
                );
                self.agents.spawn(move |conn| {
                    let mut ok = 0usize;
                    let mut first_err: Option<String> = None;
                    for (node, agent, display, _) in targets {
                        match conn.call(&node, &AgentRequest::Delete { agent, delete_branch: false }) {
                            Ok(AgentResponse::Deleted(_) | AgentResponse::Done) => ok += 1,
                            Ok(AgentResponse::Error(e)) | Err(e) => {
                                if first_err.is_none() {
                                    first_err = Some(format!("{display}: {e}"));
                                }
                            }
                            Ok(_) => {
                                if first_err.is_none() {
                                    first_err = Some(format!("{display}: unexpected answer"));
                                }
                            }
                        }
                    }
                    let said = match first_err {
                        Some(err) if ok == 0 => Err(err),
                        Some(err) => Err(format!("deleted {ok} of {total} finished sessions; {err}")),
                        None => Ok(format!("deleted {ok} finished {}", if ok == 1 { "session" } else { "sessions" })),
                    };
                    Event::Done { said, close_review: false }
                });
            }
        }
    }

    fn select_agent_index(&mut self, cx: &mut Cx, i: usize) {
        self.agents.creating = false;
        self.agents.chat_menu = None;
        if let Some(w) = &self.agents.widgets {
            cx.update(&w.list, |l, _| l.selected = Some(i));
            cx.update(&w.chat_scroll, |s, _| *s = ChatScroll::default());
            cx.update(&w.chat_selection, |s, _| s.clear());
        }
        self.agents.chosen = self.agents.rows().get(i).map(|(n, a)| (n.clone(), a.name.clone()));
        if let Some((node, snap)) = self.agents.selected(cx) {
            let key = (node, snap.name);
            if self.agents.watched.as_ref() != Some(&key) {
                self.agents.watched = Some(key);
                self.agents.next_poll = 0.0;
            }
        }
    }

    /// The commands of the table that belong here. `true` when `id` was one of them.
    pub(crate) fn agents_command(&mut self, cx: &mut Cx, id: &str) -> bool {
        match id {
            "view.agent_sessions" => {
                if self.panel_open(cx, Panel::AgentSessions) {
                    self.hide_panel(cx, Panel::AgentSessions);
                } else {
                    self.show_agent_sessions(cx);
                }
            }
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

    fn open_present_mcp_docs(&mut self, cx: &mut Cx) {
        if let Some(slot) = self.slots.get(self.active)
            && let Ok(bytes) = slot.ws.read(std::path::Path::new("docs/agents.md"))
            && let Ok(text) = String::from_utf8(bytes)
            && let Some(line_idx) =
                text.lines().position(|l| l.trim() == "## Editor tools when the organization blocks client MCP servers")
        {
            self.show_panel(cx, Panel::Editor);
            self.open_at(cx, "docs/agents.md", line_idx, 0);
            return;
        }
        self.handle_web(cx, crate::web_panel::WebMsg::OpenExternal(PRESENT_MCP_DOCS_URL.to_owned()));
    }

    /// Shows the Agent sessions panel and moves the focus into it.
    pub(crate) fn show_agent_sessions(&mut self, cx: &mut Cx) {
        self.show_panel(cx, Panel::AgentSessions);
        self.focus_panel(cx, Panel::AgentSessions);
        self.ensure_agent_widgets(cx);
        self.agents.next_poll = 0.0;
    }

    /// Shows the Agents chat panel and moves the focus into it.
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

    /// Allows or rejects a waiting request. A rejection with a `reason` also sends the reason to
    /// the agent as a message: ACP's answer to a permission request has no field for it. The node
    /// hands the message to the agent when the rejected turn ends, or at once when it has ended.
    fn decide(&mut self, node: &str, id: u64, allow: bool, reason: Option<String>) {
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
        let action_summary = approval_kind_summary(&view.kind);
        self.agents.known_requests.insert((node.clone(), id));
        // The inline approval goes away at once; the next poll confirms.
        if let Some(n) = self.agents.nodes.iter_mut().find(|n| n.name == node) {
            n.pending.retain(|p| p.id != id);
        }
        let reason = reason.map(|r| r.trim().to_owned()).filter(|r| !r.is_empty()).filter(|_| !allow);
        let (agent, title) = (view.agent.clone(), view.title.clone());
        self.agents.spawn(move |conn| {
            let decided =
                said(conn.call(&node, &AgentRequest::Decide { signed }), |_| Some(format!("{what}: {action_summary}")));
            let Some(reason) = reason else { return Event::Done { said: decided, close_review: false } };
            let decided = match decided {
                Ok(m) => m,
                Err(e) => return Event::Done { said: Err(e), close_review: false },
            };
            let text = format!("I rejected your request \"{title}\". Reason: {reason}");
            let sent = said(conn.call(&node, &AgentRequest::Prompt { agent, text }), |_| {
                Some(format!("{decided}; the reason goes to the agent"))
            })
            .map_err(|e| format!("{decided}; the reason did not reach the agent: {e}"));
            Event::Done { said: sent, close_review: false }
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
            publish: None,
        });
    }

    fn start_agent(&mut self, cx: &mut Cx) {
        let Some((name_state, task_state)) = self.agents.widgets.as_ref().map(|w| (w.name, w.task)) else { return };
        let (custom_name, task) = (text_of(cx, &name_state), text_of(cx, &task_state));
        if custom_name.is_empty() && task.is_empty() {
            return self.agents_say("write a prompt first", true);
        }
        let pending = PendingStart {
            custom_name,
            task,
            node: self.agents.form.node.clone(),
            kind: self.agents.form.kind.clone(),
            repo: self.agents.form.repo.clone(),
        };
        if self.agents.chosen_kind().is_none() || self.agents.chosen_repo().is_none() {
            if !self.agents.polled_once {
                clear(cx, &name_state);
                clear(cx, &task_state);
                self.agents.creating = false;
                self.agents.close_picker();
                self.agents.pending_start = Some(pending);
                self.agents.next_poll = 0.0;
                return self.agents_say("waiting for a node to start session...", false);
            }
            return self.agents_say("no node offers an agent and a repository yet", true);
        }
        clear(cx, &name_state);
        clear(cx, &task_state);
        self.agents.creating = false;
        self.agents.close_picker();
        self.launch_agent(pending);
    }

    fn launch_agent(&mut self, pending: PendingStart) {
        let existing: Vec<String> = self.agents.rows().into_iter().map(|(_, a)| a.name).collect();
        let (name, title) = if pending.custom_name.is_empty() {
            (derive_session_name(&pending.task, &existing), derive_session_title(&pending.task))
        } else if worktree::validate_name(&pending.custom_name).is_ok() {
            let title = derive_session_title(&pending.custom_name).filter(|t| t != &pending.custom_name);
            (pending.custom_name, title)
        } else {
            let title = derive_session_title(&pending.custom_name);
            (derive_session_name(&pending.custom_name, &existing), title)
        };
        let display = title.clone().unwrap_or_else(|| name.clone());
        let (kinds, repos) = self.agents.choices();
        let kind = pending.kind.filter(|k| kinds.contains(k)).or_else(|| kinds.into_iter().next());
        let repo = pending.repo.filter(|r| repos.contains(r)).or_else(|| repos.into_iter().next());
        let (Some(kind), Some(repo)) = (kind, repo) else {
            return self.agents_say("no node offers an agent and a repository yet", true);
        };
        let pinned = pending.node;
        let spec =
            StartSpec { name: name.clone(), kind, repo: repo.clone(), base: String::new(), task: pending.task, title };
        self.agents.pending_select = Some(name);
        self.agents_say(format!("starting {display} in {repo}..."), false);
        self.agents.spawn(move |conn| {
            let node = match pinned {
                Some(n) => n,
                None => match conn.place(&spec.repo) {
                    Ok(n) => n,
                    Err(e) => return Event::Done { said: Err(e), close_review: false },
                },
            };
            Event::Done {
                said: said(conn.call(&node, &AgentRequest::Start(spec)), |_| {
                    Some(format!("started {display} on {node}"))
                }),
                close_review: false,
            }
        });
    }

    fn resume_agent(&mut self, cx: &mut Cx, node: &str, agent: &str) {
        self.agents.close_picker();
        let rows = self.agents.rows();
        let display = rows
            .iter()
            .position(|(n, a)| n == node && a.name == agent)
            .map(|idx| {
                let title = session_title(&rows[idx].1).to_owned();
                self.select_agent_index(cx, idx);
                self.show_panel(cx, Panel::Agents);
                title
            })
            .unwrap_or_else(|| agent.to_owned());
        self.agents_say(format!("resuming {display}..."), false);
        let (node, agent) = (node.to_owned(), agent.to_owned());
        self.agents.spawn(move |conn| Event::Done {
            said: said(conn.call(&node, &AgentRequest::Resume { agent, kind: None }), |r| match r {
                AgentResponse::Resumed { loaded_conversation: true } => Some(format!("resumed {display}")),
                AgentResponse::Resumed { loaded_conversation: false } => {
                    Some(format!("resumed {display} (new conversation)"))
                }
                AgentResponse::Done => Some(format!("resumed {display}")),
                _ => None,
            }),
            close_review: false,
        });
    }

    fn prompt_agent(&mut self, cx: &mut Cx) {
        let Some((node, snap)) = self.agents.selected(cx) else {
            return self.agents_say("select an agent first", true);
        };
        let Some((state, scroll)) = self.agents.widgets.as_ref().map(|w| (w.prompt, w.chat_scroll)) else { return };
        let prompt = text_of(cx, &state);
        if prompt.is_empty() {
            return;
        }
        clear(cx, &state);
        let sent = prompt.clone();
        cx.update(&scroll, |s, _| s.pinned_bottom = true);
        let name = snap.name.clone();
        let display = session_title(&snap).to_owned();
        self.agents.spawn(move |conn| {
            let res = said(conn.call(&node, &AgentRequest::Prompt { agent: name.clone(), text: sent }), |_| {
                Some(format!("sent a prompt to {display}"))
            });
            match res {
                Err(error) if error.contains("is stopped; resume it first") => {
                    Event::SessionStopped { node, agent: name, error }
                }
                Err(error) if error.contains("a prompt is already running") => {
                    Event::PromptRefused { node, agent: name, text: prompt, error }
                }
                said => Event::Done { said, close_review: false },
            }
        });
    }

    fn set_agent_mode(&mut self, cx: &mut Cx, mode: SessionMode) {
        let Some((node, snap)) = self.agents.selected(cx) else {
            return self.agents_say("select an agent first", true);
        };
        if snap.mode == Some(mode) {
            return;
        }
        let display = session_title(&snap).to_owned();
        let request = AgentRequest::SetMode { agent: snap.name, mode };
        self.agents.spawn(move |conn| Event::Done {
            said: said(conn.call(&node, &request), |_| Some(format!("{display}: mode {}", mode.label()))),
            close_review: false,
        });
    }

    fn simple_agent_action(&mut self, cx: &mut Cx, past: &'static str, request: impl FnOnce(String) -> AgentRequest) {
        let Some((node, snap)) = self.agents.selected(cx) else {
            return self.agents_say("select an agent first", true);
        };
        let display = session_title(&snap).to_owned();
        let name = snap.name;
        let request = request(name);
        self.agents.spawn(move |conn| Event::Done {
            said: said(conn.call(&node, &request), |_| Some(format!("{past} {display}"))),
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

    // ---- badges & status ----

    pub(crate) fn pending_approvals_count(&self) -> usize {
        self.agents.nodes.iter().map(|n| n.pending.len()).sum::<usize>() + self.pending_ui_actions_count()
    }

    pub(crate) fn agents_counter(&self) -> Option<String> {
        let n = self.pending_approvals_count();
        (n > 0).then(|| format!("{n} to answer"))
    }

    /// The badge in the status bar: waiting requests first, then the agents at work.
    pub(crate) fn agents_line(&self) -> Option<String> {
        let waiting = self.pending_approvals_count();
        if waiting > 0 {
            return Some(format!("Agents: {waiting} {} to answer", if waiting == 1 { "request" } else { "requests" }));
        }
        let working = self.agents.rows().iter().filter(|(_, a)| a.status == AgentStatus::Working).count();
        (working > 0).then(|| format!("Agents: {working} working"))
    }

    // ---- view ----

    pub(crate) fn agent_sessions_parts(&self, cx: &mut Cx) -> (PanelHeader, Element) {
        let t = cx.theme.clone();
        let q = self.queue;
        let mut header =
            PanelHeader::new("Agent sessions").icon(extra_icon_sized(ExtraIcon::ListBullets, t.text, SIZE_SMALL));
        if self.agents.connector.is_some() {
            let actions_id = Id::new("agent-sessions-actions");
            let open = matches!(self.agents.action_menu, Some((SessionActionMenu::SessionsHeader, _)));
            let btn = icon_button(
                cx,
                actions_id,
                "Agent sessions actions",
                24.0,
                None,
                icon_sized(Icon::Dots, t.text_muted, SIZE_SMALL),
                move |cx| {
                    let anchor = cx.rect_of(actions_id).unwrap_or_default();
                    send(cx, q, Msg::Agents(AgentsMsg::OpenSessionsMenu(anchor)));
                },
            )
            .access(Access::new(Role::Button).label("Agent sessions actions").has_popup().expanded(open));
            header = header.action(btn);
        }
        (header, self.agent_sessions_body(cx))
    }

    pub(crate) fn agents_parts(&self, cx: &mut Cx) -> (PanelHeader, Element) {
        if !self.agents.panel_was_open {
            // The panel was just opened in this frame: the next one asks the nodes at once.
            cx.request_frame_at(cx.now());
        }
        let t = cx.theme.clone();
        let mut header = PanelHeader::new("Agents").icon(icon_sized(Icon::Agents, t.text, SIZE_SMALL));
        if let Some(c) = self.agents_counter() {
            header = header.counter(c);
        }
        if let Some((msg, is_err)) = &self.agents.message {
            header = header.status(
                text(msg, t.small_mono(), if *is_err { t.note } else { t.text_muted })
                    .access(Access::new(Role::Status).label("Agent status").value(msg.clone()).live(Live::Polite)),
            );
        }
        (header, self.agents_body(cx))
    }

    /// Top-level dropdown menu overlay for the session switcher, new-session pickers, and chat
    /// message context menu.
    pub(crate) fn agents_picker_popup(&self, cx: &mut Cx) -> Option<Element> {
        let w = self.agents.widgets.as_ref()?;
        let q = self.queue;
        if let Some((kind, anchor)) = self.agents.open_picker {
            let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Agents(AgentsMsg::ClosePicker)));
            let items: Vec<MenuItem> = match kind {
                AgentPicker::Session => {
                    let rows = self.agents.rows();
                    let selected = cx.read(&w.list, |l| l.selected);
                    let mut list: Vec<MenuItem> = rows
                        .iter()
                        .enumerate()
                        .map(|(i, (node, a))| {
                            let status = status_word(&a.status);
                            let pending_n = self.agents.pending_for(node, &a.name).len().max(a.pending_approvals);
                            let hint =
                                if pending_n > 0 { format!("{pending_n}! · {status}") } else { status.to_owned() };
                            // The same words as the session button. A title is cut to about 60
                            // chars, so two sessions can share it; the branch tells them apart.
                            let label = session_label(a, node);
                            let chosen = selected == Some(i) && !self.agents.creating;
                            let (node, agent) = (node.clone(), a.name.clone());
                            MenuItem::new(&label, Some(&hint), move |cx| {
                                let pick = AgentsMsg::SelectSession { node: node.clone(), agent: agent.clone() };
                                send(cx, q, Msg::Agents(pick))
                            })
                            .checked(chosen)
                        })
                        .collect();
                    if !list.is_empty() {
                        list.push(MenuItem::separator());
                    }
                    list.push(MenuItem::new("New session...", None, move |cx| {
                        send(cx, q, Msg::Agents(AgentsMsg::StartNew))
                    }));
                    list
                }
                AgentPicker::Node => {
                    let current = self.agents.form.node.as_deref();
                    let mut list = vec![
                        MenuItem::new("Auto", None, move |cx| send(cx, q, Msg::Agents(AgentsMsg::PickNode(None))))
                            .checked(current.is_none()),
                    ];
                    for name in self.agents.node_names() {
                        let chosen = current == Some(name.as_str());
                        let pick = name.clone();
                        list.push(
                            MenuItem::new(&name, None, move |cx| {
                                send(cx, q, Msg::Agents(AgentsMsg::PickNode(Some(pick.clone()))))
                            })
                            .checked(chosen),
                        );
                    }
                    list
                }
                AgentPicker::Kind => {
                    let (kinds, _) = self.agents.choices();
                    let current = self.agents.chosen_kind();
                    kinds
                        .into_iter()
                        .map(|k| {
                            let chosen = current.as_deref() == Some(k.as_str());
                            let pick = k.clone();
                            MenuItem::new(&k, None, move |cx| {
                                send(cx, q, Msg::Agents(AgentsMsg::PickKind(pick.clone())))
                            })
                            .checked(chosen)
                        })
                        .collect()
                }
                AgentPicker::Mode => {
                    let snap = self.agents.selected(cx).map(|(_, a)| a);
                    let current = snap.as_ref().and_then(|a| a.mode);
                    snap.map(|a| a.modes)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|m| {
                            MenuItem::new(m.label(), Some(mode_hint(m)), move |cx| {
                                send(cx, q, Msg::Agents(AgentsMsg::SetMode(m)))
                            })
                            .checked(current == Some(m))
                        })
                        .collect()
                }
                AgentPicker::Repo => {
                    let (_, repos) = self.agents.choices();
                    let current = self.agents.chosen_repo();
                    repos
                        .into_iter()
                        .map(|r| {
                            let chosen = current.as_deref() == Some(r.as_str());
                            let pick = r.clone();
                            MenuItem::new(&r, None, move |cx| {
                                send(cx, q, Msg::Agents(AgentsMsg::PickRepo(pick.clone())))
                            })
                            .checked(chosen)
                        })
                        .collect()
                }
            };
            if items.is_empty() {
                return None;
            }
            return Some(menu(
                cx,
                Id::new("agents-picker-menu"),
                kind.label(),
                &w.picker_menu,
                anchor,
                Side::Below,
                items,
                dismiss,
            ));
        }

        if let Some((target, anchor)) = self.agents.action_menu {
            let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Agents(AgentsMsg::CloseActionMenu)));
            let rows = self.agents.rows();
            let (label, items): (&str, Vec<MenuItem>) = match target {
                SessionActionMenu::Row(idx) => {
                    let (node, snap) = rows.get(idx)?;
                    let running = is_session_running(&snap.status);
                    let stopped = matches!(snap.status, AgentStatus::Stopped | AgentStatus::Error(_));
                    let del_label = if running { "Stop and delete..." } else { "Delete session..." };
                    let (n_del, a_del) = (node.clone(), snap.name.clone());
                    let (n_open, a_open) = (node.clone(), snap.name.clone());
                    let mut items = vec![MenuItem::new("Open chat", None, move |cx| {
                        let pick = AgentsMsg::SelectSession { node: n_open.clone(), agent: a_open.clone() };
                        send(cx, q, Msg::Agents(pick))
                    })];
                    if stopped {
                        let (n_res, a_res) = (node.clone(), snap.name.clone());
                        items.push(MenuItem::new("Resume session", None, move |cx| {
                            send(cx, q, Msg::Agents(AgentsMsg::Resume { node: n_res.clone(), agent: a_res.clone() }))
                        }));
                    }
                    items.push(MenuItem::separator());
                    items.push(MenuItem::new(del_label, None, move |cx| {
                        send(cx, q, Msg::Agents(AgentsMsg::RequestDelete { node: n_del.clone(), agent: a_del.clone() }))
                    }));
                    ("Session actions", items)
                }
                SessionActionMenu::SessionsHeader => {
                    let finished = rows.iter().filter(|(_, a)| !is_session_running(&a.status)).count();
                    let hint = (finished > 0).then(|| format!("{finished} finished"));
                    let mut del_all = MenuItem::new("Delete all finished sessions...", hint.as_deref(), move |cx| {
                        send(cx, q, Msg::Agents(AgentsMsg::RequestDeleteAllFinished))
                    });
                    del_all.enabled = finished > 0;
                    (
                        "Agent sessions actions",
                        vec![
                            MenuItem::new("New session...", None, move |cx| {
                                send(cx, q, Msg::Agents(AgentsMsg::StartNew))
                            }),
                            MenuItem::separator(),
                            del_all,
                        ],
                    )
                }
                SessionActionMenu::ChatHeader => {
                    let (node, snap) = self.agents.selected(cx)?;
                    let running = is_session_running(&snap.status);
                    let stopped = matches!(snap.status, AgentStatus::Stopped | AgentStatus::Error(_));
                    let del_label = if running { "Stop and delete..." } else { "Delete session..." };
                    let (n_del, a_del) = (node.clone(), snap.name.clone());
                    let mut items = Vec::new();
                    if stopped {
                        items.push(MenuItem::new("Resume session", None, move |cx| {
                            send(cx, q, Msg::Agents(AgentsMsg::Resume { node: node.clone(), agent: snap.name.clone() }))
                        }));
                        items.push(MenuItem::separator());
                    }
                    items.push(MenuItem::new(del_label, None, move |cx| {
                        send(cx, q, Msg::Agents(AgentsMsg::RequestDelete { node: n_del.clone(), agent: a_del.clone() }))
                    }));
                    ("Session actions", items)
                }
            };
            return Some(menu(
                cx,
                Id::new("agent-action-menu"),
                label,
                &w.action_menu,
                anchor,
                Side::Below,
                items,
                dismiss,
            ));
        }

        let cm = self.agents.chat_menu.as_ref()?;
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Agents(AgentsMsg::CloseChatMenu)));
        let sel_copy = cm.selected_text.clone();
        let mut copy_item = MenuItem::new("Copy", Some("Ctrl+C"), move |cx| {
            if let Some(s) = &sel_copy {
                send(cx, q, Msg::Agents(AgentsMsg::CopyText { text: s.clone(), notice: "Copied selection" }));
            }
        });
        copy_item.enabled = cm.selected_text.is_some();
        let full = cm.full_message.clone();
        let copy_msg = MenuItem::new("Copy message", None, move |cx| {
            send(cx, q, Msg::Agents(AgentsMsg::CopyText { text: full.clone(), notice: "Copied message" }))
        });
        let (target_id, text_len) = (cm.target_id, cm.text_len);
        let select_all = MenuItem::new("Select all", Some("Ctrl+A"), move |cx| {
            send(cx, q, Msg::Agents(AgentsMsg::SelectAllChat { target_id, text_len }))
        });
        let items = vec![copy_item, copy_msg, MenuItem::separator(), select_all];
        Some(menu(
            cx,
            Id::new("agent-chat-menu"),
            "Message actions",
            &w.chat_menu,
            cm.anchor,
            Side::Below,
            items,
            dismiss,
        ))
    }

    /// Modal confirmation dialog for deleting one session or all finished sessions.
    pub(crate) fn agents_delete_dialog_popup(&self, cx: &mut Cx) -> Option<Element> {
        let dlg = self.agents.delete_dialog.as_ref()?;
        let t = cx.theme.clone();
        let q = self.queue;
        let width = modal_width(cx, 420.0);
        let confirm = move |cx: &mut Cx| send(cx, q, Msg::Agents(AgentsMsg::ConfirmDelete));
        let cancel = move |cx: &mut Cx| send(cx, q, Msg::Agents(AgentsMsg::CancelDelete));
        let mut body = div().col().gap(10.0).p(16.0);
        // Every sentence of the dialog is in the accessibility tree as a label, as in the dialogs of
        // the Group panel: a screen reader reads what is deleted and what happens to the worktrees
        // and the branches, not only the buttons.
        let said = |e: Element, s: &str| e.access(Access::new(Role::Label).label(s));
        let (title, confirm_label): (&str, String) = match dlg {
            DeleteDialog::Single { node, agent, display, branch, running, branch_info, delete_branch } => {
                let heading = if *running { "Stop and delete session" } else { "Delete session" };
                let btn_label = if *running { "Stop and delete" } else { "Delete session" };
                // Which session this is, in words that tell it from the others: a title can be
                // shared, the name and the branch cannot.
                if display != agent {
                    body = body.child(said(text(display, t.ui_text().weight(600), t.text).wrapped(), display));
                }
                body = body.child(
                    text(format!("Session {agent} on {node}, branch {branch}"), t.small_mono(), t.text)
                        .wrapped()
                        .access(
                            Access::new(Role::Label)
                                .label("Session to delete")
                                .value(format!("{display}: session {agent} on {node}, branch {branch}")),
                        ),
                );
                if *running {
                    let s = "This session is still running. It will be stopped first and any pending approvals will be dropped.";
                    body = body.child(said(text(s, t.ui_text(), t.note).wrapped(), s));
                }
                let s = "The agent's worktree inside the agents worktree folder will be removed.";
                body = body.child(said(text(s, t.ui_text(), t.text_muted).wrapped(), s));
                let show_branch_toggle = match branch_info {
                    Some((base, commits @ 1..)) => {
                        let word = if *commits == 1 { "commit" } else { "commits" };
                        let s =
                            format!("Branch {branch} has {commits} {word} not merged into {base} and will be kept.");
                        body = body.child(said(text(&s, t.ui_text(), t.text).wrapped(), &s));
                        true
                    }
                    Some((_, 0)) => {
                        let s = format!("Branch {branch} has no unmerged commits and will also be deleted.");
                        body = body.child(said(text(&s, t.ui_text(), t.text_muted).wrapped(), &s));
                        false
                    }
                    None => {
                        let s = format!(
                            "Branch {branch} will be kept if it has commits not merged into the base branch, or deleted otherwise."
                        );
                        body = body.child(said(text(&s, t.ui_text(), t.text_muted).wrapped(), &s));
                        true
                    }
                };
                if show_branch_toggle {
                    let checked = *delete_branch;
                    let box_el = div()
                        .row()
                        .items_center()
                        .justify_center()
                        .w(16.0)
                        .h(16.0)
                        .no_shrink()
                        .bg(if checked { t.accent } else { t.paper })
                        .border(if checked { t.accent } else { t.line_strong })
                        .children(checked.then(|| icon_sized(Icon::Check, t.on_accent, 11.0)));
                    let toggle = div()
                        .id(Id::new("agent-delete-branch-toggle"))
                        .focusable()
                        .key_context("Button")
                        .row()
                        .items_center()
                        .gap(8.0)
                        .px(4.0)
                        .py(4.0)
                        .hover_bg(t.hover)
                        .focus_ring(t.focus)
                        .child(box_el)
                        .child(text(format!("Also delete branch {branch}"), t.ui_text(), t.text))
                        .on_click(move |cx, _| send(cx, q, Msg::Agents(AgentsMsg::ToggleDeleteBranch)))
                        .on_action("button::press", move |cx| send(cx, q, Msg::Agents(AgentsMsg::ToggleDeleteBranch)))
                        .access(Access::new(Role::CheckBox).label("Also delete branch").toggled(checked));
                    body = body.child(toggle);
                }
                (heading, btn_label.to_owned())
            }
            DeleteDialog::AllFinished { targets } => {
                let count = targets.len();
                let word = if count == 1 { "session" } else { "sessions" };
                let question = format!("Delete {count} finished {word}?");
                body = body.child(said(text(&question, t.ui_text().weight(600), t.text).wrapped(), &question));
                // One line per session, each a label of its own, so that a screen reader reads them
                // one at a time; the bullet is drawn, not read.
                let mut lines: Vec<(String, String)> = targets
                    .iter()
                    .take(8)
                    .map(|(node, _, display, branch)| {
                        let said = format!("{display} ({branch}) on {node}");
                        (format!("• {said}"), said)
                    })
                    .collect();
                if count > 8 {
                    let more = format!("...and {} more", count - 8);
                    lines.push((more.clone(), more));
                }
                let mut listing = div().col();
                for (shown, read) in &lines {
                    listing = listing.child(said(text(shown, t.small_mono(), t.text_muted).wrapped(), read));
                }
                body = body.child(listing);
                let s = "Their worktrees inside the agents worktree folder will be removed. Branches with unmerged \
                         commits will be kept; merged branches will be deleted.";
                body = body.child(said(text(s, t.ui_text(), t.text_muted).wrapped(), s));
                ("Delete finished sessions", format!("Delete {count} {word}"))
            }
        };

        let buttons = vec![
            button(cx, Id::new("agent-delete-confirm"), &confirm_label, ButtonKind::Primary, confirm),
            button(cx, Id::new("agent-delete-cancel"), "Cancel", ButtonKind::Ghost, cancel),
        ];
        let content =
            div().col().w(width).child(body).child(div().h(1.0).bg(t.line).no_shrink()).child(
                div().row().items_center().justify_end().gap(8.0).px(16.0).py(10.0).bg(t.raised).children(buttons),
            );
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Agents(AgentsMsg::CancelDelete)));
        Some(dialog(cx, Id::new("agent-delete-dialog"), title, dismiss, content))
    }

    fn no_connector_view(&self, cx: &Cx) -> Element {
        let t = &cx.theme;
        div().col().p(layout::TEXT_INSET).child(
            text(
                "This device has no connection to the group's nodes, so there are no agents to show. \
                 Agents run on a node and are reached from a device that is in the group.",
                t.ui_text(),
                t.text_muted,
            )
            .wrapped(),
        )
    }

    fn agent_sessions_body(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        if self.agents.connector.is_none() {
            return self.no_connector_view(cx);
        }
        let Some(w) = self.agents.widgets.as_ref() else { return div() };
        let active = self.agents.creating;
        let btn_h = (t.bar_height() - 6.0).max(26.0);
        let new_btn = div()
            .id(Id::new("agent-new"))
            .focusable()
            .key_context("Button")
            .row()
            .items_center()
            .justify_center()
            .gap(6.0)
            .w_full()
            .h(btn_h)
            .px(8.0)
            .no_shrink()
            .bg(if active { t.cue } else { t.control })
            .hover_bg(if active { t.cue_hover() } else { t.hover })
            .active_bg(if active { t.cue_active() } else { t.control_active() })
            .focus_ring(t.focus)
            .focus_outside()
            .child(extra_icon_sized(ExtraIcon::Plus, t.toggle_icon(active), SIZE_SMALL))
            .child(text("New session", t.small_mono(), t.toggle_icon(active)))
            .on_click(move |cx, _| send(cx, q, Msg::Agents(AgentsMsg::ToggleCreate)))
            .on_action("button::press", move |cx| send(cx, q, Msg::Agents(AgentsMsg::ToggleCreate)))
            .access(Access::new(Role::Button).label("New session").toggled(active));
        let action_bar = div().row().items_center().px(6.0).py(6.0).no_shrink().child(new_btn);

        let rows = self.agents.rows();
        let body = if rows.is_empty() {
            let why = match self.agents.nodes.iter().find_map(|n| n.error.clone()) {
                Some(e) if e.starts_with("The Taco node on this machine") || e.starts_with("device ") => e,
                Some(e) => format!("A node did not answer: {e}"),
                None if self.agents.nodes.is_empty() => "No node of the group hosts agents yet.".to_owned(),
                None => "No sessions yet.".to_owned(),
            };
            div()
                .col()
                .p(layout::TEXT_INSET)
                .grow(1.0)
                .child(text(&why, t.ui_text(), t.text_muted).wrapped().access(Access::new(Role::Label).label(why)))
        } else {
            self.agents_list_view(cx, w, &rows).grow(1.0)
        };
        div().col().grow(1.0).child(action_bar).child(div().h(1.0).bg(t.line).no_shrink()).child(body)
    }

    pub(crate) fn agents_body(&self, cx: &mut Cx) -> Element {
        if self.agents.connector.is_none() {
            return self.no_connector_view(cx);
        }
        let Some(w) = self.agents.widgets.as_ref() else { return div() };
        let rows = self.agents.rows();
        if rows.is_empty() || self.agents.creating {
            self.new_session_view(cx, w, !rows.is_empty()).grow(1.0)
        } else if let Some((node, snap)) = self.agents.selected(cx) {
            self.chat_view(cx, w, &node, &snap).grow(1.0)
        } else if let Some((node, agent, error)) = self.agents.chosen_unreachable() {
            let t = cx.theme.clone();
            let why = match error {
                Some(e) => format!("{agent} on {node} is out of reach: {e}. The chat comes back when {node} answers."),
                None => format!("{agent} on {node} is out of reach. The chat comes back when {node} answers."),
            };
            div()
                .col()
                .p(layout::TEXT_INSET)
                .grow(1.0)
                .child(text(&why, t.ui_text(), t.text_muted).wrapped().access(Access::new(Role::Label).label(why)))
        } else {
            self.new_session_view(cx, w, false).grow(1.0)
        }
    }

    /// Dropdown trigger in the chat header that shows the session's mode and switches it.
    fn mode_button(&self, cx: &Cx, snap: &AgentSnapshot, h: f32, wide: bool) -> Element {
        let t = &cx.theme;
        let q = self.queue;
        let id = Id::new("agent-mode");
        let is_open = self.agents.open_picker.is_some_and(|(k, _)| k == AgentPicker::Mode);
        // A session in a mode Taco does not offer (the agent's own `auto`) reads as "Other".
        let value = snap.mode.map_or("Other", SessionMode::label);
        // A narrow header shows "Edits" for "Accept edits"; the button's label keeps the whole name.
        let shown = if !wide && snap.mode == Some(SessionMode::AcceptEdits) { "Edits" } else { value };
        let press = move |cx: &mut Cx| {
            let anchor = cx.rect_of(id).unwrap_or_default();
            send(cx, q, Msg::Agents(AgentsMsg::OpenPicker(AgentPicker::Mode, anchor)));
        };
        let color = if snap.mode.is_some_and(|m| m != SessionMode::Default) { t.cue } else { t.text_muted };
        div()
            .id(id)
            .focusable()
            .key_context("Button")
            .row()
            .items_center()
            .gap(4.0)
            .h(h)
            .px(6.0)
            .no_shrink()
            .bg(if is_open { t.selection } else { t.raised })
            .hover_bg(if is_open { t.selection } else { t.hover })
            .border(if is_open { t.line_strong } else { t.line })
            .focus_ring(t.focus)
            .child(text(shown, t.small_mono(), color))
            .child(icon_sized(Icon::CaretDown, t.text_muted, SIZE_SMALL))
            .on_click(move |cx, _| press(cx))
            .on_action("button::press", move |cx| press(cx))
            .access(Access::new(Role::Button).label(format!("Session mode: {value}")).has_popup().expanded(is_open))
    }

    /// Dropdown trigger at the top of the Agents panel that chooses any session or "New session...".
    fn session_picker_button(&self, cx: &Cx, title: &str, machine: Option<&str>, a11y_label: String) -> Element {
        let t = &cx.theme;
        let q = self.queue;
        let id = Id::new("agent-session-picker");
        let is_open = self.agents.open_picker.is_some_and(|(k, _)| k == AgentPicker::Session);
        let h = (t.bar_height() - 8.0).max(24.0);
        let press = move |cx: &mut Cx| {
            let anchor = cx.rect_of(id).unwrap_or_default();
            send(cx, q, Msg::Agents(AgentsMsg::OpenPicker(AgentPicker::Session, anchor)));
        };
        // The button shrinks to the header, down to PICKER_MIN_W, and cuts what does not fit at
        // its own edge, so its rectangle is what is on screen: a click in its middle (a
        // person's, or an automation's on its bounds) lands on it and not on the buttons next to
        // it or outside the clipped header.
        let mut btn = div()
            .id(id)
            .focusable()
            .key_context("Button")
            .row()
            .items_center()
            .gap(6.0)
            .h(h)
            .px(8.0)
            .min_w(PICKER_MIN_W)
            .clip()
            .bg(if is_open { t.selection } else { t.paper })
            .hover_bg(if is_open { t.selection } else { t.hover })
            .border(if is_open { t.line_strong } else { t.line })
            .focus_ring(t.focus)
            .child(div().row().min_w(0.0).clip().child(text(title, t.ui_text().weight(600), t.text).no_shrink()));
        if let Some(node) = machine {
            btn = btn.child(div().row().items_center().h(16.0).px(4.0).no_shrink().bg(t.raised).child(text(
                node,
                t.small_mono(),
                t.text_muted,
            )));
        }
        btn.child(icon_sized(Icon::CaretDown, t.text_muted, SIZE_SMALL).no_shrink())
            .on_click(move |cx, _| press(cx))
            .on_action("button::press", move |cx| press(cx))
            .access(Access::new(Role::Button).label(a11y_label).has_popup().expanded(is_open))
    }

    /// Selectable list of every session across every node of the group. A single click or tap (or
    /// Enter) selects the session and opens its chat.
    fn agents_list_view(&self, cx: &Cx, w: &Widgets, rows: &[(String, AgentSnapshot)]) -> Element {
        let t = &cx.theme;
        let q = self.queue;
        let id = Id::new("agents-list");
        let focused = cx.is_focused(id);
        let row_h = t.row_height() * 2.0;
        let pad_y = 4.0;
        let inset_x = 6.0;
        let count = rows.len();
        let (selected, scroll) = cx.read(&w.list, |l| (l.selected, l.scroll));
        let content = count as f32 * row_h + 2.0 * pad_y;
        let offset = scroll.offset.clamp(0.0, scroll.max(content));
        let page = ((scroll.viewport / row_h).floor() as isize - 1).max(1);

        let row_els: Vec<Element> = rows
            .iter()
            .enumerate()
            .map(|(i, (node, a))| {
                let is_selected = selected == Some(i) && !self.agents.creating;
                let ring = selected == Some(i) && focused;
                let status = status_word(&a.status);
                let pending_n = self.agents.pending_for(node, &a.name).len().max(a.pending_approvals)
                    + self.pending_ui_actions_for(node, &a.name).len();
                let waiting = pending_n > 0 || a.status == AgentStatus::WaitingForApproval;
                let (badge_icon, status_color) = match &a.status {
                    AgentStatus::Working | AgentStatus::Starting => {
                        (icon_sized(Icon::Connecting, t.cue, SIZE_SMALL), t.cue)
                    }
                    AgentStatus::WaitingForApproval => {
                        (extra_icon_sized(ExtraIcon::Warning, t.note, SIZE_SMALL), t.note)
                    }
                    AgentStatus::Idle => (icon_sized(Icon::Check, t.text_muted, SIZE_SMALL), t.text_muted),
                    AgentStatus::Error(_) => (extra_icon_sized(ExtraIcon::XCircle, t.note, SIZE_SMALL), t.note),
                    AgentStatus::Stopped => (icon_sized(Icon::Paused, t.disabled, SIZE_SMALL), t.disabled),
                };
                let mut top_right = div().row().items_center().gap(4.0).no_shrink();
                if waiting {
                    let count_str = if pending_n > 0 { pending_n.to_string() } else { "!".to_owned() };
                    top_right = top_right.child(
                        div()
                            .row()
                            .items_center()
                            .gap(2.0)
                            .h(16.0)
                            .px(4.0)
                            .no_shrink()
                            .bg(t.accent)
                            .child(extra_icon_sized(ExtraIcon::Warning, t.on_accent, 10.0))
                            .child(text(count_str, t.small_mono().weight(600), t.on_accent)),
                    );
                }
                top_right = top_right.child(
                    div()
                        .row()
                        .items_center()
                        .h(16.0)
                        .px(4.0)
                        .no_shrink()
                        .bg(if is_selected { t.paper } else { t.raised })
                        .child(text(node, t.small_mono(), t.text_muted)),
                );

                let display = session_title(a);
                let top_line = div()
                    .row()
                    .items_center()
                    .gap(6.0)
                    .child(badge_icon)
                    .child(div().row().grow(1.0).clip().child(text(display, t.ui_text().weight(600), t.text)))
                    .child(top_right);

                let mut sub_line = div()
                    .row()
                    .items_center()
                    .gap(6.0)
                    .pl(18.0)
                    .child(text(status, t.small_mono(), status_color).no_shrink());
                let secondary = if display != a.name {
                    Some(a.branch.as_str())
                } else {
                    a.task.as_deref().map(str::trim).filter(|s| !s.is_empty())
                };
                if let Some(detail) = secondary {
                    sub_line = sub_line.child(div().row().grow(1.0).clip().child(text(
                        format!("· {}", short(detail, 48)),
                        t.small_mono(),
                        t.text_muted,
                    )));
                } else {
                    sub_line = sub_line.child(div().grow(1.0));
                }
                let files_n = a.changed_files.len();
                if files_n > 0 {
                    sub_line = sub_line.child(text(format!("±{files_n}"), t.small_mono(), t.cue).no_shrink());
                }

                let wait_note = if waiting { ", waits for you" } else { "" };
                let branch_note = if display != a.name { format!(" ({})", a.branch) } else { String::new() };
                let label = format!("{display}{branch_note} on {node}, {status}, {files_n} changed files{wait_note}");
                let row_touch = w.row_touch;
                let mut row_el = div()
                    .id(id.with(i))
                    .col()
                    .justify_center()
                    .w_full()
                    .h(row_h)
                    .px(6.0)
                    .gap(2.0)
                    .clip()
                    .no_shrink()
                    .bg(if is_selected { t.selection } else { Color::TRANSPARENT })
                    .hover_bg(if is_selected { t.selection } else { t.hover })
                    .child(top_line)
                    .child(sub_line)
                    .on_click(move |cx, _| send(cx, q, Msg::Agents(AgentsMsg::Select(i))))
                    .on_pointer(move |cx, p| {
                        if p.button == Button::Secondary && p.phase == PointerPhase::Down {
                            send(
                                cx,
                                q,
                                Msg::Agents(AgentsMsg::OpenRowMenu { index: i, anchor: Rect::new(p.x, p.y, 1.0, 1.0) }),
                            );
                        }
                    })
                    .on_touch(move |cx, touch| match touch.phase {
                        TouchPhase::Start => {
                            let now = cx.now();
                            cx.update(&row_touch, |st, _| {
                                if st.finger.is_none() {
                                    *st = RowTouch {
                                        finger: Some(touch.id),
                                        row: i,
                                        start: (touch.x, touch.y),
                                        at: now,
                                        moved: false,
                                        fired: false,
                                    };
                                }
                            });
                            cx.request_frame_at(now + ROW_LONG_PRESS_SECS);
                        }
                        TouchPhase::Move => {
                            cx.update(&row_touch, |st, _| {
                                if st.finger == Some(touch.id)
                                    && (touch.x - st.start.0).hypot(touch.y - st.start.1) > ROW_HOLD_SLOP
                                {
                                    st.moved = true;
                                }
                            });
                        }
                        TouchPhase::End | TouchPhase::Cancel => {
                            cx.update(&row_touch, |st, _| {
                                if st.finger == Some(touch.id) {
                                    st.finger = None;
                                }
                            });
                        }
                    })
                    .access(Access::new(Role::ListBoxOption).label(label).selected(is_selected).position(i + 1, count));
                if ring {
                    row_el = row_el.border(t.focus);
                }
                row_el
            })
            .collect();

        let st_scroll = w.list;
        let st_layout = w.list;
        let mut viewport = div()
            .id(id.with("rows"))
            .col()
            .clip()
            .grow(1.0)
            .h_full()
            .child(div().col().w_full().px(inset_x).py(pad_y).no_shrink().mt(-offset).children(row_els))
            .on_scroll(move |cx, _dx, dy| {
                cx.update(&st_scroll, |l, _| l.scroll.scroll_by(dy, content));
            })
            .on_layout(move |cx, rect| {
                let known = cx.read(&st_layout, |l| l.scroll.viewport);
                if (known - rect.h).abs() > 0.5 {
                    cx.update(&st_layout, |l, _| l.scroll.viewport = rect.h);
                }
            });
        if content > scroll.viewport && scroll.viewport > 0.0 {
            let thumb = (scroll.viewport * scroll.viewport / content).max(24.0);
            let top = offset / scroll.max(content) * (scroll.viewport - thumb);
            viewport =
                viewport.child(div().absolute_right(1.0, top).w(4.0).h(thumb).bg(t.scroll_thumb).hit_transparent());
        }

        let nav = |delta: isize| {
            let st = w.list;
            move |cx: &mut Cx| {
                if count == 0 {
                    return;
                }
                let next = cx.update(&st, |l, _| {
                    let at = l.selected.map_or(if delta >= 0 { -1 } else { count as isize }, |s| s as isize);
                    let next = (at + delta).clamp(0, count as isize - 1) as usize;
                    l.selected = Some(next);
                    l.scroll.reveal(next, row_h);
                    next
                });
                send(cx, q, Msg::Agents(AgentsMsg::Highlight(next)));
            }
        };
        let first_st = w.list;
        let last_st = w.list;
        let act_st = w.list;
        let mut access = Access::new(Role::ListBox).label("Agent sessions").size_of_set(count);
        if let Some(s) = selected.filter(|&s| s < count) {
            access = access.active_descendant(id.with(s));
        }
        div()
            .id(id)
            .focusable()
            .key_context("List")
            .col()
            .focus_ring(Color::TRANSPARENT)
            .child(viewport)
            .on_action("list::prev", nav(-1))
            .on_action("list::next", nav(1))
            .on_action("list::page_up", nav(-page))
            .on_action("list::page_down", nav(page))
            .on_action("list::first", move |cx| {
                if count > 0 {
                    cx.update(&first_st, |l, _| {
                        l.selected = Some(0);
                        l.scroll.offset = 0.0;
                    });
                    send(cx, q, Msg::Agents(AgentsMsg::Highlight(0)));
                }
            })
            .on_action("list::last", move |cx| {
                if count > 0 {
                    let last = count - 1;
                    cx.update(&last_st, |l, _| {
                        l.selected = Some(last);
                        l.scroll.reveal(last, row_h);
                    });
                    send(cx, q, Msg::Agents(AgentsMsg::Highlight(last)));
                }
            })
            .on_action("list::activate", move |cx| {
                if let Some(i) = cx.read(&act_st, |l| l.selected) {
                    send(cx, q, Msg::Agents(AgentsMsg::Select(i)));
                }
            })
            .on_key({
                let key_st = w.list;
                let row_keys: Vec<(String, String)> = rows.iter().map(|(n, a)| (n.clone(), a.name.clone())).collect();
                move |cx, key| {
                    let Some(i) = cx.read(&key_st, |l| l.selected) else { return false };
                    if key.key == "f10" && key.mods.shift && !key.mods.ctrl && !key.mods.alt {
                        let anchor = cx.rect_of(id.with(i)).unwrap_or_default();
                        send(
                            cx,
                            q,
                            Msg::Agents(AgentsMsg::OpenRowMenu {
                                index: i,
                                anchor: Rect::new(anchor.x + 24.0, anchor.bottom(), 1.0, 1.0),
                            }),
                        );
                        return true;
                    }
                    if key.key == "delete"
                        && !key.mods.ctrl
                        && !key.mods.alt
                        && !key.mods.shift
                        && !key.mods.meta
                        && let Some((node, agent)) = row_keys.get(i)
                    {
                        send(cx, q, Msg::Agents(AgentsMsg::RequestDelete { node: node.clone(), agent: agent.clone() }));
                        return true;
                    }
                    false
                }
            })
            .access(access)
    }

    /// The chat view for the selected agent: session switcher dropdown, compact header with small
    /// actions, scrollable conversation with folded tool calls and inline approval requests, and a
    /// prompt box below.
    fn chat_view(&self, cx: &mut Cx, w: &Widgets, node: &str, snap: &AgentSnapshot) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let msg = |m: AgentsMsg| move |cx: &mut Cx| send(cx, q, Msg::Agents(m.clone()));
        let panel_w = cx.rect_of(Panel::Agents.element()).map(|r| r.w);
        let wide = !self.phone.on && panel_w.is_none_or(|w| w >= COMPACT_CHAT);
        // The header's labelled buttons (Follow agent, Review, the mode) and the branch need more
        // room than the chat: below WIDE_CHAT_HEADER they shorten, so the session button keeps
        // at least PICKER_MIN_W.
        let header_wide = !self.phone.on && panel_w.is_none_or(|w| w >= WIDE_CHAT_HEADER);

        let status = status_word(&snap.status);
        let status_color = match &snap.status {
            AgentStatus::Working | AgentStatus::Starting => t.cue,
            AgentStatus::WaitingForApproval | AgentStatus::Error(_) => t.note,
            AgentStatus::Idle => t.text_muted,
            AgentStatus::Stopped => t.disabled,
        };
        let action_h = (t.bar_height() - 8.0).max(24.0);

        // Chat header: session dropdown, status, branch (when distinct), and compact actions.
        let display = session_title(snap);
        let picker_label = format!("Session: {}", session_label(snap, node));
        let picker = self.session_picker_button(cx, display, Some(node), picker_label);
        // The status is never cut in the middle of a word (the kit's text has no ellipsis): it is
        // the whole word, a short one, or a dot in its colour, whichever fits next to the session
        // button at its narrowest, measured on the last frame. Its label is the whole word.
        let style = t.small_mono();
        let room = cx.rect_of(Id::new(CHAT_HEADER_LEFT)).map(|r| r.w - PICKER_MIN_W - 6.0);
        let waiting = snap.status == AgentStatus::WaitingForApproval;
        let words = [status, if waiting { "waiting" } else { status }, status_short(&snap.status)];
        let shown = words.into_iter().find(|w| room.is_none_or(|room| cx.text.shape(w, &style, None).width <= room));
        let status_el = match shown {
            Some(word) => text(word, style, status_color),
            None => div().w(STATUS_DOT).h(STATUS_DOT).bg(status_color),
        }
        .no_shrink()
        .access(Access::new(Role::Label).label(status));
        // The branch gives way before the session button: it shrinks and is cut at its edge (the
        // button's label holds the branch as well). The group never gets narrower than the button
        // and the dot, so the clip cuts neither.
        let mut header_left = div()
            .id(Id::new(CHAT_HEADER_LEFT))
            .row()
            .items_center()
            .gap(6.0)
            .grow(1.0)
            .min_w(PICKER_MIN_W + 6.0 + STATUS_DOT)
            .clip()
            .child(picker)
            .child(status_el);
        if header_wide && display != snap.name {
            header_left = header_left.child(text(&snap.branch, t.small_mono(), t.text_muted));
        }

        let files_n = snap.changed_files.len();
        let review_text = match (header_wide, files_n > 0) {
            (true, true) => Some(format!("Review ({files_n})")),
            (true, false) => Some("Review".to_owned()),
            (false, true) => Some(files_n.to_string()),
            (false, false) => None,
        };
        let mut review_btn = div()
            .id(Id::new("agent-review"))
            .focusable()
            .key_context("Button")
            .row()
            .items_center()
            .justify_center()
            .gap(4.0)
            .h(action_h)
            .px(if review_text.is_some() { 6.0 } else { 0.0 })
            .no_shrink()
            .bg(t.control)
            .hover_bg(t.hover)
            .active_bg(t.control_active())
            .focus_ring(t.focus)
            .focus_outside()
            .child(icon_sized(Icon::Changes, if files_n > 0 { t.cue } else { t.text_muted }, SIZE_SMALL));
        if let Some(label_text) = review_text {
            review_btn = review_btn.child(text(label_text, t.small_mono(), t.text));
        } else {
            review_btn = review_btn.w(action_h);
        }
        let review_btn = review_btn
            .on_click(move |cx, _| send(cx, q, Msg::Agents(AgentsMsg::Review)))
            .on_action("button::press", move |cx| send(cx, q, Msg::Agents(AgentsMsg::Review)))
            .access(Access::new(Role::Button).label("Review changes"));

        let stopped = matches!(snap.status, AgentStatus::Stopped | AgentStatus::Error(_));
        let mut header_actions = div()
            .row()
            .items_center()
            .gap(4.0)
            .no_shrink()
            .children(self.present_header_controls(cx, node, &snap.name, header_wide));
        if !stopped && !snap.modes.is_empty() {
            header_actions = header_actions.child(self.mode_button(cx, snap, action_h, header_wide));
        }
        let mut header_actions = header_actions.child(review_btn);
        if matches!(snap.status, AgentStatus::Working | AgentStatus::Starting | AgentStatus::WaitingForApproval) {
            header_actions = header_actions.child(icon_button(
                cx,
                Id::new("agent-cancel"),
                "Cancel turn",
                action_h,
                None,
                extra_icon_sized(ExtraIcon::Undo, t.text_muted, SIZE_SMALL),
                msg(AgentsMsg::Cancel),
            ));
        }
        if !stopped {
            header_actions = header_actions.child(icon_button(
                cx,
                Id::new("agent-stop"),
                "Stop agent",
                action_h,
                None,
                extra_icon_sized(ExtraIcon::Stop, t.text_muted, SIZE_SMALL),
                msg(AgentsMsg::Stop),
            ));
        }
        let chat_actions_id = Id::new("agent-chat-actions");
        let chat_actions_open = matches!(self.agents.action_menu, Some((SessionActionMenu::ChatHeader, _)));
        header_actions = header_actions.child(
            icon_button(
                cx,
                chat_actions_id,
                "Session actions",
                action_h,
                None,
                icon_sized(Icon::Dots, t.text_muted, SIZE_SMALL),
                move |cx| {
                    let anchor = cx.rect_of(chat_actions_id).unwrap_or_default();
                    send(cx, q, Msg::Agents(AgentsMsg::OpenChatHeaderMenu(anchor)));
                },
            )
            .access(Access::new(Role::Button).label("Session actions").has_popup().expanded(chat_actions_open)),
        );

        let chat_header = div()
            .row()
            .items_center()
            .justify_between()
            .gap(8.0)
            .h(t.bar_height())
            .px(8.0)
            .bg(t.raised)
            .no_shrink()
            .child(header_left)
            .child(header_actions);

        // Conversation feed + inline approval requests.
        let pending = self.agents.pending_for(node, &snap.name);
        let key = (node.to_owned(), snap.name.clone());
        let log: &[ActivityEntry] = self.agents.activity_cache.get(&key).map_or(&[], |(_, entries)| entries.as_slice());
        let present_available = snap.present_connected
            || self.present.cursors.get(&key).copied().unwrap_or(0) > 0
            || log.iter().any(|e| line_uses_present_tool(&e.text));
        let now_unix = self.agents.clock.now_unix();
        let ui_logs = self.ui_action_log_for(node, &snap.name);
        let ui_splits: Vec<(u64, usize)> = ui_logs.iter().map(|e| (e.at, e.after_activity)).collect();
        let mut items =
            build_chat_items_with_ui_splits(snap.task.as_deref(), log, !pending.is_empty(), now_unix, &ui_splits);
        if present_available {
            items.retain(|entry| !matches!(entry.item, ChatItem::PresentMcpBlocked(_)));
        }
        let items = merge_ui_actions_into_chat(items, &ui_logs);
        let author = snap.kind.as_deref().filter(|s| !s.is_empty()).unwrap_or("agent");
        let web_cards = self.web_proposal_cards(cx, node, &snap.name);
        let ui_approval_cards = self.ui_control_approval_cards(cx, node, &snap.name);
        let hovered_time = cx.read(&w.hovered_time, |h| *h);
        let hover_entity = w.hovered_time;
        let time_badge = |cx: &Cx, item_idx: usize, short_t: &str, full_t: &str, accessible: bool| {
            let tid = Id::new("chat-time").with(item_idx);
            let expanded = hovered_time == Some(item_idx) || (accessible && cx.is_focused(tid));
            let shown = if expanded { full_t } else { short_t };
            let enter = hover_entity;
            let leave = hover_entity;
            let mut el = div()
                .id(tid)
                .row()
                .items_center()
                .px(4.0)
                .h(18.0)
                .no_shrink()
                .child(text(shown, t.small_mono(), if expanded { t.text } else { t.text_muted }))
                .on_hover_enter(move |cx| cx.update(&enter, |h, _| *h = Some(item_idx)))
                .on_hover_leave(move |cx| {
                    cx.update(&leave, |h, _| {
                        if *h == Some(item_idx) {
                            *h = None;
                        }
                    });
                });
            if accessible {
                el = el
                    .focusable()
                    .focus_ring(t.focus)
                    .access(Access::new(Role::Label).label(format!("Sent at {full_t}")).value(shown.to_owned()));
            }
            if expanded {
                el = el.bg(t.control);
            }
            el
        };

        let fallback_w = cx.rect_of(Id::new("agent-chat-viewport")).map_or(420.0, |r| (r.w - 44.0).max(120.0));
        let scroll_for_touch = w.chat_scroll;
        let sel_hooks = SelectableHooks {
            on_copy: Rc::new(move |cx, text| {
                send(cx, q, Msg::Agents(AgentsMsg::CopyText { text, notice: "Copied selection" }));
            }),
            on_context_menu: Rc::new(move |cx, anchor, selected_text, full_message, target_id, text_len| {
                send(
                    cx,
                    q,
                    Msg::Agents(AgentsMsg::OpenChatMenu { anchor, selected_text, full_message, target_id, text_len }),
                );
            }),
            on_scroll: Rc::new(move |cx, dy| {
                cx.update(&scroll_for_touch, |s, _| s.scroll_by(dy));
            }),
            viewport: Some(Id::new("agent-chat-viewport")),
        };
        let copy_btn = |id: Id, visible: &'static str, a11y: &'static str, payload: String, notice: &'static str| {
            let p1 = payload.clone();
            div()
                .id(id)
                .focusable()
                .key_context("Button")
                .row()
                .items_center()
                .gap(4.0)
                .h(20.0)
                .px(5.0)
                .no_shrink()
                .hover_bg(t.hover)
                .focus_ring(t.focus)
                .child(extra_icon_sized(ExtraIcon::Copy, t.text_muted, SIZE_SMALL))
                .child(text(visible, t.small_mono(), t.text_muted))
                .on_click(move |cx, _| {
                    send(cx, q, Msg::Agents(AgentsMsg::CopyText { text: p1.clone(), notice }));
                })
                .on_action("button::press", move |cx| {
                    send(cx, q, Msg::Agents(AgentsMsg::CopyText { text: payload.clone(), notice }));
                })
                .access(Access::new(Role::Button).label(a11y))
        };

        let mut stream_children: Vec<Element> = Vec::new();
        if items.is_empty() && pending.is_empty() && web_cards.is_empty() && ui_approval_cards.is_empty() {
            stream_children.push(text("No messages yet. Send a prompt below.", t.ui_text(), t.text_muted).wrapped());
        } else {
            for (item_idx, timed) in items.iter().enumerate() {
                let (short_t, full_t) = self.agents.clock.format_pair(timed.at);
                // Only chat messages with a header row expose a dedicated "Sent at <time>" label
                // in the accessibility tree; auxiliary rows (system notices, tool outputs, editor
                // tool notices) already carry the full timestamp in their own TextInput label and
                // keep the visual hover-to-expand badge without duplicating "Sent at" labels.
                let is_message = matches!(timed.item, ChatItem::User(_) | ChatItem::Assistant(_) | ChatItem::Plan(_));
                let stamp = time_badge(cx, item_idx, &short_t, &full_t, is_message);
                let el = match &timed.item {
                    ChatItem::User(body) => {
                        let body_el = selectable_text(
                            cx,
                            Id::new("chat-msg").with(item_idx),
                            format!("User message, {full_t}"),
                            body.clone(),
                            body.clone(),
                            t.ui_text(),
                            t.text,
                            fallback_w,
                            w.chat_selection,
                            sel_hooks.clone(),
                        );
                        div()
                            .col()
                            .w_full()
                            .gap(4.0)
                            .px(10.0)
                            .py(6.0)
                            .bg(t.raised)
                            .border(t.line)
                            .no_shrink()
                            .child(
                                div()
                                    .row()
                                    .items_center()
                                    .justify_between()
                                    .gap(6.0)
                                    .child(
                                        div()
                                            .row()
                                            .items_center()
                                            .gap(6.0)
                                            .child(text("YOU", t.small_mono().weight(600), t.text_muted))
                                            .child(stamp),
                                    )
                                    .child(copy_btn(
                                        Id::new("chat-copy-msg").with(item_idx),
                                        "Copy",
                                        "Copy message",
                                        body.clone(),
                                        "Copied message",
                                    )),
                            )
                            .child(body_el)
                    }
                    ChatItem::Assistant(body) => {
                        let segments = parse_message_segments(body);
                        let mut seg_els: Vec<Element> = Vec::new();
                        for (seg_idx, seg) in segments.into_iter().enumerate() {
                            match seg {
                                MessageSegment::Prose(prose) => {
                                    seg_els.push(selectable_markdown(
                                        cx,
                                        Id::new("chat-msg").with(item_idx).with(seg_idx),
                                        format!("Message from {author}, {full_t}"),
                                        prose,
                                        body.clone(),
                                        t.ui_text(),
                                        t.text,
                                        fallback_w,
                                        w.chat_selection,
                                        sel_hooks.clone(),
                                    ));
                                }
                                MessageSegment::Code { lang, code } => {
                                    let lang_label = lang.as_deref().unwrap_or("code");
                                    let code_a11y = match &lang {
                                        Some(l) => format!("Code block ({l}), {full_t}"),
                                        None => format!("Code block, {full_t}"),
                                    };
                                    let code_el = selectable_text(
                                        cx,
                                        Id::new("chat-code").with(item_idx).with(seg_idx),
                                        code_a11y,
                                        code.clone(),
                                        body.clone(),
                                        t.code_text(),
                                        t.text,
                                        (fallback_w - 16.0).max(100.0),
                                        w.chat_selection,
                                        sel_hooks.clone(),
                                    );
                                    let code_card = div()
                                        .col()
                                        .w_full()
                                        .bg(t.paper)
                                        .border(t.line)
                                        .no_shrink()
                                        .child(
                                            div()
                                                .row()
                                                .items_center()
                                                .justify_between()
                                                .gap(6.0)
                                                .h(24.0)
                                                .px(8.0)
                                                .bg(t.raised)
                                                .no_shrink()
                                                .child(text(lang_label, t.small_mono(), t.text_muted))
                                                .child(copy_btn(
                                                    Id::new("chat-copy-code").with(item_idx).with(seg_idx),
                                                    "Copy",
                                                    "Copy",
                                                    code,
                                                    "Copied code",
                                                )),
                                        )
                                        .child(div().h(1.0).bg(t.line).no_shrink())
                                        .child(div().col().w_full().px(8.0).py(6.0).child(code_el));
                                    seg_els.push(code_card);
                                }
                            }
                        }
                        div()
                            .col()
                            .w_full()
                            .gap(4.0)
                            .px(4.0)
                            .py(4.0)
                            .no_shrink()
                            .child(
                                div()
                                    .row()
                                    .items_center()
                                    .justify_between()
                                    .gap(6.0)
                                    .child(
                                        div()
                                            .row()
                                            .items_center()
                                            .gap(6.0)
                                            .child(icon_sized(Icon::Agents, t.text_muted, SIZE_SMALL))
                                            .child(text(author, t.small_mono().weight(600), t.text_muted))
                                            .child(stamp),
                                    )
                                    .child(copy_btn(
                                        Id::new("chat-copy-msg").with(item_idx),
                                        "Copy",
                                        "Copy message",
                                        body.clone(),
                                        "Copied message",
                                    )),
                            )
                            .children(seg_els)
                    }
                    ChatItem::Tool { summary, done, failed } => {
                        let (glyph, color) = if *failed {
                            (extra_icon_sized(ExtraIcon::XCircle, t.note, SIZE_SMALL), t.note)
                        } else if *done {
                            (icon_sized(Icon::Check, t.text_muted, SIZE_SMALL), t.text_muted)
                        } else {
                            (icon_sized(Icon::Terminal, t.cue, SIZE_SMALL), t.text_muted)
                        };
                        let tool_el = selectable_text(
                            cx,
                            Id::new("chat-tool").with(item_idx),
                            format!("Tool output, {full_t}"),
                            summary.clone(),
                            summary.clone(),
                            t.small_mono(),
                            color,
                            (fallback_w - 86.0).max(100.0),
                            w.chat_selection,
                            sel_hooks.clone(),
                        );
                        div()
                            .row()
                            .items_center()
                            .gap(6.0)
                            .w_full()
                            .px(8.0)
                            .py(3.0)
                            .bg(t.raised)
                            .border(t.line)
                            .no_shrink()
                            .child(glyph)
                            .child(div().col().grow(1.0).child(tool_el))
                            .child(stamp)
                    }
                    ChatItem::Plan(entries) => {
                        let joined = entries.join("\n");
                        let plan_el = selectable_text(
                            cx,
                            Id::new("chat-plan").with(item_idx),
                            format!("Agent plan, {full_t}"),
                            joined.clone(),
                            joined.clone(),
                            t.small_mono(),
                            t.text,
                            (fallback_w - 20.0).max(100.0),
                            w.chat_selection,
                            sel_hooks.clone(),
                        );
                        div()
                            .col()
                            .w_full()
                            .gap(4.0)
                            .px(10.0)
                            .py(6.0)
                            .bg(t.raised)
                            .border(t.line)
                            .no_shrink()
                            .child(
                                div()
                                    .row()
                                    .items_center()
                                    .justify_between()
                                    .gap(6.0)
                                    .child(
                                        div()
                                            .row()
                                            .items_center()
                                            .gap(6.0)
                                            .child(text("PLAN", t.small_mono().weight(600), t.cue))
                                            .child(stamp),
                                    )
                                    .child(copy_btn(
                                        Id::new("chat-copy-msg").with(item_idx),
                                        "Copy",
                                        "Copy message",
                                        joined,
                                        "Copied message",
                                    )),
                            )
                            .child(plan_el)
                    }
                    ChatItem::PresentMcpBlocked(detail) => {
                        let summary =
                            "Editor tools (taco-present) blocked by organization policy (disableSideloadFlags).";
                        let notice_w =
                            if wide { (fallback_w - 220.0).max(120.0) } else { (fallback_w - 44.0).max(120.0) };
                        let notice_el = selectable_text(
                            cx,
                            Id::new("chat-present-notice").with(item_idx),
                            format!("Editor tools notice, {full_t}"),
                            summary.to_owned(),
                            detail.clone(),
                            t.small_mono(),
                            t.text_muted,
                            notice_w,
                            w.chat_selection,
                            sel_hooks.clone(),
                        );
                        let link_btn = div()
                            .id(Id::new("chat-present-mcp-docs").with(item_idx))
                            .focusable()
                            .key_context("Button")
                            .row()
                            .items_center()
                            .gap(4.0)
                            .h(20.0)
                            .px(6.0)
                            .no_shrink()
                            .hover_bg(t.hover)
                            .focus_ring(t.focus)
                            .child(text("How to enable", t.small_mono().weight(600), t.cue))
                            .child(extra_icon_sized(ExtraIcon::External, t.cue, SIZE_SMALL))
                            .on_click(move |cx, _| send(cx, q, Msg::Agents(AgentsMsg::OpenPresentMcpDocs)))
                            .on_action("button::press", move |cx| {
                                send(cx, q, Msg::Agents(AgentsMsg::OpenPresentMcpDocs))
                            })
                            .access(Access::new(Role::Link).label(
                                "Editor tools when the organization blocks client MCP servers (docs/agents.md)",
                            ));
                        if wide {
                            div()
                                .row()
                                .items_center()
                                .gap(6.0)
                                .w_full()
                                .px(8.0)
                                .py(4.0)
                                .bg(t.raised)
                                .border(t.line)
                                .no_shrink()
                                .child(extra_icon_sized(ExtraIcon::Info, t.cue, SIZE_SMALL))
                                .child(div().col().grow(1.0).child(notice_el))
                                .child(stamp)
                                .child(link_btn)
                        } else {
                            div()
                                .col()
                                .gap(4.0)
                                .w_full()
                                .px(8.0)
                                .py(6.0)
                                .bg(t.raised)
                                .border(t.line)
                                .no_shrink()
                                .child(
                                    div()
                                        .row()
                                        .items_start()
                                        .gap(6.0)
                                        .w_full()
                                        .child(div().pt(2.0).child(extra_icon_sized(
                                            ExtraIcon::Info,
                                            t.cue,
                                            SIZE_SMALL,
                                        )))
                                        .child(div().col().grow(1.0).child(notice_el)),
                                )
                                .child(
                                    div()
                                        .row()
                                        .items_center()
                                        .justify_between()
                                        .gap(6.0)
                                        .pl(18.0)
                                        .child(stamp)
                                        .child(link_btn),
                                )
                        }
                    }
                    ChatItem::System { text: note, error } => {
                        let sys_el = selectable_text(
                            cx,
                            Id::new("chat-sys").with(item_idx),
                            format!("{}, {full_t}", if *error { "Agent error" } else { "Session notice" }),
                            note.clone(),
                            note.clone(),
                            t.small_mono(),
                            if *error { t.note } else { t.text_muted },
                            (fallback_w - 64.0).max(100.0),
                            w.chat_selection,
                            sel_hooks.clone(),
                        );
                        div()
                            .row()
                            .items_center()
                            .gap(6.0)
                            .w_full()
                            .px(4.0)
                            .py(2.0)
                            .no_shrink()
                            .child(div().col().grow(1.0).child(sys_el))
                            .child(stamp)
                    }
                    ChatItem::UiAction { agent, summary, ok, seq } => {
                        let entry = UiActionLogEntry {
                            node: node.to_owned(),
                            agent: agent.clone(),
                            summary: summary.clone(),
                            ok: *ok,
                            at: timed.at,
                            after_activity: timed.activity_pos,
                            seq: *seq,
                        };
                        self.ui_action_log_row(cx, item_idx, &entry, Some(stamp))
                    }
                };
                stream_children.push(el);
            }
        }

        // Inline approval cards inside the chat stream.
        for p in &pending {
            let what =
                if p.paths.is_empty() { p.title.clone() } else { format!("{} ({})", p.title, p.paths.join(", ")) };
            let warning = if p.outside_worktree { " Touches files outside the agent's worktree." } else { "" };
            let label = format!("Approval request: {} asks {}.{warning}", p.agent, what);
            let (n1, n2, n3) = (node.to_owned(), node.to_owned(), node.to_owned());
            let id = p.id;
            let mut btns = div().row().items_center().gap(6.0).wrap_children();
            if !p.edits.is_empty() {
                btns =
                    btns.child(button(cx, Id::new("req-diff").with(id), "Show diff", ButtonKind::Ghost, move |cx| {
                        send(cx, q, Msg::Agents(AgentsMsg::Proposal { node: n3.clone(), id }))
                    }));
            }
            let asking_reason = self.agents.reject_reason_for.as_ref().is_some_and(|(n, i)| n == node && *i == id);
            btns =
                btns.child(button(cx, Id::new("req-allow").with(id), "Allow once", ButtonKind::Primary, move |cx| {
                    send(cx, q, Msg::Agents(AgentsMsg::Decide { node: n1.clone(), id, allow: true }))
                }));
            let reason_row = if asking_reason {
                let (n4, n5) = (node.to_owned(), node.to_owned());
                let hooks = InputHooks {
                    on_submit: Some(Rc::new(move |cx, _| {
                        send(cx, q, Msg::Agents(AgentsMsg::RejectWithReason { node: n4.clone(), id }))
                    })),
                    on_escape: Some(Rc::new(move |cx| send(cx, q, Msg::Agents(AgentsMsg::CancelRejectReason)))),
                    ..InputHooks::default()
                };
                Some(
                    div()
                        .row()
                        .items_center()
                        .gap(6.0)
                        .w_full()
                        .child(div().grow(1.0).child(input(
                            cx,
                            Id::new("req-reason").with(id),
                            "Reason for rejecting, sent to the agent",
                            "Why not (optional)",
                            &w.reject_reason,
                            hooks,
                        )))
                        .child(button(cx, Id::new("req-reject").with(id), "Reject", ButtonKind::Secondary, move |cx| {
                            send(cx, q, Msg::Agents(AgentsMsg::RejectWithReason { node: n5.clone(), id }))
                        }))
                        .child(button(
                            cx,
                            Id::new("req-reason-cancel").with(id),
                            "Back",
                            ButtonKind::Ghost,
                            move |cx| send(cx, q, Msg::Agents(AgentsMsg::CancelRejectReason)),
                        )),
                )
            } else {
                let n4 = node.to_owned();
                btns = btns
                    .child(button(cx, Id::new("req-reject").with(id), "Reject", ButtonKind::Secondary, move |cx| {
                        send(cx, q, Msg::Agents(AgentsMsg::Decide { node: n2.clone(), id, allow: false }))
                    }))
                    .child(button(
                        cx,
                        Id::new("req-reject-why").with(id),
                        "Reject with reason...",
                        ButtonKind::Ghost,
                        move |cx| send(cx, q, Msg::Agents(AgentsMsg::AskRejectReason { node: n4.clone(), id })),
                    ));
                None
            };

            let badge = div()
                .row()
                .items_center()
                .gap(4.0)
                .h(18.0)
                .px(6.0)
                .no_shrink()
                .bg(t.accent)
                .child(extra_icon_sized(ExtraIcon::Warning, t.on_accent, 11.0))
                .child(text("Approval needed", t.small_mono().weight(600), t.on_accent));

            let card = div()
                .row()
                .w_full()
                .no_shrink()
                .bg(t.selection)
                .border(t.line_strong)
                .child(div().w(3.0).bg(t.accent).no_shrink())
                .child(
                    div()
                        .col()
                        .grow(1.0)
                        .gap(6.0)
                        .p(8.0)
                        .child(div().row().items_center().gap(6.0).child(badge).child(text(
                            &p.kind,
                            t.small_mono(),
                            t.text_muted,
                        )))
                        .child(
                            text(
                                format!("{what}{warning}"),
                                t.ui_text(),
                                if p.outside_worktree { t.note } else { t.text },
                            )
                            .wrapped(),
                        )
                        .child(btns)
                        .children(reason_row),
                )
                .access(Access::new(Role::Group).label(label));
            stream_children.push(card);
        }

        // Inline UI-control approval cards (`agents.ui_control = "ask"` or destructive actions).
        stream_children.extend(ui_approval_cards);

        // Inline URL proposal cards queued by `taco_propose_url`.
        stream_children.extend(web_cards);

        if let Some((err_msg, true)) = &self.agents.message {
            let err_el = selectable_text(
                cx,
                Id::new("chat-err-msg"),
                "Agent error",
                err_msg.clone(),
                err_msg.clone(),
                t.small_mono(),
                t.note,
                fallback_w,
                w.chat_selection,
                sel_hooks,
            );
            stream_children.push(div().col().w_full().px(4.0).py(2.0).no_shrink().child(err_el));
        }

        // Scrollable chat viewport: stays pinned to the bottom for new messages, and scrolls
        // focused items inside the chat viewport into view when navigated via Tab.
        let vp_id = Id::new("agent-chat-viewport");
        let focused = cx.focused_id();
        if cx.read(&w.focus_seen, |s| *s) != focused {
            cx.update(&w.focus_seen, |s, _| *s = focused);
            if let (Some(fid), Some(vp)) = (focused, cx.rect_of(vp_id))
                && cx.focus_within(vp_id)
                && let Some(r) = cx.rect_of(fid)
            {
                if r.y < vp.y {
                    cx.update(&w.chat_scroll, |s, _| s.scroll_by(r.y - vp.y - 8.0));
                } else if r.bottom() > vp.bottom() {
                    cx.update(&w.chat_scroll, |s, _| s.scroll_by(r.bottom() - vp.bottom() + 8.0));
                }
            }
        }

        let scroll_state = cx.read(&w.chat_scroll, |s| *s);
        let offset = scroll_state.effective();
        let st_scroll = w.chat_scroll;
        let st_vp = w.chat_scroll;
        let st_content = w.chat_scroll;

        let inner = div().col().w_full().gap(6.0).p(10.0).no_shrink().mt(-offset).children(stream_children).on_layout(
            move |cx, rect| {
                let (known, pinned) = cx.read(&st_content, |s| (s.content, s.pinned_bottom));
                if (known - rect.h).abs() > 0.5 {
                    cx.update(&st_content, |s, _| s.content = rect.h);
                    if pinned {
                        cx.notify();
                    }
                }
            },
        );

        let summary_value = chat_a11y_summary(&items);
        let mut viewport = div()
            .id(vp_id)
            .col()
            .grow(1.0)
            .clip()
            .child(inner)
            .on_scroll(move |cx, _dx, dy| {
                cx.update(&st_scroll, |s, _| s.scroll_by(dy));
            })
            .on_layout(move |cx, rect| {
                let known = cx.read(&st_vp, |s| s.viewport);
                if (known - rect.h).abs() > 0.5 {
                    cx.update(&st_vp, |s, _| s.viewport = rect.h);
                }
            })
            .access(Access::new(Role::Group).label(format!("Chat with {display}")).value(summary_value));

        if scroll_state.content > scroll_state.viewport && scroll_state.viewport > 0.0 {
            let max = scroll_state.max();
            let thumb = (scroll_state.viewport * scroll_state.viewport / scroll_state.content).max(24.0);
            let top = if max > 0.0 { offset / max * (scroll_state.viewport - thumb) } else { 0.0 };
            viewport =
                viewport.child(div().absolute_right(1.0, top).w(4.0).h(thumb).bg(t.scroll_thumb).hit_transparent());
        }

        // Bottom prompt composer (or Resume bar when the session is stopped).
        let bottom_bar = if stopped {
            let resume_node = node.to_owned();
            let resume_agent = snap.name.clone();
            let caption = match &snap.status {
                AgentStatus::Error(_) => {
                    format!("Session failed on {}. Resume to continue in this worktree.", snap.branch)
                }
                _ => format!("Session stopped on {}. Resume to continue in this worktree.", snap.branch),
            };
            div()
                .row()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(layout::TEXT_INSET)
                .py(8.0)
                .bg(t.raised)
                .no_shrink()
                .child(
                    div()
                        .row()
                        .items_center()
                        .gap(6.0)
                        .grow(1.0)
                        .child(icon_sized(Icon::Paused, t.text_muted, SIZE_SMALL))
                        .child(text(caption, t.ui_text(), t.text_muted).wrapped().grow(1.0)),
                )
                .child(button(cx, Id::new("agent-resume"), "Resume", ButtonKind::Primary, move |cx| {
                    send(
                        cx,
                        q,
                        Msg::Agents(AgentsMsg::Resume { node: resume_node.clone(), agent: resume_agent.clone() }),
                    )
                }))
        } else {
            let on_prompt = InputHooks {
                on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Agents(AgentsMsg::Prompt)))),
                ..InputHooks::default()
            };
            div()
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
                    "Message the agent",
                    &w.prompt,
                    on_prompt,
                )))
                .child(button(cx, Id::new("agent-send"), "Send", ButtonKind::Secondary, msg(AgentsMsg::Prompt)))
        };

        let mut col = div().col().grow(1.0).child(chat_header).child(div().h(1.0).bg(t.line).no_shrink());
        if let Some(strip) = self.present_marks_strip(cx, node, &snap.name, wide) {
            col = col.child(strip).child(div().h(1.0).bg(t.line).no_shrink());
        }
        col.child(viewport).child(div().h(1.0).bg(t.line).no_shrink()).child(bottom_bar)
    }

    /// Simple new-session composer: session switcher dropdown at the top, two dropdown pickers
    /// (Model and Machine), a prompt box, and optional Repository / Session name tucked behind a
    /// small "More" control.
    fn new_session_view(&self, cx: &mut Cx, w: &Widgets, can_cancel: bool) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let kind_val = self.agents.chosen_kind().unwrap_or_else(|| "none".into());
        let node_val = self.agents.form.node.clone().unwrap_or_else(|| "Auto".into());
        let repo_val = self.agents.chosen_repo().unwrap_or_else(|| "none".into());
        let open_kind = self.agents.open_picker.is_some_and(|(k, _)| k == AgentPicker::Kind);
        let open_node = self.agents.open_picker.is_some_and(|(k, _)| k == AgentPicker::Node);
        let open_repo = self.agents.open_picker.is_some_and(|(k, _)| k == AgentPicker::Repo);
        let action_h = (t.bar_height() - 8.0).max(24.0);

        let picker = self.session_picker_button(cx, "New session", None, "Session: New session".into());
        let header_left = div().row().items_center().gap(6.0).grow(1.0).clip().child(picker);

        let mut header = div()
            .row()
            .items_center()
            .justify_between()
            .gap(8.0)
            .h(t.bar_height())
            .px(8.0)
            .bg(t.raised)
            .no_shrink()
            .child(header_left);
        if can_cancel {
            header = header.child(icon_button(
                cx,
                Id::new("agent-new-close"),
                "Close new session",
                action_h,
                None,
                icon_sized(Icon::Close, t.text_muted, SIZE_SMALL),
                move |cx| send(cx, q, Msg::Agents(AgentsMsg::CancelCreate)),
            ));
        }

        let picker_btn = |id: Id, caption: &str, value: &str, kind: AgentPicker, is_open: bool| {
            let press = move |cx: &mut Cx| {
                let anchor = cx.rect_of(id).unwrap_or_default();
                send(cx, q, Msg::Agents(AgentsMsg::OpenPicker(kind, anchor)));
            };
            div().col().grow(1.0).gap(4.0).child(text(caption, t.small_mono(), t.text_muted)).child(
                div()
                    .id(id)
                    .focusable()
                    .key_context("Button")
                    .row()
                    .items_center()
                    .justify_between()
                    .gap(6.0)
                    .h(t.control_height())
                    .px(8.0)
                    .bg(if is_open { t.selection } else { t.raised })
                    .hover_bg(if is_open { t.selection } else { t.hover })
                    .border(if is_open { t.line_strong } else { t.line })
                    .focus_ring(t.focus)
                    .child(div().row().grow(1.0).clip().child(text(value, t.ui_text(), t.text)))
                    .child(icon_sized(Icon::CaretDown, t.text_muted, SIZE_SMALL))
                    .on_click(move |cx, _| press(cx))
                    .on_action("button::press", move |cx| press(cx))
                    .access(
                        Access::new(Role::Button).label(format!("{caption}: {value}")).has_popup().expanded(is_open),
                    ),
            )
        };

        let pickers_row = div()
            .row()
            .gap(8.0)
            .w_full()
            .no_shrink()
            .child(picker_btn(Id::new("agent-kind"), "Model", &kind_val, AgentPicker::Kind, open_kind))
            .child(picker_btn(Id::new("agent-node"), "Machine", &node_val, AgentPicker::Node, open_node));

        let more_open = self.agents.form.more;
        let more_toggle = div()
            .id(Id::new("agent-more"))
            .focusable()
            .key_context("Button")
            .row()
            .items_center()
            .gap(4.0)
            .h(22.0)
            .px(4.0)
            .no_shrink()
            .hover_bg(t.hover)
            .focus_ring(t.focus)
            .child(icon_sized(if more_open { Icon::CaretDown } else { Icon::CaretRight }, t.text_muted, SIZE_SMALL))
            .child(text("More", t.small_mono(), t.text_muted))
            .on_click(move |cx, _| send(cx, q, Msg::Agents(AgentsMsg::ToggleMore)))
            .on_action("button::press", move |cx| send(cx, q, Msg::Agents(AgentsMsg::ToggleMore)))
            .access(Access::new(Role::Button).label("More options").expanded(more_open));

        let mut form_body = div().col().grow(1.0).gap(10.0).p(layout::TEXT_INSET).clip().child(pickers_row);

        let mut more_row = div().row().items_center().gap(8.0).no_shrink().child(more_toggle);
        if !more_open {
            more_row = more_row.child(text(format!("repo: {repo_val}"), t.small_mono(), t.text_muted));
        }
        form_body = form_body.child(more_row);

        if more_open {
            let name_col =
                div().col().grow(1.0).gap(4.0).child(text("Session name", t.small_mono(), t.text_muted)).child(input(
                    cx,
                    Id::new("agent-name"),
                    "Session name",
                    "Auto from prompt",
                    &w.name,
                    InputHooks::default(),
                ));
            let extra = div()
                .row()
                .gap(8.0)
                .w_full()
                .no_shrink()
                .child(picker_btn(Id::new("agent-repo"), "Repository", &repo_val, AgentPicker::Repo, open_repo))
                .child(name_col);
            form_body = form_body.child(extra);
        }

        if let Some((err_msg, true)) = &self.agents.message {
            form_body = form_body.child(
                text(err_msg, t.small_mono(), t.note).wrapped().access(Access::new(Role::Label).label(err_msg.clone())),
            );
        } else if let Some(err) = self.agents.nodes.iter().find_map(|n| n.error.as_deref()) {
            let note = if err.starts_with("The Taco node on this machine") || err.starts_with("device ") {
                err.to_owned()
            } else {
                format!("A node did not answer: {err}")
            };
            form_body = form_body
                .child(text(&note, t.small_mono(), t.note).wrapped().access(Access::new(Role::Label).label(note)));
        }

        let on_start = InputHooks {
            on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Agents(AgentsMsg::Start)))),
            ..InputHooks::default()
        };
        let prompt_bar = div()
            .row()
            .items_center()
            .gap(6.0)
            .px(8.0)
            .py(6.0)
            .no_shrink()
            .child(div().grow(1.0).child(input(
                cx,
                Id::new("agent-new-prompt"),
                "Prompt",
                "What should the agent work on?",
                &w.task,
                on_start,
            )))
            .child(button(cx, Id::new("agent-start"), "Start session", ButtonKind::Primary, move |cx| {
                send(cx, q, Msg::Agents(AgentsMsg::Start))
            }));

        div()
            .col()
            .grow(1.0)
            .child(header)
            .child(div().h(1.0).bg(t.line).no_shrink())
            .child(form_body)
            .child(div().h(1.0).bg(t.line).no_shrink())
            .child(prompt_bar)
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
                        .px(layout::TEXT_INSET)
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
            _ => div().col().p(layout::TEXT_INSET).child(text("Loading the file...", t.ui_text(), t.text_muted)),
        };
        let mut actions = self.review_publish_buttons(cx, r);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_session_name_makes_valid_unique_slugs() {
        assert_eq!(derive_session_name("Fix off-by-one in line totals", &[]), "fix-off-by-one");
        assert_eq!(derive_session_name("Say hello to the team!", &[]), "say-hello-to-the");
        assert_eq!(derive_session_name("...", &[]), "session");
        assert_eq!(derive_session_name("Say hello to the team", &["say-hello-to-the".into()]), "say-hello-to-the-2");
    }

    fn entry(text: &str) -> ActivityEntry {
        ActivityEntry { at: 1_700_000_000, text: text.to_owned() }
    }

    #[test]
    fn queued_prompts_are_notices_until_the_node_sends_them() {
        let log = vec![
            entry("you: Check totals"),
            entry("queued: Also check the rounding"),
            entry("turn ended: EndTurn"),
            entry("you: Also check the rounding"),
            entry("queued: one more"),
            entry("queued message dropped: the session ended"),
        ];
        let items: Vec<ChatItem> =
            build_chat_items(None, &log, false, 1_700_000_000).into_iter().map(|t| t.item).collect();
        assert_eq!(
            items,
            vec![
                ChatItem::User("Check totals".into()),
                ChatItem::System { text: "Waits for the turn to end: Also check the rounding".into(), error: false },
                ChatItem::System { text: "turn ended: EndTurn".into(), error: false },
                ChatItem::User("Also check the rounding".into()),
                ChatItem::System { text: "Waits for the turn to end: one more".into(), error: false },
                ChatItem::System { text: "queued message dropped: the session ended".into(), error: true },
            ]
        );
    }

    #[test]
    fn node_notices_about_modes_turns_and_publishing_are_not_agent_messages() {
        let log = vec![
            entry("mode: Accept edits"),
            entry("edit allowed by the session mode Accept edits"),
            entry("turn ended: EndTurn"),
            entry("the agent started a turn on its own"),
            entry("agent: the background build finished"),
            entry("turn ended: EndTurn"),
            entry("pushed agent/x to origin at 0123abcd"),
            entry("opened pull request https://git.example/demo/pull/1 into main"),
        ];
        let items: Vec<ChatItem> =
            build_chat_items(None, &log, false, 1_700_000_000).into_iter().map(|t| t.item).collect();
        let notice = |text: &str| ChatItem::System { text: text.into(), error: false };
        assert_eq!(
            items,
            vec![
                notice("mode: Accept edits"),
                notice("edit allowed by the session mode Accept edits"),
                notice("turn ended: EndTurn"),
                notice("the agent started a turn on its own"),
                ChatItem::Assistant("the background build finished".into()),
                notice("turn ended: EndTurn"),
                notice("pushed agent/x to origin at 0123abcd"),
                notice("opened pull request https://git.example/demo/pull/1 into main"),
            ]
        );
    }

    #[test]
    fn chat_items_fold_tools_and_group_assistant_text() {
        let log = vec![
            entry("started on agent/x in demo"),
            entry("you: Check totals"),
            entry("tool read: src/main.rs"),
            entry("tool done: src/main.rs"),
            entry("Found the issue."),
            entry("Added a test."),
            entry("waiting for approval 1"),
        ];
        let items: Vec<ChatItem> =
            build_chat_items(Some("Check totals"), &log, true, 1_700_000_000).into_iter().map(|t| t.item).collect();
        assert_eq!(
            items,
            vec![
                ChatItem::System { text: "started on agent/x in demo".into(), error: false },
                ChatItem::User("Check totals".into()),
                ChatItem::Tool { summary: "read: src/main.rs".into(), done: false, failed: false },
                ChatItem::Tool { summary: "src/main.rs".into(), done: true, failed: false },
                ChatItem::Assistant("Found the issue.\nAdded a test.".into()),
            ]
        );
    }

    #[test]
    fn blocked_taco_present_mcp_message_becomes_a_notice_not_an_error() {
        let msg = "Session abc starts without MCP server taco-present: Your organization's managed settings (disableSideloadFlags) let Claude Code use MCP servers only from sources that your administrator approved.";
        let from_plain: Vec<ChatItem> =
            build_chat_items(None, &[entry(msg)], false, 1_700_000_000).into_iter().map(|t| t.item).collect();
        assert_eq!(from_plain, vec![ChatItem::PresentMcpBlocked(msg.to_owned())]);

        let from_err: Vec<ChatItem> = build_chat_items(None, &[entry(&format!("error: {msg}"))], false, 1_700_000_000)
            .into_iter()
            .map(|t| t.item)
            .collect();
        assert_eq!(from_err, vec![ChatItem::PresentMcpBlocked(msg.to_owned())]);

        // Even if an adapter emits the MCP notice and the agent reply on the same line without a newline,
        // the reply text is preserved as a separate Assistant item and never swallowed.
        let combined = format!("agent: {msg} Napisałem słowo „banan”.");
        let split: Vec<ChatItem> =
            build_chat_items(None, &[entry(&combined)], false, 1_700_000_000).into_iter().map(|t| t.item).collect();
        assert_eq!(
            split,
            vec![ChatItem::PresentMcpBlocked(msg.to_owned()), ChatItem::Assistant("Napisałem słowo „banan”.".into())]
        );
    }

    #[test]
    fn transliterates_polish_and_european_diacritics_without_splitting_words() {
        assert_eq!(derive_session_name("cześć", &[]), "czesc");
        assert_eq!(derive_session_name("zażółć gęślą jaźń", &[]), "zazolc-gesla-jazn");
        assert_eq!(derive_session_name("ZAŻÓŁĆ GĘŚLĄ JAŹŃ", &[]), "zazolc-gesla-jazn");
        assert_eq!(derive_session_name("cześć, krótko w Rust", &[]), "czesc-krotko-w-rust");
        assert_eq!(derive_session_name("Überprüfung & Größe", &[]), "uberprufung-grosse");
        assert_eq!(derive_session_name("café naïve résumé œuvre", &[]), "cafe-naive-resume-oeuvre");
        assert_eq!(derive_session_name("Příliš žluťoučký kůň", &[]), "prilis-zlutoucky-kun");
        assert_eq!(derive_session_name("Æble øl årgang þorn", &[]), "aeble-ol-argang-thorn");
        assert_eq!(derive_session_name("español niño", &[]), "espanol-nino");
        // Unmapped non-Latin letters are dropped without splitting the word.
        assert_eq!(derive_session_name("hello世界world", &[]), "helloworld");
        // NFD combining marks are dropped without splitting the word.
        assert_eq!(derive_session_name("czes\u{0301}c\u{0301}", &[]), "czesc");
    }

    #[test]
    fn session_title_keeps_polish_first_line_and_shortens_long_prompts() {
        assert_eq!(derive_session_title("cześć, krótko w Rust\ndruga linia").as_deref(), Some("cześć, krótko w Rust"));
        assert_eq!(derive_session_title("  \n  zażółć   gęślą   jaźń  \n").as_deref(), Some("zażółć gęślą jaźń"));
        let long = "zażółć ".repeat(15);
        let titled = derive_session_title(&long).unwrap();
        assert!(titled.ends_with("..."), "{titled}");
        assert!(titled.chars().count() <= 63, "{titled}");
    }

    #[test]
    fn agent_prefix_is_stripped_and_raw_tool_ids_stay_out_of_a11y_summary() {
        let log = vec![
            entry("you: cześć"),
            entry("tool read: Read src/lib.rs"),
            entry("tool done: toolu_01LdAbCdEfGhIjKl"),
            entry("agent: Cześć! Znalazłem błąd."),
        ];
        let timed = build_chat_items(None, &log, false, 1_700_000_000);
        let items: Vec<ChatItem> = timed.iter().map(|t| t.item.clone()).collect();
        assert_eq!(
            items,
            vec![
                ChatItem::User("cześć".into()),
                ChatItem::Tool { summary: "read: Read src/lib.rs".into(), done: false, failed: false },
                ChatItem::Tool { summary: "Tool completed".into(), done: true, failed: false },
                ChatItem::Assistant("Cześć! Znalazłem błąd.".into()),
            ]
        );
        let summary = chat_a11y_summary(&timed);
        assert!(!summary.contains("toolu_01Ld"), "{summary}");
        assert!(!summary.contains("agent: "), "{summary}");
        assert!(summary.contains("Read src/lib.rs"), "{summary}");
        assert!(summary.contains("Cześć! Znalazłem błąd."), "{summary}");
    }
}
