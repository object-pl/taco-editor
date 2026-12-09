//! Agent presentation: display-only directives from an agent on a node to the editor UI on a
//! device (`docs/agent-present.md`).
//!
//! Agents never supply pixel coordinates or mutate files through these tools. Every file path is
//! checked against the agent's worktree, git refs are validated, diff texts and labels are
//! bounded, and UI targets are named symbolically and validated against the latest UI snapshot
//! reported by the following device.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agent::relative_to_worktree;
use crate::model::EditPreview;
use crate::review;
use crate::worktree::git;

/// Wire version for presentation sync messages. Unknown versions are ignored cleanly by devices.
pub const PRESENT_PROTOCOL_VERSION: u16 = 1;

/// Maximum presentation commands retained in one agent's ring buffer.
const MAX_QUEUE: usize = 256;
/// Maximum active marks/highlights/diffs tracked per agent.
pub const MAX_ACTIVE_ITEMS: usize = 64;
/// Maximum label characters kept on a mark or highlight.
const MAX_LABEL_CHARS: usize = 200;
/// Maximum reason characters kept on a URL proposal.
const MAX_REASON_CHARS: usize = 400;
/// Maximum URL length accepted by `taco_propose_url`.
const MAX_URL_CHARS: usize = 2048;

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
    Range { path: String, range: TextRange },
    Element { kind: Option<ElementKind>, name: String },
}

/// One display-only presentation command queued by an agent for devices following it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PresentCommand {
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
}

impl UiSnapshot {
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
}

/// Per-host registry of agent presentation sessions, queues, and latest device UI snapshots.
#[derive(Default)]
pub struct PresentHub {
    inner: Mutex<HubInner>,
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

fn validate_worktree_path(worktree: &Path, raw: &str, must_exist: bool) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("path is empty".into());
    }
    let Some(rel) = relative_to_worktree(worktree, trimmed) else {
        return Err(format!("`{raw}` is outside the agent's repository/worktree"));
    };
    if rel == "." || rel == ".git" || rel.starts_with(".git/") {
        return Err(format!("`{raw}` is not a repository file"));
    }
    if must_exist {
        let full = worktree.join(&rel);
        if !full.is_file() {
            return Err(format!("file `{rel}` was not found in the repository"));
        }
    }
    Ok(rel)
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

fn parse_mark_target(worktree: &Path, target: &Value) -> Result<MarkTarget, String> {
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
        let path = validate_worktree_path(worktree, raw_path, true)?;
        let range = parse_range(target)?;
        return Ok(MarkTarget::Range { path, range });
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

    /// Registers an agent session and returns its fresh 128-bit random MCP session token.
    pub fn register(&self, agent: &str, repo: PathBuf, worktree: PathBuf, branch: String) -> String {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = inner.agents.remove(agent) {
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
                mcp_connected: false,
            },
        );
        token
    }

    /// Removes an agent's token so its MCP URL stops answering.
    pub fn unregister(&self, agent: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = inner.agents.remove(agent) {
            inner.tokens.remove(&old.token);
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
        if let Some(snapshot) = ui {
            state.ui = Some(snapshot);
        }
        Ok(state.since(since))
    }

    /// Executes one presentation MCP tool call for the session owning `token`.
    pub fn call_tool(&self, token: &str, name: &str, args: &Value) -> Result<Value, String> {
        let (agent, repo, worktree, branch) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let agent = inner.tokens.get(token).ok_or_else(|| "unknown session token".to_owned())?.clone();
            let s = inner.agents.get(&agent).ok_or_else(|| "session is no longer active".to_owned())?;
            (agent, s.repo.clone(), s.worktree.clone(), s.branch.clone())
        };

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
                        "ui": ui,
                    })),
                    None => Ok(json!({
                        "ids": active_ids,
                        "summary": "no device is currently following this agent",
                        "connected": false,
                        "known_panels": KNOWN_PANELS,
                    })),
                }
            }
            "taco_open_file" => {
                let raw_path =
                    args.get("path").and_then(Value::as_str).ok_or_else(|| "missing `path` string".to_owned())?;
                let path = validate_worktree_path(&worktree, raw_path, true)?;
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
                s.push(&agent, PresentCommand::OpenFile { path: path.clone(), line, column });
                let screen = s.ui.as_ref().map_or_else(
                    || format!("queued opening `{path}` at line {line}, column {column}"),
                    |ui| format!("opening `{path}` at line {line}, column {column} (previous view: {})", ui.describe()),
                );
                Ok(json!({ "ids": [], "path": path, "line": line, "column": column, "summary": screen }))
            }
            "taco_highlight" => {
                let raw_path =
                    args.get("path").and_then(Value::as_str).ok_or_else(|| "missing `path` string".to_owned())?;
                let path = validate_worktree_path(&worktree, raw_path, true)?;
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
                let mut target = parse_mark_target(&worktree, raw_target)?;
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
                    MarkTarget::Range { path, range } => {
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
                let path = validate_worktree_path(&worktree, raw_path, false)?;
                let explicit_old = args.get("old_text").and_then(Value::as_str);
                let explicit_new = args.get("new_text").and_then(Value::as_str);
                let base = args.get("base").and_then(Value::as_str).filter(|s| !s.trim().is_empty());

                let (old_text, new_text, title) = if explicit_old.is_some() || explicit_new.is_some() {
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
            other => Err(format!(
                "unknown tool `{other}`; available presentation tools are taco_ui_state, taco_open_file, taco_highlight, taco_mark, taco_show_diff, taco_propose_url, taco_clear"
            )),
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
        assert!(parse_mark_target(&tmp.0, &json!({"x": 10, "y": 20, "width": 50, "height": 30})).is_err());
        assert!(parse_mark_target(&tmp.0, &json!({"rect": [0, 0, 100, 100]})).is_err());

        assert_eq!(
            parse_mark_target(&tmp.0, &json!("panel:Explorer")).unwrap(),
            MarkTarget::Element { kind: Some(ElementKind::Panel), name: "Explorer".into() }
        );
        assert_eq!(
            parse_mark_target(&tmp.0, &json!({"type": "range", "path": "src/main.rs", "start_line": 1, "end_line": 2}))
                .unwrap(),
            MarkTarget::Range { path: "src/main.rs".into(), range: TextRange::lines(1, 2) }
        );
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
}
