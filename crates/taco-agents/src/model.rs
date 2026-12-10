//! The words of the agents module, independent of the protocol version. A [`Dialect`]
//! (see [`crate::dialect`]) translates the wire format into these types.

use serde::{Deserialize, Serialize};

/// The working modes of a session that a device may choose. They are the ACP session modes of
/// the Claude Code adapter that keep the approvals inbox in use; `bypassPermissions` and `auto`
/// are left out on purpose, since with them the agent acts without asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SessionMode {
    /// The agent asks before every edit and command.
    #[default]
    Default,
    /// Edits of files inside the worktree go through without a request; commands still ask.
    AcceptEdits,
    /// The agent plans and does not edit.
    Plan,
}

impl SessionMode {
    pub const ALL: [SessionMode; 3] = [SessionMode::Default, SessionMode::AcceptEdits, SessionMode::Plan];

    /// The ACP mode id.
    pub fn acp_id(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
        }
    }

    pub fn from_acp(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.acp_id() == id)
    }

    /// The name shown in the panel.
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::AcceptEdits => "Accept edits",
            Self::Plan => "Plan",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    Other,
}

impl ToolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Edit => "edit",
            Self::Delete => "delete",
            Self::Move => "move",
            Self::Search => "search",
            Self::Execute => "execute",
            Self::Think => "think",
            Self::Fetch => "fetch",
            Self::SwitchMode => "switch_mode",
            Self::Other => "other",
        }
    }

    /// An unknown kind is `Other`, so a newer agent never breaks an older Taco.
    pub fn parse(s: &str) -> Self {
        match s {
            "read" => Self::Read,
            "edit" => Self::Edit,
            "delete" => Self::Delete,
            "move" => Self::Move,
            "search" => Self::Search,
            "execute" => Self::Execute,
            "think" => Self::Think,
            "fetch" => Self::Fetch,
            "switch_mode" => Self::SwitchMode,
            _ => Self::Other,
        }
    }

    /// Whether a call of this kind changes files.
    pub fn writes(self) -> bool {
        matches!(self, Self::Edit | Self::Delete | Self::Move)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

impl ToolStatus {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(Self::Pending),
            "in_progress" => Some(Self::InProgress),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// A tool call as the agent reports it. `paths` are as the agent wrote them, usually absolute.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub title: String,
    pub kind: ToolKind,
    pub status: ToolStatus,
    pub paths: Vec<String>,
}

/// A later report about a tool call. Missing fields did not change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolUpdate {
    pub id: String,
    pub title: Option<String>,
    pub kind: Option<ToolKind>,
    pub status: Option<ToolStatus>,
    pub paths: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

impl OptionKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "allow_once" => Some(Self::AllowOnce),
            "allow_always" => Some(Self::AllowAlways),
            "reject_once" => Some(Self::RejectOnce),
            "reject_always" => Some(Self::RejectAlways),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionOption {
    pub id: String,
    pub name: String,
    pub kind: OptionKind,
}

/// The answer to a permission request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Selected(String),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanEntry {
    pub content: String,
    pub status: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
}

impl StopReason {
    pub fn parse(s: &str) -> Self {
        match s {
            "max_tokens" => Self::MaxTokens,
            "max_turn_requests" => Self::MaxTurnRequests,
            "refusal" => Self::Refusal,
            "cancelled" => Self::Cancelled,
            _ => Self::EndTurn,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cost {
    pub amount: f64,
    pub currency: String,
}

/// What a protocol version reports about usage. Every field is optional because agents report
/// what they know.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageReport {
    /// Tokens used by one turn, from the answer to a prompt.
    pub turn_tokens: Option<u64>,
    /// Tokens currently in the context window.
    pub context_used: Option<u64>,
    pub context_size: Option<u64>,
    /// Cost of the whole session so far.
    pub cost: Option<Cost>,
}

/// One notification of the agent about its session.
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    Message(String),
    Thought(String),
    ToolCall(ToolCall),
    ToolUpdate(ToolUpdate),
    Plan(Vec<PlanEntry>),
    Usage(UsageReport),
    /// The agent switched the session to the mode with this ACP id (`current_mode_update`).
    Mode(String),
}

impl Update {
    /// Whether the update is work of the agent (text, thoughts, tool calls, a plan), as opposed
    /// to bookkeeping such as usage or a mode change.
    pub fn is_activity(&self) -> bool {
        !matches!(self, Update::Usage(_) | Update::Mode(_))
    }
}

/// One file edit an agent proposes, as the permission request shows it (ACP `diff` content).
/// `old` is `None` for a file that does not exist yet. Text over [`EditPreview::LIMIT`] bytes
/// is cut at a character boundary and `truncated` is set, so a request never carries a whole
/// large file over the network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditPreview {
    pub path: String,
    pub old: Option<String>,
    pub new: String,
    pub truncated: bool,
}

impl EditPreview {
    pub const LIMIT: usize = 64 * 1024;

    pub fn new(path: &str, old: Option<&str>, new: &str) -> Self {
        let (old, cut_old) = match old {
            Some(o) => {
                let (t, c) = cut(o);
                (Some(t), c)
            }
            None => (None, false),
        };
        let (new, cut_new) = cut(new);
        Self { path: path.to_owned(), old, new, truncated: cut_old || cut_new }
    }
}

fn cut(text: &str) -> (String, bool) {
    if text.len() <= EditPreview::LIMIT {
        return (text.to_owned(), false);
    }
    let mut end = EditPreview::LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

/// A permission request as the protocol delivers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawPermission {
    pub session: String,
    pub tool: ToolCall,
    pub options: Vec<PermissionOption>,
    pub edits: Vec<EditPreview>,
    /// Optional raw MCP/adapter tool name from `_meta.claudeCode.toolName` (used to classify
    /// `taco-present` MCP server calls without relying solely on display title).
    pub meta_tool_name: Option<String>,
    /// The shell command of an `execute` call, from `rawInput.command`, when the agent sent it.
    pub command: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PromptResult {
    pub stop: StopReason,
    pub usage: UsageReport,
}
