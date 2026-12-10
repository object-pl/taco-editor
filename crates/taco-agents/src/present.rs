//! Agent presentation: display-only directives from an agent on a node to the editor UI on a
//! device (`docs/agent-present.md`).
//!
//! Agents never supply pixel coordinates or mutate files through these tools. Every file path is
//! resolved against the session's worktree first and the editor's workspace second (see
//! [`PathScope`]); anything else is refused. Git refs are validated, diff texts and labels are
//! bounded, and UI targets are named symbolically and validated against the latest UI snapshot
//! reported by the following device.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agent::{is_absolute, relative_to_worktree};
use crate::model::EditPreview;
use crate::review;
use crate::worktree::git;

/// Wire version for presentation sync messages. Unknown versions are ignored cleanly by devices.
/// Version 2: paths of the display and read tools belong to the session's worktree
/// ([`PathScope`], [`PresentCommand::OpenSessionFile`]). A device of version 1 would open such a
/// path in its own workspace, so the two versions exchange no commands.
pub const PRESENT_PROTOCOL_VERSION: u16 = 2;

/// The largest worktree file `taco_open_file` sends to the device.
pub const MAX_SESSION_FILE_BYTES: usize = 1024 * 1024;
/// Lines `taco_read_buffer` returns from a worktree file when `end_line` is omitted.
const SESSION_READ_MAX_LINES: usize = 200;
/// Bytes `taco_read_buffer` returns from a worktree file at most.
const SESSION_READ_MAX_BYTES: usize = 256 * 1024;

/// Which tree a path in a presentation command belongs to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathScope {
    /// The folder open in the editor on the device; the path is relative to it.
    #[default]
    Workspace,
    /// The git worktree of the agent's session on the node; the path is relative to it. The
    /// device shows such a file as a read-only tab marked as the session's.
    Session,
}

/// Maximum presentation commands retained in one agent's ring buffer.
const MAX_QUEUE: usize = 256;
/// Maximum recent user UI events retained per agent.
const MAX_UI_EVENTS: usize = 200;
/// Maximum active marks/highlights/diffs tracked per agent.
pub const MAX_ACTIVE_ITEMS: usize = 64;
/// Maximum label characters kept on a mark or highlight.
const MAX_LABEL_CHARS: usize = 200;
/// Maximum reason characters kept on a URL proposal.
const MAX_REASON_CHARS: usize = 400;
/// Maximum URL length accepted by `taco_propose_url`.
const MAX_URL_CHARS: usize = 2048;
/// Maximum text edits allowed in a single `taco_edit_file` call.
const MAX_EDITS_PER_CALL: usize = 128;
/// Safety-limit timeout waiting for a device to answer a UI control action (10 minutes).
/// Actions wait until answered, cancelled, the client disconnects, the turn is cancelled, or the
/// session stops; if this safety limit fires, the request is withdrawn from the chat.
pub const DEFAULT_ACTION_TIMEOUT: Duration = Duration::from_secs(600);
/// Poll slice while waiting on a pending UI action so client disconnect / cancellation is detected promptly.
const ACTION_WAIT_SLICE: Duration = Duration::from_millis(100);

/// All tool names exposed by the `taco-present` MCP server.
pub const PRESENT_TOOL_NAMES: &[&str] = &[
    "taco_ui_state",
    "taco_open_file",
    "taco_highlight",
    "taco_mark",
    "taco_show_diff",
    "taco_propose_url",
    "taco_clear",
    "taco_list_commands",
    "taco_run_command",
    "taco_get_setting",
    "taco_set_setting",
    "taco_edit_file",
    "taco_save_file",
    "taco_create_file",
    "taco_rename_path",
    "taco_delete_path",
    "taco_ui_events",
    "taco_read_buffer",
];

/// Policy classification for tools of the `taco-present` MCP server (`docs/agent-present.md` §3.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentToolClass {
    /// Pure inspection (`taco_ui_state`, `taco_list_commands`, `taco_get_setting`, `taco_ui_events`).
    ReadOnly,
    /// Display-only presentation (`taco_open_file`, `taco_highlight`, `taco_mark`, `taco_show_diff`, `taco_clear`).
    DisplayOnly,
    /// Proposes a web page; consent is enforced by `agents.open_pages` on the device.
    OpenPage,
    /// State-changing UI control or editor editing; consent is enforced by `agents.ui_control` on the device.
    UiControl,
    /// Destructive UI control (`taco_delete_path`); always asks on the device (refused under `never`).
    DestructiveUiControl,
}

/// Classifies a canonical `taco-present` tool name (without any MCP server prefix).
pub fn classify_present_tool_name(name: &str) -> Option<PresentToolClass> {
    match name {
        "taco_ui_state" | "taco_list_commands" | "taco_get_setting" | "taco_ui_events" => {
            Some(PresentToolClass::ReadOnly)
        }
        "taco_open_file" | "taco_highlight" | "taco_mark" | "taco_show_diff" | "taco_clear" | "taco_read_buffer" => {
            Some(PresentToolClass::DisplayOnly)
        }
        "taco_propose_url" => Some(PresentToolClass::OpenPage),
        "taco_run_command" | "taco_set_setting" | "taco_edit_file" | "taco_save_file" | "taco_create_file"
        | "taco_rename_path" => Some(PresentToolClass::UiControl),
        "taco_delete_path" => Some(PresentToolClass::DestructiveUiControl),
        _ => None,
    }
}

/// Strips a recognized `taco-present` MCP server prefix (e.g. `mcp__taco-present__`) if present,
/// returning the canonical tool name only if it is one of [`PRESENT_TOOL_NAMES`].
pub fn extract_present_mcp_tool<'a>(title: &'a str, meta_tool_name: Option<&'a str>) -> Option<&'a str> {
    let strip = |raw: &'a str| -> Option<&'a str> {
        let trimmed = raw.trim();
        let candidate = trimmed
            .strip_prefix("mcp__taco-present__")
            .or_else(|| trimmed.strip_prefix("mcp__taco_present__"))
            .or_else(|| trimmed.strip_prefix("taco-present/"))
            .or_else(|| trimmed.strip_prefix("taco-present:"))
            .or_else(|| trimmed.strip_prefix("taco_present/"))
            .or_else(|| trimmed.strip_prefix("taco_present:"))
            .map(str::trim)
            .unwrap_or(trimmed);
        classify_present_tool_name(candidate).map(|_| candidate)
    };
    if let Some(meta) = meta_tool_name {
        return strip(meta);
    }
    strip(title)
}

/// Node-level policy classification of an ACP permission request's tool identity for `taco-present`.
pub fn classify_present_mcp_tool(title: &str, meta_tool_name: Option<&str>) -> Option<PresentToolClass> {
    extract_present_mcp_tool(title, meta_tool_name).and_then(classify_present_tool_name)
}

/// How the device handles state-changing UI control calls (`agents.ui_control`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiControlMode {
    /// Ask in the chat for each state-changing call (default).
    #[default]
    Ask,
    /// Execute non-destructive calls automatically; destructive calls still ask.
    Auto,
    /// Refuse all state-changing UI control calls with a clear error.
    Never,
}

impl UiControlMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
            Self::Never => "never",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ask" => Some(Self::Ask),
            "auto" => Some(Self::Auto),
            "never" => Some(Self::Never),
            _ => None,
        }
    }
}

/// Settings layer targeted by `taco_set_setting`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingLayer {
    #[default]
    Machine,
    Group,
    Project,
}

impl SettingLayer {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Machine => "machine",
            Self::Group => "group",
            Self::Project => "project",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "machine" | "user" => Ok(Self::Machine),
            "group" => Ok(Self::Group),
            "project" => Ok(Self::Project),
            other => Err(format!("unknown setting layer `{other}`; valid layers are machine, group, project")),
        }
    }
}

/// One text replacement inside `taco_edit_file`. Either `range` or `old_text` is provided.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEditSpec {
    pub range: Option<TextRange>,
    pub old_text: Option<String>,
    pub new_text: String,
}

/// A state-changing UI control or editor editing action executed on the device (`docs/agent-present.md` §3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiAction {
    RunCommand {
        id: String,
        args_json: Option<String>,
    },
    SetSetting {
        key: String,
        value_json: String,
        layer: SettingLayer,
    },
    EditFile {
        path: String,
        edits: Vec<FileEditSpec>,
    },
    SaveFile {
        path: Option<String>,
    },
    CreateFile {
        path: String,
        content: String,
    },
    RenamePath {
        from: String,
        to: String,
    },
    DeletePath {
        path: String,
    },
    /// Read-only inspection of the current in-memory buffer text (`taco_read_buffer`, DisplayOnly).
    /// Appended at the end of `UiAction` to preserve postcard discriminant order.
    ReadBuffer {
        path: String,
        start_line: Option<u32>,
        end_line: Option<u32>,
    },
}

impl UiAction {
    /// Whether this action is purely read-only (never mutates UI state, settings, or files) and
    /// therefore bypasses `agents.ui_control` prompts and `never` refusal.
    pub fn is_read_only(&self) -> bool {
        matches!(self, Self::ReadBuffer { .. })
    }
}

/// Device reply to a [`UiAction`], carried back on the next `PresentSync`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiActionReply {
    pub id: String,
    pub ok: bool,
    pub summary: String,
    pub data_json: Option<String>,
}

/// Structured state of one Taco panel in `taco_ui_state`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelState {
    pub id: String,
    pub title: String,
    pub visible: bool,
    pub docked_side: String,
    pub maximized: bool,
}

/// Structured state of one open tab in an editor group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabState {
    pub path: String,
    pub title: String,
    pub kind: String,
    pub dirty: bool,
    pub pinned: bool,
    pub active: bool,
    /// Name of the agent that modified this buffer via `taco_edit_file` (when still unsaved).
    pub changed_by_agent: Option<String>,
    /// Logical line count for text buffers (matches `wc -l`, excluding phantom EOF newline line).
    pub line_count: Option<u32>,
}

/// Structured state of one editor group (pane) in `taco_ui_state`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorGroupInfo {
    pub id: String,
    pub title: String,
    pub active: bool,
    pub active_tab: Option<String>,
    pub tabs: Vec<TabState>,
}

/// Active theme metadata in `taco_ui_state`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeInfo {
    pub id: String,
    pub name: String,
    pub dark: bool,
    pub high_contrast: bool,
}

/// Symbolic layout summary (no pixel coordinates) in `taco_ui_state`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutInfo {
    pub mode: String,
    pub maximized_panel: Option<String>,
    pub visible_tree: String,
}

/// Symbolic description of the currently focused UI element (no pixel coordinates).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusedInfo {
    pub role: String,
    pub label: String,
    pub id: Option<String>,
}

/// Parameter specification for a command that accepts arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandArgSpec {
    pub name: String,
    pub arg_type: String,
    pub required: bool,
    pub description: String,
    pub choices: Vec<String>,
}

/// One command advertised by Taco's command palette (`taco_list_commands`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandInfo {
    pub id: String,
    pub title: String,
    pub category: Option<String>,
    pub args: Vec<CommandArgSpec>,
    pub enabled: bool,
    pub destructive: bool,
}

/// One setting reported by the device for `taco_get_setting` and `taco_ui_state`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingInfo {
    pub key: String,
    pub value_json: String,
    pub default_json: String,
    pub differs_from_default: bool,
    pub origin: Option<String>,
    pub value_type: String,
    pub sensitive: bool,
    pub description: String,
}

/// One recent user UI event reported for `taco_ui_events`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiEvent {
    pub seq: u64,
    pub kind: String,
    pub summary: String,
    pub detail: Option<String>,
}

/// Known Taco panel names for validation before a device has reported its live UI snapshot.
pub const KNOWN_PANELS: &[&str] = &[
    "Explorer",
    "Editor",
    "Source control",
    "Terminal",
    "Problems",
    "Tasks",
    "Test explorer",
    "References",
    "Agent sessions",
    "Agents",
    "Web",
    "Group",
];

/// A 1-based text range inside a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextRange {
    /// 1-based inclusive start line.
    pub start_line: u32,
    /// 1-based inclusive end line (`>= start_line`).
    pub end_line: u32,
    /// Optional 1-based inclusive start column (defaults to 1).
    pub start_column: Option<u32>,
    /// Optional 1-based inclusive end column (defaults to end of `end_line`).
    pub end_column: Option<u32>,
}

impl TextRange {
    pub fn lines(start_line: u32, end_line: u32) -> Self {
        Self { start_line, end_line, start_column: None, end_column: None }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.start_line == 0 {
            return Err("start_line must be >= 1 (line numbers are 1-based)".into());
        }
        if self.end_line < self.start_line {
            return Err(format!("end_line ({}) must be >= start_line ({})", self.end_line, self.start_line));
        }
        if let Some(sc) = self.start_column
            && sc == 0
        {
            return Err("start_column must be >= 1 (column numbers are 1-based)".into());
        }
        if let Some(ec) = self.end_column
            && ec == 0
        {
            return Err("end_column must be >= 1 (column numbers are 1-based)".into());
        }
        if self.start_line == self.end_line
            && let (Some(sc), Some(ec)) = (self.start_column, self.end_column)
            && ec < sc
        {
            return Err(format!("end_column ({ec}) must be >= start_column ({sc}) on the same line"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HighlightStyle {
    Underline,
    Background,
    Box,
}

impl HighlightStyle {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "underline" => Ok(Self::Underline),
            "background" => Ok(Self::Background),
            "box" => Ok(Self::Box),
            other => Err(format!("unknown highlight style `{other}`; valid styles are underline, background, box")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Underline => "underline",
            Self::Background => "background",
            Self::Box => "box",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    Note,
    Cue,
    Warning,
}

impl Tone {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "note" => Ok(Self::Note),
            "cue" => Ok(Self::Cue),
            "warning" => Ok(Self::Warning),
            other => Err(format!("unknown tone `{other}`; valid tones are note, cue, warning")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Cue => "cue",
            Self::Warning => "warning",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElementKind {
    Panel,
    Tab,
    TreeItem,
    Button,
}

impl ElementKind {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "panel" => Ok(Self::Panel),
            "tab" => Ok(Self::Tab),
            "tree" | "tree_item" | "treeitem" | "file" => Ok(Self::TreeItem),
            "button" => Ok(Self::Button),
            other => Err(format!("unknown element kind `{other}`; valid kinds are panel, tab, tree_item, button")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Panel => "panel",
            Self::Tab => "tab",
            Self::TreeItem => "tree_item",
            Self::Button => "button",
        }
    }
}

/// What a `taco_mark` rectangle attaches to. Never accepts pixel coordinates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarkTarget {
    Range { path: String, range: TextRange, scope: PathScope },
    Element { kind: Option<ElementKind>, name: String },
}

/// One display-only presentation command queued by an agent for devices following it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PresentCommand {
    /// Opens a file of the editor's workspace (`path` relative to it).
    OpenFile {
        path: String,
        line: u32,
        column: u32,
    },
    Highlight {
        id: String,
        path: String,
        ranges: Vec<TextRange>,
        style: HighlightStyle,
        tone: Tone,
        label: Option<String>,
        scope: PathScope,
    },
    Mark {
        id: String,
        target: MarkTarget,
        tone: Tone,
        label: Option<String>,
    },
    ShowDiff {
        id: String,
        path: String,
        title: String,
        old_text: Option<String>,
        new_text: Option<String>,
    },
    Clear {
        id: Option<String>,
    },
    /// Phase 2: propose a web page or video for the user to inspect (`taco_propose_url`).
    /// Appended at the end of `PresentCommand` to preserve postcard discriminant order.
    ProposeUrl {
        id: String,
        url: String,
        title: Option<String>,
        reason: Option<String>,
    },
    /// Phase 3: state-changing UI control or editor editing action (`docs/agent-present.md` §3).
    /// Appended at the end of `PresentCommand` to preserve postcard discriminant order.
    UiAction {
        id: String,
        action: UiAction,
    },
    /// Withdraws a previously queued `UiAction` whose tool call ended (timed out, client closed,
    /// turn cancelled, or session stopped) so its approval card disappears and never runs later.
    /// Appended at the end of `PresentCommand` to preserve postcard discriminant order.
    WithdrawUiAction {
        id: String,
    },
    /// Opens a file of the session's worktree (`path` relative to it) with the text the node
    /// read, in a read-only tab marked as the session's. Opening it again replaces the text.
    OpenSessionFile {
        path: String,
        line: u32,
        column: u32,
        text: String,
    },
}

/// A sequenced presentation command emitted by `agent`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresentEnvelope {
    pub seq: u64,
    pub agent: String,
    pub command: PresentCommand,
}

/// One addressable UI element currently known to the device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedElement {
    pub kind: ElementKind,
    pub name: String,
}

/// One editor pane's visible view state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorViewInfo {
    pub pane: String,
    pub tabs: Vec<String>,
    pub active_file: Option<String>,
    /// 1-based inclusive visible line range `(first_line, last_line)`.
    pub visible_lines: Option<(u32, u32)>,
    /// 1-based `(line, column)` of the primary caret.
    pub cursor: Option<(u32, u32)>,
    /// 1-based `(start_line, start_col, end_line, end_col)` when text is selected.
    pub selection: Option<(u32, u32, u32, u32)>,
}

/// What the user currently sees on the device following an agent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiSnapshot {
    pub active_pane: Option<String>,
    pub active_file: Option<String>,
    pub editors: Vec<EditorViewInfo>,
    pub visible_panels: Vec<String>,
    pub elements: Vec<NamedElement>,
    pub off_screen_ids: Vec<String>,
    /// Phase 3 structured UI state (small stable IDs, no pixel coordinates).
    pub panels: Vec<PanelState>,
    pub editor_groups: Vec<EditorGroupInfo>,
    pub theme: Option<ThemeInfo>,
    pub layout: Option<LayoutInfo>,
    pub focused: Option<FocusedInfo>,
    pub open_dialogs: Vec<String>,
    pub settings: Vec<SettingInfo>,
    pub commands: Vec<CommandInfo>,
    pub ui_control: UiControlMode,
    pub recent_events: Vec<UiEvent>,
    /// Replies to completed or rejected `PresentCommand::UiAction` requests.
    pub action_replies: Vec<UiActionReply>,
    /// Absolute path of the active workspace root currently open in the editor (not the agent's worktree).
    pub workspace_root: Option<String>,
}

impl UiSnapshot {
    /// Builds the compact JSON representation returned by `taco_ui_state` (omits the full
    /// command catalog and default settings; includes only settings that differ from default).
    pub fn to_state_json(&self) -> Value {
        let mut overrides = serde_json::Map::new();
        for s in &self.settings {
            if s.differs_from_default {
                let val: Value = serde_json::from_str(&s.value_json).unwrap_or(Value::String(s.value_json.clone()));
                overrides.insert(
                    s.key.clone(),
                    json!({
                        "value": val,
                        "layer": s.origin,
                    }),
                );
            }
        }
        json!({
            "workspace_root": self.workspace_root,
            "active_pane": self.active_pane,
            "active_file": self.active_file,
            "editors": self.editors,
            "visible_panels": self.visible_panels,
            "elements": self.elements,
            "off_screen_ids": self.off_screen_ids,
            "panels": self.panels,
            "editor_groups": self.editor_groups,
            "theme": self.theme,
            "layout": self.layout,
            "focused": self.focused,
            "open_dialogs": self.open_dialogs,
            "settings_overrides": Value::Object(overrides),
            "ui_control": self.ui_control,
        })
    }
    /// Whether `kind`/`name` resolves to an element in this snapshot.
    pub fn find_element(&self, kind: Option<ElementKind>, name: &str) -> Option<&NamedElement> {
        let needle = name.trim();
        self.elements.iter().find(|e| {
            kind.is_none_or(|k| k == e.kind)
                && (e.name.eq_ignore_ascii_case(needle)
                    || (e.kind == ElementKind::Tab
                        && e.name.rsplit('/').next().is_some_and(|base| base.eq_ignore_ascii_case(needle))))
        })
    }

    /// Formatted list of valid element names for an error message.
    pub fn valid_names_summary(&self) -> String {
        let mut by_kind: BTreeMap<ElementKind, Vec<&str>> = BTreeMap::new();
        for e in &self.elements {
            by_kind.entry(e.kind).or_default().push(e.name.as_str());
        }
        let mut parts = Vec::new();
        for (kind, mut names) in by_kind {
            names.sort_unstable();
            names.dedup();
            parts.push(format!("{}: {}", kind.as_str(), names.join(", ")));
        }
        if parts.is_empty() { format!("panel: {}", KNOWN_PANELS.join(", ")) } else { parts.join("; ") }
    }

    /// Short human-readable summary of what is on screen.
    pub fn describe(&self) -> String {
        let panels = if self.visible_panels.is_empty() { "none".to_owned() } else { self.visible_panels.join(", ") };
        match &self.active_file {
            Some(file) => {
                let cursor = self
                    .editors
                    .iter()
                    .find(|e| e.active_file.as_deref() == Some(file.as_str()))
                    .and_then(|e| e.cursor)
                    .map(|(l, c)| format!(" (Ln {l}, Col {c})"))
                    .unwrap_or_default();
                format!("active file `{file}`{cursor}; visible panels: {panels}")
            }
            None => format!("no active file; visible panels: {panels}"),
        }
    }
}

struct ActionWaiter {
    reply: Mutex<Option<UiActionReply>>,
    cv: Condvar,
}

#[derive(Debug)]
enum WaitOutcome {
    Replied(UiActionReply),
    Cancelled,
    TimedOut,
}

impl ActionWaiter {
    fn new() -> Arc<Self> {
        Arc::new(Self { reply: Mutex::new(None), cv: Condvar::new() })
    }

    fn resolve(&self, reply: UiActionReply) {
        let mut guard = self.reply.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(reply);
            self.cv.notify_all();
        }
    }

    fn wait_cancellable(&self, timeout: Duration, is_cancelled: &dyn Fn() -> bool) -> WaitOutcome {
        let mut guard = self.reply.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + timeout;
        while guard.is_none() {
            if is_cancelled() {
                return WaitOutcome::Cancelled;
            }
            let now = Instant::now();
            if now >= deadline {
                return WaitOutcome::TimedOut;
            }
            let wait_for = (deadline - now).min(ACTION_WAIT_SLICE);
            let (g, _) = self.cv.wait_timeout(guard, wait_for).unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
        match guard.take() {
            Some(reply) => WaitOutcome::Replied(reply),
            None => WaitOutcome::TimedOut,
        }
    }
}

struct AgentState {
    repo: PathBuf,
    worktree: PathBuf,
    branch: String,
    token: String,
    first_seq: u64,
    queue: VecDeque<PresentEnvelope>,
    active_ids: BTreeSet<String>,
    next_id: u64,
    ui: Option<UiSnapshot>,
    events: VecDeque<UiEvent>,
    last_event_seq: u64,
    pending_actions: BTreeMap<String, Arc<ActionWaiter>>,
    mcp_connected: bool,
}

impl AgentState {
    fn next_seq(&self) -> u64 {
        self.first_seq + self.queue.len() as u64
    }

    fn push(&mut self, agent: &str, command: PresentCommand) -> u64 {
        let seq = self.next_seq();
        self.queue.push_back(PresentEnvelope { seq, agent: agent.to_owned(), command });
        while self.queue.len() > MAX_QUEUE {
            self.queue.pop_front();
            self.first_seq += 1;
        }
        seq
    }

    fn since(&self, since: u64) -> (Vec<PresentEnvelope>, u64) {
        let skip = since.saturating_sub(self.first_seq) as usize;
        (self.queue.iter().skip(skip).cloned().collect(), self.next_seq())
    }

    fn alloc_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}-{}", self.next_id)
    }

    fn merge_events(&mut self, incoming: Vec<UiEvent>) {
        for ev in incoming {
            if ev.seq > self.last_event_seq {
                self.last_event_seq = ev.seq;
                self.events.push_back(ev);
                while self.events.len() > MAX_UI_EVENTS {
                    self.events.pop_front();
                }
            }
        }
    }

    fn cancel_all_actions(&mut self, agent: &str, reason: &str) {
        let pending = std::mem::take(&mut self.pending_actions);
        for (id, waiter) in pending {
            self.push(agent, PresentCommand::WithdrawUiAction { id: id.clone() });
            waiter.resolve(UiActionReply { id, ok: false, summary: reason.to_owned(), data_json: None });
        }
    }
}

/// Per-host registry of agent presentation sessions, queues, and latest device UI snapshots.
pub struct PresentHub {
    inner: Mutex<HubInner>,
    action_timeout: Duration,
}

impl Default for PresentHub {
    fn default() -> Self {
        Self { inner: Mutex::new(HubInner::default()), action_timeout: DEFAULT_ACTION_TIMEOUT }
    }
}

#[derive(Default)]
struct HubInner {
    agents: BTreeMap<String, AgentState>,
    tokens: BTreeMap<String, String>,
}

fn new_token() -> String {
    let b: [u8; 16] = rand::random();
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn clean_label(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(MAX_LABEL_CHARS).collect())
}

fn clean_reason(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(MAX_REASON_CHARS).collect())
}

/// Validates a URL for agent presentation (`taco_propose_url`).
///
/// Only `http://` and `https://` URLs with a non-empty host and no embedded credentials are
/// accepted. All other schemes (`file:`, `javascript:`, `data:`, `blob:`, `about:`, `chrome:`,
/// `edge:`, `intent:`, custom protocols) are rejected with a clear message naming the scheme.
pub fn validate_web_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL is empty; provide an http:// or https:// URL".into());
    }
    if trimmed.len() > MAX_URL_CHARS {
        return Err(format!("URL exceeds maximum length of {MAX_URL_CHARS} characters"));
    }
    if trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err("URL must not contain control characters".into());
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| {
        if let Some((scheme, _)) = trimmed.split_once(':')
            && !scheme.is_empty()
            && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            && !scheme.eq_ignore_ascii_case("http")
            && !scheme.eq_ignore_ascii_case("https")
        {
            return format!("URL scheme `{scheme}:` is not allowed; only http:// and https:// URLs are permitted");
        }
        format!("invalid URL `{trimmed}`: {e}")
    })?;
    match parsed.scheme() {
        "http" | "https" => {}
        scheme => {
            return Err(format!("URL scheme `{scheme}:` is not allowed; only http:// and https:// URLs are permitted"));
        }
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err("URL must include a host name".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URLs containing embedded credentials (user:pass@) are not allowed".into());
    }
    Ok(parsed.to_string())
}

fn clip_text(text: &str) -> String {
    if text.len() <= EditPreview::LIMIT {
        return text.to_owned();
    }
    let mut end = EditPreview::LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// The two roots a path of a presentation tool may lie in: the session's worktree on the node and
/// the folder open in the editor of the following device (`None` while no device follows).
#[derive(Clone, Copy)]
struct Roots<'a> {
    worktree: &'a Path,
    workspace: Option<&'a str>,
}

impl Roots<'_> {
    fn outside(&self, raw: &str) -> String {
        let workspace = self
            .workspace
            .map_or_else(|| "unknown, because no Taco device follows this session".to_owned(), |w| format!("`{w}`"));
        format!(
            "`{raw}` is outside the session's worktree (`{}`) and the editor's workspace ({workspace})",
            self.worktree.display()
        )
    }

    /// The path of a display or read tool: relative to the worktree, or absolute inside the
    /// worktree or the workspace. With `must_exist`, a worktree path has to be a file.
    fn resolve(&self, raw: &str, must_exist: bool) -> Result<(PathScope, String), String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("path is empty".into());
        }
        let resolved = if let Some(rel) = relative_to_worktree(self.worktree, trimmed) {
            (PathScope::Session, rel)
        } else if let Some(rel) = self.in_workspace(trimmed) {
            (PathScope::Workspace, rel)
        } else {
            return Err(self.outside(raw));
        };
        not_git_internals(raw, &resolved.1)?;
        if must_exist && resolved.0 == PathScope::Session {
            self.session_file(&resolved.1)?;
        }
        Ok(resolved)
    }

    /// The path of an editing tool, which changes the editor's workspace: relative to the
    /// workspace, or absolute inside it. A path in the worktree is refused with the reason.
    fn resolve_workspace(&self, tool: &str, raw: &str) -> Result<String, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("path is empty".into());
        }
        let rel = if is_absolute(trimmed) {
            if relative_to_worktree(self.worktree, trimmed).is_some() {
                return Err(format!(
                    "`{raw}` is in the session's worktree; {tool} changes the editor's workspace. Change worktree files with your own file tools (they reach the workspace through the review) and show them with taco_open_file"
                ));
            }
            self.in_workspace(trimmed).ok_or_else(|| self.outside(raw))?
        } else {
            // Lexically inside the workspace: `..` may not climb out of it.
            relative_to_worktree(Path::new("/workspace"), &format!("/workspace/{trimmed}"))
                .ok_or_else(|| format!("`{raw}` is outside the editor's workspace"))?
        };
        not_git_internals(raw, &rel)?;
        Ok(rel)
    }

    fn in_workspace(&self, raw: &str) -> Option<String> {
        let root = self.workspace?;
        if !is_absolute(raw) {
            return None;
        }
        relative_to_worktree(Path::new(root), raw)
    }

    /// The full path of a worktree file, checked after symbolic links are followed, so that a
    /// link inside the worktree cannot hand out a file from elsewhere on the node.
    fn session_file(&self, rel: &str) -> Result<PathBuf, String> {
        let full = self.worktree.join(rel);
        if !full.is_file() {
            return Err(format!("file `{rel}` was not found in the session's worktree"));
        }
        let real = full.canonicalize().map_err(|e| format!("`{rel}`: {e}"))?;
        let root = self.worktree.canonicalize().map_err(|e| format!("the session's worktree: {e}"))?;
        if !real.starts_with(&root) {
            return Err(format!("`{rel}` is a link that leads out of the session's worktree"));
        }
        Ok(real)
    }

    /// The text of a worktree file, for the device or for the agent.
    fn session_text(&self, rel: &str) -> Result<String, String> {
        let full = self.session_file(rel)?;
        let bytes = std::fs::read(&full).map_err(|e| format!("`{rel}`: {e}"))?;
        if bytes.len() > MAX_SESSION_FILE_BYTES {
            return Err(format!(
                "`{rel}` has {} bytes; taco_open_file shows worktree files up to {MAX_SESSION_FILE_BYTES} bytes",
                bytes.len()
            ));
        }
        String::from_utf8(bytes).map_err(|_| format!("`{rel}` is not UTF-8 text"))
    }
}

fn not_git_internals(raw: &str, rel: &str) -> Result<(), String> {
    if rel == "." || rel == ".git" || rel.starts_with(".git/") {
        return Err(format!("`{raw}` is not a repository file"));
    }
    Ok(())
}

/// `taco_read_buffer` for a worktree file: the lines the agent asked for, read from the node's disk.
fn read_session_lines(
    roots: Roots<'_>,
    rel: &str,
    start_line: Option<u32>,
    end_line: Option<u32>,
) -> Result<Value, String> {
    let text = roots.session_text(rel)?;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let total = lines.len();
    let (first, last, capped) = if total == 0 {
        (1, 0, false)
    } else {
        let first = start_line.map_or(1, |n| n as usize);
        if first > total {
            return Err(format!("`start_line` ({first}) is out of bounds for `{rel}` ({total} lines)"));
        }
        match end_line {
            Some(n) => (first, (n as usize).min(total), false),
            None => {
                let cap = first + SESSION_READ_MAX_LINES - 1;
                if total > cap { (first, cap, true) } else { (first, total, false) }
            }
        }
    };
    let mut slice = if total == 0 { String::new() } else { lines[first - 1..last].concat() };
    let cut = slice.len() > SESSION_READ_MAX_BYTES;
    if cut {
        let mut end = SESSION_READ_MAX_BYTES;
        while !slice.is_char_boundary(end) {
            end -= 1;
        }
        slice.truncate(end);
    }
    let note = if capped {
        Some(format!(
            "Showing lines {first}..={last} of {total} (capped at {SESSION_READ_MAX_LINES} lines when end_line is omitted). Call taco_read_buffer with start_line={} to read more.",
            last + 1
        ))
    } else if cut {
        Some(format!("Output truncated at {SESSION_READ_MAX_BYTES} bytes; pass a narrower start_line/end_line range."))
    } else {
        None
    };
    let mut out = json!({
        "ok": true,
        "path": rel,
        "target": "session_worktree",
        "scope_note": "Read from the session's worktree on the node, as the agent's tools see it.",
        "total_lines": total,
        "start_line": first,
        "end_line": last,
        "truncated": capped || cut,
        "text": slice,
        "summary": format!("Read `{rel}` lines {first}..={last} of {total} from the session's worktree"),
    });
    if let Some(note) = note {
        out["note"] = Value::String(note);
    }
    Ok(out)
}

fn validate_git_ref(base: &str) -> Result<&str, String> {
    let trimmed = base.trim();
    if trimmed.is_empty() {
        return Err("base ref is empty".into());
    }
    if trimmed.starts_with('-') || trimmed.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b':')
    {
        return Err(format!("`{base}` is not a valid git branch or revision"));
    }
    Ok(trimmed)
}

fn parse_range(v: &Value) -> Result<TextRange, String> {
    let u32_field = |k: &str| -> Result<Option<u32>, String> {
        match v.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(n) => n
                .as_u64()
                .and_then(|x| u32::try_from(x).ok())
                .map(Some)
                .ok_or_else(|| format!("`{k}` must be a positive integer")),
        }
    };
    let start_line = u32_field("start_line")?.ok_or_else(|| "missing `start_line`".to_owned())?;
    let end_line = u32_field("end_line")?.unwrap_or(start_line);
    let range = TextRange {
        start_line,
        end_line,
        start_column: u32_field("start_column")?,
        end_column: u32_field("end_column")?,
    };
    range.validate()?;
    Ok(range)
}

fn reject_pixel_fields(v: &Value) -> Result<(), String> {
    if let Some(obj) = v.as_object() {
        for forbidden in ["x", "y", "width", "height", "rect", "pixels", "left", "top"] {
            if obj.contains_key(forbidden) {
                return Err(
                    "pixel coordinates are not accepted; specify a text range or a named UI element (panel, tab, tree_item, button)"
                        .into(),
                );
            }
        }
    }
    Ok(())
}

fn parse_mark_target(roots: Roots<'_>, target: &Value) -> Result<MarkTarget, String> {
    reject_pixel_fields(target)?;
    if let Some(s) = target.as_str() {
        let s = s.trim();
        if s.is_empty() {
            return Err("target name is empty".into());
        }
        if let Some((prefix, rest)) = s.split_once(':')
            && let Ok(kind) = ElementKind::parse(prefix)
        {
            let name = rest.trim();
            if name.is_empty() {
                return Err(format!("missing element name after `{prefix}:`"));
            }
            return Ok(MarkTarget::Element { kind: Some(kind), name: name.to_owned() });
        }
        return Ok(MarkTarget::Element { kind: None, name: s.to_owned() });
    }
    let Some(obj) = target.as_object() else {
        return Err("`target` must be an object (range or element) or a named element string".into());
    };
    let explicit_type = obj.get("type").and_then(Value::as_str);
    let is_range = explicit_type == Some("range") || (explicit_type.is_none() && obj.contains_key("start_line"));
    if is_range {
        let raw_path = obj
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| "text range mark target requires `path`".to_owned())?;
        let (scope, path) = roots.resolve(raw_path, true)?;
        let range = parse_range(target)?;
        return Ok(MarkTarget::Range { path, range, scope });
    }
    let kind = match obj.get("kind").and_then(Value::as_str) {
        Some(k) => Some(ElementKind::parse(k)?),
        None => None,
    };
    let name = obj
        .get("name")
        .or_else(|| obj.get("element"))
        .or_else(|| obj.get("label"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "element mark target requires a non-empty `name`".to_owned())?;
    Ok(MarkTarget::Element { kind, name: name.to_owned() })
}

fn known_panel_match(name: &str) -> Option<&'static str> {
    let needle = name.trim();
    KNOWN_PANELS.iter().copied().find(|p| p.eq_ignore_ascii_case(needle)).or_else(|| {
        match needle.to_ascii_lowercase().as_str() {
            "changes" => Some("Source control"),
            "tests" => Some("Test explorer"),
            _ => None,
        }
    })
}

fn diff_sides_for_base(
    repo: &Path,
    worktree: &Path,
    branch: &str,
    path: &str,
    base: Option<&str>,
) -> Result<review::Sides, String> {
    match base {
        None => review::sides(repo, worktree, branch, path).map_err(|e| e.to_string()),
        Some(raw) => {
            let rev = validate_git_ref(raw)?;
            let old = git(worktree, &["show", &format!("{rev}:{path}")]).ok();
            let full = worktree.join(path);
            let new =
                std::fs::read_to_string(&full).ok().or_else(|| git(worktree, &["show", &format!(":{path}")]).ok());
            if old.is_none() && new.is_none() {
                return Err(format!("`{path}` was not found in `{rev}` or in the worktree"));
            }
            Ok(review::Sides { old, new })
        }
    }
}

impl PresentHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a hub with a custom timeout for synchronous UI control actions (used in tests).
    pub fn with_action_timeout(timeout: Duration) -> Self {
        Self { inner: Mutex::new(HubInner::default()), action_timeout: timeout }
    }

    /// Registers an agent session and returns its fresh 128-bit random MCP session token.
    pub fn register(&self, agent: &str, repo: PathBuf, worktree: PathBuf, branch: String) -> String {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut old) = inner.agents.remove(agent) {
            old.cancel_all_actions(agent, "agent session restarted");
            inner.tokens.remove(&old.token);
        }
        let token = new_token();
        inner.tokens.insert(token.clone(), agent.to_owned());
        inner.agents.insert(
            agent.to_owned(),
            AgentState {
                repo,
                worktree,
                branch,
                token: token.clone(),
                first_seq: 0,
                queue: VecDeque::new(),
                active_ids: BTreeSet::new(),
                next_id: 0,
                ui: None,
                events: VecDeque::new(),
                last_event_seq: 0,
                pending_actions: BTreeMap::new(),
                mcp_connected: false,
            },
        );
        token
    }

    /// Removes an agent's token so its MCP URL stops answering.
    pub fn unregister(&self, agent: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut old) = inner.agents.remove(agent) {
            old.cancel_all_actions(agent, "agent session stopped");
            inner.tokens.remove(&old.token);
        }
    }

    /// Wakes and cancels any in-flight UI control actions for `agent` (e.g. on turn cancel).
    pub fn cancel_pending(&self, agent: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = inner.agents.get_mut(agent) {
            state.cancel_all_actions(agent, "agent turn cancelled");
        }
    }

    /// Whether `token` belongs to a registered agent session.
    pub fn has_token(&self, token: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.tokens.contains_key(token)
    }

    /// Returns the registered session token for `agent`, if any.
    pub fn token_of(&self, agent: &str) -> Option<String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.agents.get(agent).map(|a| a.token.clone())
    }

    /// Marks the session owning `token` as having connected to the presentation MCP server.
    pub fn mark_mcp_connected(&self, token: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(agent) = inner.tokens.get(token).cloned()
            && let Some(state) = inner.agents.get_mut(&agent)
        {
            state.mcp_connected = true;
        }
    }

    /// Whether the session has connected to the loopback `taco-present` MCP server.
    pub fn is_mcp_connected(&self, agent: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.agents.get(agent).is_some_and(|a| a.mcp_connected)
    }

    /// Called by `AgentHost::run` when a device polls `AgentRequest::PresentSync`.
    pub fn sync(&self, agent: &str, since: u64, ui: Option<UiSnapshot>) -> Result<(Vec<PresentEnvelope>, u64), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let state = inner.agents.get_mut(agent).ok_or_else(|| format!("no agent named `{agent}` on this node"))?;
        if let Some(mut snapshot) = ui {
            let replies = std::mem::take(&mut snapshot.action_replies);
            for reply in replies {
                if let Some(waiter) = state.pending_actions.remove(&reply.id) {
                    waiter.resolve(reply);
                }
            }
            let incoming_events = std::mem::take(&mut snapshot.recent_events);
            state.merge_events(incoming_events);
            state.ui = Some(snapshot);
        }
        Ok(state.since(since))
    }

    /// Dispatches a `UiAction` to the following device and blocks until it completes, is rejected,
    /// is cancelled (turn cancel / session stop / MCP client disconnect), or hits the safety limit.
    /// If the call ends without a device reply, enqueues `PresentCommand::WithdrawUiAction` so the
    /// pending approval card is removed from chat and never executes later.
    fn run_ui_action(&self, agent: &str, action: UiAction, is_cancelled: &dyn Fn() -> bool) -> Result<Value, String> {
        let (id, waiter) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let s = inner.agents.get_mut(agent).ok_or_else(|| "session is no longer active".to_owned())?;
            let Some(ui) = &s.ui else {
                return Err(
                    "no Taco UI device is currently following this agent; open the Agents panel and follow this session first"
                        .into(),
                );
            };
            if !action.is_read_only() && ui.ui_control == UiControlMode::Never {
                return Err(
                    "UI control by agents is disabled on this device (agents.ui_control = \"never\"). Change Settings -> Agent UI control to enable it."
                        .into(),
                );
            }
            let id = s.alloc_id("u");
            let waiter = ActionWaiter::new();
            s.pending_actions.insert(id.clone(), waiter.clone());
            s.push(agent, PresentCommand::UiAction { id: id.clone(), action });
            (id, waiter)
        };

        let reply = match waiter.wait_cancellable(self.action_timeout, is_cancelled) {
            WaitOutcome::Replied(reply) => reply,
            WaitOutcome::Cancelled => {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(s) = inner.agents.get_mut(agent) {
                    s.pending_actions.remove(&id);
                    s.push(agent, PresentCommand::WithdrawUiAction { id: id.clone() });
                }
                return Err(format!(
                    "action `{id}` was cancelled before approval and withdrawn from the chat so it will not execute later"
                ));
            }
            WaitOutcome::TimedOut => {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(s) = inner.agents.get_mut(agent) {
                    s.pending_actions.remove(&id);
                    s.push(agent, PresentCommand::WithdrawUiAction { id: id.clone() });
                }
                let secs = self.action_timeout.as_secs();
                return Err(format!(
                    "timed out after the {secs}s safety limit waiting for user approval of action `{id}`; the pending request was withdrawn from the chat so it will not execute later"
                ));
            }
        };

        if reply.ok {
            let mut out = match reply.data_json.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()) {
                Some(Value::Object(map)) => map,
                Some(other) => {
                    let mut m = serde_json::Map::new();
                    m.insert("data".into(), other);
                    m
                }
                None => serde_json::Map::new(),
            };
            out.entry("ok").or_insert(Value::Bool(true));
            out.entry("id").or_insert(Value::String(reply.id));
            out.entry("summary").or_insert(Value::String(reply.summary));
            Ok(Value::Object(out))
        } else {
            Err(reply.summary)
        }
    }

    /// Executes one presentation / UI-control MCP tool call for the session owning `token`.
    pub fn call_tool(&self, token: &str, name: &str, args: &Value) -> Result<Value, String> {
        self.call_tool_cancellable(token, name, args, &|| false)
    }

    /// Executes one presentation / UI-control MCP tool call, aborting and withdrawing any waiting
    /// UI approval if `is_cancelled()` becomes `true` (e.g. MCP client disconnect or cancellation).
    pub fn call_tool_cancellable(
        &self,
        token: &str,
        name: &str,
        args: &Value,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let (agent, repo, worktree, branch, workspace) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let agent = inner.tokens.get(token).ok_or_else(|| "unknown session token".to_owned())?.clone();
            let s = inner.agents.get(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
            let workspace = s.ui.as_ref().and_then(|ui| ui.workspace_root.clone());
            (agent, s.repo.clone(), s.worktree.clone(), s.branch.clone(), workspace)
        };
        let roots = Roots { worktree: &worktree, workspace: workspace.as_deref() };

        match name {
            "taco_ui_state" => {
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let s = inner.agents.get(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
                let active_ids: Vec<String> = s.active_ids.iter().cloned().collect();
                match &s.ui {
                    Some(ui) => Ok(json!({
                        "ids": active_ids,
                        "summary": ui.describe(),
                        "connected": true,
                        "ui_control": ui.ui_control,
                        "session_worktree": worktree.display().to_string(),
                        "ui": ui.to_state_json(),
                    })),
                    None => Ok(json!({
                        "ids": active_ids,
                        "summary": "no device is currently following this agent",
                        "connected": false,
                        "session_worktree": worktree.display().to_string(),
                        "known_panels": KNOWN_PANELS,
                    })),
                }
            }
            "taco_open_file" => {
                let raw_path =
                    args.get("path").and_then(Value::as_str).ok_or_else(|| "missing `path` string".to_owned())?;
                let (scope, path) = roots.resolve(raw_path, true)?;
                let text = match scope {
                    PathScope::Session => Some(roots.session_text(&path)?),
                    PathScope::Workspace => None,
                };
                let line = match args.get("line") {
                    None | Some(Value::Null) => 1u32,
                    Some(v) => v
                        .as_u64()
                        .and_then(|x| u32::try_from(x).ok())
                        .filter(|&n| n >= 1)
                        .ok_or_else(|| "`line` must be an integer >= 1".to_owned())?,
                };
                let column = match args.get("column") {
                    None | Some(Value::Null) => 1u32,
                    Some(v) => v
                        .as_u64()
                        .and_then(|x| u32::try_from(x).ok())
                        .filter(|&n| n >= 1)
                        .ok_or_else(|| "`column` must be an integer >= 1".to_owned())?,
                };
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let s = inner.agents.get_mut(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
                let (command, from) = match text {
                    Some(text) => (
                        PresentCommand::OpenSessionFile { path: path.clone(), line, column, text },
                        "the session's worktree, read-only",
                    ),
                    None => (PresentCommand::OpenFile { path: path.clone(), line, column }, "the editor's workspace"),
                };
                s.push(&agent, command);
                let screen = s.ui.as_ref().map_or_else(
                    || format!("queued opening `{path}` from {from} at line {line}, column {column}"),
                    |ui| {
                        format!(
                            "opening `{path}` from {from} at line {line}, column {column} (previous view: {})",
                            ui.describe()
                        )
                    },
                );
                Ok(json!({
                    "ids": [],
                    "path": path,
                    "scope": scope,
                    "line": line,
                    "column": column,
                    "summary": screen,
                }))
            }
            "taco_highlight" => {
                let raw_path =
                    args.get("path").and_then(Value::as_str).ok_or_else(|| "missing `path` string".to_owned())?;
                let (scope, path) = roots.resolve(raw_path, true)?;
                let raw_ranges = args
                    .get("ranges")
                    .and_then(Value::as_array)
                    .filter(|r| !r.is_empty())
                    .ok_or_else(|| "missing non-empty `ranges` array".to_owned())?;
                let mut ranges = Vec::with_capacity(raw_ranges.len());
                for item in raw_ranges {
                    ranges.push(parse_range(item)?);
                }
                let style = HighlightStyle::parse(args.get("style").and_then(Value::as_str).unwrap_or("background"))?;
                let tone = Tone::parse(args.get("tone").and_then(Value::as_str).unwrap_or("cue"))?;
                let label = clean_label(args.get("label").and_then(Value::as_str));

                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let s = inner.agents.get_mut(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
                if s.active_ids.len() >= MAX_ACTIVE_ITEMS {
                    return Err(format!(
                        "too many active highlights/marks ({MAX_ACTIVE_ITEMS}); call taco_clear first"
                    ));
                }
                let id = s.alloc_id("h");
                s.active_ids.insert(id.clone());
                s.push(
                    &agent,
                    PresentCommand::Highlight {
                        id: id.clone(),
                        path: path.clone(),
                        ranges: ranges.clone(),
                        style,
                        tone,
                        label: label.clone(),
                        scope,
                    },
                );
                let desc = format!(
                    "highlighted {} range(s) in `{path}` ({}, {})",
                    ranges.len(),
                    style.as_str(),
                    tone.as_str()
                );
                Ok(json!({ "ids": [id], "summary": desc }))
            }
            "taco_mark" => {
                let raw_target = args.get("target").ok_or_else(|| "missing `target`".to_owned())?;
                let mut target = parse_mark_target(roots, raw_target)?;
                let tone = Tone::parse(args.get("tone").and_then(Value::as_str).unwrap_or("cue"))?;
                let label = clean_label(args.get("label").and_then(Value::as_str));

                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let s = inner.agents.get_mut(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
                if s.active_ids.len() >= MAX_ACTIVE_ITEMS {
                    return Err(format!(
                        "too many active highlights/marks ({MAX_ACTIVE_ITEMS}); call taco_clear first"
                    ));
                }
                if let MarkTarget::Element { kind, name } = &mut target {
                    if let Some(ui) = &s.ui {
                        if let Some(matched) = ui.find_element(*kind, name) {
                            *kind = Some(matched.kind);
                            *name = matched.name.clone();
                        } else if kind.is_none_or(|k| k == ElementKind::Panel)
                            && let Some(panel) = known_panel_match(name)
                        {
                            // A known panel that is currently hidden: allow marking it (will show as off-screen chip).
                            *kind = Some(ElementKind::Panel);
                            *name = panel.to_owned();
                        } else {
                            return Err(format!(
                                "element `{name}` was not found; valid elements: {}",
                                ui.valid_names_summary()
                            ));
                        }
                    } else if kind.is_none_or(|k| k == ElementKind::Panel) {
                        if let Some(panel) = known_panel_match(name) {
                            *kind = Some(ElementKind::Panel);
                            *name = panel.to_owned();
                        } else if *kind == Some(ElementKind::Panel) {
                            return Err(format!(
                                "panel `{name}` was not found; valid panels: {}",
                                KNOWN_PANELS.join(", ")
                            ));
                        }
                    }
                }
                let id = s.alloc_id("m");
                s.active_ids.insert(id.clone());
                let summary = match &target {
                    MarkTarget::Range { path, range, .. } => {
                        format!("marked `{path}` lines {}-{}", range.start_line, range.end_line)
                    }
                    MarkTarget::Element { kind, name } => {
                        let k = kind.map_or("element", ElementKind::as_str);
                        format!("marked {k} `{name}`")
                    }
                };
                s.push(&agent, PresentCommand::Mark { id: id.clone(), target, tone, label });
                Ok(json!({ "ids": [id], "summary": summary }))
            }
            "taco_show_diff" => {
                let raw_path =
                    args.get("path").and_then(Value::as_str).ok_or_else(|| "missing `path` string".to_owned())?;
                let (scope, path) = roots.resolve(raw_path, false)?;
                let explicit_old = args.get("old_text").and_then(Value::as_str);
                let explicit_new = args.get("new_text").and_then(Value::as_str);
                let base = args.get("base").and_then(Value::as_str).filter(|s| !s.trim().is_empty());
                let explicit = explicit_old.is_some() || explicit_new.is_some();
                if scope == PathScope::Workspace && !explicit {
                    return Err(format!(
                        "`{raw_path}` is in the editor's workspace; taco_show_diff computes a diff only for a file of the session's worktree. Pass old_text/new_text to show other texts"
                    ));
                }

                let (old_text, new_text, title) = if explicit {
                    let old = explicit_old.map(clip_text);
                    let new = explicit_new.map(clip_text);
                    (old, new, format!("Diff by {agent}: {path}"))
                } else {
                    let sides = diff_sides_for_base(&repo, &worktree, &branch, &path, base)?;
                    let label_base = base.unwrap_or("base");
                    (
                        sides.old.as_deref().map(clip_text),
                        sides.new.as_deref().map(clip_text),
                        format!("Diff by {agent}: {path} (vs {label_base})"),
                    )
                };

                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let s = inner.agents.get_mut(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
                let id = s.alloc_id("d");
                s.active_ids.insert(id.clone());
                s.push(
                    &agent,
                    PresentCommand::ShowDiff {
                        id: id.clone(),
                        path: path.clone(),
                        title: title.clone(),
                        old_text,
                        new_text,
                    },
                );
                Ok(json!({ "ids": [id], "summary": format!("opened diff for `{path}` ({title})") }))
            }
            "taco_propose_url" => {
                let raw_url =
                    args.get("url").and_then(Value::as_str).ok_or_else(|| "missing `url` string".to_owned())?;
                let url = validate_web_url(raw_url)?;
                let title = clean_label(args.get("title").and_then(Value::as_str));
                let reason = clean_reason(args.get("reason").and_then(Value::as_str));

                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let s = inner.agents.get_mut(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
                if s.active_ids.len() >= MAX_ACTIVE_ITEMS {
                    return Err(format!(
                        "too many active presentation items ({MAX_ACTIVE_ITEMS}); call taco_clear first"
                    ));
                }
                let id = s.alloc_id("p");
                s.active_ids.insert(id.clone());
                s.push(&agent, PresentCommand::ProposeUrl { id: id.clone(), url: url.clone(), title, reason });
                Ok(json!({
                    "ids": [id],
                    "url": url,
                    "summary": format!("proposed URL `{url}` for the user"),
                }))
            }
            "taco_clear" => {
                let target_id = args.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let s = inner.agents.get_mut(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
                match target_id {
                    Some(id) => {
                        if !s.active_ids.remove(id) {
                            let active: Vec<&str> = s.active_ids.iter().map(String::as_str).collect();
                            return Err(if active.is_empty() {
                                format!("no active presentation item `{id}` (there are no active items)")
                            } else {
                                format!("no active presentation item `{id}`; active ids: {}", active.join(", "))
                            });
                        }
                        s.push(&agent, PresentCommand::Clear { id: Some(id.to_owned()) });
                        Ok(json!({ "ids": [id], "summary": format!("cleared `{id}`") }))
                    }
                    None => {
                        let cleared: Vec<String> = std::mem::take(&mut s.active_ids).into_iter().collect();
                        s.push(&agent, PresentCommand::Clear { id: None });
                        Ok(json!({
                            "ids": cleared,
                            "summary": format!("cleared all presentation items for `{agent}`"),
                        }))
                    }
                }
            }
            "taco_list_commands" => {
                let query = args.get("query").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase());
                let category = args.get("category").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase());
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let s = inner.agents.get(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
                let Some(ui) = &s.ui else {
                    return Ok(json!({
                        "connected": false,
                        "commands": [],
                        "count": 0,
                        "summary": "no device is currently following this agent",
                    }));
                };
                let commands: Vec<&CommandInfo> = ui
                    .commands
                    .iter()
                    .filter(|c| {
                        let cat_ok = category.as_deref().is_none_or(|cat| {
                            cat.is_empty() || c.category.as_deref().is_some_and(|cc| cc.to_ascii_lowercase() == cat)
                        });
                        let q_ok = query.as_deref().is_none_or(|q| {
                            q.is_empty()
                                || c.id.to_ascii_lowercase().contains(q)
                                || c.title.to_ascii_lowercase().contains(q)
                        });
                        cat_ok && q_ok
                    })
                    .collect();
                let count = commands.len();
                Ok(json!({
                    "connected": true,
                    "count": count,
                    "commands": commands,
                    "summary": format!("{count} command(s) available"),
                }))
            }
            "taco_run_command" => {
                let id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing non-empty `id` string".to_owned())?
                    .to_owned();
                let args_json = match args.get("args") {
                    None | Some(Value::Null) => None,
                    Some(v) if v.is_object() => Some(v.to_string()),
                    Some(_) => return Err("`args` must be a JSON object when provided".into()),
                };
                // Validate against the device's live command catalog when reported.
                {
                    let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let s = inner.agents.get(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
                    if let Some(ui) = &s.ui
                        && !ui.commands.is_empty()
                        && !ui.commands.iter().any(|c| c.id == id)
                    {
                        let needle = id.to_ascii_lowercase();
                        let mut close: Vec<&str> = ui
                            .commands
                            .iter()
                            .filter(|c| {
                                c.id.to_ascii_lowercase().contains(&needle)
                                    || c.title.to_ascii_lowercase().contains(&needle)
                            })
                            .take(6)
                            .map(|c| c.id.as_str())
                            .collect();
                        if close.is_empty() {
                            close = ui.commands.iter().take(6).map(|c| c.id.as_str()).collect();
                        }
                        return Err(format!(
                            "unknown command `{id}`; call taco_list_commands to see valid ids (examples: {})",
                            close.join(", ")
                        ));
                    }
                }
                self.run_ui_action(&agent, UiAction::RunCommand { id, args_json }, is_cancelled)
            }
            "taco_get_setting" => {
                let key = args.get("key").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let s = inner.agents.get(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
                let Some(ui) = &s.ui else {
                    return Err("no Taco UI device is currently following this agent".into());
                };
                let to_json = |info: &SettingInfo| {
                    let value: Value =
                        serde_json::from_str(&info.value_json).unwrap_or(Value::String(info.value_json.clone()));
                    let default: Value =
                        serde_json::from_str(&info.default_json).unwrap_or(Value::String(info.default_json.clone()));
                    json!({
                        "key": info.key,
                        "value": value,
                        "default": default,
                        "differs_from_default": info.differs_from_default,
                        "origin": info.origin,
                        "type": info.value_type,
                        "sensitive": info.sensitive,
                        "description": info.description,
                    })
                };
                match key {
                    Some(k) => {
                        let Some(found) = ui.settings.iter().find(|item| item.key == k) else {
                            let valid: Vec<&str> = ui.settings.iter().map(|item| item.key.as_str()).collect();
                            return Err(format!("unknown setting `{k}`; valid keys: {}", valid.join(", ")));
                        };
                        Ok(to_json(found))
                    }
                    None => {
                        let all: Vec<Value> = ui.settings.iter().map(to_json).collect();
                        let overrides: Vec<Value> =
                            ui.settings.iter().filter(|item| item.differs_from_default).map(to_json).collect();
                        Ok(json!({
                            "settings": all,
                            "overrides": overrides,
                            "summary": format!("{} settings ({} differ from default)", all.len(), overrides.len()),
                        }))
                    }
                }
            }
            "taco_set_setting" => {
                let key = args
                    .get("key")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing non-empty `key` string".to_owned())?
                    .to_owned();
                let value = args.get("value").ok_or_else(|| "missing `value`".to_owned())?;
                let layer = match args.get("layer").and_then(Value::as_str) {
                    Some(raw) => SettingLayer::parse(raw)?,
                    None => SettingLayer::Machine,
                };
                self.run_ui_action(
                    &agent,
                    UiAction::SetSetting { key, value_json: value.to_string(), layer },
                    is_cancelled,
                )
            }
            "taco_edit_file" => {
                let raw_path =
                    args.get("path").and_then(Value::as_str).ok_or_else(|| "missing `path` string".to_owned())?;
                let path = roots.resolve_workspace(name, raw_path)?;
                let raw_edits = args
                    .get("edits")
                    .and_then(Value::as_array)
                    .filter(|a| !a.is_empty())
                    .ok_or_else(|| "missing non-empty `edits` array".to_owned())?;
                if raw_edits.len() > MAX_EDITS_PER_CALL {
                    return Err(format!("too many edits in one call (max {MAX_EDITS_PER_CALL})"));
                }
                let mut edits = Vec::with_capacity(raw_edits.len());
                for item in raw_edits {
                    let Some(obj) = item.as_object() else {
                        return Err("each entry in `edits` must be an object".into());
                    };
                    let new_text = obj
                        .get("new_text")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "each edit requires a `new_text` string".to_owned())?
                        .to_owned();
                    let range = match obj.get("range") {
                        None | Some(Value::Null) => None,
                        Some(r) => Some(parse_range(r)?),
                    };
                    let old_text = match obj.get("old_text") {
                        None | Some(Value::Null) => None,
                        Some(s) => {
                            let s = s.as_str().ok_or_else(|| "`old_text` must be a string".to_owned())?;
                            if s.is_empty() {
                                return Err("`old_text` must not be empty; use `range` to insert text".into());
                            }
                            Some(s.to_owned())
                        }
                    };
                    if range.is_none() && old_text.is_none() {
                        return Err("each edit must specify either `range` or `old_text`".into());
                    }
                    if range.is_some() && old_text.is_some() {
                        return Err("each edit must specify only one of `range` or `old_text`, not both".into());
                    }
                    edits.push(FileEditSpec { range, old_text, new_text });
                }
                self.run_ui_action(&agent, UiAction::EditFile { path, edits }, is_cancelled)
            }
            "taco_save_file" => {
                let path = match args.get("path").and_then(Value::as_str) {
                    Some(raw) if !raw.trim().is_empty() => Some(roots.resolve_workspace(name, raw)?),
                    _ => None,
                };
                self.run_ui_action(&agent, UiAction::SaveFile { path }, is_cancelled)
            }
            "taco_create_file" => {
                let raw_path =
                    args.get("path").and_then(Value::as_str).ok_or_else(|| "missing `path` string".to_owned())?;
                let path = roots.resolve_workspace(name, raw_path)?;
                let content = args.get("content").and_then(Value::as_str).unwrap_or("").to_owned();
                self.run_ui_action(&agent, UiAction::CreateFile { path, content }, is_cancelled)
            }
            "taco_rename_path" => {
                let raw_from =
                    args.get("from").and_then(Value::as_str).ok_or_else(|| "missing `from` string".to_owned())?;
                let raw_to = args.get("to").and_then(Value::as_str).ok_or_else(|| "missing `to` string".to_owned())?;
                let from = roots.resolve_workspace(name, raw_from)?;
                let to = roots.resolve_workspace(name, raw_to)?;
                if from == to {
                    return Err("`from` and `to` are the same path".into());
                }
                self.run_ui_action(&agent, UiAction::RenamePath { from, to }, is_cancelled)
            }
            "taco_delete_path" => {
                let raw_path =
                    args.get("path").and_then(Value::as_str).ok_or_else(|| "missing `path` string".to_owned())?;
                let path = roots.resolve_workspace(name, raw_path)?;
                self.run_ui_action(&agent, UiAction::DeletePath { path }, is_cancelled)
            }
            "taco_ui_events" => {
                let since = args.get("since").and_then(Value::as_u64).unwrap_or(0);
                let limit =
                    args.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, MAX_UI_EVENTS as u64) as usize;
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let s = inner.agents.get(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
                let events: Vec<&UiEvent> = s.events.iter().filter(|e| e.seq > since).take(limit).collect();
                let next = events.last().map_or(s.last_event_seq, |e| e.seq);
                Ok(json!({
                    "events": events,
                    "count": events.len(),
                    "next": next,
                    "summary": format!("{} recent UI event(s)", events.len()),
                }))
            }
            "taco_read_buffer" => {
                let raw_path =
                    args.get("path").and_then(Value::as_str).ok_or_else(|| "missing `path` string".to_owned())?;
                let (scope, path) = roots.resolve(raw_path, false)?;
                let start_line = match args.get("start_line") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(
                        v.as_u64()
                            .and_then(|x| u32::try_from(x).ok())
                            .filter(|&n| n >= 1)
                            .ok_or_else(|| "`start_line` must be an integer >= 1".to_owned())?,
                    ),
                };
                let end_line = match args.get("end_line") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(
                        v.as_u64()
                            .and_then(|x| u32::try_from(x).ok())
                            .filter(|&n| n >= 1)
                            .ok_or_else(|| "`end_line` must be an integer >= 1".to_owned())?,
                    ),
                };
                if let (Some(s), Some(e)) = (start_line, end_line)
                    && e < s
                {
                    return Err(format!("`end_line` ({e}) must be >= `start_line` ({s})"));
                }
                match scope {
                    PathScope::Session => read_session_lines(roots, &path, start_line, end_line),
                    PathScope::Workspace => {
                        self.run_ui_action(&agent, UiAction::ReadBuffer { path, start_line, end_line }, is_cancelled)
                    }
                }
            }
            other => Err(format!("unknown tool `{other}`; available tools: {}", PRESENT_TOOL_NAMES.join(", "))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "taco-present-unit-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("src/main.rs"), "fn main() {\n    println!(\"hi\");\n}\n").unwrap();
            Self(dir)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn text_range_validation_rejects_zero_or_inverted_bounds() {
        assert!(TextRange::lines(1, 3).validate().is_ok());
        assert!(TextRange::lines(0, 1).validate().is_err());
        assert!(TextRange::lines(5, 2).validate().is_err());
        assert!(
            TextRange { start_line: 2, end_line: 2, start_column: Some(5), end_column: Some(3) }.validate().is_err()
        );
        assert!(
            TextRange { start_line: 2, end_line: 2, start_column: Some(0), end_column: Some(3) }.validate().is_err()
        );
        assert!(
            TextRange { start_line: 2, end_line: 2, start_column: Some(3), end_column: Some(3) }.validate().is_ok()
        );
    }

    #[test]
    fn mark_target_rejects_pixel_coordinates_and_accepts_symbolic_targets() {
        let tmp = Tmp::new();
        let roots = Roots { worktree: &tmp.0, workspace: None };
        assert!(parse_mark_target(roots, &json!({"x": 10, "y": 20, "width": 50, "height": 30})).is_err());
        assert!(parse_mark_target(roots, &json!({"rect": [0, 0, 100, 100]})).is_err());

        assert_eq!(
            parse_mark_target(roots, &json!("panel:Explorer")).unwrap(),
            MarkTarget::Element { kind: Some(ElementKind::Panel), name: "Explorer".into() }
        );
        assert_eq!(
            parse_mark_target(roots, &json!({"type": "range", "path": "src/main.rs", "start_line": 1, "end_line": 2}))
                .unwrap(),
            MarkTarget::Range { path: "src/main.rs".into(), range: TextRange::lines(1, 2), scope: PathScope::Session }
        );
    }

    #[test]
    fn a_path_belongs_to_the_session_worktree_first_then_to_the_workspace_and_nothing_else() {
        let tmp = Tmp::new();
        let worktree = tmp.0.join("wt");
        std::fs::create_dir_all(worktree.join("src")).unwrap();
        std::fs::write(worktree.join("src/main.rs"), "fn main() {}\n").unwrap();
        let in_tree = worktree.join("src/main.rs").display().to_string();
        let roots = Roots { worktree: &worktree, workspace: Some("/home/me/demo") };

        // Relative paths and absolute paths inside the worktree are the session's.
        assert_eq!(roots.resolve("src/main.rs", true), Ok((PathScope::Session, "src/main.rs".into())));
        assert_eq!(roots.resolve(&in_tree, true), Ok((PathScope::Session, "src/main.rs".into())));
        assert!(roots.resolve("src/missing.rs", true).is_err());
        assert_eq!(roots.resolve("src/missing.rs", false), Ok((PathScope::Session, "src/missing.rs".into())));
        // An absolute path inside the editor's workspace is the workspace's.
        assert_eq!(roots.resolve("/home/me/demo/src/main.rs", true), Ok((PathScope::Workspace, "src/main.rs".into())));
        // Anything else is refused, and so are the git internals.
        for outside in ["../secret.txt", "/etc/passwd", "/home/me/other/a.rs", "/home/me/demo/../x"] {
            let err = roots.resolve(outside, false).unwrap_err();
            assert!(err.contains("outside the session's worktree"), "{outside}: {err}");
        }
        assert!(roots.resolve(".git/config", false).unwrap_err().contains("not a repository file"));
        assert!(roots.resolve("/home/me/demo/.git/HEAD", false).is_err());
        // Without a following device the workspace is unknown, and the message says so.
        let alone = Roots { worktree: &worktree, workspace: None };
        assert!(alone.resolve("/home/me/demo/src/main.rs", false).unwrap_err().contains("no Taco device follows"));

        // The editing tools change the workspace: relative paths are the workspace's, and a
        // worktree path is refused with the reason.
        assert_eq!(roots.resolve_workspace("taco_edit_file", "README.md"), Ok("README.md".into()));
        assert_eq!(roots.resolve_workspace("taco_edit_file", "/home/me/demo/src/a.rs"), Ok("src/a.rs".into()));
        assert!(roots.resolve_workspace("taco_edit_file", "../x").is_err());
        assert!(roots.resolve_workspace("taco_edit_file", "/etc/passwd").is_err());
        let err = roots.resolve_workspace("taco_edit_file", &in_tree).unwrap_err();
        assert!(err.contains("session's worktree") && err.contains("own file tools"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_worktree_is_not_opened() {
        let tmp = Tmp::new();
        let worktree = tmp.0.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(tmp.0.join("secret.txt"), "secret\n").unwrap();
        std::os::unix::fs::symlink(tmp.0.join("secret.txt"), worktree.join("link.txt")).unwrap();
        let hub = PresentHub::new();
        let tok = hub.register("scout", worktree.clone(), worktree.clone(), "agent/scout".into());
        for tool in ["taco_open_file", "taco_read_buffer"] {
            let err = hub.call_tool(&tok, tool, &json!({"path": "link.txt"})).unwrap_err();
            assert!(err.contains("leads out of the session's worktree"), "{tool}: {err}");
        }
    }

    #[test]
    fn worktree_files_open_with_their_text_and_read_without_a_device() {
        let tmp = Tmp::new();
        let hub = PresentHub::new();
        let tok = hub.register("scout", tmp.0.clone(), tmp.0.clone(), "agent/scout".into());

        let open = hub.call_tool(&tok, "taco_open_file", &json!({"path": "src/main.rs", "line": 2})).unwrap();
        assert_eq!(open["scope"], "session");
        let read = hub.call_tool(&tok, "taco_read_buffer", &json!({"path": "src/main.rs", "start_line": 2})).unwrap();
        assert_eq!(read["target"], "session_worktree");
        assert_eq!(read["text"], "    println!(\"hi\");\n}\n");
        assert_eq!(
            (read["start_line"].as_u64(), read["end_line"].as_u64(), read["total_lines"].as_u64()),
            (Some(2), Some(3), Some(3))
        );
        let (cmds, _) = hub.sync("scout", 0, None).unwrap();
        assert_eq!(
            cmds[0].command,
            PresentCommand::OpenSessionFile {
                path: "src/main.rs".into(),
                line: 2,
                column: 1,
                text: "fn main() {\n    println!(\"hi\");\n}\n".into(),
            }
        );

        // With a device that has a workspace open, an absolute path there opens the workspace's file.
        let ui = UiSnapshot { workspace_root: Some("/home/me/demo".into()), ..UiSnapshot::default() };
        hub.sync("scout", 1, Some(ui)).unwrap();
        hub.call_tool(&tok, "taco_open_file", &json!({"path": "/home/me/demo/src/main.rs"})).unwrap();
        hub.call_tool(
            &tok,
            "taco_highlight",
            &json!({"path": "/home/me/demo/src/main.rs", "ranges": [{"start_line": 1}], "style": "box", "tone": "note"}),
        )
        .unwrap();
        let (cmds, _) = hub.sync("scout", 1, None).unwrap();
        assert_eq!(cmds[0].command, PresentCommand::OpenFile { path: "src/main.rs".into(), line: 1, column: 1 });
        assert!(matches!(&cmds[1].command, PresentCommand::Highlight { scope: PathScope::Workspace, .. }));
        // A computed diff needs the worktree.
        let err = hub.call_tool(&tok, "taco_show_diff", &json!({"path": "/home/me/demo/src/main.rs"})).unwrap_err();
        assert!(err.contains("old_text/new_text"), "{err}");
    }

    #[test]
    fn hub_validates_paths_and_elements_and_queues_commands() {
        let tmp = Tmp::new();
        let hub = PresentHub::new();
        let tok = hub.register("scout", tmp.0.clone(), tmp.0.clone(), "agent/scout".into());

        // Path traversal is rejected.
        assert!(hub.call_tool(&tok, "taco_open_file", &json!({"path": "../secret.txt"})).is_err());
        assert!(hub.call_tool(&tok, "taco_open_file", &json!({"path": ".git/config"})).is_err());
        assert!(hub.call_tool(&tok, "taco_open_file", &json!({"path": "missing.rs"})).is_err());

        // Valid open + highlight + mark.
        let open =
            hub.call_tool(&tok, "taco_open_file", &json!({"path": "src/main.rs", "line": 2, "column": 5})).unwrap();
        assert_eq!(open["path"], "src/main.rs");

        let hl = hub
            .call_tool(
                &tok,
                "taco_highlight",
                &json!({
                    "path": "src/main.rs",
                    "ranges": [{"start_line": 1, "end_line": 2}],
                    "style": "underline",
                    "tone": "warning",
                    "label": "check"
                }),
            )
            .unwrap();
        let hid = hl["ids"][0].as_str().unwrap().to_owned();

        // Feed a device UI snapshot; unknown element error lists valid names.
        let ui = UiSnapshot {
            active_pane: Some("editor".into()),
            active_file: Some("src/main.rs".into()),
            editors: vec![EditorViewInfo {
                pane: "editor".into(),
                tabs: vec!["src/main.rs".into()],
                active_file: Some("src/main.rs".into()),
                visible_lines: Some((1, 3)),
                cursor: Some((2, 5)),
                selection: None,
            }],
            visible_panels: vec!["Explorer".into(), "Editor".into()],
            elements: vec![
                NamedElement { kind: ElementKind::Panel, name: "Explorer".into() },
                NamedElement { kind: ElementKind::Panel, name: "Editor".into() },
                NamedElement { kind: ElementKind::Tab, name: "src/main.rs".into() },
                NamedElement { kind: ElementKind::Button, name: "Review changes".into() },
            ],
            off_screen_ids: Vec::new(),
            ..UiSnapshot::default()
        };
        let (cmds, next) = hub.sync("scout", 0, Some(ui)).unwrap();
        assert_eq!(cmds.len(), 2);
        assert_eq!(next, 2);

        let err = hub.call_tool(&tok, "taco_mark", &json!({"target": "NoSuchThing"})).unwrap_err();
        assert!(err.contains("Explorer") && err.contains("Review changes"), "{err}");

        let mark = hub
            .call_tool(&tok, "taco_mark", &json!({"target": {"type": "element", "kind": "panel", "name": "explorer"}}))
            .unwrap();
        let mid = mark["ids"][0].as_str().unwrap().to_owned();

        // Clear one by id, then clear remaining.
        assert!(hub.call_tool(&tok, "taco_clear", &json!({"id": hid})).is_ok());
        assert!(hub.call_tool(&tok, "taco_clear", &json!({"id": hid})).is_err());
        let cleared = hub.call_tool(&tok, "taco_clear", &json!({})).unwrap();
        assert_eq!(cleared["ids"], json!([mid]));
    }

    #[test]
    fn validate_web_url_allows_only_http_and_https_without_credentials() {
        assert_eq!(validate_web_url("https://example.test/docs?a=1#top").unwrap(), "https://example.test/docs?a=1#top");
        assert_eq!(validate_web_url("  http://127.0.0.1:8080/page  ").unwrap(), "http://127.0.0.1:8080/page");
        assert_eq!(
            validate_web_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ").unwrap(),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );

        for bad in [
            "",
            "   ",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "blob:https://example.test/123",
            "about:blank",
            "chrome://settings",
            "edge://flags",
            "intent://scan/#Intent;end",
            "ftp://files.example.test/a",
            "mailto:user@example.test",
            "customapp://open",
        ] {
            let err = validate_web_url(bad).unwrap_err();
            assert!(!err.is_empty(), "expected error for {bad:?}");
            if let Some((scheme, _)) = bad.split_once(':') {
                assert!(
                    err.contains(scheme) && err.contains("http://"),
                    "error for {bad:?} should name scheme and allowed schemes, got: {err}"
                );
            }
        }

        // Embedded credentials and control chars are rejected.
        let cred_err = validate_web_url("https://user:secret@example.test/").unwrap_err();
        assert!(cred_err.contains("credentials"), "{cred_err}");
        assert!(validate_web_url("https://example.test/a\nb").is_err());
        assert!(validate_web_url(&format!("https://example.test/{}", "a".repeat(2100))).is_err());
    }

    #[test]
    fn classify_present_mcp_tool_covers_all_18_tools_and_rejects_unknowns() {
        assert_eq!(PRESENT_TOOL_NAMES.len(), 18);
        for name in PRESENT_TOOL_NAMES {
            assert!(classify_present_tool_name(name).is_some(), "missing class for {name}");
            let claude = format!("mcp__taco-present__{name}");
            assert_eq!(classify_present_mcp_tool(&claude, Some(&claude)), classify_present_tool_name(name));
            let slash = format!("taco-present/{name}");
            assert_eq!(classify_present_mcp_tool(&slash, None), classify_present_tool_name(name));
        }
        assert_eq!(
            classify_present_mcp_tool("mcp__taco-present__taco_ui_state", None),
            Some(PresentToolClass::ReadOnly)
        );
        assert_eq!(
            classify_present_mcp_tool("mcp__taco-present__taco_open_file", None),
            Some(PresentToolClass::DisplayOnly)
        );
        assert_eq!(
            classify_present_mcp_tool("mcp__taco-present__taco_read_buffer", None),
            Some(PresentToolClass::DisplayOnly)
        );
        assert_eq!(
            classify_present_mcp_tool("mcp__taco-present__taco_propose_url", None),
            Some(PresentToolClass::OpenPage)
        );
        assert_eq!(
            classify_present_mcp_tool("mcp__taco-present__taco_run_command", None),
            Some(PresentToolClass::UiControl)
        );
        assert_eq!(
            classify_present_mcp_tool("mcp__taco-present__taco_delete_path", None),
            Some(PresentToolClass::DestructiveUiControl)
        );
        assert_eq!(classify_present_mcp_tool("mcp__taco-present__unknown", None), None);
        assert_eq!(classify_present_mcp_tool("mcp__other__taco_ui_state", None), None);
        assert_eq!(classify_present_mcp_tool("Bash", None), None);
    }

    #[test]
    fn ui_state_commands_settings_events_and_never_mode_work_via_hub() {
        let dir = Tmp::new();
        std::fs::create_dir_all(dir.0.join("src")).unwrap();
        std::fs::write(dir.0.join("src/main.rs"), "fn main() {}\n").unwrap();

        let hub = PresentHub::with_action_timeout(std::time::Duration::from_secs(2));
        let tok = hub.register("ctrl", dir.0.clone(), dir.0.clone(), "agent/ctrl".into());

        let ui = UiSnapshot {
            active_pane: Some("editor".into()),
            active_file: Some("src/main.rs".into()),
            panels: vec![
                PanelState {
                    id: "explorer".into(),
                    title: "Explorer".into(),
                    visible: true,
                    docked_side: "left".into(),
                    maximized: false,
                },
                PanelState {
                    id: "terminal".into(),
                    title: "Terminal".into(),
                    visible: false,
                    docked_side: "bottom".into(),
                    maximized: false,
                },
            ],
            editor_groups: vec![EditorGroupInfo {
                id: "editor".into(),
                title: "Editor".into(),
                active: true,
                active_tab: Some("src/main.rs".into()),
                tabs: vec![TabState {
                    path: "src/main.rs".into(),
                    title: "main.rs".into(),
                    dirty: true,
                    pinned: false,
                    active: true,
                    kind: "file".into(),
                    changed_by_agent: Some("ctrl".into()),
                    line_count: Some(1),
                }],
            }],
            theme: Some(ThemeInfo { id: "dark".into(), name: "Dark".into(), dark: true, high_contrast: false }),
            layout: Some(LayoutInfo { mode: "desktop".into(), maximized_panel: None, visible_tree: "split".into() }),
            focused: Some(FocusedInfo {
                role: "editor".into(),
                label: "src/main.rs".into(),
                id: Some("editor:src/main.rs".into()),
            }),
            open_dialogs: vec![],
            commands: vec![
                CommandInfo {
                    id: "panel.hide".into(),
                    title: "Panel: Hide panel".into(),
                    category: Some("Panel".into()),
                    args: vec![CommandArgSpec {
                        name: "panel".into(),
                        arg_type: "string".into(),
                        required: true,
                        description: "panel id".into(),
                        choices: vec!["terminal".into()],
                    }],
                    enabled: true,
                    destructive: false,
                },
                CommandInfo {
                    id: "theme.set".into(),
                    title: "Theme: Set theme by name".into(),
                    category: Some("Theme".into()),
                    args: vec![],
                    enabled: true,
                    destructive: false,
                },
            ],
            settings: vec![
                SettingInfo {
                    key: "theme".into(),
                    value_json: "\"dark\"".into(),
                    default_json: "\"dark\"".into(),
                    differs_from_default: false,
                    origin: None,
                    value_type: "string".into(),
                    sensitive: false,
                    description: "Active theme".into(),
                },
                SettingInfo {
                    key: "tab_size".into(),
                    value_json: "2".into(),
                    default_json: "4".into(),
                    differs_from_default: true,
                    origin: Some("machine".into()),
                    value_type: "integer".into(),
                    sensitive: false,
                    description: "Spaces per tab".into(),
                },
            ],
            ui_control: UiControlMode::Never,
            recent_events: vec![
                UiEvent {
                    seq: 1,
                    kind: "file.open".into(),
                    summary: "Opened src/main.rs".into(),
                    detail: Some("src/main.rs".into()),
                },
                UiEvent {
                    seq: 2,
                    kind: "command".into(),
                    summary: "Ran theme.set".into(),
                    detail: Some("theme.set".into()),
                },
            ],
            ..UiSnapshot::default()
        };

        hub.sync("ctrl", 0, Some(ui)).unwrap();

        // Read-only tools succeed even when ui_control = never.
        let state = hub.call_tool(&tok, "taco_ui_state", &json!({})).unwrap();
        assert_eq!(state["connected"], true);
        assert_eq!(state["ui"]["theme"]["id"], "dark");
        assert_eq!(state["ui"]["settings_overrides"]["tab_size"]["value"], 2);
        assert_eq!(state["ui"]["ui_control"], "never");

        let cmds = hub.call_tool(&tok, "taco_list_commands", &json!({"query": "theme"})).unwrap();
        assert_eq!(cmds["count"], 1);
        assert_eq!(cmds["commands"][0]["id"], "theme.set");

        let setting = hub.call_tool(&tok, "taco_get_setting", &json!({"key": "tab_size"})).unwrap();
        assert_eq!(setting["value"], 2);
        assert_eq!(setting["differs_from_default"], true);

        let events = hub.call_tool(&tok, "taco_ui_events", &json!({"since": 1, "limit": 10})).unwrap();
        assert_eq!(events["events"].as_array().unwrap().len(), 1);
        assert_eq!(events["events"][0]["seq"], 2);

        // State-changing tools fail fast when ui_control = never.
        for (tool, args) in [
            ("taco_run_command", json!({"id": "theme.set", "args": {"theme": "light"}})),
            ("taco_set_setting", json!({"key": "tab_size", "value": 2})),
            (
                "taco_edit_file",
                json!({"path": "src/main.rs", "edits": [{"old_text": "fn main", "new_text": "pub fn main"}]}),
            ),
            ("taco_save_file", json!({"path": "src/main.rs"})),
            ("taco_create_file", json!({"path": "src/new.rs", "content": ""})),
            ("taco_rename_path", json!({"from": "src/main.rs", "to": "src/app.rs"})),
            ("taco_delete_path", json!({"path": "src/main.rs"})),
        ] {
            let err = hub.call_tool(&tok, tool, &args).unwrap_err();
            assert!(err.contains("never"), "{tool} expected 'never' refusal, got: {err}");
        }
    }

    #[test]
    fn file_tools_reject_paths_outside_workspace_and_dot_git() {
        let dir = Tmp::new();
        let hub = PresentHub::with_action_timeout(std::time::Duration::from_millis(200));
        let tok = hub.register("sec", dir.0.clone(), dir.0.clone(), "agent/sec".into());
        hub.sync("sec", 0, Some(UiSnapshot { ui_control: UiControlMode::Auto, ..UiSnapshot::default() })).unwrap();

        for bad in ["../outside.txt", "/etc/passwd", ".git/config", "sub/../../escape.rs"] {
            assert!(
                hub.call_tool(
                    &tok,
                    "taco_edit_file",
                    &json!({"path": bad, "edits": [{"old_text": "a", "new_text": "b"}]})
                )
                .is_err(),
                "edit should reject {bad}"
            );
            assert!(hub.call_tool(&tok, "taco_save_file", &json!({"path": bad})).is_err(), "save should reject {bad}");
            assert!(
                hub.call_tool(&tok, "taco_create_file", &json!({"path": bad})).is_err(),
                "create should reject {bad}"
            );
            assert!(
                hub.call_tool(&tok, "taco_rename_path", &json!({"from": bad, "to": "ok.rs"})).is_err(),
                "rename from should reject {bad}"
            );
            assert!(
                hub.call_tool(&tok, "taco_rename_path", &json!({"from": "ok.rs", "to": bad})).is_err(),
                "rename to should reject {bad}"
            );
            assert!(
                hub.call_tool(&tok, "taco_delete_path", &json!({"path": bad})).is_err(),
                "delete should reject {bad}"
            );
        }
    }

    #[test]
    fn sync_ui_action_round_trip_and_cancel_wakes_waiter() {
        let dir = Tmp::new();
        let hub = std::sync::Arc::new(PresentHub::with_action_timeout(std::time::Duration::from_secs(3)));
        let tok = hub.register("act", dir.0.clone(), dir.0.clone(), "agent/act".into());
        hub.sync("act", 0, Some(UiSnapshot { ui_control: UiControlMode::Ask, ..UiSnapshot::default() })).unwrap();

        // Spawn a background device responder that delivers a UiActionReply on the next sync.
        let hub_bg = hub.clone();
        let responder = std::thread::spawn(move || {
            for _ in 0..50 {
                let (cmds, _) = hub_bg.sync("act", 0, None).unwrap();
                if let Some(PresentCommand::UiAction { id, .. }) = cmds.last().map(|e| &e.command) {
                    let reply = UiActionReply {
                        id: id.clone(),
                        ok: true,
                        summary: "Closed panel Terminal".into(),
                        data_json: Some(json!({"closed": "terminal"}).to_string()),
                    };
                    hub_bg
                        .sync(
                            "act",
                            cmds.len() as u64,
                            Some(UiSnapshot { action_replies: vec![reply], ..UiSnapshot::default() }),
                        )
                        .unwrap();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });

        let res = hub
            .call_tool(&tok, "taco_run_command", &json!({"id": "panel.hide", "args": {"panel": "terminal"}}))
            .unwrap();
        responder.join().unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["summary"], "Closed panel Terminal");
        assert_eq!(res["closed"], "terminal");

        // Now verify cancel_pending wakes a blocked action immediately.
        let hub_cancel = hub.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(40));
            hub_cancel.cancel_pending("act");
        });
        let err = hub.call_tool(&tok, "taco_run_command", &json!({"id": "view.split_right"})).unwrap_err();
        canceller.join().unwrap();
        assert!(err.contains("cancelled"), "{err}");
    }
}
