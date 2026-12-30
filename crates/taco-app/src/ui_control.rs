//! Agent UI control, settings validation, editor file operations, approval cards, and chat action
//! log (`docs/agent-present.md` §3).
//!
//! Every state-changing UI action arriving over `PresentCommand::UiAction` passes through
//! [`App::on_ui_action`], which enforces `agents.ui_control` (`ask`, `auto`, `never`), per-session
//! consent, and the destructive-action guard (delete, security/group settings, quit/leave group,
//! external processes always ask). Executed actions go through the exact same code paths as the
//! user (command palette, settings layers, `RustacoEditor` with Undo, Explorer trash/rename/create)
//! and append a short visible line to the agent's chat.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use rustaco_core::{Edit, LineEnding};
use serde_json::{Value, json};
use taco_agents::{
    CommandInfo, EditorGroupInfo, FileEditSpec, FocusedInfo, LayoutInfo, PanelState, SettingLayer, TabState, ThemeInfo,
    UiAction, UiActionReply, UiEvent,
};
use taco_render::Color;
use taco_ui::widgets::{ButtonKind, button};
use taco_ui::{Access, Cx, Element, Id, Role, div, text};

use crate::app::{App, BufferKind, Msg, send};
use crate::commands;
use crate::editors::{pane_title, side_from};
use crate::icons::{ExtraIcon, Icon, SIZE_SMALL, extra_icon_sized, icon_sized};
use crate::panels::{LayoutPreset, MOST_EDITORS, Panel, editor_panel_id, layout_tree_summary, panel_docked_side};
use crate::present::{edit_range_to_char_range, logical_line_count, resolve_panel_id};
use crate::settings::{AgentUiControl, Layer, is_sensitive_setting, validate_setting_json};
use crate::workspace_files::clean_relative_name;

/// Maximum short UI action lines kept in chat history across sessions.
const MAX_ACTION_LOG: usize = 120;
/// Maximum recent user UI events retained for `taco_ui_events`.
const MAX_EVENTS: usize = 200;
/// Maximum withdrawn / handled action IDs retained to prevent duplicate or post-timeout execution.
const MAX_ACTION_IDS: usize = 512;
/// Default maximum lines returned by `taco_read_buffer` when `start_line`/`end_line` are omitted.
const DEFAULT_READ_BUFFER_MAX_LINES: usize = 200;
/// Maximum bytes returned by a single `taco_read_buffer` call.
const MAX_READ_BUFFER_BYTES: usize = 256 * 1024;
/// Standard scope note reminding agents that editor file tools act on the editor's workspace.
const EDITOR_WORKSPACE_NOTE: &str = "Applies to the editor's open workspace, not the agent's git worktree.";

/// Messages emitted by compact UI-control approval cards in the agent chat.
#[derive(Clone, Debug)]
pub enum UiControlMsg {
    AllowOnce { node: String, agent: String, id: String },
    AllowSession { node: String, agent: String, id: String },
    Reject { node: String, agent: String, id: String },
}

/// One UI control action waiting for the person's approval in the agent chat.
#[derive(Clone, Debug)]
pub struct PendingUiAction {
    pub id: String,
    pub node: String,
    pub agent: String,
    pub action: UiAction,
    /// Human-readable description shown after `"Agent wants to: "`.
    pub label: String,
    /// True for destructive / security / group / process-launching actions (never session-allowed).
    pub destructive: bool,
}

/// One short action line rendered inline in the agent chat recording what the agent did (or tried).
#[derive(Clone, Debug)]
pub struct UiActionLogEntry {
    pub node: String,
    pub agent: String,
    pub summary: String,
    pub ok: bool,
    /// Unix timestamp in seconds when the UI action completed/failed (used for chronological placement).
    pub at: u64,
    /// Number of activity entries already observed for `(node, agent)` when this UI action occurred,
    /// used to break ties when an activity entry and a UI action share the same second.
    pub after_activity: usize,
    /// Monotonic sequence number preserving exact ordering among UI actions.
    pub seq: u64,
}

/// Per-application state for agent UI control (`agents.ui_control`).
#[derive(Default)]
pub(crate) struct UiControlState {
    /// Sessions where the user clicked "Allow for this session" for non-destructive actions.
    pub session_allowed: BTreeSet<(String, String)>,
    /// Actions waiting for the user's decision in the chat.
    pub pending: Vec<PendingUiAction>,
    /// Actions withdrawn by the node (timeout, client disconnect, turn cancel, session stop) so
    /// they disappear from chat and can never execute later.
    pub withdrawn: BTreeSet<(String, String, String)>,
    /// Action IDs already executed or rejected so no action can ever execute twice.
    pub handled: BTreeSet<(String, String, String)>,
    /// Replies queued to be delivered back to the node on the next `PresentSync`.
    pub outbox_replies: BTreeMap<(String, String), Vec<UiActionReply>>,
    /// Short visible action lines shown inline in each agent's chat.
    pub action_log: Vec<UiActionLogEntry>,
    pub next_log_seq: u64,
    /// Recent user UI events (`taco_ui_events`).
    pub events: VecDeque<UiEvent>,
    pub next_event_seq: u64,
}

fn wire_layer_to_layer(layer: SettingLayer) -> Layer {
    match layer {
        SettingLayer::Machine => Layer::Machine,
        SettingLayer::Group => Layer::Group,
        SettingLayer::Project => Layer::Project,
    }
}

/// Parses a `side` string (`left`, `right`, `top`, `bottom`).
fn parse_side(raw: &str) -> Result<taco_ui::dock::DockSide, String> {
    side_from(&raw.trim().to_ascii_lowercase())
        .ok_or_else(|| format!("unknown side `{raw}`; valid sides are left, right, top, bottom"))
}

impl App {
    /// Records a user action for `taco_ui_events`.
    pub(crate) fn record_ui_event(&mut self, kind: &str, summary: impl Into<String>, detail: Option<String>) {
        self.ui_control.next_event_seq += 1;
        let seq = self.ui_control.next_event_seq;
        self.ui_control.events.push_back(UiEvent { seq, kind: kind.to_owned(), summary: summary.into(), detail });
        while self.ui_control.events.len() > MAX_EVENTS {
            self.ui_control.events.pop_front();
        }
    }

    /// Number of pending UI-control approvals across all agents.
    pub(crate) fn pending_ui_actions_count(&self) -> usize {
        self.ui_control.pending.len()
    }

    /// Pending UI-control approvals for a specific `(node, agent)`.
    pub fn pending_ui_actions_for(&self, node: &str, agent: &str) -> Vec<&PendingUiAction> {
        self.ui_control.pending.iter().filter(|p| p.node == node && p.agent == agent).collect()
    }

    /// Whether `(node, agent)` currently has `"Allow for this session"` active.
    pub fn is_ui_control_session_allowed(&self, node: &str, agent: &str) -> bool {
        self.ui_control.session_allowed.contains(&(node.to_owned(), agent.to_owned()))
    }

    /// Short UI action log entries for `(node, agent)`.
    pub fn ui_action_log_for(&self, node: &str, agent: &str) -> Vec<&UiActionLogEntry> {
        self.ui_control.action_log.iter().filter(|e| e.node == node && e.agent == agent).collect()
    }

    /// Handles `agents.ui_control_*` commands from the Settings menu or command palette.
    pub(crate) fn ui_control_settings_command(&mut self, cx: &mut Cx, id: &str) -> bool {
        let mode = match id {
            "agents.ui_control_ask" => AgentUiControl::Ask,
            "agents.ui_control_auto" => AgentUiControl::Auto,
            "agents.ui_control_never" => AgentUiControl::Never,
            _ => return false,
        };
        self.set_setting(cx, Layer::Machine, "agents.ui_control", toml::Value::String(mode.as_str().into()));
        if mode == AgentUiControl::Never {
            // Immediately reject any pending UI actions when switching to Never.
            let pending = std::mem::take(&mut self.ui_control.pending);
            for item in pending {
                self.push_ui_reply(
                    &item.node,
                    &item.agent,
                    UiActionReply {
                        id: item.id,
                        ok: false,
                        summary: "UI control was switched to \"never\"".into(),
                        data_json: None,
                    },
                );
            }
            self.ui_control.session_allowed.clear();
        }
        self.say(match mode {
            AgentUiControl::Ask => "Agent UI control will ask before acting",
            AgentUiControl::Auto => "Agent UI control will allow non-destructive actions automatically",
            AgentUiControl::Never => "Agent UI control is disabled (never allow)",
        });
        self.record_ui_event("setting", format!("Set agents.ui_control to {}", mode.as_str()), None);
        true
    }

    /// Withdraws a pending UI action whose tool call ended (timed out, client closed, turn
    /// cancelled, or session stopped) so its approval card disappears and can never run later.
    pub(crate) fn withdraw_ui_action(&mut self, cx: &mut Cx, node: &str, agent: &str, id: &str) {
        let key = (node.to_owned(), agent.to_owned(), id.to_owned());
        self.record_withdrawn_id(key);
        let before = self.ui_control.pending.len();
        self.ui_control.pending.retain(|p| !(p.node == node && p.agent == agent && p.id == id));
        if self.ui_control.pending.len() != before {
            cx.notify();
        }
    }

    /// Withdraws all pending UI actions for `(node, agent)` (e.g. when the session stops or disconnects).
    pub(crate) fn withdraw_all_ui_actions_for(&mut self, cx: &mut Cx, node: &str, agent: &str) {
        let mut removed = Vec::new();
        self.ui_control.pending.retain(|p| {
            if p.node == node && p.agent == agent {
                removed.push((p.node.clone(), p.agent.clone(), p.id.clone()));
                false
            } else {
                true
            }
        });
        for key in removed {
            self.record_withdrawn_id(key);
        }
        cx.notify();
    }

    fn record_withdrawn_id(&mut self, key: (String, String, String)) {
        if self.ui_control.withdrawn.len() >= MAX_ACTION_IDS
            && let Some(first) = self.ui_control.withdrawn.iter().next().cloned()
        {
            self.ui_control.withdrawn.remove(&first);
        }
        self.ui_control.withdrawn.insert(key);
    }

    fn record_handled_id(&mut self, key: (String, String, String)) -> bool {
        if self.ui_control.withdrawn.contains(&key) || self.ui_control.handled.contains(&key) {
            return false;
        }
        if self.ui_control.handled.len() >= MAX_ACTION_IDS
            && let Some(first) = self.ui_control.handled.iter().next().cloned()
        {
            self.ui_control.handled.remove(&first);
        }
        self.ui_control.handled.insert(key);
        true
    }

    /// Handles an incoming `PresentCommand::UiAction` from a followed agent.
    pub(crate) fn on_ui_action(&mut self, cx: &mut Cx, node: &str, agent: &str, id: String, action: UiAction) {
        let key = (node.to_owned(), agent.to_owned(), id.clone());
        if self.ui_control.withdrawn.contains(&key)
            || self.ui_control.handled.contains(&key)
            || self.ui_control.pending.iter().any(|p| p.node == node && p.agent == agent && p.id == id)
        {
            return;
        }

        // Read-only queries (e.g. `taco_read_buffer`, DisplayOnly) run immediately without
        // prompting, without `agents.ui_control = never` refusal, and without chat action logs.
        if action.is_read_only() {
            if let Err(err) = self.prevalidate_ui_action(&action) {
                self.push_ui_reply(node, agent, UiActionReply { id, ok: false, summary: err, data_json: None });
                self.request_agents_poll_now();
                return;
            }
            self.execute_ui_action(cx, node, agent, id, action);
            return;
        }

        let mode = self.settings.agents_ui_control;
        let (label, destructive) = self.describe_ui_action(&action);

        if mode == AgentUiControl::Never {
            self.record_handled_id(key);
            let err = format!(
                "UI control by agents is disabled on this device (agents.ui_control = \"never\"); refused: {label}"
            );
            self.log_ui_action(node, agent, format!("Blocked ({label}): agents.ui_control is never"), false);
            self.push_ui_reply(node, agent, UiActionReply { id, ok: false, summary: err, data_json: None });
            self.request_agents_poll_now();
            return;
        }

        // Validate schema/paths before prompting the user so invalid calls fail fast with an error.
        if let Err(err) = self.prevalidate_ui_action(&action) {
            self.record_handled_id(key);
            self.push_ui_reply(node, agent, UiActionReply { id, ok: false, summary: err, data_json: None });
            self.request_agents_poll_now();
            return;
        }

        let session_ok = self.is_ui_control_session_allowed(node, agent);
        if !destructive && (mode == AgentUiControl::Auto || session_ok) {
            self.execute_ui_action(cx, node, agent, id, action);
            return;
        }

        // Queue a compact approval card in the agent's chat.
        self.ui_control.pending.push(PendingUiAction {
            id,
            node: node.to_owned(),
            agent: agent.to_owned(),
            action,
            label: label.clone(),
            destructive,
        });
        self.say(format!("Agent request: {agent} wants to: {label}"));
        cx.notify();
    }

    /// Handles Allow once / Allow for this session / Reject clicks on UI-control approval cards.
    pub(crate) fn handle_ui_control(&mut self, cx: &mut Cx, msg: UiControlMsg) {
        match msg {
            UiControlMsg::AllowOnce { node, agent, id } => {
                if let Some(pos) =
                    self.ui_control.pending.iter().position(|p| p.node == node && p.agent == agent && p.id == id)
                {
                    let item = self.ui_control.pending.remove(pos);
                    self.execute_ui_action(cx, &item.node, &item.agent, item.id, item.action);
                }
            }
            UiControlMsg::AllowSession { node, agent, id } => {
                if let Some(pos) =
                    self.ui_control.pending.iter().position(|p| p.node == node && p.agent == agent && p.id == id)
                {
                    let item = self.ui_control.pending.remove(pos);
                    if !item.destructive {
                        self.ui_control.session_allowed.insert((node.clone(), agent.clone()));
                    }
                    self.execute_ui_action(cx, &item.node, &item.agent, item.id, item.action);
                    // Auto-run any other queued non-destructive actions for the same session.
                    let mut rest_keep = Vec::new();
                    let mut auto_run = Vec::new();
                    for other in std::mem::take(&mut self.ui_control.pending) {
                        if other.node == node && other.agent == agent && !other.destructive {
                            auto_run.push(other);
                        } else {
                            rest_keep.push(other);
                        }
                    }
                    self.ui_control.pending = rest_keep;
                    for other in auto_run {
                        self.execute_ui_action(cx, &other.node, &other.agent, other.id, other.action);
                    }
                }
            }
            UiControlMsg::Reject { node, agent, id } => {
                if let Some(pos) =
                    self.ui_control.pending.iter().position(|p| p.node == node && p.agent == agent && p.id == id)
                {
                    let item = self.ui_control.pending.remove(pos);
                    if !self.record_handled_id((item.node.clone(), item.agent.clone(), item.id.clone())) {
                        cx.notify();
                        return;
                    }
                    self.log_ui_action(&item.node, &item.agent, format!("Rejected: {}", item.label), false);
                    self.push_ui_reply(
                        &item.node,
                        &item.agent,
                        UiActionReply {
                            id: item.id,
                            ok: false,
                            summary: format!("Rejected by user: {}", item.label),
                            data_json: None,
                        },
                    );
                    self.say(format!("Rejected agent action: {}", item.label));
                    self.request_agents_poll_now();
                }
            }
        }
        cx.notify();
    }

    /// Completes an agent-requested delete after `files_service` finishes trashing/removing on disk.
    pub(crate) fn finish_agent_delete(
        &mut self,
        node: String,
        agent: String,
        action_id: String,
        path: &str,
        used_trash: bool,
        result: Result<(), String>,
    ) {
        match result {
            Ok(()) => {
                let verb = if used_trash { "Moved to trash" } else { "Deleted" };
                let abs = self.editor_workspace_abs(path);
                let chat_line = format!("{verb} {path}");
                let summary = format!("{verb} {abs} in the editor's open workspace (not the agent's git worktree)");
                self.log_ui_action(&node, &agent, chat_line, true);
                let data = json!({
                    "path": path,
                    "absolute_path": abs,
                    "target": "editor_workspace",
                    "scope_note": EDITOR_WORKSPACE_NOTE,
                    "trashed": used_trash,
                })
                .to_string();
                self.push_ui_reply(
                    &node,
                    &agent,
                    UiActionReply { id: action_id, ok: true, summary, data_json: Some(data) },
                );
            }
            Err(e) => {
                let summary = format!("Cannot delete {path}: {e}");
                self.log_ui_action(&node, &agent, summary.clone(), false);
                self.push_ui_reply(&node, &agent, UiActionReply { id: action_id, ok: false, summary, data_json: None });
            }
        }
        self.request_agents_poll_now();
    }

    /// Clones queued action replies for `(node, agent)` to attach to `PresentSync`.
    /// Replies stay queued until [`Self::ack_ui_action_replies`] confirms delivery so a transient
    /// network timeout or superseded poll can never drop a reply.
    pub(crate) fn peek_ui_action_replies(&self, node: &str, agent: &str) -> Vec<UiActionReply> {
        self.ui_control.outbox_replies.get(&(node.to_owned(), agent.to_owned())).cloned().unwrap_or_default()
    }

    /// Removes action replies whose `PresentSync` delivery to `(node, agent)` succeeded.
    pub(crate) fn ack_ui_action_replies(&mut self, node: &str, agent: &str, delivered_ids: &[String]) {
        if delivered_ids.is_empty() {
            return;
        }
        let key = (node.to_owned(), agent.to_owned());
        if let Some(queue) = self.ui_control.outbox_replies.get_mut(&key) {
            queue.retain(|r| !delivered_ids.iter().any(|id| id == &r.id));
            if queue.is_empty() {
                self.ui_control.outbox_replies.remove(&key);
            }
        }
    }

    /// Whether there are unsent UI action replies waiting to be sent to a node immediately.
    pub(crate) fn has_pending_ui_replies(&self) -> bool {
        self.ui_control.outbox_replies.values().any(|v| !v.is_empty())
    }

    fn push_ui_reply(&mut self, node: &str, agent: &str, reply: UiActionReply) {
        self.ui_control.outbox_replies.entry((node.to_owned(), agent.to_owned())).or_default().push(reply);
    }

    pub(crate) fn log_ui_action(&mut self, node: &str, agent: &str, summary: String, ok: bool) {
        let at = self.agents_now_unix();
        let after_activity = self.agents_activity_count(node, agent);
        self.log_ui_action_at(node, agent, summary, ok, at, after_activity);
    }

    pub fn log_ui_action_at(
        &mut self,
        node: &str,
        agent: &str,
        summary: String,
        ok: bool,
        at: u64,
        after_activity: usize,
    ) {
        self.ui_control.next_log_seq += 1;
        let seq = self.ui_control.next_log_seq;
        self.ui_control.action_log.push(UiActionLogEntry {
            node: node.to_owned(),
            agent: agent.to_owned(),
            summary,
            ok,
            at,
            after_activity,
            seq,
        });
        while self.ui_control.action_log.len() > MAX_ACTION_LOG {
            self.ui_control.action_log.remove(0);
        }
    }

    /// Human-readable description (shown after `"Agent wants to: "`) and destructiveness flag.
    pub(crate) fn describe_ui_action(&self, action: &UiAction) -> (String, bool) {
        match action {
            UiAction::RunCommand { id, args_json } => {
                let args: Option<Value> = args_json.as_deref().and_then(|s| serde_json::from_str(s).ok());
                let destructive = commands::is_destructive_command(id);
                let label = match id.as_str() {
                    "panel.hide" => {
                        let p = args.as_ref().and_then(|a| a.get("panel")).and_then(Value::as_str).unwrap_or("panel");
                        format!("close panel {}", panel_display_name(p))
                    }
                    "panel.show" => {
                        let p = args.as_ref().and_then(|a| a.get("panel")).and_then(Value::as_str).unwrap_or("panel");
                        format!("open panel {}", panel_display_name(p))
                    }
                    "panel.toggle" => {
                        let p = args.as_ref().and_then(|a| a.get("panel")).and_then(Value::as_str).unwrap_or("panel");
                        format!("toggle panel {}", panel_display_name(p))
                    }
                    "panel.move" => {
                        let p = args.as_ref().and_then(|a| a.get("panel")).and_then(Value::as_str).unwrap_or("panel");
                        let s = args.as_ref().and_then(|a| a.get("side")).and_then(Value::as_str).unwrap_or("side");
                        format!("move panel {} to {s}", panel_display_name(p))
                    }
                    "panel.maximize" => {
                        let p = args.as_ref().and_then(|a| a.get("panel")).and_then(Value::as_str).unwrap_or("panel");
                        format!("maximize/restore panel {}", panel_display_name(p))
                    }
                    "theme.set" => {
                        let t = args.as_ref().and_then(|a| a.get("theme")).and_then(Value::as_str).unwrap_or("theme");
                        format!("switch theme to {t}")
                    }
                    "view.layout_preset" => {
                        let p =
                            args.as_ref().and_then(|a| a.get("preset")).and_then(Value::as_str).unwrap_or("default");
                        format!("apply layout preset {p}")
                    }
                    _ => {
                        if let Some(rest) = id.strip_prefix("view.hide_") {
                            format!("close panel {}", panel_display_name(&rest.replace('_', "-")))
                        } else if let Some(rest) = id.strip_prefix("view.show_") {
                            format!("open panel {}", panel_display_name(&rest.replace('_', "-")))
                        } else if let Some(cmd) = commands::find(id) {
                            cmd.title.to_owned()
                        } else {
                            format!("run command {id}")
                        }
                    }
                };
                (label, destructive)
            }
            UiAction::SetSetting { key, value_json, layer } => {
                let destructive = is_sensitive_setting(key) || *layer == SettingLayer::Group;
                let where_s = if *layer == SettingLayer::Machine {
                    String::new()
                } else {
                    format!(" ({} settings)", layer.as_str())
                };
                (format!("set {key} = {value_json}{where_s}"), destructive)
            }
            UiAction::EditFile { path, edits } => {
                let n = edits.len();
                (format!("edit {path} ({n} {})", if n == 1 { "edit" } else { "edits" }), false)
            }
            UiAction::SaveFile { path } => match path {
                Some(p) => (format!("save {p}"), false),
                None => ("save active file".into(), false),
            },
            UiAction::CreateFile { path, .. } => (format!("create file {path}"), false),
            UiAction::RenamePath { from, to } => (format!("rename {from} to {to}"), false),
            UiAction::DeletePath { path } => {
                let how = if self.files.can_trash { "move to trash" } else { "delete permanently" };
                (format!("delete {path} ({how})"), true)
            }
            UiAction::ReadBuffer { path, .. } => (format!("read buffer {path}"), false),
        }
    }

    fn prevalidate_ui_action(&self, action: &UiAction) -> Result<(), String> {
        match action {
            UiAction::RunCommand { id, args_json } => {
                if commands::find(id).is_none() {
                    return Err(format!("unknown command `{id}`; call taco_list_commands to see valid ids"));
                }
                if let Some(raw) = args_json
                    && serde_json::from_str::<Value>(raw).ok().is_none_or(|v| !v.is_object())
                {
                    return Err("`args` must be a JSON object".into());
                }
                Ok(())
            }
            UiAction::SetSetting { key, value_json, .. } => {
                let val: Value = serde_json::from_str(value_json).map_err(|e| format!("invalid JSON value: {e}"))?;
                let user_ids: Vec<String> = self.user_themes.loaded.themes.iter().map(|t| t.id.to_owned()).collect();
                validate_setting_json(key, &val, &user_ids).map(|_| ())
            }
            UiAction::EditFile { path, edits } => {
                clean_workspace_rel(path)?;
                if edits.is_empty() {
                    return Err("`edits` must not be empty".into());
                }
                for spec in edits {
                    if let Some(old) = &spec.old_text
                        && old.is_empty()
                    {
                        return Err("`old_text` must not be empty; use `range` to insert text".into());
                    }
                    if spec.range.is_none() && spec.old_text.is_none() {
                        return Err("each edit must specify either `range` or `old_text`".into());
                    }
                    if spec.range.is_some() && spec.old_text.is_some() {
                        return Err("each edit must specify only one of `range` or `old_text`, not both".into());
                    }
                }
                Ok(())
            }
            UiAction::CreateFile { path, .. } | UiAction::DeletePath { path } | UiAction::ReadBuffer { path, .. } => {
                clean_workspace_rel(path)?;
                Ok(())
            }
            UiAction::SaveFile { path } => {
                if let Some(p) = path {
                    clean_workspace_rel(p)?;
                }
                Ok(())
            }
            UiAction::RenamePath { from, to } => {
                clean_workspace_rel(from)?;
                clean_workspace_rel(to)?;
                Ok(())
            }
        }
    }

    fn execute_ui_action(&mut self, cx: &mut Cx, node: &str, agent: &str, id: String, action: UiAction) {
        if !self.record_handled_id((node.to_owned(), agent.to_owned(), id.clone())) {
            return;
        }
        let (label, _) = self.describe_ui_action(&action);
        match action {
            UiAction::RunCommand { id: cmd_id, args_json } => {
                let args: Value =
                    args_json.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_else(|| json!({}));
                match self.agent_run_command(cx, &cmd_id, &args) {
                    Ok(summary) => {
                        self.log_ui_action(node, agent, summary.clone(), true);
                        let data = json!({
                            "command": cmd_id,
                            "summary": summary,
                            "ui": self.ui_snapshot(cx).to_state_json(),
                        })
                        .to_string();
                        self.push_ui_reply(node, agent, UiActionReply { id, ok: true, summary, data_json: Some(data) });
                    }
                    Err(err) => {
                        self.log_ui_action(node, agent, format!("Failed ({label}): {err}"), false);
                        self.push_ui_reply(node, agent, UiActionReply { id, ok: false, summary: err, data_json: None });
                    }
                }
            }
            UiAction::SetSetting { key, value_json, layer } => {
                let val: Value = match serde_json::from_str(&value_json) {
                    Ok(v) => v,
                    Err(e) => {
                        self.push_ui_reply(
                            node,
                            agent,
                            UiActionReply { id, ok: false, summary: format!("invalid JSON: {e}"), data_json: None },
                        );
                        self.request_agents_poll_now();
                        return;
                    }
                };
                let user_ids: Vec<String> = self.user_themes.loaded.themes.iter().map(|t| t.id.to_owned()).collect();
                match validate_setting_json(&key, &val, &user_ids) {
                    Ok(toml_val) => {
                        let app_layer = wire_layer_to_layer(layer);
                        self.set_setting(cx, app_layer, &key, toml_val);
                        let effective = self.settings.value_json(&key).unwrap_or(Value::Null);
                        let summary = format!("Set {key} = {effective} ({})", app_layer.name());
                        self.log_ui_action(node, agent, summary.clone(), true);
                        let data = json!({
                            "key": key,
                            "value": effective,
                            "layer": app_layer.name(),
                        })
                        .to_string();
                        self.push_ui_reply(node, agent, UiActionReply { id, ok: true, summary, data_json: Some(data) });
                    }
                    Err(err) => {
                        self.log_ui_action(node, agent, format!("Failed ({label}): {err}"), false);
                        self.push_ui_reply(node, agent, UiActionReply { id, ok: false, summary: err, data_json: None });
                    }
                }
            }
            UiAction::EditFile { path, edits } => match self.agent_edit_file(cx, agent, &path, &edits) {
                Ok((count, line_count, dirty, abs_path)) => {
                    let chat_line = format!(
                        "Edited {path} ({count} {}, unsaved, undoable)",
                        if count == 1 { "edit" } else { "edits" }
                    );
                    let summary = format!(
                        "Edited {abs_path} in-memory in the editor's open workspace (not saved to disk yet; not the agent's git worktree; {count} {}, {line_count} lines, undoable)",
                        if count == 1 { "edit" } else { "edits" }
                    );
                    self.log_ui_action(node, agent, chat_line, true);
                    let data = json!({
                        "path": path,
                        "absolute_path": abs_path,
                        "target": "editor_workspace",
                        "scope_note": "Edited in-memory buffer in the editor's open workspace (not saved to disk yet and exempt from auto-save; not the agent's git worktree). Use taco_read_buffer to verify or taco_save_file to write to disk.",
                        "edits_applied": count,
                        "dirty": dirty,
                        "saved_to_disk": false,
                        "changed_by_agent": if dirty { Some(agent) } else { None },
                        "line_count": line_count,
                    })
                    .to_string();
                    self.push_ui_reply(node, agent, UiActionReply { id, ok: true, summary, data_json: Some(data) });
                }
                Err(err) => {
                    self.log_ui_action(node, agent, format!("Edit failed ({path}): {err}"), false);
                    self.push_ui_reply(node, agent, UiActionReply { id, ok: false, summary: err, data_json: None });
                }
            },
            UiAction::SaveFile { path } => match self.agent_save_file(cx, path.as_deref()) {
                Ok((saved_path, abs_path)) => {
                    let chat_line = format!("Saved {saved_path}");
                    let summary =
                        format!("Saved {abs_path} in the editor's open workspace (not the agent's git worktree)");
                    self.log_ui_action(node, agent, chat_line, true);
                    let data = json!({
                        "path": saved_path,
                        "absolute_path": abs_path,
                        "target": "editor_workspace",
                        "scope_note": EDITOR_WORKSPACE_NOTE,
                        "saved": true,
                        "dirty": false,
                        "changed_by_agent": Value::Null,
                    })
                    .to_string();
                    self.push_ui_reply(node, agent, UiActionReply { id, ok: true, summary, data_json: Some(data) });
                }
                Err(err) => {
                    self.log_ui_action(node, agent, format!("Save failed: {err}"), false);
                    self.push_ui_reply(node, agent, UiActionReply { id, ok: false, summary: err, data_json: None });
                }
            },
            UiAction::CreateFile { path, content } => match self.agent_create_file(cx, &path, &content) {
                Ok((bytes, abs_path)) => {
                    let chat_line = format!("Created {path} ({bytes} bytes)");
                    let summary = format!(
                        "Created {abs_path} ({bytes} bytes) in the editor's open workspace (not the agent's git worktree)"
                    );
                    self.log_ui_action(node, agent, chat_line, true);
                    let data = json!({
                        "path": path,
                        "absolute_path": abs_path,
                        "target": "editor_workspace",
                        "scope_note": EDITOR_WORKSPACE_NOTE,
                        "bytes": bytes,
                    })
                    .to_string();
                    self.push_ui_reply(node, agent, UiActionReply { id, ok: true, summary, data_json: Some(data) });
                }
                Err(err) => {
                    self.log_ui_action(node, agent, format!("Create failed ({path}): {err}"), false);
                    self.push_ui_reply(node, agent, UiActionReply { id, ok: false, summary: err, data_json: None });
                }
            },
            UiAction::RenamePath { from, to } => match self.agent_rename_path(cx, &from, &to) {
                Ok((abs_from, abs_to)) => {
                    let chat_line = format!("Renamed {from} to {to}");
                    let summary = format!(
                        "Renamed {abs_from} to {abs_to} in the editor's open workspace (not the agent's git worktree)"
                    );
                    self.log_ui_action(node, agent, chat_line, true);
                    let data = json!({
                        "from": from,
                        "to": to,
                        "absolute_from": abs_from,
                        "absolute_to": abs_to,
                        "absolute_path": abs_to,
                        "target": "editor_workspace",
                        "scope_note": EDITOR_WORKSPACE_NOTE,
                    })
                    .to_string();
                    self.push_ui_reply(node, agent, UiActionReply { id, ok: true, summary, data_json: Some(data) });
                }
                Err(err) => {
                    self.log_ui_action(node, agent, format!("Rename failed ({from}): {err}"), false);
                    self.push_ui_reply(node, agent, UiActionReply { id, ok: false, summary: err, data_json: None });
                }
            },
            UiAction::DeletePath { path } => {
                // Uses the exact same `files_service` trash/remove path as Explorer Delete!
                match self.queue_agent_delete(cx, &path, node.to_owned(), agent.to_owned(), id.clone()) {
                    Ok(()) => {
                        // Reply will be sent once `files_service` finishes on the next service tick.
                        cx.notify();
                        return;
                    }
                    Err(err) => {
                        self.log_ui_action(node, agent, format!("Delete failed ({path}): {err}"), false);
                        self.push_ui_reply(node, agent, UiActionReply { id, ok: false, summary: err, data_json: None });
                    }
                }
            }
            UiAction::ReadBuffer { path, start_line, end_line } => {
                match self.agent_read_buffer(cx, &path, start_line, end_line) {
                    Ok((summary, data)) => {
                        self.push_ui_reply(
                            node,
                            agent,
                            UiActionReply { id, ok: true, summary, data_json: Some(data.to_string()) },
                        );
                    }
                    Err(err) => {
                        self.push_ui_reply(node, agent, UiActionReply { id, ok: false, summary: err, data_json: None });
                    }
                }
            }
        }
        self.request_agents_poll_now();
    }

    // ---- command execution with arguments ----

    /// Executes a command from `commands::COMMANDS` with optional structured `args` through the
    /// exact same application code path as the palette, menus, and keybindings.
    pub fn run_command_with_args(&mut self, cx: &mut Cx, id: &str, args: &Value) -> Result<String, String> {
        let Some(cmd) = commands::find(id) else {
            return Err(format!("unknown command `{id}`"));
        };
        match id {
            "panel.show" => {
                let raw = need_arg_str(args, "panel")?;
                let pid = resolve_panel_id(raw)
                    .ok_or_else(|| format!("unknown panel `{raw}`; valid panels: {}", valid_panel_ids().join(", ")))?;
                if let Some(p) = Panel::from_id(&pid) {
                    if !self.prepare_panel(cx, p) {
                        self.open_panel(cx, p);
                    }
                    Ok(format!("Opened panel {}", p.title()))
                } else {
                    cx.update(&self.dock, |d, _| d.show(&pid));
                    Ok(format!("Opened panel {}", pane_title(&pid)))
                }
            }
            "panel.hide" => {
                let raw = need_arg_str(args, "panel")?;
                let pid = resolve_panel_id(raw)
                    .ok_or_else(|| format!("unknown panel `{raw}`; valid panels: {}", valid_panel_ids().join(", ")))?;
                if let Some(p) = Panel::from_id(&pid) {
                    self.hide_panel(cx, p);
                    Ok(format!("Closed panel {}", p.title()))
                } else {
                    cx.update(&self.dock, |d, _| d.hide(&pid));
                    Ok(format!("Closed panel {}", pane_title(&pid)))
                }
            }
            "panel.toggle" => {
                let raw = need_arg_str(args, "panel")?;
                let pid = resolve_panel_id(raw)
                    .ok_or_else(|| format!("unknown panel `{raw}`; valid panels: {}", valid_panel_ids().join(", ")))?;
                if let Some(p) = Panel::from_id(&pid) {
                    self.toggle_panel_command(cx, p);
                    let open = self.panel_open(cx, p);
                    Ok(format!("{} panel {}", if open { "Opened" } else { "Closed" }, p.title()))
                } else {
                    let open = cx.update(&self.dock, |d, _| d.toggle(&pid));
                    Ok(format!("{} panel {}", if open { "Opened" } else { "Closed" }, pane_title(&pid)))
                }
            }
            "panel.move" => {
                let raw_panel = need_arg_str(args, "panel")?;
                let pid = resolve_panel_id(raw_panel).ok_or_else(|| format!("unknown panel `{raw_panel}`"))?;
                let side = parse_side(need_arg_str(args, "side")?)?;
                let target = match args.get("target").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    Some(t) => Some(resolve_panel_id(t).ok_or_else(|| format!("unknown target panel `{t}`"))?),
                    None => None,
                };
                self.move_panel_dock(cx, &pid, side, target.as_deref())?;
                Ok(match target {
                    Some(t) => format!("Moved panel {pid} beside {t}"),
                    None => format!("Moved panel {pid} to {}", args["side"].as_str().unwrap_or("")),
                })
            }
            "panel.maximize" => {
                let raw = need_arg_str(args, "panel")?;
                let pid = resolve_panel_id(raw).ok_or_else(|| format!("unknown panel `{raw}`"))?;
                let maxed = self.toggle_maximize_panel(cx, &pid)?;
                Ok(format!("{} panel {pid}", if maxed { "Maximized" } else { "Restored" }))
            }
            "view.layout_preset" => {
                let raw = need_arg_str(args, "preset")?;
                let preset = LayoutPreset::parse(raw).ok_or_else(|| {
                    format!("unknown preset `{raw}`; valid presets: default, focus, coding, agents, review")
                })?;
                self.apply_layout_preset(cx, preset);
                Ok(format!("Applied layout preset {}", preset.label()))
            }
            "theme.set" => {
                let raw = need_arg_str(args, "theme")?;
                let user_ids: Vec<String> = self.user_themes.loaded.themes.iter().map(|t| t.id.to_owned()).collect();
                let toml_val = validate_setting_json("theme", &Value::String(raw.to_owned()), &user_ids)?;
                let chosen = toml_val.as_str().unwrap_or(raw).to_owned();
                self.set_setting(cx, Layer::Machine, "theme", toml_val);
                Ok(format!("Switched theme to {chosen}"))
            }
            "tab.activate" => {
                let path = need_arg_str(args, "path")?;
                let target_pane = args.get("pane").and_then(Value::as_str);
                if let Some(p) = target_pane {
                    self.activate_pane(cx, p);
                }
                if self.live().is_some_and(|l| l.buffer(path).is_some() || l.media(path).is_some()) {
                    self.activate_tab(cx, path);
                } else {
                    self.open_file(cx, path);
                }
                Ok(format!("Activated tab {path}"))
            }
            "view.pin_tab" => {
                let pane_id = args
                    .get("pane")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.active_pane_id().map(str::to_owned))
                    .ok_or_else(|| "no active editor pane".to_owned())?;
                let tab_id = args
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.active_displayed_tab(cx, &pane_id))
                    .ok_or_else(|| "no active tab to pin".to_owned())?;
                if !self.live().and_then(|l| l.pane(&pane_id)).is_some_and(|p| p.has(&tab_id)) {
                    return Err(format!("tab `{tab_id}` is not open in `{pane_id}`"));
                }
                self.pin_tab(cx, &pane_id, &tab_id);
                Ok(format!("Pinned tab {tab_id}"))
            }
            "view.unpin_tab" => {
                let pane_id = args
                    .get("pane")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.active_pane_id().map(str::to_owned))
                    .ok_or_else(|| "no active editor pane".to_owned())?;
                let tab_id = args
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.active_displayed_tab(cx, &pane_id))
                    .ok_or_else(|| "no active tab to unpin".to_owned())?;
                if !self.live().and_then(|l| l.pane(&pane_id)).is_some_and(|p| p.has(&tab_id)) {
                    return Err(format!("tab `{tab_id}` is not open in `{pane_id}`"));
                }
                self.unpin_tab(cx, &pane_id, &tab_id);
                Ok(format!("Unpinned tab {tab_id}"))
            }
            "view.close_others" => {
                let pane_id = args
                    .get("pane")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.active_pane_id().map(str::to_owned))
                    .ok_or_else(|| "no active editor pane".to_owned())?;
                let keep = args
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.active_displayed_tab(cx, &pane_id))
                    .ok_or_else(|| "no active tab".to_owned())?;
                self.close_other_tabs(cx, &pane_id, &keep);
                Ok(format!("Closed other tabs in {pane_id}"))
            }
            "view.close_right" => {
                let pane_id = args
                    .get("pane")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.active_pane_id().map(str::to_owned))
                    .ok_or_else(|| "no active editor pane".to_owned())?;
                let from = args
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.active_displayed_tab(cx, &pane_id))
                    .ok_or_else(|| "no active tab".to_owned())?;
                self.close_tabs_to_right(cx, &pane_id, &from);
                Ok(format!("Closed tabs to the right of {from}"))
            }
            "view.close_saved" => {
                let pane_id = args
                    .get("pane")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.active_pane_id().map(str::to_owned))
                    .ok_or_else(|| "no active editor pane".to_owned())?;
                self.close_saved_tabs(cx, &pane_id);
                Ok(format!("Closed saved tabs in {pane_id}"))
            }
            "view.close_all" => {
                let pane_id = args
                    .get("pane")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.active_pane_id().map(str::to_owned))
                    .ok_or_else(|| "no active editor pane".to_owned())?;
                self.close_all_tabs(cx, &pane_id);
                Ok(format!("Closed all unpinned tabs in {pane_id}"))
            }
            "file.close" if args.get("path").and_then(Value::as_str).is_some() => {
                let path = args["path"].as_str().unwrap();
                let pane = args
                    .get("pane")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.active_pane_id().map(str::to_owned))
                    .ok_or_else(|| "no active editor pane".to_owned())?;
                self.close_tab(cx, &pane, path);
                Ok(format!("Closed tab {path}"))
            }
            _ => {
                self.run_command(cx, id);
                Ok(format!("Ran {}", cmd.title))
            }
        }
    }

    /// Handles the Phase 3 commands added to `commands::COMMANDS` when invoked with no extra args
    /// (from the palette, menu, or keymap).
    pub(crate) fn extra_ui_command(&mut self, cx: &mut Cx, id: &str) -> bool {
        if let Some(rest) = id.strip_prefix("view.show_")
            && let Some(p) = Panel::from_id(rest).or_else(|| Panel::from_id(&rest.replace('_', "-")))
        {
            if !self.prepare_panel(cx, p) {
                self.open_panel(cx, p);
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix("view.hide_")
            && let Some(p) = Panel::from_id(rest).or_else(|| Panel::from_id(&rest.replace('_', "-")))
        {
            self.hide_panel(cx, p);
            return true;
        }
        match id {
            "view.layout_default" => self.apply_layout_preset(cx, LayoutPreset::Default),
            "view.layout_focus" => self.apply_layout_preset(cx, LayoutPreset::Focus),
            "view.layout_coding" => self.apply_layout_preset(cx, LayoutPreset::Coding),
            "view.layout_agents" => self.apply_layout_preset(cx, LayoutPreset::Agents),
            "view.layout_review" => self.apply_layout_preset(cx, LayoutPreset::Review),
            "explorer.collapse_all" => self.handle(cx, Msg::ExplorerCollapseAll),
            "explorer.refresh" => self.handle(cx, Msg::ExplorerRefresh),
            "editor.undo" => {
                if let Some(buf_id) = self.active_buffer_id(cx)
                    && let Some(editor) = self.live().and_then(|l| l.buffer(&buf_id)).map(|b| b.editor)
                {
                    cx.update(&editor, |e, _| {
                        e.doc.undo();
                    });
                    self.sync_clean_buffers(cx);
                }
            }
            "editor.redo" => {
                if let Some(buf_id) = self.active_buffer_id(cx)
                    && let Some(editor) = self.live().and_then(|l| l.buffer(&buf_id)).map(|b| b.editor)
                {
                    cx.update(&editor, |e, _| {
                        e.doc.redo();
                    });
                    self.sync_clean_buffers(cx);
                }
            }
            "theme.light" => self.set_setting(cx, Layer::Machine, "theme", toml::Value::String("light".into())),
            "theme.dark" => self.set_setting(cx, Layer::Machine, "theme", toml::Value::String("dark".into())),
            "theme.ember" => self.set_setting(cx, Layer::Machine, "theme", toml::Value::String("ember".into())),
            "theme.tidewater" => self.set_setting(cx, Layer::Machine, "theme", toml::Value::String("tidewater".into())),
            "theme.contrast_night" => {
                self.set_setting(cx, Layer::Machine, "theme", toml::Value::String("contrast-night".into()))
            }
            "theme.dune" => self.set_setting(cx, Layer::Machine, "theme", toml::Value::String("dune".into())),
            "theme.parchment" => self.set_setting(cx, Layer::Machine, "theme", toml::Value::String("parchment".into())),
            "theme.contrast_day" => {
                self.set_setting(cx, Layer::Machine, "theme", toml::Value::String("contrast-day".into()))
            }
            // Parameterized commands invoked from the palette without arguments open the nearest picker.
            "theme.set" => self.open_palette(cx, crate::app::PaletteMode::Themes),
            "view.layout_preset" => self.reset_layout(cx),
            "panel.show" | "panel.hide" | "panel.toggle" | "panel.move" | "panel.maximize" | "tab.activate" => {
                self.say(format!("`{id}` requires arguments when invoked by an agent"));
            }
            _ => return false,
        }
        true
    }

    // ---- editor-native file operations ----

    fn editor_workspace_abs(&self, rel: &str) -> String {
        self.active_slot()
            .and_then(|s| s.local_path(rel))
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| rel.to_owned())
    }

    fn agent_read_buffer(
        &self,
        cx: &Cx,
        raw_path: &str,
        start_line: Option<u32>,
        end_line: Option<u32>,
    ) -> Result<(String, Value), String> {
        let path = clean_workspace_rel(raw_path)?;
        let slot = self.active_slot().ok_or_else(|| "no workspace is open".to_owned())?;
        let abs_path = self.editor_workspace_abs(&path);

        let (full_text, open_in_editor, dirty, changed_by_agent) =
            if let Some(buf) = self.live().and_then(|l| l.buffer(&path)) {
                let text = cx.read(&buf.editor, |e| e.doc.text());
                let dirty = buf.is_dirty(cx);
                let changed_by = if dirty { buf.changed_by_agent.clone() } else { None };
                (text, true, dirty, changed_by)
            } else {
                let bytes = slot
                    .ws
                    .read(Path::new(&path))
                    .map_err(|e| format!("file `{path}` was not found in the editor's workspace: {e}"))?;
                let text = String::from_utf8(bytes).map_err(|_| format!("`{path}` is not UTF-8 text"))?;
                (text, false, false, None)
            };

        let rope = rustaco_core::Rope::from_str(&full_text);
        let total_lines = logical_line_count(&rope);
        let (slice_start_1, slice_end_1, sliced_text, line_capped) = if total_lines == 0 {
            (1usize, 0usize, String::new(), false)
        } else {
            let s1 = start_line.map_or(1, |n| n as usize);
            if s1 == 0 || s1 > total_lines {
                return Err(format!("`start_line` ({s1}) is out of bounds for `{path}` ({total_lines} lines)"));
            }
            let (e1, capped) = match end_line {
                Some(n) => ((n as usize).min(total_lines), false),
                None => {
                    let cap_end = s1.saturating_add(DEFAULT_READ_BUFFER_MAX_LINES - 1);
                    if total_lines > cap_end { (cap_end, true) } else { (total_lines, false) }
                }
            };
            if e1 < s1 {
                return Err(format!("`end_line` ({e1}) must be >= `start_line` ({s1})"));
            }
            let char_start = rope.line_to_char(s1 - 1);
            let char_end = if e1 >= total_lines { rope.len_chars() } else { rope.line_to_char(e1) };
            (s1, e1, rope.slice(char_start..char_end).to_string(), capped)
        };

        let (text, byte_truncated) = if sliced_text.len() > MAX_READ_BUFFER_BYTES {
            let mut cut = MAX_READ_BUFFER_BYTES;
            while cut > 0 && !sliced_text.is_char_boundary(cut) {
                cut -= 1;
            }
            (sliced_text[..cut].to_owned(), true)
        } else {
            (sliced_text, false)
        };
        let truncated = line_capped || byte_truncated;
        let truncation_note = if line_capped {
            let next_start = slice_end_1 + 1;
            let next_end = (slice_end_1 + DEFAULT_READ_BUFFER_MAX_LINES).min(total_lines);
            Some(format!(
                "Showing lines {slice_start_1}..={slice_end_1} of {total_lines} (capped at {DEFAULT_READ_BUFFER_MAX_LINES} lines when end_line is omitted). Call taco_read_buffer with start_line={next_start} and end_line={next_end} to read more."
            ))
        } else if byte_truncated {
            Some(format!(
                "Output truncated at {MAX_READ_BUFFER_BYTES} bytes; pass a narrower start_line/end_line range to read the rest."
            ))
        } else {
            None
        };

        let mut summary = format!(
            "Read {abs_path} lines {slice_start_1}..={slice_end_1} of {total_lines} from the editor's open workspace ({}{})",
            if open_in_editor { "open buffer" } else { "disk" },
            if dirty { ", unsaved" } else { "" }
        );
        if let Some(note) = &truncation_note {
            summary.push_str(". ");
            summary.push_str(note);
        }
        let mut data = json!({
            "path": path,
            "absolute_path": abs_path,
            "target": "editor_workspace",
            "scope_note": "Read from the editor's open workspace (not the agent's git worktree).",
            "open_in_editor": open_in_editor,
            "dirty": dirty,
            "changed_by_agent": changed_by_agent,
            "total_lines": total_lines,
            "start_line": slice_start_1,
            "end_line": slice_end_1,
            "truncated": truncated,
            "text": text,
        });
        if let Some(note) = truncation_note {
            data["note"] = Value::String(note);
        }
        Ok((summary, data))
    }

    fn agent_edit_file(
        &mut self,
        cx: &mut Cx,
        agent: &str,
        raw_path: &str,
        edits: &[FileEditSpec],
    ) -> Result<(usize, usize, bool, String), String> {
        let path = clean_workspace_rel(raw_path)?;
        let slot = self.active_slot().ok_or_else(|| "no workspace is open".to_owned())?;
        // Verify file exists in the workspace (or is already open as a buffer).
        let already_open = self.live().is_some_and(|l| l.buffer(&path).is_some());
        if !already_open && slot.ws.read(Path::new(&path)).is_err() {
            return Err(format!("file `{path}` was not found in the editor's workspace"));
        }
        let abs_path = self.editor_workspace_abs(&path);
        self.close_present_diff(cx);
        self.show_panel(cx, Panel::Editor);
        self.open_file(cx, &path);
        let editor = self
            .live()
            .and_then(|l| l.buffer(&path))
            .map(|b| b.editor)
            .ok_or_else(|| format!("cannot open `{path}` as a text buffer"))?;

        // Build all core edits against the current rope before applying them in one undoable transaction.
        let core_edits: Result<Vec<Edit>, String> = cx.read(&editor, |e| {
            let rope = e.doc.rope();
            let text = e.doc.text();
            let is_crlf = e.doc.model().line_ending() == LineEnding::CrLf;
            let nl = if is_crlf { "\r\n" } else { "\n" };
            let normalize_new = |s: &str| -> String {
                if is_crlf && !s.contains("\r\n") && s.contains('\n') {
                    s.replace('\n', "\r\n")
                } else {
                    s.to_owned()
                }
            };
            let mut resolved: Vec<Edit> = Vec::with_capacity(edits.len());
            for spec in edits {
                if let Some(range) = &spec.range {
                    let (char_range, needs_leading_nl) = edit_range_to_char_range(rope, range)?;
                    let mut repl = normalize_new(&spec.new_text);
                    if needs_leading_nl && !repl.starts_with('\n') && !repl.starts_with("\r\n") {
                        repl.insert_str(0, nl);
                    }
                    resolved.push(Edit::new(char_range.start, char_range.end, repl));
                } else if let Some(old_text) = &spec.old_text {
                    if old_text.is_empty() {
                        return Err("`old_text` must not be empty; use `range` to insert text".into());
                    }
                    let needle = if is_crlf && !old_text.contains("\r\n") && !text.contains(old_text.as_str()) {
                        old_text.replace('\n', "\r\n")
                    } else {
                        old_text.clone()
                    };
                    let repl = normalize_new(&spec.new_text);
                    let matches: Vec<usize> = text.match_indices(&needle).map(|(b, _)| b).collect();
                    if matches.is_empty() {
                        return Err(format!("`old_text` was not found in `{path}`"));
                    }
                    if matches.len() > 1 {
                        return Err(format!(
                            "`old_text` matched {} times in `{path}`; include more surrounding context or pass a 1-based `range`",
                            matches.len()
                        ));
                    }
                    let byte_start = matches[0];
                    let byte_end = byte_start + needle.len();
                    let char_start = rope.byte_to_char(byte_start);
                    let char_end = rope.byte_to_char(byte_end);
                    resolved.push(Edit::new(char_start, char_end, repl));
                } else {
                    return Err("each edit must specify either `range` or `old_text`".into());
                }
            }
            // Sort by start offset and reject overlapping ranges so the batch is atomic.
            resolved.sort_by_key(|ed| (ed.start, ed.end));
            for w in resolved.windows(2) {
                if w[0].end > w[1].start {
                    return Err("edits overlap; provide non-overlapping ranges or old_text matches".into());
                }
            }
            Ok(resolved)
        });
        let core_edits = core_edits?;
        let count = core_edits.len();
        let line_count = cx.update(&editor, |e, _| {
            e.doc.checkpoint();
            e.doc.apply_edits(core_edits);
            e.doc.checkpoint();
            logical_line_count(e.doc.rope())
        });
        self.sync_clean_buffers(cx);
        let dirty = self.live().and_then(|l| l.buffer(&path)).is_some_and(|b| b.is_dirty(cx));
        if dirty {
            if let Some(b) = self.buffer_mut(&path) {
                b.changed_by_agent = Some(agent.to_owned());
            }
            self.autosave.forget(&path);
        }
        self.say(format!(
            "Agent {agent} edited {path} ({count} {}, unsaved)",
            if count == 1 { "edit" } else { "edits" }
        ));
        Ok((count, line_count, dirty, abs_path))
    }

    fn agent_save_file(&mut self, cx: &mut Cx, raw_path: Option<&str>) -> Result<(String, String), String> {
        let target = match raw_path {
            Some(p) => clean_workspace_rel(p)?,
            None => self.active_buffer_id(cx).ok_or_else(|| "no active text buffer to save".to_owned())?,
        };
        self.agent_save_buffer(cx, target)
    }

    fn agent_save_buffer(&mut self, cx: &mut Cx, target: String) -> Result<(String, String), String> {
        let Some(buffer) = self.live().and_then(|l| l.buffer(&target)) else {
            return Err(format!("buffer `{target}` is not open"));
        };
        let mut changed = buffer.conflict;
        // The file watcher may not have spoken yet, and a remote workspace has none.
        if buffer.kind == BufferKind::File {
            let text = cx.read(&buffer.editor, |e| e.doc.text());
            let on_disk = match self.slots[self.active].ws.read(Path::new(&target)) {
                Ok(bytes) => bytes,
                // A project settings file is open before it exists, as an empty text.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(format!("`{target}` could not be saved, the file cannot be read: {e}")),
            };
            changed |= on_disk != text.as_bytes()
                && crate::autosave::text_hash(&String::from_utf8_lossy(&on_disk)) != buffer.disk;
        }
        // Overwriting a change made outside is for the person to decide, with a second Ctrl+S.
        if changed {
            if let Some(b) = self.buffer_mut(&target) {
                b.conflict = true;
            }
            cx.notify();
            return Err(format!(
                "`{target}` was changed on disk or deleted outside the editor; it was not saved, and the user \
                 decides in the editor which text stays"
            ));
        }
        let abs_path = self.editor_workspace_abs(&target);
        self.write_buffer(cx, &target, false)
            .map_err(|e| format!("`{target}` could not be saved, its text is only in the editor: {e}"))?;
        Ok((target, abs_path))
    }

    /// A command run for an agent. The commands that ask the person by refusing once (save over a
    /// changed file, close a tab with unsaved text) take no answer from an agent: its second call
    /// would be the confirmation.
    fn agent_run_command(&mut self, cx: &mut Cx, id: &str, args: &Value) -> Result<String, String> {
        match id {
            "file.save" => self.agent_save_file(cx, None).map(|(path, _)| format!("Saved {path}")),
            "file.save_all" => {
                let dirty: Vec<String> = self.live().map_or_else(Vec::new, |l| {
                    l.buffers.iter().filter(|b| b.is_dirty(cx)).map(|b| b.id.clone()).collect()
                });
                let count = dirty.len();
                let failed: Vec<String> =
                    dirty.into_iter().filter_map(|id| self.agent_save_buffer(cx, id).err()).collect();
                if failed.is_empty() { Ok(format!("Saved {count} files")) } else { Err(failed.join("; ")) }
            }
            "file.close" => {
                self.close_armed = None;
                let done = self.run_command_with_args(cx, id, args);
                if self.close_armed.take().is_some() {
                    return Err("the tab has unsaved changes and stays open; save it first, or let the user close it"
                        .to_owned());
                }
                done
            }
            _ => self.run_command_with_args(cx, id, args),
        }
    }

    fn agent_create_file(&mut self, cx: &mut Cx, raw_path: &str, content: &str) -> Result<(usize, String), String> {
        let path = clean_workspace_rel(raw_path)?;
        let slot = self.active_slot().ok_or_else(|| "no workspace is open".to_owned())?;
        if slot.local_path(&path).is_some_and(|p| p.exists()) || slot.ws.read(Path::new(&path)).is_ok() {
            return Err(format!("`{path}` already exists; use taco_edit_file to modify it"));
        }
        let abs_path = self.editor_workspace_abs(&path);
        if let Some(full) = slot.local_path(&path)
            && let Some(parent) = full.parent()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("cannot create parent folder: {e}"))?;
        }
        slot.ws.write(Path::new(&path), content.as_bytes()).map_err(|e| format!("cannot create `{path}`: {e}"))?;
        self.rescan(cx);
        self.reveal_in_tree(cx, &path);
        self.show_panel(cx, Panel::Editor);
        self.open_file(cx, &path);
        self.say(format!("Created {path}"));
        Ok((content.len(), abs_path))
    }

    fn agent_rename_path(&mut self, cx: &mut Cx, raw_from: &str, raw_to: &str) -> Result<(String, String), String> {
        let from = clean_workspace_rel(raw_from)?;
        let to = clean_workspace_rel(raw_to)?;
        let slot = self.active_slot().ok_or_else(|| "no workspace is open".to_owned())?;
        if slot.is_multi_root() && slot.folders.iter().any(|f| f.key == from) {
            return Err("workspace root folders cannot be renamed".into());
        }
        let (Some(old_disk), Some(new_disk)) = (slot.local_path(&from), slot.local_path(&to)) else {
            return Err("renaming requires a local workspace".into());
        };
        if !old_disk.exists() {
            return Err(format!("`{from}` does not exist in the workspace"));
        }
        if new_disk.exists() {
            return Err(format!("`{to}` already exists"));
        }
        let abs_from = old_disk.display().to_string();
        let abs_to = new_disk.display().to_string();
        let is_dir = old_disk.is_dir();
        if let Some(parent) = new_disk.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("cannot create destination folder: {e}"))?;
        }
        std::fs::rename(&old_disk, &new_disk).map_err(|e| format!("could not rename `{from}` to `{to}`: {e}"))?;
        self.update_tabs_after_rename(cx, &from, &to, is_dir);
        self.rescan(cx);
        self.reveal_in_tree(cx, &to);
        self.say(format!("Renamed {from} to {to}"));
        Ok((abs_from, abs_to))
    }

    // ---- command catalog & structured UI state snapshot ----

    /// Returns every command in Taco's command table with its live `enabled` state, accepted
    /// `args`, and `destructive` classification.
    pub fn command_catalog(&self, cx: &Cx) -> Vec<CommandInfo> {
        let has_workspace = self.live().is_some();
        let active_buf = self.active_buffer_id(cx);
        let has_active_buf = active_buf.is_some();
        let active_pane = self.active_pane_id().unwrap_or("editor");
        let pane_count = self.live().map_or(0, |l| l.panes.len());
        let has_extra_pane = active_pane != "editor";
        let can_undo = active_buf
            .as_deref()
            .and_then(|id| self.live()?.buffer(id))
            .is_some_and(|b| cx.read(&b.editor, |e| e.doc.can_undo()));
        let can_redo = active_buf
            .as_deref()
            .and_then(|id| self.live()?.buffer(id))
            .is_some_and(|b| cx.read(&b.editor, |e| e.doc.can_redo()));

        commands::COMMANDS
            .iter()
            .filter(|c| self.folders.offers(c.id))
            .map(|c| {
                let enabled = match c.id {
                    "file.save" | "file.reload" | "diff.saved" | "editor.fold" | "editor.unfold"
                    | "editor.fold_all" | "editor.unfold_all" | "editor.complete" | "editor.hover"
                    | "editor.definition" | "editor.references" => has_active_buf,
                    "editor.undo" => can_undo,
                    "editor.redo" => can_redo,
                    "file.save_all"
                    | "file.open"
                    | "file.new"
                    | "folder.new"
                    | "search.open"
                    | "explorer.collapse_all"
                    | "explorer.refresh"
                    | "git.changes" => has_workspace,
                    "file.close"
                    | "tab.next"
                    | "tab.previous"
                    | "view.pin_tab"
                    | "view.unpin_tab"
                    | "view.close_others"
                    | "view.close_right"
                    | "view.close_saved"
                    | "view.close_all"
                    | "file.copy_path"
                    | "file.copy_relative_path"
                    | "file.reveal_in_explorer" => {
                        self.live().and_then(|l| l.pane(active_pane)).is_some_and(|p| !p.files.is_empty())
                    }
                    "view.next_editor" | "view.previous_editor" | "view.move_editor" => pane_count >= 2,
                    "view.close_editor" => has_extra_pane,
                    "view.editor_2" => self.live().is_some_and(|l| l.pane("editor-2").is_some()),
                    "view.editor_3" => self.live().is_some_and(|l| l.pane("editor-3").is_some()),
                    _ => true,
                };
                CommandInfo {
                    id: c.id.to_owned(),
                    title: c.title.to_owned(),
                    category: commands::category(c.title).map(str::to_owned),
                    args: commands::command_args(c.id),
                    enabled,
                    destructive: commands::is_destructive_command(c.id),
                }
            })
            .collect()
    }

    /// Populates the Phase 3 structured fields of [`taco_agents::UiSnapshot`].
    pub(crate) fn fill_ui_control_snapshot(&self, cx: &Cx, snap: &mut taco_agents::UiSnapshot) {
        let (layout, maximized) = cx.read(&self.dock, |d| (d.layout.clone(), d.maximized().map(str::to_owned)));
        let mut panels = Vec::new();
        for p in Panel::ALL {
            panels.push(PanelState {
                id: p.id().to_owned(),
                title: p.title().to_owned(),
                visible: self.panel_open(cx, p),
                docked_side: panel_docked_side(&layout, p.id()),
                maximized: maximized.as_deref() == Some(p.id()),
            });
        }
        for n in 2..=MOST_EDITORS {
            let pid = editor_panel_id(n);
            if layout.panel_ids().iter().any(|x| x == &pid) {
                let vis = if self.phone.on { self.phone.panel == pid } else { layout.is_open(&pid) };
                panels.push(PanelState {
                    id: pid.clone(),
                    title: pane_title(&pid),
                    visible: vis,
                    docked_side: panel_docked_side(&layout, &pid),
                    maximized: maximized.as_deref() == Some(pid.as_str()),
                });
            }
        }

        let mut editor_groups = Vec::new();
        if let Some(live) = self.live() {
            let active_pane_id = live.active().id.as_str();
            for pane in &live.panes {
                let active_tab = cx.read(&pane.tabs, |t| (!t.active.is_empty()).then(|| t.active.clone()));
                let active_tab = active_tab.or_else(|| pane.files.first().cloned());
                let tabs = pane
                    .files
                    .iter()
                    .map(|fid| {
                        let (title, kind, dirty, changed_by_agent, line_count) = if let Some(b) = live.buffer(fid) {
                            let lines = cx.read(&b.editor, |e| logical_line_count(e.doc.rope()));
                            let dirty = b.is_dirty(cx);
                            let changed_by = if dirty { b.changed_by_agent.clone() } else { None };
                            let kind = if b.kind == BufferKind::AgentSession { "session_file" } else { "file" };
                            (b.label.clone(), kind.to_owned(), dirty, changed_by, Some(lines as u32))
                        } else if let Some(m) = live.media(fid) {
                            (m.label.clone(), "media".to_owned(), false, None, None)
                        } else {
                            (fid.clone(), "diff".to_owned(), false, None, None)
                        };
                        TabState {
                            path: fid.clone(),
                            title,
                            kind,
                            dirty,
                            pinned: pane.is_pinned(fid),
                            active: active_tab.as_deref() == Some(fid.as_str()),
                            changed_by_agent,
                            line_count,
                        }
                    })
                    .collect();
                editor_groups.push(EditorGroupInfo {
                    id: pane.id.clone(),
                    title: pane_title(&pane.id),
                    active: pane.id == active_pane_id,
                    active_tab,
                    tabs,
                });
            }
        }

        let theme = Some(ThemeInfo {
            id: cx.theme.id.to_owned(),
            name: cx.theme.name.to_owned(),
            dark: cx.theme.dark,
            high_contrast: cx.theme.high_contrast,
        });

        let layout_info = Some(LayoutInfo {
            mode: if self.phone.on { "phone".into() } else { "desktop".into() },
            maximized_panel: maximized,
            visible_tree: layout_tree_summary(&layout),
        });

        let focused = self.focused_info(cx);
        let open_dialogs = self.open_dialog_names();

        snap.panels = panels;
        snap.editor_groups = editor_groups;
        snap.theme = theme;
        snap.layout = layout_info;
        snap.focused = focused;
        snap.open_dialogs = open_dialogs;
        snap.settings = self.settings.snapshot(&self.layers);
        snap.commands = self.command_catalog(cx);
        snap.ui_control = self.settings.agents_ui_control.to_wire();
        snap.recent_events = self.ui_control.events.iter().cloned().collect();
        snap.workspace_root = self.active_slot().and_then(|s| s.root.as_ref()).map(|p| p.display().to_string());
    }

    fn focused_info(&self, cx: &Cx) -> Option<FocusedInfo> {
        let fid = cx.focused_id()?;
        if let Some(live) = self.live() {
            for pane in &live.panes {
                if let Some(buf) = live.pane_buffer(cx, &pane.id)
                    && crate::app::ids::editor_in(&pane.id, &buf) == fid
                {
                    return Some(FocusedInfo {
                        role: "editor".into(),
                        label: buf.clone(),
                        id: Some(format!("editor:{}:{}", pane.id, buf)),
                    });
                }
            }
        }
        if fid == crate::app::ids::tree() {
            return Some(FocusedInfo {
                role: "tree".into(),
                label: "Project files".into(),
                id: Some("explorer-tree".into()),
            });
        }
        if fid == crate::app::ids::terminal() {
            return Some(FocusedInfo {
                role: "terminal".into(),
                label: "Terminal".into(),
                id: Some("terminal".into()),
            });
        }
        if fid == crate::app::ids::palette_input() {
            return Some(FocusedInfo {
                role: "input".into(),
                label: "Command palette".into(),
                id: Some("palette-input".into()),
            });
        }
        if fid == crate::app::ids::search_input() {
            return Some(FocusedInfo {
                role: "input".into(),
                label: "Find in files".into(),
                id: Some("search-input".into()),
            });
        }
        if fid == Id::new("agent-prompt") {
            return Some(FocusedInfo {
                role: "input".into(),
                label: "Agent prompt".into(),
                id: Some("agent-prompt".into()),
            });
        }
        Some(FocusedInfo { role: "element".into(), label: "focused".into(), id: None })
    }

    fn open_dialog_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(mode) = self.palette {
            out.push(format!("palette:{mode:?}").to_ascii_lowercase());
        }
        if let Some((kind, _)) = self.menu {
            out.push(format!("menu:{}", kind.name()));
        }
        if let Some(dlg) = &self.files.dialog {
            let tag = match dlg {
                crate::workspace_files::FileDialog::NewFile { .. } => "new_file",
                crate::workspace_files::FileDialog::NewFolder { .. } => "new_folder",
                crate::workspace_files::FileDialog::Rename { .. } => "rename",
                crate::workspace_files::FileDialog::Delete { .. } => "delete",
            };
            out.push(format!("file_dialog:{tag}"));
        }
        if self.dialog.is_some() {
            out.push("session_or_device_dialog".into());
        }
        if self.updates.dialog.is_some() {
            out.push("update_dialog".into());
        }
        if self.agents_review_open() {
            out.push("agent_review".into());
        }
        if self.present.diff.is_some() {
            out.push("present_diff".into());
        }
        if self.tab_menu.menu.is_some() {
            out.push("menu:tab".into());
        }
        if self.close_confirm_open() {
            out.push("close_tabs_confirm".into());
        }
        if self.agents_delete_dialog_open() {
            out.push("agent_delete_dialog".into());
        }
        if self.agents_publish_dialog_open() {
            out.push("agent_publish_dialog".into());
        }
        out
    }

    // ---- UI rendering: compact approval cards & short action lines in agent chat ----

    /// Compact inline UI-control approval cards for `(node, agent)` rendered inside the chat stream.
    pub(crate) fn ui_control_approval_cards(&self, cx: &Cx, node: &str, agent: &str) -> Vec<Element> {
        let t = &cx.theme;
        let q = self.queue;
        let mut cards = Vec::new();
        for p in self.pending_ui_actions_for(node, agent) {
            let accent = if p.destructive { t.note } else { t.accent };
            let badge_text = if p.destructive { "Destructive action" } else { "UI approval" };
            let badge_fg = if p.destructive { t.paper } else { t.on_accent };
            let badge = div()
                .row()
                .items_center()
                .gap(4.0)
                .h(18.0)
                .px(6.0)
                .no_shrink()
                .bg(accent)
                .child(extra_icon_sized(ExtraIcon::Warning, badge_fg, 11.0))
                .child(text(badge_text, t.small_mono().weight(600), badge_fg));

            let (n1, a1, id1) = (p.node.clone(), p.agent.clone(), p.id.clone());
            let (n2, a2, id2) = (p.node.clone(), p.agent.clone(), p.id.clone());
            let (n3, a3, id3) = (p.node.clone(), p.agent.clone(), p.id.clone());

            let mut btns = div().row().items_center().gap(6.0).wrap_children().child(button(
                cx,
                Id::new("ui-act-allow").with(&p.id),
                "Allow once",
                ButtonKind::Primary,
                move |cx| {
                    send(
                        cx,
                        q,
                        Msg::UiControl(UiControlMsg::AllowOnce {
                            node: n1.clone(),
                            agent: a1.clone(),
                            id: id1.clone(),
                        }),
                    )
                },
            ));
            if !p.destructive {
                btns = btns.child(button(
                    cx,
                    Id::new("ui-act-session").with(&p.id),
                    "Allow for this session",
                    ButtonKind::Secondary,
                    move |cx| {
                        send(
                            cx,
                            q,
                            Msg::UiControl(UiControlMsg::AllowSession {
                                node: n2.clone(),
                                agent: a2.clone(),
                                id: id2.clone(),
                            }),
                        )
                    },
                ));
            }
            btns = btns.child(button(
                cx,
                Id::new("ui-act-reject").with(&p.id),
                "Reject",
                ButtonKind::Secondary,
                move |cx| {
                    send(
                        cx,
                        q,
                        Msg::UiControl(UiControlMsg::Reject { node: n3.clone(), agent: a3.clone(), id: id3.clone() }),
                    )
                },
            ));

            let prompt_line = format!("Agent wants to: {}", p.label);
            let a11y_label = format!("UI approval request: {} wants to: {}", p.agent, p.label);

            let card = div()
                .id(Id::new("ui-approval-card").with(&p.id))
                .row()
                .w_full()
                .no_shrink()
                .bg(t.selection)
                .border(t.line_strong)
                .child(div().w(3.0).bg(accent).no_shrink())
                .child(
                    div()
                        .col()
                        .grow(1.0)
                        .gap(6.0)
                        .p(8.0)
                        .child(div().row().items_center().gap(6.0).child(badge).child(text(
                            &p.agent,
                            t.small_mono(),
                            t.text_muted,
                        )))
                        .child(text(prompt_line, t.ui_text().weight(600), t.text).wrapped())
                        .child(btns),
                )
                .access(Access::new(Role::Group).label(a11y_label));
            cards.push(card);
        }
        cards
    }

    /// Compact action row rendered inline in the chat stream for one `UiActionLogEntry`.
    pub(crate) fn ui_action_log_row(
        &self,
        cx: &Cx,
        idx: usize,
        entry: &UiActionLogEntry,
        stamp: Option<Element>,
    ) -> Element {
        let t = &cx.theme;
        let (glyph, color) = if entry.ok {
            (icon_sized(Icon::Check, t.cue, SIZE_SMALL), t.text)
        } else {
            (extra_icon_sized(ExtraIcon::XCircle, t.note, SIZE_SMALL), t.note)
        };
        let pill = div()
            .row()
            .items_center()
            .h(16.0)
            .px(4.0)
            .no_shrink()
            .bg(if entry.ok { t.control } else { Color::TRANSPARENT })
            .child(text("UI", t.small_mono().weight(600), t.text_muted));
        let mut row = div()
            .id(Id::new("ui-action-line").with(idx))
            .row()
            .items_center()
            .gap(6.0)
            .w_full()
            .h(22.0)
            .px(8.0)
            .bg(t.raised)
            .border(t.line)
            .no_shrink()
            .clip()
            .child(glyph)
            .child(pill)
            .child(text(&entry.summary, t.small_mono(), color).grow(1.0));
        if let Some(s) = stamp {
            row = row.child(s);
        }
        row.access(Access::new(Role::Note).label(format!("UI action by {}: {}", entry.agent, entry.summary)))
    }
}

fn need_arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing required string argument `{key}`"))
}

fn valid_panel_ids() -> Vec<&'static str> {
    Panel::ALL.iter().map(|p| p.id()).collect()
}

fn panel_display_name(raw: &str) -> String {
    if let Some(pid) = resolve_panel_id(raw) {
        if let Some(p) = Panel::from_id(&pid) {
            return p.title().to_owned();
        }
        return pane_title(&pid);
    }
    raw.to_owned()
}

fn clean_workspace_rel(raw: &str) -> Result<String, String> {
    let cleaned = clean_relative_name(raw).map_err(str::to_owned)?;
    if cleaned == ".git" || cleaned.starts_with(".git/") {
        return Err(format!("`{raw}` is inside .git and cannot be modified"));
    }
    Ok(cleaned)
}
