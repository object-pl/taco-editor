//! Agent presentation in the Taco editor UI (`docs/agent-present.md`).
//!
//! Keeps all presentation state, wire sync helpers, range anchoring (`rustaco_core::Decorations`),
//! symbolic UI element resolution (`cx.rect_of(...)`), overlay rendering, read-only diff view, and
//! agent-panel controls isolated in one module so `agents_panel.rs` needs only minimal hooks.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::rc::Rc;

use rustaco_core::{DecorationId, Rope, Stickiness, char_to_position, line_len};
use taco_agents::{
    AgentRequest, AgentResponse, AgentsConnector, EditorViewInfo, ElementKind, HighlightStyle, MarkTarget,
    NamedElement, PRESENT_PROTOCOL_VERSION, PathScope, PresentCommand, PresentEnvelope, TextRange, Tone, UiActionReply,
    UiSnapshot,
};
use taco_render::{Color, Rect, Scene, TextStyle};
use taco_ui::tokens::layout;
use taco_ui::widgets::{ButtonKind, PanelHeader, button, dock_panel_id};
use taco_ui::{Access, Cx, Element, Id, Role, Theme, canvas, div, text};

use crate::app::{App, BufferKind, Msg, ids, send};
use crate::diff_widget::{DiffHandles, DiffModel, diff_view};
use crate::editors::pane_title;
use crate::features::spans_of;
use crate::icons::{ExtraIcon, Icon, SIZE_SMALL, extra_icon_sized, icon_sized};
use crate::panels::{MOST_EDITORS, Panel, editor_panel_id};

/// Dedicated `rustaco_core::Decorations` owner id for agent presentation ranges (separate from
/// `object_kit_apps`'s diagnostic owner `0x7AC0_0000`).
pub const AGENT_PRESENT_OWNER: u32 = 0x7AC0_1000;

/// The prefix of the tab id of a file from an agent session's worktree.
const SESSION_TAB: &str = "session:";

/// The tab id of `path` (relative to the worktree) of session `agent` on `node`:
/// `session:<agent>@<node>/<path>`. It is not a workspace path, so nothing reads or writes it
/// through the workspace.
pub fn session_tab_id(node: &str, agent: &str, path: &str) -> String {
    format!("{SESSION_TAB}{agent}@{node}/{path}")
}

pub fn is_session_tab_id(id: &str) -> bool {
    id.starts_with(SESSION_TAB)
}

/// How a tab id reads for a person: a session tab as `<path> (session <agent>)`, any other id as it is.
pub fn tab_display(id: &str) -> String {
    let Some(rest) = id.strip_prefix(SESSION_TAB) else { return id.to_owned() };
    let Some((who, path)) = rest.split_once('/') else { return id.to_owned() };
    let agent = who.split_once('@').map_or(who, |(agent, _)| agent);
    format!("{path} (session {agent})")
}

/// The id of the buffer a path of a presentation command refers to on this device.
fn present_buffer_id(node: &str, agent: &str, scope: PathScope, path: String) -> String {
    match scope {
        PathScope::Workspace => path,
        PathScope::Session => session_tab_id(node, agent, &path),
    }
}

/// Messages handled by the presentation module.
#[derive(Clone, Debug)]
pub enum PresentMsg {
    ToggleFollow { node: String, agent: String },
    DismissAgent { node: String, agent: String },
    CloseDiff,
    RevealItem { node: String, agent: String, id: String },
}

/// Request built on the UI thread before spawning the background agents poll.
#[derive(Clone, Debug, Default)]
pub(crate) struct PresentPollRequest {
    pub targets: Vec<(String, String, u64, Vec<UiActionReply>)>,
    pub ui: UiSnapshot,
}

/// Result returned from the background agents poll.
#[derive(Clone, Debug, Default)]
pub(crate) struct PresentPollResult {
    pub updates: Vec<(String, String, Vec<PresentEnvelope>, u64)>,
    /// `(node, agent, reply_ids)` whose `PresentSync` reached the node (or the agent is gone),
    /// so those replies can now be removed from `ui_control.outbox_replies`.
    pub delivered_replies: Vec<(String, String, Vec<String>)>,
    pub unsupported_nodes: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ActiveHighlight {
    pub id: String,
    pub node: String,
    pub agent: String,
    pub path: String,
    pub ranges: Vec<TextRange>,
    pub decorations: Vec<DecorationId>,
    pub attached: bool,
    pub style: HighlightStyle,
    pub tone: Tone,
    pub label: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ActiveMark {
    pub id: String,
    pub node: String,
    pub agent: String,
    pub target: MarkTarget,
    pub decoration: Option<DecorationId>,
    pub tone: Tone,
    pub label: Option<String>,
}

pub(crate) struct PresentDiff {
    pub id: String,
    pub node: String,
    pub agent: String,
    pub path: String,
    pub title: String,
    pub model: Rc<DiffModel>,
    pub handles: DiffHandles,
}

/// Per-application presentation state.
#[derive(Default)]
pub(crate) struct PresentState {
    /// Explicit user overrides for "Follow agent" per `(node, agent)`.
    /// When absent, the currently selected agent defaults to `true` and others to `false`.
    pub follow_override: BTreeMap<(String, String), bool>,
    /// Next sequence number to fetch per `(node, agent)`.
    pub cursors: BTreeMap<(String, String), u64>,
    /// Nodes that rejected `PresentSync` (older node without presentation support).
    pub unsupported_nodes: BTreeSet<String>,
    pub highlights: Vec<ActiveHighlight>,
    pub marks: Vec<ActiveMark>,
    pub diff: Option<PresentDiff>,
    /// Items that are currently visible vs off-screen (computed each view pass).
    pub off_screen: BTreeSet<String>,
}

/// Maps a presentation tone to a colour from the active [`Theme`] (no hard-coded colours).
pub fn tone_color(theme: &Theme, tone: Tone) -> Color {
    match tone {
        Tone::Cue => theme.cue,
        Tone::Note => theme.accent,
        Tone::Warning => theme.note,
    }
}

/// Logical line count of `rope` (matches `wc -l` / `str::lines().count()`):
/// an empty buffer has 0 lines, `"a\nb\n"` has 2 lines (excluding ropey's phantom empty line
/// after the trailing newline), and `"a\nb\n\n"` has 3 lines (a genuine blank final line counts).
pub fn logical_line_count(rope: &Rope) -> usize {
    let n = rope.len_chars();
    if n == 0 {
        return 0;
    }
    let lines = rope.len_lines();
    if rope.char(n - 1) == '\n' { lines.saturating_sub(1) } else { lines }
}

/// Converts a 1-based [`TextRange`] into a char-offset range inside `rope` for editing
/// (`taco_edit_file`). Unlike [`text_range_to_char_range`] (which clamps highlights), this rejects
/// out-of-bounds line numbers instead of silently editing the wrong line, and treats
/// `start_line == logical_line_count + 1` as a clean EOF append (returning `needs_leading_newline =
/// true` when the existing non-empty buffer does not end with a newline).
pub fn edit_range_to_char_range(rope: &Rope, range: &TextRange) -> Result<(Range<usize>, bool), String> {
    if range.start_line == 0 || range.end_line < range.start_line {
        return Err(format!("invalid 1-based line range {}..={}", range.start_line, range.end_line));
    }
    let lines = logical_line_count(rope);
    let len = rope.len_chars();
    let start_1 = range.start_line as usize;
    let end_1 = range.end_line as usize;

    // Empty file: allow inserting at line 1.
    if lines == 0 {
        if start_1 == 1 && end_1 == 1 {
            return Ok((0..0, false));
        }
        return Err(format!("line range {start_1}..={end_1} is out of bounds for an empty file"));
    }

    // Pure append after the last line (`start_line == lines + 1, end_line == lines + 1`).
    if start_1 == lines + 1 && end_1 == lines + 1 {
        let needs_nl = len > 0 && rope.char(len - 1) != '\n';
        return Ok((len..len, needs_nl));
    }

    if start_1 > lines || end_1 > lines + 1 {
        return Err(format!(
            "line range {start_1}..={end_1} is out of bounds for file with {lines} line(s) (use start_line = {}, end_line = {} to append at end)",
            lines + 1,
            lines + 1
        ));
    }

    let start_line = start_1 - 1;
    let start_line_len = line_len(rope, start_line);
    let start_col = range.start_column.map_or(0, |c| c.saturating_sub(1) as usize).min(start_line_len);
    let start = rope.line_to_char(start_line) + start_col;

    let end = if end_1 == lines + 1 {
        len
    } else {
        let end_line = end_1 - 1;
        let end_line_len = line_len(rope, end_line);
        let end_col = range.end_column.map_or(end_line_len, |c| (c as usize).min(end_line_len));
        rope.line_to_char(end_line) + end_col
    };

    if end < start {
        return Err("edit range end precedes start".into());
    }
    Ok((start.min(len)..end.min(len), false))
}

/// Converts a 1-based [`TextRange`] into a char-offset range inside `rope`, clamped to the document.
pub fn text_range_to_char_range(rope: &Rope, range: &TextRange) -> Range<usize> {
    let total_lines = rope.len_lines();
    if total_lines == 0 {
        return 0..0;
    }
    let start_line = (range.start_line.saturating_sub(1) as usize).min(total_lines - 1);
    let end_line = (range.end_line.saturating_sub(1) as usize).min(total_lines - 1).max(start_line);
    let start_line_len = line_len(rope, start_line);
    let start_col = range.start_column.map_or(0, |c| c.saturating_sub(1) as usize).min(start_line_len);
    let start = rope.line_to_char(start_line) + start_col;

    let end_line_len = line_len(rope, end_line);
    let end_col = range.end_column.map_or(end_line_len, |c| (c as usize).min(end_line_len));
    let end = (rope.line_to_char(end_line) + end_col).max(start);
    start.min(rope.len_chars())..end.min(rope.len_chars())
}

/// Computes the union bounding box of non-empty rectangles.
pub fn union_rects(rects: &[Rect]) -> Option<Rect> {
    let mut iter = rects.iter().copied().filter(|r| r.w > 0.0 || r.h > 0.0);
    let first = iter.next()?;
    let mut x0 = first.x;
    let mut y0 = first.y;
    let mut x1 = first.right();
    let mut y1 = first.bottom();
    for r in iter {
        x0 = x0.min(r.x);
        y0 = y0.min(r.y);
        x1 = x1.max(r.right());
        y1 = y1.max(r.bottom());
    }
    Some(Rect::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0)))
}

/// Known buttons exposed for symbolic `taco_mark` targeting: `(accessibility label, element Id)`.
fn known_buttons() -> Vec<(String, Id)> {
    let mut out = vec![
        ("File".into(), ids::menu_button("File")),
        ("View".into(), ids::menu_button("View")),
        ("Go".into(), ids::menu_button("Go")),
        ("Settings".into(), ids::menu_button("Settings")),
        ("Compare with saved".into(), Id::new("editor-diff").with("editor")),
        ("Split editor right".into(), Id::new("editor-split").with("editor")),
        ("Collapse all folders".into(), Id::new("explorer-collapse")),
        ("Refresh explorer".into(), Id::new("explorer-refresh")),
        ("Match case".into(), Id::new("search-case")),
        ("Show errors".into(), Id::new("problems-filter-errors")),
        ("Show warnings".into(), Id::new("problems-filter-warnings")),
        ("Start session".into(), Id::new("agent-start")),
        ("Send".into(), Id::new("agent-send")),
        ("Review changes".into(), Id::new("agent-review")),
        ("Cancel turn".into(), Id::new("agent-cancel")),
        ("Stop agent".into(), Id::new("agent-stop")),
        ("New session".into(), Id::new("agent-new")),
        ("Back to agents".into(), Id::new("agent-back")),
        ("Follow agent".into(), Id::new("agent-present-follow")),
        ("Dismiss marks".into(), Id::new("agent-present-dismiss")),
        ("Restart terminal".into(), Id::new("terminal-restart")),
        ("New terminal on device".into(), Id::new("terminal-remote")),
        ("Refresh changes".into(), Id::new("changes-refresh")),
        ("Accept changes".into(), Id::new("review-accept")),
        ("Close diff".into(), Id::new("present-diff-close")),
        ("Back".into(), Id::new("web-back")),
        ("Reload".into(), Id::new("web-reload")),
        ("Open in external browser".into(), Id::new("web-open-external")),
        ("Close web page".into(), Id::new("web-close")),
        ("Menu".into(), ids::phone_menu_button()),
        ("Panels".into(), ids::phone_panel_button()),
    ];
    for p in Panel::ALL {
        out.push((format!("Rail: {}", p.title()), Id::new("rail").with(p.id())));
    }
    out
}

/// Resolves a symbolic panel name or id to its canonical dock panel id.
pub fn resolve_panel_id(name: &str) -> Option<String> {
    let needle = name.trim();
    let dashed = needle.replace('_', "-");
    for p in Panel::ALL {
        if p.id().eq_ignore_ascii_case(needle)
            || p.id().eq_ignore_ascii_case(&dashed)
            || p.title().eq_ignore_ascii_case(needle)
        {
            return Some(p.id().to_owned());
        }
    }
    for n in 2..=MOST_EDITORS {
        let id = editor_panel_id(n);
        let title = pane_title(&id);
        if id.eq_ignore_ascii_case(needle) || title.eq_ignore_ascii_case(needle) {
            return Some(id);
        }
    }
    None
}

/// Runs on the background agents poll thread to fetch queued presentation commands for all followed
/// agents and push the device's current UI snapshot.
pub(crate) fn poll_present(conn: &dyn AgentsConnector, req: PresentPollRequest) -> PresentPollResult {
    let mut out = PresentPollResult::default();
    let mut bad_nodes = BTreeSet::new();
    for (node, agent, since, action_replies) in req.targets {
        if bad_nodes.contains(&node) {
            continue;
        }
        let reply_ids: Vec<String> = action_replies.iter().map(|r| r.id.clone()).collect();
        let mut ui = req.ui.clone();
        ui.action_replies = action_replies;
        let wire_req = AgentRequest::PresentSync {
            version: PRESENT_PROTOCOL_VERSION,
            agent: agent.clone(),
            since,
            ui: Some(Box::new(ui)),
        };
        match conn.call(&node, &wire_req) {
            Ok(AgentResponse::PresentSync { version, commands, next }) if version == PRESENT_PROTOCOL_VERSION => {
                if !reply_ids.is_empty() {
                    out.delivered_replies.push((node.clone(), agent.clone(), reply_ids));
                }
                out.updates.push((node, agent, commands, next));
            }
            Ok(AgentResponse::PresentSync { .. }) => {
                // Unknown future version: ignore cleanly.
            }
            Ok(AgentResponse::Error(msg))
                if msg.contains("request:") || msg.contains("decode") || msg.contains("unknown") =>
            {
                bad_nodes.insert(node);
            }
            Ok(AgentResponse::Error(msg)) if msg.contains("no agent named") => {
                // Session no longer exists on the node; drop any stale replies for it.
                if !reply_ids.is_empty() {
                    out.delivered_replies.push((node, agent, reply_ids));
                }
            }
            Ok(_) | Err(_) => {}
        }
    }
    out.unsupported_nodes = bad_nodes.into_iter().collect();
    out
}

struct DrawnHighlight {
    tone: Tone,
    style: HighlightStyle,
    editor_clip: Rect,
    rects: Vec<Rect>,
    agent: String,
    label: Option<String>,
}

struct DrawnMark {
    id: String,
    rect: Rect,
    clip: Option<Rect>,
    tone: Tone,
    agent: String,
    label: Option<String>,
    target_desc: String,
    is_range: bool,
}

impl App {
    /// Whether this device currently follows `(node, agent)` for presentation.
    pub fn is_following_agent(&self, cx: &Cx, node: &str, agent: &str) -> bool {
        if let Some(&explicit) = self.present.follow_override.get(&(node.to_owned(), agent.to_owned())) {
            return explicit;
        }
        self.selected_agent_key(cx).is_some_and(|(n, a)| n == node && a == agent)
    }

    /// All `(node, agent)` pairs currently followed by this device.
    fn followed_agents(&self, cx: &Cx) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (node, snap) in self.all_agent_keys() {
            if self.is_following_agent(cx, &node, &snap) {
                out.push((node, snap));
            }
        }
        out
    }

    /// Builds the presentation poll request for the background thread.
    ///
    /// Pending `UiActionReply` entries are cloned (not removed) so a transient network failure,
    /// timeout, or superseded poll never drops a reply; they are acknowledged in
    /// [`Self::on_present_polled`] only after `PresentSync` confirms delivery.
    pub(crate) fn present_poll_request(&mut self, cx: &Cx) -> PresentPollRequest {
        let ui = self.ui_snapshot(cx);
        let mut seen = BTreeSet::new();
        let mut targets = Vec::new();
        for (node, agent) in self.followed_agents(cx) {
            if self.present.unsupported_nodes.contains(&node) {
                continue;
            }
            seen.insert((node.clone(), agent.clone()));
            let since = self.present.cursors.get(&(node.clone(), agent.clone())).copied().unwrap_or(0);
            let replies = self.peek_ui_action_replies(&node, &agent);
            targets.push((node, agent, since, replies));
        }
        // Also flush any pending UI-action replies for agents that are no longer followed.
        let extra_keys: Vec<(String, String)> =
            self.ui_control.outbox_replies.keys().filter(|k| !seen.contains(*k)).cloned().collect();
        for (node, agent) in extra_keys {
            if self.present.unsupported_nodes.contains(&node) {
                continue;
            }
            let since = self.present.cursors.get(&(node.clone(), agent.clone())).copied().unwrap_or(0);
            let replies = self.peek_ui_action_replies(&node, &agent);
            if !replies.is_empty() {
                targets.push((node, agent, since, replies));
            }
        }
        PresentPollRequest { targets, ui }
    }

    /// Applies the presentation poll results back on the UI thread.
    pub(crate) fn on_present_polled(&mut self, cx: &mut Cx, result: PresentPollResult) {
        for (node, agent, ids) in result.delivered_replies {
            self.ack_ui_action_replies(&node, &agent, &ids);
        }
        for node in result.unsupported_nodes {
            self.present.unsupported_nodes.insert(node);
        }
        let mut applied_any = false;
        for (node, agent, commands, next) in result.updates {
            self.present.cursors.insert((node.clone(), agent.clone()), next);
            if !self.is_following_agent(cx, &node, &agent) {
                continue;
            }
            for env in commands {
                self.apply_present_command(cx, &node, &env.agent, env.command);
                applied_any = true;
            }
        }
        if applied_any {
            cx.notify();
        }
    }

    /// Checks whether any followed agent has never been polled for presentation yet.
    pub(crate) fn needs_initial_present_poll(&self, cx: &Cx) -> bool {
        self.followed_agents(cx).into_iter().any(|(node, agent)| {
            !self.present.unsupported_nodes.contains(&node) && !self.present.cursors.contains_key(&(node, agent))
        })
    }

    /// Applies a single display-only presentation command (also usable directly in tests/demos).
    pub fn apply_present_command(&mut self, cx: &mut Cx, node: &str, agent: &str, command: PresentCommand) {
        match command {
            PresentCommand::OpenFile { path, line, column } => {
                // The agent shows a file; the keyboard stays where the person is. Opening a file
                // asks for the focus in its editor, and the next key the person types into the
                // Agents panel would edit that file instead.
                let before = cx.focused_id();
                self.close_present_diff(cx);
                self.show_panel(cx, Panel::Editor);
                let line0 = line.saturating_sub(1) as usize;
                let col0 = column.saturating_sub(1) as usize;
                self.open_at(cx, &path, line0, col0);
                self.attach_pending_present_decorations(cx);
                // An id that is never laid out leaves nothing focused, as before the command.
                cx.request_focus(before.unwrap_or_else(|| Id::new("present-keeps-no-focus")));
            }
            PresentCommand::OpenSessionFile { path, line, column, text } => {
                let before = cx.focused_id();
                self.close_present_diff(cx);
                self.show_panel(cx, Panel::Editor);
                self.open_session_file(cx, node, agent, &path, &text);
                let id = session_tab_id(node, agent, &path);
                self.open_at(cx, &id, line.saturating_sub(1) as usize, column.saturating_sub(1) as usize);
                self.attach_pending_present_decorations(cx);
                cx.request_focus(before.unwrap_or_else(|| Id::new("present-keeps-no-focus")));
            }
            PresentCommand::Highlight { id, path, ranges, style, tone, label, scope } => {
                let path = present_buffer_id(node, agent, scope, path);
                self.present.highlights.retain(|h| !(h.node == node && h.agent == agent && h.id == id));
                self.show_range_from_caret(cx, &path, ranges.first());
                self.present.highlights.push(ActiveHighlight {
                    id,
                    node: node.to_owned(),
                    agent: agent.to_owned(),
                    path: path.clone(),
                    ranges,
                    decorations: Vec::new(),
                    attached: false,
                    style,
                    tone,
                    label,
                });
                self.sync_present_decorations(cx, &path);
            }
            PresentCommand::Mark { id, target, tone, label } => {
                // On this device a range mark names the buffer it is drawn on.
                let target = match target {
                    MarkTarget::Range { path, range, scope } => MarkTarget::Range {
                        path: present_buffer_id(node, agent, scope, path),
                        range,
                        scope: PathScope::Workspace,
                    },
                    element => element,
                };
                self.present.marks.retain(|m| !(m.node == node && m.agent == agent && m.id == id));
                let range_path = match &target {
                    MarkTarget::Range { path, .. } => Some(path.clone()),
                    MarkTarget::Element { .. } => None,
                };
                self.present.marks.push(ActiveMark {
                    id,
                    node: node.to_owned(),
                    agent: agent.to_owned(),
                    target,
                    decoration: None,
                    tone,
                    label,
                });
                if let Some(path) = range_path {
                    self.sync_present_decorations(cx, &path);
                }
            }
            PresentCommand::ShowDiff { id, path, title, old_text, new_text } => {
                self.close_present_diff(cx);
                let old = old_text.unwrap_or_default();
                let new = new_text.unwrap_or_default();
                let (old_spans, new_spans) = (spans_of(&path, &old, &cx.theme), spans_of(&path, &new, &cx.theme));
                let model = Rc::new(DiffModel::new(&old, &new).with_spans(old_spans, new_spans));
                let handles = DiffHandles::new(cx);
                self.present.diff = Some(PresentDiff {
                    id,
                    node: node.to_owned(),
                    agent: agent.to_owned(),
                    path,
                    title,
                    model,
                    handles,
                });
                self.show_panel(cx, Panel::Editor);
            }
            PresentCommand::Clear { id } => match id {
                Some(target_id) => {
                    let mut touched = BTreeSet::new();
                    self.present.highlights.retain(|h| {
                        let remove = h.node == node && h.agent == agent && h.id == target_id;
                        if remove {
                            touched.insert(h.path.clone());
                        }
                        !remove
                    });
                    self.present.marks.retain(|m| {
                        let remove = m.node == node && m.agent == agent && m.id == target_id;
                        if remove && let MarkTarget::Range { path, .. } = &m.target {
                            touched.insert(path.clone());
                        }
                        !remove
                    });
                    if self
                        .present
                        .diff
                        .as_ref()
                        .is_some_and(|d| d.node == node && d.agent == agent && d.id == target_id)
                    {
                        self.close_present_diff(cx);
                    }
                    for p in touched {
                        self.sync_present_decorations(cx, &p);
                    }
                    self.clear_agent_web_proposals(cx, node, agent, Some(&target_id));
                }
                None => self.dismiss_agent_present(cx, node, agent),
            },
            PresentCommand::ProposeUrl { id, url, title, reason } => {
                self.on_propose_url(
                    cx,
                    crate::web_panel::UrlProposal {
                        id,
                        node: node.to_owned(),
                        agent: agent.to_owned(),
                        url,
                        title,
                        reason,
                        dismissed: false,
                        opened: false,
                    },
                );
            }
            PresentCommand::UiAction { id, action } => {
                self.on_ui_action(cx, node, agent, id, action);
            }
            PresentCommand::WithdrawUiAction { id } => {
                self.withdraw_ui_action(cx, node, agent, &id);
            }
        }
        cx.notify();
    }

    /// Handles presentation UI actions (`Follow agent`, `Dismiss marks`, `Close diff`, `RevealItem`).
    pub(crate) fn handle_present(&mut self, cx: &mut Cx, msg: PresentMsg) {
        match msg {
            PresentMsg::ToggleFollow { node, agent } => {
                let next = !self.is_following_agent(cx, &node, &agent);
                self.present.follow_override.insert((node.clone(), agent.clone()), next);
                self.say(if next {
                    format!("Following agent {agent}")
                } else {
                    format!("Stopped following agent {agent}")
                });
                if next {
                    self.request_agents_poll_now();
                }
            }
            PresentMsg::DismissAgent { node, agent } => {
                self.dismiss_agent_present(cx, &node, &agent);
                self.say(format!("Dismissed marks of {agent}"));
            }
            PresentMsg::CloseDiff => {
                self.close_present_diff(cx);
            }
            PresentMsg::RevealItem { node, agent, id } => {
                self.reveal_present_item(cx, &node, &agent, &id);
            }
        }
        cx.notify();
    }

    /// Puts the text the node read from the session's worktree into the session's read-only tab
    /// of `path`, making the tab when it is not open. The tab's label names the session, so it is
    /// not taken for the workspace's file.
    pub(crate) fn open_session_file(&mut self, cx: &mut Cx, node: &str, agent: &str, path: &str, text: &str) {
        let Some(live) = self.live() else { return };
        let id = session_tab_id(node, agent, path);
        if live.buffer(&id).is_some() {
            cx.update(&live.buffer(&id).expect("open").editor, |e, _| e.read_only = false);
            self.load_into(cx, &id, text);
        } else {
            let name = path.rsplit('/').next().unwrap_or(path);
            let label = format!("{name} (session {agent})");
            let buffer = self.make_buffer(cx, &id, &label, BufferKind::AgentSession, text);
            self.live_mut().expect("live").buffers.push(buffer);
        }
        if let Some(b) = self.live().and_then(|l| l.buffer(&id)) {
            cx.update(&b.editor, |e, _| e.read_only = true);
        }
        self.say(format!("Opened {path} from the worktree of session {agent} (read-only)"));
    }

    /// Removes every local highlight, mark, and agent-opened diff belonging to `(node, agent)`.
    pub fn dismiss_agent_present(&mut self, cx: &mut Cx, node: &str, agent: &str) {
        let mut touched = BTreeSet::new();
        self.present.highlights.retain(|h| {
            let remove = h.node == node && h.agent == agent;
            if remove {
                touched.insert(h.path.clone());
            }
            !remove
        });
        self.present.marks.retain(|m| {
            let remove = m.node == node && m.agent == agent;
            if remove && let MarkTarget::Range { path, .. } = &m.target {
                touched.insert(path.clone());
            }
            !remove
        });
        if self.present.diff.as_ref().is_some_and(|d| d.node == node && d.agent == agent) {
            self.close_present_diff(cx);
        }
        for p in touched {
            self.sync_present_decorations(cx, &p);
        }
        self.clear_agent_web_proposals(cx, node, agent, None);
    }

    pub(crate) fn close_present_diff(&mut self, cx: &mut Cx) {
        if let Some(diff) = self.present.diff.take() {
            diff.handles.release(cx);
        }
    }

    /// An agent opens a file at a line and then highlights a range from that line: the range is
    /// shown whole when it fits. A highlight elsewhere does not move the view; its off-screen chip
    /// leads to it.
    fn show_range_from_caret(&mut self, cx: &mut Cx, path: &str, range: Option<&TextRange>) {
        let Some(range) = range else { return };
        if self.active_buffer_id(cx).as_deref() != Some(path) {
            return;
        }
        let Some(editor) = self.live().and_then(|l| l.buffer(path)).map(|b| b.editor) else { return };
        let first = range.start_line.saturating_sub(1) as usize;
        let last = (range.end_line.saturating_sub(1) as usize).max(first);
        let caret = cx.read(&editor, |e| {
            let caret = e.doc.selections().primary().head;
            (e.doc.rope().char_to_line(caret) == first).then_some(caret)
        });
        if let Some(caret) = caret {
            self.reveal_in(cx, path, crate::reveal::Target { first, last, caret }, None);
        }
    }

    fn reveal_present_item(&mut self, cx: &mut Cx, node: &str, agent: &str, id: &str) {
        if let Some(h) =
            self.present.highlights.iter().find(|h| h.node == node && h.agent == agent && h.id == id).cloned()
        {
            let line0 = h.ranges.first().map_or(0, |r| r.start_line.saturating_sub(1) as usize);
            let last0 = h.ranges.first().map_or(0, |r| r.end_line.saturating_sub(1) as usize);
            let col0 = h.ranges.first().and_then(|r| r.start_column).map_or(0, |c| c.saturating_sub(1) as usize);
            self.close_present_diff(cx);
            self.show_panel(cx, Panel::Editor);
            self.open_range(cx, &h.path, line0, col0, last0);
            self.attach_pending_present_decorations(cx);
            return;
        }
        if let Some(m) = self.present.marks.iter().find(|m| m.node == node && m.agent == agent && m.id == id).cloned() {
            match m.target {
                MarkTarget::Range { path, range, .. } => {
                    self.close_present_diff(cx);
                    self.show_panel(cx, Panel::Editor);
                    self.open_range(
                        cx,
                        &path,
                        range.start_line.saturating_sub(1) as usize,
                        range.start_column.map_or(0, |c| c.saturating_sub(1) as usize),
                        range.end_line.saturating_sub(1) as usize,
                    );
                    self.attach_pending_present_decorations(cx);
                }
                MarkTarget::Element { kind, name } => {
                    if kind.is_none_or(|k| k == ElementKind::Panel)
                        && let Some(pid) = resolve_panel_id(&name)
                        && let Some(p) = Panel::from_id(&pid)
                    {
                        self.show_panel(cx, p);
                    }
                }
            }
        }
    }

    // ---- decoration anchoring ----

    /// Attaches any pending highlights/marks for buffers that have been opened since they arrived.
    pub(crate) fn attach_pending_present_decorations(&mut self, cx: &mut Cx) {
        let Some(live) = self.live() else { return };
        let mut to_sync = BTreeSet::new();
        for h in &self.present.highlights {
            if !h.attached && live.buffer(&h.path).is_some() {
                to_sync.insert(h.path.clone());
            }
        }
        for m in &self.present.marks {
            if m.decoration.is_none()
                && let MarkTarget::Range { path, .. } = &m.target
                && live.buffer(path).is_some()
            {
                to_sync.insert(path.clone());
            }
        }
        for path in to_sync {
            self.sync_present_decorations(cx, &path);
        }
    }

    /// Rebuilds the `AGENT_PRESENT_OWNER` decorations on `path`, preserving existing edit-tracked
    /// char ranges and attaching any newly added ranges.
    fn sync_present_decorations(&mut self, cx: &mut Cx, path: &str) {
        let Some(editor) = self.live().and_then(|l| l.buffer(path)).map(|b| b.editor) else {
            return;
        };
        let mut ranges_out: Vec<Range<usize>> = Vec::new();
        let mut hl_slots: Vec<(usize, usize)> = Vec::new();
        let mut mk_slots: Vec<(usize, usize)> = Vec::new();

        cx.read(&editor, |e| {
            let rope = e.doc.rope();
            let decs = &e.doc.model().decorations;
            for (idx, h) in self.present.highlights.iter().enumerate() {
                if h.path != path {
                    continue;
                }
                let start_at = ranges_out.len();
                if h.attached && !h.decorations.is_empty() {
                    for &dec_id in &h.decorations {
                        if let Some(d) = decs.get(dec_id) {
                            ranges_out.push(d.range.clone());
                        }
                    }
                } else {
                    for r in &h.ranges {
                        ranges_out.push(text_range_to_char_range(rope, r));
                    }
                }
                hl_slots.push((idx, start_at));
            }
            for (idx, m) in self.present.marks.iter().enumerate() {
                if let MarkTarget::Range { path: mp, range, .. } = &m.target
                    && mp == path
                {
                    let slot = ranges_out.len();
                    let char_range = m
                        .decoration
                        .and_then(|id| decs.get(id).map(|d| d.range.clone()))
                        .unwrap_or_else(|| text_range_to_char_range(rope, range));
                    ranges_out.push(char_range);
                    mk_slots.push((idx, slot));
                }
            }
        });

        let new_ids = cx.update(&editor, |e, _| {
            if ranges_out.is_empty() {
                e.doc.decorations_mut().clear(AGENT_PRESENT_OWNER);
                Vec::new()
            } else {
                e.doc.decorations_mut().set_each(
                    AGENT_PRESENT_OWNER,
                    Stickiness::NeverGrows,
                    ranges_out.into_iter().map(|r| (r, AGENT_PRESENT_OWNER)),
                )
            }
        });

        // Map newly issued DecorationIds back onto highlights and range marks.
        for (pos, &(hl_idx, start_at)) in hl_slots.iter().enumerate() {
            let end_at = hl_slots
                .get(pos + 1)
                .map(|(_, s)| *s)
                .or_else(|| mk_slots.first().map(|(_, s)| *s))
                .unwrap_or(new_ids.len());
            let h = &mut self.present.highlights[hl_idx];
            h.decorations = new_ids[start_at..end_at].to_vec();
            h.attached = true;
        }
        for &(mk_idx, slot) in &mk_slots {
            self.present.marks[mk_idx].decoration = new_ids.get(slot).copied();
        }
    }

    // ---- UI snapshot & element resolution ----

    /// Builds a [`UiSnapshot`] of what the user currently sees (sent on `PresentSync` and usable
    /// by tests).
    pub fn ui_snapshot(&self, cx: &Cx) -> UiSnapshot {
        let mut visible_panels = Vec::new();
        let mut elements = Vec::new();

        for p in Panel::ALL {
            if self.panel_open(cx, p) {
                visible_panels.push(p.title().to_owned());
                elements.push(NamedElement { kind: ElementKind::Panel, name: p.title().to_owned() });
            }
        }
        for n in 2..=MOST_EDITORS {
            let id = editor_panel_id(n);
            let open =
                if self.phone.on { self.phone.panel == id } else { cx.read(&self.dock, |d| d.layout.is_open(&id)) };
            if open {
                let title = pane_title(&id);
                visible_panels.push(title.clone());
                elements.push(NamedElement { kind: ElementKind::Panel, name: title });
            }
        }

        let mut editors = Vec::new();
        if let Some(live) = self.live() {
            for pane in &live.panes {
                let tabs = pane.files.clone();
                for tab_id in &tabs {
                    let strip_tab = ids::tabs_in(&pane.id).with("strip").with(tab_id);
                    if cx.rect_of(strip_tab).is_some_and(|r| !r.is_empty()) {
                        elements.push(NamedElement { kind: ElementKind::Tab, name: tab_id.clone() });
                    }
                }
                let active_file = live.pane_buffer(cx, &pane.id);
                let (visible_lines, cursor, selection) = active_file
                    .as_deref()
                    .and_then(|path| live.buffer(path))
                    .map(|buf| {
                        cx.read(&buf.editor, |e| {
                            let rope = e.doc.rope();
                            let vis = e.view.visible_lines(rope);
                            let max_line = logical_line_count(rope).max(1);
                            let vis_1 = if vis.is_empty() {
                                None
                            } else {
                                let first = (vis.start + 1).min(max_line) as u32;
                                let last = vis.end.max(vis.start + 1).min(max_line) as u32;
                                Some((first, last.max(first)))
                            };
                            let prim = e.doc.selections().primary();
                            let head = char_to_position(rope, prim.head);
                            let cur = Some((head.line as u32 + 1, head.column as u32 + 1));
                            let sel = (!prim.is_empty()).then(|| {
                                let s = char_to_position(rope, prim.start());
                                let en = char_to_position(rope, prim.end());
                                (s.line as u32 + 1, s.column as u32 + 1, en.line as u32 + 1, en.column as u32 + 1)
                            });
                            (vis_1, cur, sel)
                        })
                    })
                    .unwrap_or((None, None, None));
                editors.push(EditorViewInfo {
                    pane: pane.id.clone(),
                    tabs,
                    active_file,
                    visible_lines,
                    cursor,
                    selection,
                });
            }
            // Visible tree items (those that actually laid out a rect in the last frame).
            let tree_id = ids::tree();
            for file in &live.scan.files {
                if cx.rect_of(tree_id.with(file)).is_some_and(|r| !r.is_empty()) {
                    elements.push(NamedElement { kind: ElementKind::TreeItem, name: file.clone() });
                }
            }
        }

        // Visible buttons.
        for (label, id) in known_buttons() {
            if cx.rect_of(id).is_some_and(|r| !r.is_empty()) {
                elements.push(NamedElement { kind: ElementKind::Button, name: label });
            }
        }

        let mut snap = UiSnapshot {
            active_pane: self.active_pane_id().map(str::to_owned),
            active_file: self.active_buffer_id(cx),
            editors,
            visible_panels,
            elements,
            off_screen_ids: self.present.off_screen.iter().cloned().collect(),
            ..UiSnapshot::default()
        };
        self.fill_ui_control_snapshot(cx, &mut snap);
        snap
    }

    /// Resolves a named UI element to its last-frame rectangle via `cx.rect_of(...)`.
    pub(crate) fn resolve_element_rect(&self, cx: &Cx, kind: Option<ElementKind>, name: &str) -> Option<Rect> {
        let needle = name.trim();
        let rect_if_shown = |id: Id| cx.rect_of(id).filter(|r| !r.is_empty());

        if kind.is_none_or(|k| k == ElementKind::Panel)
            && let Some(pid) = resolve_panel_id(needle)
        {
            if let Some(r) = rect_if_shown(dock_panel_id(App::dock_id(), &pid)) {
                return Some(r);
            }
            if kind == Some(ElementKind::Panel) {
                return None;
            }
        }

        if kind.is_none_or(|k| k == ElementKind::Tab)
            && let Some(live) = self.live()
        {
            for pane in &live.panes {
                let strip = ids::tabs_in(&pane.id).with("strip");
                for tab_id in &pane.files {
                    let base = tab_id.rsplit('/').next().unwrap_or(tab_id);
                    if (tab_id.eq_ignore_ascii_case(needle) || base.eq_ignore_ascii_case(needle))
                        && let Some(r) = rect_if_shown(strip.with(tab_id))
                    {
                        return Some(r);
                    }
                }
            }
            if kind == Some(ElementKind::Tab) {
                return None;
            }
        }

        if kind.is_none_or(|k| k == ElementKind::TreeItem)
            && let Some(live) = self.live()
        {
            let tree = ids::tree();
            for file in &live.scan.files {
                let base = file.rsplit('/').next().unwrap_or(file);
                if (file.eq_ignore_ascii_case(needle) || base.eq_ignore_ascii_case(needle))
                    && let Some(r) = rect_if_shown(tree.with(file))
                {
                    return Some(r);
                }
            }
            if kind == Some(ElementKind::TreeItem) {
                return None;
            }
        }

        if kind.is_none_or(|k| k == ElementKind::Button) {
            for (label, id) in known_buttons() {
                if label.eq_ignore_ascii_case(needle)
                    && let Some(r) = rect_if_shown(id)
                {
                    return Some(r);
                }
            }
        }

        None
    }

    /// Resolves a char range inside `path` to screen-space rectangles inside the first visible
    /// editor pane displaying `path`, returning `(editor_area_clip, range_rects)`.
    fn resolve_range_rects(&self, cx: &Cx, path: &str, range: Range<usize>) -> Option<(Rect, Vec<Rect>)> {
        let live = self.live()?;
        let buf = live.buffer(path)?;
        // If an agent review or presentation diff is covering the main editor, it is not showing the file.
        let main_covered = self.present.diff.is_some() || self.agents_review_open();
        for pane in &live.panes {
            if pane.id == "editor" && main_covered {
                continue;
            }
            if live.pane_buffer(cx, &pane.id).as_deref() != Some(path) {
                continue;
            }
            let Some(area) = cx.rect_of(ids::editor_in(&pane.id, path)).filter(|r| !r.is_empty()) else {
                continue;
            };
            let view_rects = cx.read(&buf.editor, |e| {
                let model = e.doc.model();
                let mut rects = e.view.char_range_rects(model, range.clone());
                let cw = e.view.metrics.char_width;
                for r in &mut rects {
                    if r.width < cw {
                        r.width = cw * 2.0;
                    }
                }
                rects
            });
            let screen_rects: Vec<Rect> = view_rects
                .into_iter()
                .map(|r| Rect::new(area.x + r.x, area.y + r.y, r.width, r.height))
                .filter(|r| !r.intersect(&area).is_empty())
                .collect();
            if !screen_rects.is_empty() {
                return Some((area, screen_rects));
            }
        }
        None
    }

    /// Recomputes which highlights and marks are currently visible vs off-screen.
    fn compute_drawn(&self, cx: &Cx) -> (Vec<DrawnHighlight>, Vec<DrawnMark>, BTreeSet<String>) {
        let mut drawn_hl = Vec::new();
        let mut drawn_mk = Vec::new();
        let mut off_screen = BTreeSet::new();

        for h in &self.present.highlights {
            if !self.is_following_agent(cx, &h.node, &h.agent) {
                continue;
            }
            let ranges = self.current_highlight_ranges(cx, h);
            let mut combined = Vec::new();
            let mut clip_rect = None;
            for range in ranges {
                if let Some((clip, rects)) = self.resolve_range_rects(cx, &h.path, range) {
                    clip_rect = Some(clip);
                    combined.extend(rects);
                }
            }
            if let Some(editor_clip) = clip_rect
                && !combined.is_empty()
            {
                drawn_hl.push(DrawnHighlight {
                    tone: h.tone,
                    style: h.style,
                    editor_clip,
                    rects: combined,
                    agent: h.agent.clone(),
                    label: h.label.clone(),
                });
            } else {
                off_screen.insert(h.id.clone());
            }
        }

        for m in &self.present.marks {
            if !self.is_following_agent(cx, &m.node, &m.agent) {
                continue;
            }
            let (rect_opt, clip_opt, target_desc, is_range) = match &m.target {
                MarkTarget::Element { kind, name } => {
                    let k = kind.map_or("element", ElementKind::as_str);
                    (self.resolve_element_rect(cx, *kind, name), None, format!("{k} {name}"), false)
                }
                MarkTarget::Range { path, range, .. } => {
                    let char_range = self.current_mark_range(cx, m, path, range);
                    let resolved =
                        char_range.and_then(|r| self.resolve_range_rects(cx, path, r)).and_then(|(clip, rects)| {
                            union_rects(&rects).map(|u| u.intersect(&clip)).filter(|r| !r.is_empty()).map(|r| (r, clip))
                        });
                    let desc = format!("{} lines {}-{}", tab_display(path), range.start_line, range.end_line);
                    match resolved {
                        Some((r, clip)) => (Some(r), Some(clip), desc, true),
                        None => (None, None, desc, true),
                    }
                }
            };
            if let Some(rect) = rect_opt {
                drawn_mk.push(DrawnMark {
                    id: m.id.clone(),
                    rect,
                    clip: clip_opt,
                    tone: m.tone,
                    agent: m.agent.clone(),
                    label: m.label.clone(),
                    target_desc,
                    is_range,
                });
            } else {
                off_screen.insert(m.id.clone());
            }
        }

        (drawn_hl, drawn_mk, off_screen)
    }

    fn current_highlight_ranges(&self, cx: &Cx, h: &ActiveHighlight) -> Vec<Range<usize>> {
        let Some(buf) = self.live().and_then(|l| l.buffer(&h.path)) else {
            return Vec::new();
        };
        cx.read(&buf.editor, |e| {
            if h.attached && !h.decorations.is_empty() {
                h.decorations
                    .iter()
                    .filter_map(|&id| e.doc.model().decorations.get(id).map(|d| d.range.clone()))
                    .collect()
            } else {
                let rope = e.doc.rope();
                h.ranges.iter().map(|r| text_range_to_char_range(rope, r)).collect()
            }
        })
    }

    fn current_mark_range(&self, cx: &Cx, m: &ActiveMark, path: &str, fallback: &TextRange) -> Option<Range<usize>> {
        let buf = self.live()?.buffer(path)?;
        Some(cx.read(&buf.editor, |e| {
            m.decoration
                .and_then(|id| e.doc.model().decorations.get(id).map(|d| d.range.clone()))
                .unwrap_or_else(|| text_range_to_char_range(e.doc.rope(), fallback))
        }))
    }

    /// Updates cached off-screen status before building the agents panel and overlay.
    pub(crate) fn update_present_visibility(&mut self, cx: &mut Cx) {
        self.attach_pending_present_decorations(cx);
        let (_, _, off_screen) = self.compute_drawn(cx);
        self.present.off_screen = off_screen;
    }

    // ---- overlay rendering ----

    /// Full-window hit-transparent overlay layer for editor highlights and element/range marks,
    /// plus accessible `Role::Note` nodes for screen readers.
    pub(crate) fn present_overlay(&self, cx: &Cx) -> Vec<Element> {
        let (highlights, marks, _) = self.compute_drawn(cx);
        if highlights.is_empty() && marks.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();

        // Accessible notes for every visible highlight and mark (hit-transparent).
        for (i, h) in highlights.iter().enumerate() {
            if let Some(bounds) = union_rects(&h.rects) {
                let clipped = bounds.intersect(&h.editor_clip);
                if !clipped.is_empty() {
                    let desc = match &h.label {
                        Some(lbl) => format!("Agent highlight by {}: {}", h.agent, lbl),
                        None => format!("Agent highlight by {} ({})", h.agent, h.style.as_str()),
                    };
                    out.push(
                        div()
                            .id(Id::new("present-hl").with(i))
                            .absolute(clipped.x, clipped.y)
                            .size(clipped.w, clipped.h)
                            .hit_transparent()
                            .access(Access::new(Role::Note).label(desc)),
                    );
                }
            }
        }
        for m in &marks {
            let desc = match &m.label {
                Some(lbl) => format!("Agent mark by {}: {} on {}", m.agent, lbl, m.target_desc),
                None => format!("Agent mark by {} on {}", m.agent, m.target_desc),
            };
            out.push(
                div()
                    .id(Id::new("present-mark").with(&m.id))
                    .absolute(m.rect.x, m.rect.y)
                    .size(m.rect.w, m.rect.h)
                    .hit_transparent()
                    .access(Access::new(Role::Note).label(desc)),
            );
        }

        // Single overlay canvas painted above all panels (and below popups/menus/dialogs).
        let paint_layer = canvas(move |window_rect: Rect, scene: &mut Scene, cx: &mut Cx| {
            let t = cx.theme.clone();
            let mut placed_pills: Vec<Rect> = Vec::new();
            for h in &highlights {
                let color = tone_color(&t, h.tone);
                scene.push_clip(h.editor_clip);
                match h.style {
                    HighlightStyle::Underline => {
                        for &r in &h.rects {
                            let line_y = (r.bottom() - 2.0).max(r.y);
                            scene.quad(Rect::new(r.x, line_y, r.w, 2.0), color);
                        }
                    }
                    HighlightStyle::Background => {
                        for &r in &h.rects {
                            scene.quad(r, color.faded(0.20));
                            scene.quad(Rect::new(r.x, r.y, 2.0, r.h), color);
                        }
                    }
                    HighlightStyle::Box => {
                        if let Some(u) = union_rects(&h.rects) {
                            let boxed = Rect::new(u.x - 2.0, u.y - 1.0, u.w + 4.0, u.h + 2.0);
                            scene.quad(boxed, color.faded(0.08));
                            scene.border(boxed, color, 2.0);
                        }
                    }
                }
                scene.pop_clip();
                if let Some(lbl) = &h.label
                    && let Some(u) = union_rects(&h.rects)
                {
                    let anchor = u.intersect(&h.editor_clip);
                    if !anchor.is_empty() {
                        draw_tag_pill(
                            scene,
                            cx,
                            h.editor_clip,
                            anchor,
                            &format!("{}: {lbl}", h.agent),
                            color,
                            true,
                            &mut placed_pills,
                        );
                    }
                }
            }

            for m in &marks {
                let color = tone_color(&t, m.tone);
                scene.quad(m.rect, color.faded(0.08));
                scene.border(m.rect, color, 2.0);
                let tag = match &m.label {
                    Some(lbl) => format!("{}: {lbl}", m.agent),
                    None => m.agent.clone(),
                };
                let bounds = m.clip.unwrap_or(window_rect);
                draw_tag_pill(scene, cx, bounds, m.rect, &tag, color, m.is_range, &mut placed_pills);
            }
        })
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .hit_transparent();

        out.push(paint_layer);
        out
    }

    // ---- agent-opened read-only diff view ----

    /// Renders an agent-opened diff inside the editor card, reusing `taco_ui::widgets::diff_view`.
    pub(crate) fn present_diff_area(&self, cx: &mut Cx) -> Option<(PanelHeader, Element)> {
        let d = self.present.diff.as_ref()?;
        let t = cx.theme.clone();
        let q = self.queue;
        let close = button(cx, Id::new("present-diff-close"), "Close diff", ButtonKind::Ghost, move |cx| {
            send(cx, q, Msg::Present(PresentMsg::CloseDiff))
        });
        let header = PanelHeader::new(&d.title)
            .icon(icon_sized(Icon::Changes, t.text, SIZE_SMALL))
            .counter(format!("by {}", d.agent))
            .action(close);
        let body = diff_view(cx, Id::new("present-diff").with(&d.path), &d.path, &d.handles, &d.model, &[]);
        Some((header, body))
    }

    // ---- minimal hooks for agents_panel.rs ----

    /// Header buttons for the selected agent: `"Following"` toggle and one-click `"Dismiss marks"`,
    /// sized to match the compact chat header actions (`wide` shows text labels; narrow/phone uses
    /// compact icons with the same accessibility labels).
    pub(crate) fn present_header_controls(&self, cx: &Cx, node: &str, agent: &str, wide: bool) -> Vec<Element> {
        let t = &cx.theme;
        let q = self.queue;
        let action_h = (t.bar_height() - 8.0).max(24.0);
        let following = self.is_following_agent(cx, node, agent);
        let (n1, a1) = (node.to_owned(), agent.to_owned());
        let (n1k, a1k) = (n1.clone(), a1.clone());
        let follow_label = if following { "Following" } else { "Follow" };
        let mut follow_btn = div()
            .id(Id::new("agent-present-follow"))
            .focusable()
            .key_context("Button")
            .row()
            .items_center()
            .justify_center()
            .gap(4.0)
            .h(action_h)
            .no_shrink()
            .bg(if following { t.cue } else { Color::TRANSPARENT })
            .hover_bg(if following { t.cue_hover() } else { t.hover })
            .active_bg(if following { t.cue_active() } else { t.control_active() })
            .focus_ring(t.focus);
        if following {
            follow_btn = follow_btn.focus_outside();
        }
        if wide {
            follow_btn = follow_btn.px(6.0).child(text(follow_label, t.small_mono(), t.toggle_icon(following)));
        } else {
            follow_btn = follow_btn.w(action_h).child(extra_icon_sized(
                ExtraIcon::Crosshair,
                if following { t.paper } else { t.text_muted },
                SIZE_SMALL,
            ));
        }
        let follow_btn = follow_btn
            .on_click(move |cx, _| {
                send(cx, q, Msg::Present(PresentMsg::ToggleFollow { node: n1.clone(), agent: a1.clone() }))
            })
            .on_action("button::press", move |cx| {
                send(cx, q, Msg::Present(PresentMsg::ToggleFollow { node: n1k.clone(), agent: a1k.clone() }))
            })
            .access(Access::new(Role::Button).label("Follow agent").toggled(following));

        let mut controls = vec![follow_btn];
        if self.agent_present_count(node, agent) > 0 {
            let (n2, a2) = (node.to_owned(), agent.to_owned());
            let (n2k, a2k) = (n2.clone(), a2.clone());
            let mut dismiss_btn = div()
                .id(Id::new("agent-present-dismiss"))
                .focusable()
                .key_context("Button")
                .row()
                .items_center()
                .justify_center()
                .gap(4.0)
                .h(action_h)
                .no_shrink()
                .hover_bg(t.hover)
                .active_bg(t.control_active())
                .focus_ring(t.focus);
            if wide {
                dismiss_btn = dismiss_btn.px(6.0).child(text("Dismiss marks", t.small_mono(), t.text));
            } else {
                dismiss_btn = dismiss_btn.w(action_h).child(extra_icon_sized(ExtraIcon::XCircle, t.text, SIZE_SMALL));
            }
            controls.push(
                dismiss_btn
                    .on_click(move |cx, _| {
                        send(cx, q, Msg::Present(PresentMsg::DismissAgent { node: n2.clone(), agent: a2.clone() }))
                    })
                    .on_action("button::press", move |cx| {
                        send(cx, q, Msg::Present(PresentMsg::DismissAgent { node: n2k.clone(), agent: a2k.clone() }))
                    })
                    .access(Access::new(Role::Button).label("Dismiss marks")),
            );
        }
        controls
    }

    /// Compact strip inside the agent's chat/activity area listing every active mark/highlight of
    /// that agent, with `"off screen"` chips when a target is currently hidden or scrolled away.
    pub(crate) fn present_marks_strip(&self, cx: &Cx, node: &str, agent: &str, wide: bool) -> Option<Element> {
        let t = cx.theme.clone();
        let q = self.queue;
        let mut chips: Vec<Element> = Vec::new();

        for h in self.present.highlights.iter().filter(|h| h.node == node && h.agent == agent) {
            let off = self.present.off_screen.contains(&h.id);
            let range_txt = h.ranges.first().map(|r| format!("L{}-{}", r.start_line, r.end_line)).unwrap_or_default();
            let what = h.label.as_deref().unwrap_or(h.style.as_str());
            chips.push(mark_chip(
                cx,
                q,
                node,
                agent,
                &h.id,
                tone_color(&t, h.tone),
                &format!("{} · {} {}", h.agent, tab_display(&h.path), range_txt),
                what,
                off,
                wide,
            ));
        }
        for m in self.present.marks.iter().filter(|m| m.node == node && m.agent == agent) {
            let off = self.present.off_screen.contains(&m.id);
            let target_txt = match &m.target {
                MarkTarget::Element { name, .. } => name.clone(),
                MarkTarget::Range { path, range, .. } => {
                    format!("{} L{}-{}", tab_display(path), range.start_line, range.end_line)
                }
            };
            let what = m.label.as_deref().unwrap_or("mark");
            chips.push(mark_chip(
                cx,
                q,
                node,
                agent,
                &m.id,
                tone_color(&t, m.tone),
                &format!("{} · {}", m.agent, target_txt),
                what,
                off,
                wide,
            ));
        }
        if let Some(d) = self.present.diff.as_ref().filter(|d| d.node == node && d.agent == agent) {
            chips.push(
                div()
                    .row()
                    .items_center()
                    .gap(6.0)
                    .px(6.0)
                    .py(2.0)
                    .bg(t.raised)
                    .border(t.cue)
                    .child(text(format!("{}: diff {}", d.agent, d.path), t.small_mono(), t.text))
                    .access(Access::new(Role::Note).label(format!("Diff by {}: {}", d.agent, d.path))),
            );
        }

        if chips.is_empty() {
            return None;
        }
        let strip = if wide {
            div()
                .id(Id::new("agent-present-strip"))
                .row()
                .wrap_children()
                .items_center()
                .gap(6.0)
                .px(layout::TEXT_INSET)
                .py(4.0)
        } else {
            div().id(Id::new("agent-present-strip")).col().w_full().gap(4.0).px(8.0).py(4.0)
        };
        Some(strip.bg(t.paper).no_shrink().children(chips).access(Access::new(Role::Group).label("Agent marks")))
    }

    fn agent_present_count(&self, node: &str, agent: &str) -> usize {
        let hl = self.present.highlights.iter().filter(|h| h.node == node && h.agent == agent).count();
        let mk = self.present.marks.iter().filter(|m| m.node == node && m.agent == agent).count();
        let df = usize::from(self.present.diff.as_ref().is_some_and(|d| d.node == node && d.agent == agent));
        hl + mk + df
    }

    /// Exposes active decoration char ranges for tests.
    pub fn present_highlight_char_ranges(&self, cx: &Cx, id: &str) -> Vec<Range<usize>> {
        self.present
            .highlights
            .iter()
            .find(|h| h.id == id)
            .map(|h| self.current_highlight_ranges(cx, h))
            .unwrap_or_default()
    }

    /// Whether a presentation item id is currently off-screen.
    pub fn is_present_off_screen(&self, id: &str) -> bool {
        self.present.off_screen.contains(id)
    }
}

#[allow(clippy::too_many_arguments, reason = "renders one compact chip with agent attribution and off-screen state")]
fn mark_chip(
    cx: &Cx,
    q: taco_ui::Entity<crate::app::Queue>,
    node: &str,
    agent: &str,
    id: &str,
    accent: Color,
    summary: &str,
    label: &str,
    off_screen: bool,
    wide: bool,
) -> Element {
    let t = &cx.theme;
    let (n, a, item_id) = (node.to_owned(), agent.to_owned(), id.to_owned());
    let (nk, ak, item_idk) = (n.clone(), a.clone(), item_id.clone());
    let a11y_label =
        if off_screen { format!("{summary}: {label} (off screen)") } else { format!("{summary}: {label}") };
    let label_el = if wide {
        text(format!("{summary}: {label}"), t.small_mono(), t.text)
    } else {
        div().col().grow(1.0).child(text(format!("{summary}: {label}"), t.small_mono(), t.text).wrapped())
    };
    let mut chip = div()
        .id(Id::new("present-chip").with(id))
        .focusable()
        .key_context("Button")
        .row()
        .items_center()
        .gap(6.0)
        .px(6.0)
        .py(2.0)
        .bg(t.raised)
        .hover_bg(t.raised_hover)
        .border(if off_screen { t.line_strong } else { accent })
        .focus_ring(t.focus)
        .child(div().w(3.0).h(12.0).bg(accent).no_shrink())
        .child(label_el)
        .on_click(move |cx, _| {
            send(cx, q, Msg::Present(PresentMsg::RevealItem { node: n.clone(), agent: a.clone(), id: item_id.clone() }))
        })
        .on_action("button::press", move |cx| {
            send(
                cx,
                q,
                Msg::Present(PresentMsg::RevealItem { node: nk.clone(), agent: ak.clone(), id: item_idk.clone() }),
            )
        });
    if !wide {
        chip = chip.w_full();
    }
    if off_screen {
        chip = chip.child(div().px(4.0).no_shrink().bg(t.selection).child(text(
            "off screen",
            t.small_mono(),
            t.text_muted,
        )));
    }
    chip.access(Access::new(Role::Button).label(a11y_label))
}

/// Paints a high-contrast theme-native tag pill anchored to `anchor` and clamped inside `bounds`.
#[allow(clippy::too_many_arguments, reason = "paints a non-overlapping label pill inside clip bounds")]
fn draw_tag_pill(
    scene: &mut Scene,
    cx: &mut Cx,
    bounds: Rect,
    anchor: Rect,
    label: &str,
    accent: Color,
    prefer_right: bool,
    placed: &mut Vec<Rect>,
) {
    let t = cx.theme.clone();
    let style = TextStyle::mono(11.0).weight(600).line_height(14.0);
    let shaped = cx.text.shape(label, &style, None);
    let pad_x = 6.0;
    let bar_w = 3.0;
    let pill_w = (bar_w + pad_x * 2.0 + shaped.width.ceil()).min((bounds.w - 12.0).max(40.0));
    let pill_h = 18.0;

    let min_x = bounds.x + 6.0;
    let max_x = (bounds.right() - pill_w - 6.0).max(min_x);
    let min_y = bounds.y + 4.0;
    let max_y = (bounds.bottom() - pill_h - 4.0).max(min_y);

    let (mut x, mut y) = if prefer_right && anchor.right() + 10.0 + pill_w <= bounds.right() - 6.0 {
        (anchor.right() + 10.0, anchor.y.clamp(min_y, max_y))
    } else if !prefer_right && anchor.y - pill_h - 4.0 < bounds.y + 44.0 {
        if anchor.h >= 64.0 {
            ((anchor.x + 8.0).clamp(min_x, max_x), (anchor.bottom() - pill_h - 8.0).clamp(min_y, max_y))
        } else {
            (anchor.x.clamp(min_x, max_x), (anchor.bottom() + 4.0).clamp(min_y, max_y))
        }
    } else {
        let above_y = anchor.y - pill_h - 4.0;
        let py = if above_y >= min_y { above_y } else { (anchor.bottom() + 4.0).clamp(min_y, max_y) };
        (anchor.x.clamp(min_x, max_x), py)
    };

    // Avoid overlapping previously placed pills during this frame.
    let mut pill = Rect::new(x, y, pill_w, pill_h);
    for _ in 0..8 {
        if placed.iter().any(|p| !p.intersect(&pill).is_empty()) {
            y = (y + pill_h + 4.0).clamp(min_y, max_y);
            x = x.clamp(min_x, max_x);
            pill = Rect::new(x, y, pill_w, pill_h);
        } else {
            break;
        }
    }
    placed.push(pill);

    scene.quad(pill, t.raised);
    scene.quad(Rect::new(pill.x, pill.y, bar_w, pill.h), accent);
    scene.border(pill, accent, 1.0);
    scene.push_clip(Rect::new(pill.x + bar_w + 2.0, pill.y, (pill.w - bar_w - 4.0).max(0.0), pill.h));
    scene.text(&shaped, (pill.x + bar_w + pad_x, pill.y + 2.0), t.text);
    scene.pop_clip();
}

#[cfg(test)]
mod tests {
    use super::*;
    use taco_ui::ThemeExt;

    #[test]
    fn text_range_converts_one_based_lines_and_columns_to_char_offsets() {
        let rope = Rope::from_str("first line\nsecond line\nthird\n");
        // Whole line 2 ("second line").
        let r = text_range_to_char_range(&rope, &TextRange::lines(2, 2));
        assert_eq!(rope.slice(r).to_string(), "second line");

        // Columns 1..5 on line 1 ("first").
        let r = text_range_to_char_range(
            &rope,
            &TextRange { start_line: 1, end_line: 1, start_column: Some(1), end_column: Some(5) },
        );
        assert_eq!(rope.slice(r).to_string(), "first");

        // Multi-line exact range (lines 2..=3) and clamped past EOF.
        let r = text_range_to_char_range(&rope, &TextRange::lines(2, 3));
        assert_eq!(rope.slice(r).to_string(), "second line\nthird");
        let r = text_range_to_char_range(&rope, &TextRange::lines(2, 99));
        assert_eq!(rope.slice(r).to_string(), "second line\nthird\n");
    }

    #[test]
    fn panel_names_resolve_case_insensitively_by_id_and_title() {
        assert_eq!(resolve_panel_id("Explorer").as_deref(), Some("explorer"));
        assert_eq!(resolve_panel_id("source control").as_deref(), Some("changes"));
        assert_eq!(resolve_panel_id("Test explorer").as_deref(), Some("tests"));
        assert_eq!(resolve_panel_id("editor-2").as_deref(), Some("editor-2"));
        assert_eq!(resolve_panel_id("Editor 2").as_deref(), Some("editor-2"));
        assert_eq!(resolve_panel_id("Nonexistent"), None);
    }

    #[test]
    fn tones_come_strictly_from_theme_roles() {
        for t in Theme::all() {
            assert_eq!(tone_color(&t, Tone::Cue), t.cue);
            assert_eq!(tone_color(&t, Tone::Note), t.accent);
            assert_eq!(tone_color(&t, Tone::Warning), t.note);
        }
    }

    #[test]
    fn union_rects_combines_multiple_segments() {
        let a = Rect::new(10.0, 20.0, 40.0, 20.0);
        let b = Rect::new(5.0, 40.0, 80.0, 20.0);
        assert_eq!(union_rects(&[a, b]), Some(Rect::new(5.0, 20.0, 80.0, 40.0)));
        assert_eq!(union_rects(&[]), None);
    }

    #[test]
    fn logical_line_count_matches_newline_terminated_files() {
        assert_eq!(logical_line_count(&Rope::from_str("")), 0);
        assert_eq!(logical_line_count(&Rope::from_str("single")), 1);
        assert_eq!(logical_line_count(&Rope::from_str("single\n")), 1);
        assert_eq!(logical_line_count(&Rope::from_str("a\nb\n")), 2);
        assert_eq!(logical_line_count(&Rope::from_str("a\nb\n\n")), 3);
        let mut s = String::new();
        for i in 1..=602 {
            s.push_str(&format!("line {i}\n"));
        }
        assert_eq!(logical_line_count(&Rope::from_str(&s)), 602);
        s.push_str("<!-- test agenta -->\n");
        assert_eq!(logical_line_count(&Rope::from_str(&s)), 603);
    }

    #[test]
    fn edit_range_handles_eof_append_and_rejects_out_of_bounds() {
        let rope_nl = Rope::from_str("first\nsecond\n");
        assert_eq!(logical_line_count(&rope_nl), 2);
        let (r, needs_nl) = edit_range_to_char_range(&rope_nl, &TextRange::lines(3, 3)).unwrap();
        assert_eq!(r, rope_nl.len_chars()..rope_nl.len_chars());
        assert!(!needs_nl, "file already ends with newline");

        let rope_no_nl = Rope::from_str("first\nsecond");
        assert_eq!(logical_line_count(&rope_no_nl), 2);
        let (r, needs_nl) = edit_range_to_char_range(&rope_no_nl, &TextRange::lines(3, 3)).unwrap();
        assert_eq!(r, rope_no_nl.len_chars()..rope_no_nl.len_chars());
        assert!(needs_nl, "file lacks trailing newline so append needs leading separator");

        let empty = Rope::from_str("");
        assert_eq!(edit_range_to_char_range(&empty, &TextRange::lines(1, 1)).unwrap(), (0..0, false));
        assert!(edit_range_to_char_range(&empty, &TextRange::lines(2, 2)).is_err());

        // Out-of-bounds line numbers fail instead of clamping to the wrong line.
        assert!(edit_range_to_char_range(&rope_nl, &TextRange::lines(0, 1)).is_err());
        assert!(edit_range_to_char_range(&rope_nl, &TextRange::lines(4, 4)).is_err());
        assert!(edit_range_to_char_range(&rope_nl, &TextRange::lines(2, 1)).is_err());
    }
}
