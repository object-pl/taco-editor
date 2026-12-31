//! The protocol version as a replaceable layer (spec 9). The rest of the crate talks to
//! [`Dialect`] and never builds or reads protocol JSON itself, so version 2 (a draft of July
//! 2026: idle signalling and updates outside turns) is a second implementation here and nothing
//! else changes. Version 1 is the only one so far; the trait has the second implementation the
//! spec plans.
//!
//! Version 1 uses the stable part of ACP: `initialize`, `session/new`, `session/prompt`,
//! `session/cancel`, `session/update` and `session/request_permission`. Taco does not offer the
//! agent its file system or terminal methods: the agent works in its own worktree with its own
//! tools, and everything it asks permission for passes the approvals inbox.

use serde_json::{Value, json};

use crate::error::{AgentError, Result};
use crate::model::*;

/// Method names of one protocol version.
pub struct Methods {
    pub initialize: &'static str,
    pub new_session: &'static str,
    pub load_session: &'static str,
    pub prompt: &'static str,
    pub cancel: &'static str,
    pub update: &'static str,
    pub request_permission: &'static str,
    pub set_mode: &'static str,
}

pub trait Dialect: Send + Sync {
    fn version(&self) -> u64;
    fn methods(&self) -> &'static Methods;
    fn initialize_params(&self) -> Value;
    fn new_session_params(&self, cwd: &str) -> Value;
    fn new_session_params_with_mcp(&self, cwd: &str, mcp_servers: &[Value]) -> Value {
        let mut params = self.new_session_params(cwd);
        if !mcp_servers.is_empty()
            && let Some(obj) = params.as_object_mut()
        {
            obj.insert("mcpServers".into(), Value::Array(mcp_servers.to_vec()));
        }
        params
    }
    fn session_id(&self, result: &Value) -> Result<String>;
    /// Whether the agent advertised `agentCapabilities.loadSession: true` in `initialize`.
    fn supports_load_session(&self, init_result: &Value) -> bool;
    /// Parameters for `session/load` to resume an existing conversation in `cwd`.
    fn load_session_params(&self, session: &str, cwd: &str, mcp_servers: &[Value]) -> Value;
    /// The parameters of the call that puts a new session into the mode in which the agent asks before it
    /// acts, when the agent offers one and the session is not in it already. Taco decides what is
    /// allowed without asking in the project's `[agents]` rules, not in the agent's own settings.
    fn ask_mode_params(&self, new_session: &Value, session: &str) -> Option<Value> {
        self.mode_params(new_session, session, SessionMode::Default)
    }
    /// The parameters of the call that puts a session into `mode`, when the agent offers it in its
    /// answer to `session/new` or `session/load` and the session is not in it already.
    fn mode_params(&self, new_session: &Value, session: &str, mode: SessionMode) -> Option<Value>;
    /// The modes of [`SessionMode`] the agent offers in its answer to `session/new` or
    /// `session/load`, and the ACP id of the mode the session is in.
    fn offered_modes(&self, new_session: &Value) -> (Vec<SessionMode>, Option<String>);
    /// The parameters of `session/set_mode` for `mode`.
    fn set_mode_params(&self, session: &str, mode: SessionMode) -> Value;
    fn prompt_params(&self, session: &str, text: &str) -> Value;
    fn cancel_params(&self, session: &str) -> Value;
    /// `None` for updates Taco has no use for (user message echoes, command lists).
    fn decode_update(&self, params: &Value) -> Option<Update>;
    /// Whether a `session/update` notification is a user prompt chunk (`user_message_chunk`),
    /// which separates turns when `session/load` replays a conversation.
    fn is_user_message(&self, _params: &Value) -> bool {
        false
    }
    /// The protocol message id of an `agent_message_chunk`, when the agent sends one.
    fn message_id<'a>(&self, _params: &'a Value) -> Option<&'a str> {
        None
    }
    fn decode_permission(&self, params: &Value) -> Result<RawPermission>;
    fn encode_outcome(&self, outcome: &Outcome) -> Value;
    fn decode_prompt_result(&self, result: &Value) -> PromptResult;
}

/// The dialects this build knows, newest first. The client proposes the first one; the agent
/// answers with a version it supports, which must be one of these.
pub fn proposed() -> Box<dyn Dialect> {
    Box::new(V1)
}

pub fn for_version(version: u64) -> Result<Box<dyn Dialect>> {
    match version {
        1 => Ok(Box::new(V1)),
        other => Err(AgentError::UnsupportedVersion(other)),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct V1;

static V1_METHODS: Methods = Methods {
    initialize: "initialize",
    new_session: "session/new",
    load_session: "session/load",
    prompt: "session/prompt",
    cancel: "session/cancel",
    update: "session/update",
    request_permission: "session/request_permission",
    set_mode: "session/set_mode",
};

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn content_text(update: &Value) -> Option<String> {
    let content = update.get("content")?;
    // Only text is shown; an image or a resource chunk has no text to keep.
    (text(content, "type") == Some("text")).then(|| text(content, "text").unwrap_or("").to_owned())
}

/// Paths a tool call touches: its `locations` and the files of `diff` content.
fn paths_of(update: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(locations) = update.get("locations").and_then(Value::as_array) {
        out.extend(locations.iter().filter_map(|l| text(l, "path")).map(str::to_owned));
    }
    if let Some(content) = update.get("content").and_then(Value::as_array) {
        out.extend(
            content
                .iter()
                .filter(|c| text(c, "type") == Some("diff"))
                .filter_map(|c| text(c, "path"))
                .map(str::to_owned),
        );
    }
    out.dedup();
    out
}

/// The proposed edits of a tool call: its `diff` content.
fn edits_of(call: &Value) -> Vec<EditPreview> {
    call.get("content")
        .and_then(Value::as_array)
        .map(|content| {
            content
                .iter()
                .filter(|c| text(c, "type") == Some("diff"))
                .filter_map(|c| {
                    let path = text(c, "path")?;
                    Some(EditPreview::new(path, text(c, "oldText"), text(c, "newText").unwrap_or("")))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn usage_of(v: &Value) -> UsageReport {
    let mut report = UsageReport::default();
    let u = |k: &str| v.get(k).and_then(Value::as_u64);
    report.turn_tokens = u("totalTokens").or_else(|| match (u("inputTokens"), u("outputTokens")) {
        (None, None) => None,
        (i, o) => Some(i.unwrap_or(0) + o.unwrap_or(0)),
    });
    report.context_used = u("used");
    report.context_size = u("size");
    if let Some(cost) = v.get("cost")
        && let Some(amount) = cost.get("amount").and_then(Value::as_f64)
    {
        report.cost = Some(Cost { amount, currency: text(cost, "currency").unwrap_or("USD").to_owned() });
    }
    report
}

impl Dialect for V1 {
    fn version(&self) -> u64 {
        1
    }

    fn methods(&self) -> &'static Methods {
        &V1_METHODS
    }

    fn initialize_params(&self) -> Value {
        json!({
            "protocolVersion": 1,
            "clientCapabilities": {
                "fs": {"readTextFile": false, "writeTextFile": false},
                "terminal": false,
            },
            "clientInfo": {"name": "taco", "title": "Taco", "version": crate::build_version()},
        })
    }

    fn new_session_params(&self, cwd: &str) -> Value {
        json!({"cwd": cwd, "mcpServers": []})
    }

    fn session_id(&self, result: &Value) -> Result<String> {
        text(result, "sessionId")
            .map(str::to_owned)
            .ok_or_else(|| AgentError::Protocol("session/new answered without a sessionId".into()))
    }

    fn supports_load_session(&self, init_result: &Value) -> bool {
        init_result
            .get("agentCapabilities")
            .and_then(|c| c.get("loadSession"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    fn load_session_params(&self, session: &str, cwd: &str, mcp_servers: &[Value]) -> Value {
        json!({"sessionId": session, "cwd": cwd, "mcpServers": mcp_servers})
    }

    fn mode_params(&self, new_session: &Value, session: &str, mode: SessionMode) -> Option<Value> {
        let modes = new_session.get("modes")?;
        if text(modes, "currentModeId") == Some(mode.acp_id()) {
            return None;
        }
        let offered = modes.get("availableModes")?.as_array()?.iter().any(|m| text(m, "id") == Some(mode.acp_id()));
        offered.then(|| self.set_mode_params(session, mode))
    }

    fn offered_modes(&self, new_session: &Value) -> (Vec<SessionMode>, Option<String>) {
        let Some(modes) = new_session.get("modes") else { return (Vec::new(), None) };
        let mut offered: Vec<SessionMode> = modes
            .get("availableModes")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(|m| text(m, "id").and_then(SessionMode::from_acp)).collect())
            .unwrap_or_default();
        offered.sort();
        offered.dedup();
        (offered, text(modes, "currentModeId").map(str::to_owned))
    }

    fn set_mode_params(&self, session: &str, mode: SessionMode) -> Value {
        json!({"sessionId": session, "modeId": mode.acp_id()})
    }

    fn prompt_params(&self, session: &str, prompt: &str) -> Value {
        json!({"sessionId": session, "prompt": [{"type": "text", "text": prompt}]})
    }

    fn cancel_params(&self, session: &str) -> Value {
        json!({"sessionId": session})
    }

    fn decode_update(&self, params: &Value) -> Option<Update> {
        let update = params.get("update")?;
        match text(update, "sessionUpdate")? {
            "agent_message_chunk" => content_text(update).map(|mut text| {
                // Keep adapter-injected MCP status notices on their own line so they can never
                // merge with the following streamed reply chunks.
                if update.pointer("/_meta/claudeCode/kind").and_then(Value::as_str) == Some("mcpServerStatus")
                    && !text.ends_with('\n')
                {
                    text.push('\n');
                }
                Update::Message(text)
            }),
            "agent_thought_chunk" => content_text(update).map(Update::Thought),
            "tool_call" => Some(Update::ToolCall(ToolCall {
                id: text(update, "toolCallId")?.to_owned(),
                title: text(update, "title").unwrap_or("").to_owned(),
                kind: text(update, "kind").map_or(ToolKind::Other, ToolKind::parse),
                status: text(update, "status").and_then(ToolStatus::parse).unwrap_or(ToolStatus::Pending),
                paths: paths_of(update),
            })),
            "tool_call_update" => Some(Update::ToolUpdate(ToolUpdate {
                id: text(update, "toolCallId")?.to_owned(),
                title: text(update, "title").map(str::to_owned),
                kind: text(update, "kind").map(ToolKind::parse),
                status: text(update, "status").and_then(ToolStatus::parse),
                paths: paths_of(update),
            })),
            "plan" => {
                let entries = update.get("entries").and_then(Value::as_array)?;
                Some(Update::Plan(
                    entries
                        .iter()
                        .map(|e| PlanEntry {
                            content: text(e, "content").unwrap_or("").to_owned(),
                            status: text(e, "status").unwrap_or("pending").to_owned(),
                        })
                        .collect(),
                ))
            }
            "usage_update" => Some(Update::Usage(usage_of(update))),
            "current_mode_update" => text(update, "currentModeId").map(|id| Update::Mode(id.to_owned())),
            _ => None,
        }
    }

    fn is_user_message(&self, params: &Value) -> bool {
        params.get("update").and_then(|u| text(u, "sessionUpdate")) == Some("user_message_chunk")
    }

    fn message_id<'a>(&self, params: &'a Value) -> Option<&'a str> {
        let update = params.get("update")?;
        (text(update, "sessionUpdate") == Some("agent_message_chunk")).then(|| text(update, "messageId")).flatten()
    }

    fn decode_permission(&self, params: &Value) -> Result<RawPermission> {
        let bad = |what: &str| AgentError::Protocol(format!("permission request without {what}"));
        let session = text(params, "sessionId").ok_or_else(|| bad("sessionId"))?.to_owned();
        let call = params.get("toolCall").ok_or_else(|| bad("toolCall"))?;
        let tool = ToolCall {
            id: text(call, "toolCallId").ok_or_else(|| bad("toolCallId"))?.to_owned(),
            title: text(call, "title").unwrap_or("").to_owned(),
            kind: text(call, "kind").map_or(ToolKind::Other, ToolKind::parse),
            status: text(call, "status").and_then(ToolStatus::parse).unwrap_or(ToolStatus::Pending),
            paths: paths_of(call),
        };
        let options = params
            .get("options")
            .and_then(Value::as_array)
            .ok_or_else(|| bad("options"))?
            .iter()
            .filter_map(|o| {
                Some(PermissionOption {
                    id: text(o, "optionId")?.to_owned(),
                    name: text(o, "name").unwrap_or("").to_owned(),
                    kind: OptionKind::parse(text(o, "kind")?)?,
                })
            })
            .collect();
        let meta_tool_name = call
            .get("_meta")
            .and_then(|m| m.get("claudeCode"))
            .and_then(|c| c.get("toolName"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let command = call.get("rawInput").and_then(|r| r.get("command")).and_then(Value::as_str).map(str::to_owned);
        Ok(RawPermission { session, tool, options, edits: edits_of(call), meta_tool_name, command })
    }

    fn encode_outcome(&self, outcome: &Outcome) -> Value {
        match outcome {
            Outcome::Selected(id) => json!({"outcome": {"outcome": "selected", "optionId": id}}),
            Outcome::Cancelled => json!({"outcome": {"outcome": "cancelled"}}),
        }
    }

    fn decode_prompt_result(&self, result: &Value) -> PromptResult {
        PromptResult {
            stop: StopReason::parse(text(result, "stopReason").unwrap_or("end_turn")),
            usage: result.get("usage").map(usage_of).unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(v: Value) -> Option<Update> {
        V1.decode_update(&json!({"sessionId": "s", "update": v}))
    }

    #[test]
    fn an_agent_is_told_who_asks_and_that_files_and_terminals_are_its_own() {
        assert_eq!(
            V1.initialize_params(),
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false,
                },
                "clientInfo": {"name": "taco", "title": "Taco", "version": crate::build_version()},
            })
        );
    }

    #[test]
    fn text_chunks_and_tool_calls_decode() {
        assert_eq!(
            update(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "hi"}})),
            Some(Update::Message("hi".into()))
        );
        assert_eq!(
            update(json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "MCP server taco-present failed"},
                "_meta": {"claudeCode": {"kind": "mcpServerStatus", "server": "taco-present", "status": "failed"}}
            })),
            Some(Update::Message("MCP server taco-present failed\n".into()))
        );
        assert_eq!(update(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "image"}})), None);
        let call = update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Edit", "kind": "edit",
            "status": "in_progress", "locations": [{"path": "/w/a.rs", "line": 3}],
            "content": [{"type": "diff", "path": "/w/a.rs", "oldText": "", "newText": "x"}]
        }));
        let Some(Update::ToolCall(call)) = call else { panic!("not a tool call") };
        assert_eq!(call.kind, ToolKind::Edit);
        assert_eq!(call.status, ToolStatus::InProgress);
        assert_eq!(call.paths, vec!["/w/a.rs"]);
    }

    #[test]
    fn an_unknown_kind_or_update_is_not_an_error() {
        let Some(Update::ToolCall(c)) =
            update(json!({"sessionUpdate": "tool_call", "toolCallId": "t", "kind": "teleport"}))
        else {
            panic!()
        };
        assert_eq!(c.kind, ToolKind::Other);
        assert_eq!(update(json!({"sessionUpdate": "from_the_future"})), None);
        assert_eq!(update(json!({"sessionUpdate": "tool_call"})), None);
        assert_eq!(V1.decode_update(&json!({})), None);
    }

    /// What `kilo acp` (Kilo CLI 7.4.22) sent on a local model, shortened. The session has no `modes` (its
    /// mode is a config option and it asks according to `permission` in its config), the options carry
    /// the ids `once`, `always` and `reject`, and the edit comes as `diff` content next to a raw
    /// unified diff and tool titles that are paths.
    #[test]
    fn kilo_sessions_permissions_and_updates_decode() {
        let session = json!({"sessionId": "ses_1", "configOptions": [
            {"id": "mode", "category": "mode", "type": "select", "currentValue": "code", "options": [{"value": "code"}, {"value": "ask"}]}
        ]});
        assert_eq!(V1.session_id(&session).unwrap(), "ses_1");
        assert_eq!(V1.ask_mode_params(&session, "ses_1"), None);

        let raw = V1
            .decode_permission(&json!({
                "sessionId": "ses_1",
                "toolCall": {
                    "toolCallId": "chatcmpl-tool-1", "title": "/w/src/lib.rs", "kind": "edit", "status": "pending",
                    "locations": [{"path": "/w/src/lib.rs"}],
                    "rawInput": {"filepath": "/w/src/lib.rs", "diff": "Index: /w/src/lib.rs\n", "filediff": {"additions": 12}},
                    "content": [{"type": "diff", "path": "/w/src/lib.rs", "oldText": "a\n", "newText": "a\nb\n"}]
                },
                "options": [
                    {"optionId": "once", "kind": "allow_once", "name": "Allow once"},
                    {"optionId": "always", "kind": "allow_always", "name": "Always allow"},
                    {"optionId": "reject", "kind": "reject_once", "name": "Reject"}
                ]
            }))
            .unwrap();
        assert_eq!(raw.tool.kind, ToolKind::Edit);
        assert_eq!(raw.tool.paths, vec!["/w/src/lib.rs"]);
        assert_eq!(raw.options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(), ["once", "always", "reject"]);
        assert_eq!(raw.edits, vec![EditPreview::new("/w/src/lib.rs", Some("a\n"), "a\nb\n")]);
        assert_eq!(raw.command, None);
        let bash = V1
            .decode_permission(&json!({
                "sessionId": "s",
                "toolCall": {"toolCallId": "t", "title": "git status", "kind": "execute",
                             "rawInput": {"command": "git status", "description": "Show status"}},
                "options": [{"optionId": "once", "kind": "allow_once", "name": "Allow once"}]
            }))
            .unwrap();
        assert_eq!(bash.command.as_deref(), Some("git status"));

        // A tool call starts with empty raw input and no path, the path comes with the next update.
        let Some(Update::ToolCall(call)) = update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "t", "title": "edit", "kind": "edit",
            "status": "pending", "locations": [], "rawInput": {}
        })) else {
            panic!("not a tool call")
        };
        assert!(call.paths.is_empty());
        // The update that closes a read has a text content and no diff.
        let Some(Update::ToolUpdate(done)) = update(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "t", "status": "completed", "title": "src/lib.rs",
            "content": [{"type": "content", "content": {"type": "text", "text": "x"}}]
        })) else {
            panic!("not an update")
        };
        assert_eq!(done.status, Some(ToolStatus::Completed));
        assert!(done.paths.is_empty());
        // The command list Kilo sends right after the session starts is of no use to Taco.
        assert_eq!(update(json!({"sessionUpdate": "available_commands_update", "availableCommands": []})), None);
        // Its usage counts cache reads next to the input and output tokens.
        let r = V1.decode_prompt_result(&json!({"stopReason": "end_turn", "usage": {"inputTokens": 387, "outputTokens": 54, "totalTokens": 11055, "cachedReadTokens": 10560}}));
        assert_eq!(r.usage.turn_tokens, Some(11055));
    }

    #[test]
    fn usage_comes_from_updates_and_from_prompt_results() {
        let Some(Update::Usage(u)) = update(
            json!({"sessionUpdate": "usage_update", "used": 100, "size": 1000, "cost": {"amount": 0.25, "currency": "USD"}}),
        ) else {
            panic!()
        };
        assert_eq!((u.context_used, u.context_size), (Some(100), Some(1000)));
        assert_eq!(u.cost, Some(Cost { amount: 0.25, currency: "USD".into() }));
        let r = V1
            .decode_prompt_result(&json!({"stopReason": "max_tokens", "usage": {"inputTokens": 5, "outputTokens": 7}}));
        assert_eq!(r.stop, StopReason::MaxTokens);
        assert_eq!(r.usage.turn_tokens, Some(12));
        assert_eq!(V1.decode_prompt_result(&json!({"stopReason": "end_turn"})).usage, UsageReport::default());
    }

    #[test]
    fn a_permission_request_decodes_and_drops_unknown_option_kinds() {
        let raw = V1
            .decode_permission(&json!({
                "sessionId": "s",
                "toolCall": {"toolCallId": "t", "title": "Run ls", "kind": "execute"},
                "options": [
                    {"optionId": "a", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "x", "name": "?", "kind": "sparkle"},
                    {"optionId": "r", "name": "Reject", "kind": "reject_once"}
                ]
            }))
            .unwrap();
        assert_eq!(raw.options.len(), 2);
        assert_eq!(raw.tool.kind, ToolKind::Execute);
        assert!(V1.decode_permission(&json!({"sessionId": "s"})).is_err());
    }

    #[test]
    fn a_proposed_edit_is_kept_with_both_sides_and_cut_when_huge() {
        let raw = V1
            .decode_permission(&json!({
                "sessionId": "s",
                "toolCall": {"toolCallId": "t", "kind": "edit", "content": [
                    {"type": "diff", "path": "/w/a.rs", "oldText": "a\n", "newText": "b\n"},
                    {"type": "diff", "path": "/w/new.rs", "oldText": null, "newText": "x".repeat(EditPreview::LIMIT + 10)},
                    {"type": "content", "content": {"type": "text", "text": "ignored"}}
                ]},
                "options": []
            }))
            .unwrap();
        assert_eq!(raw.edits.len(), 2);
        assert_eq!(raw.edits[0], EditPreview::new("/w/a.rs", Some("a\n"), "b\n"));
        assert_eq!(raw.edits[1].old, None);
        assert!(raw.edits[1].truncated);
        assert_eq!(raw.edits[1].new.len(), EditPreview::LIMIT);
    }

    #[test]
    fn a_session_in_another_mode_is_put_into_the_asking_mode() {
        let auto = json!({"sessionId": "s", "modes": {"currentModeId": "auto", "availableModes": [{"id": "auto"}, {"id": "default"}]}});
        assert_eq!(V1.ask_mode_params(&auto, "s"), Some(json!({"sessionId": "s", "modeId": "default"})));
        let asking = json!({"modes": {"currentModeId": "default", "availableModes": [{"id": "default"}]}});
        assert_eq!(V1.ask_mode_params(&asking, "s"), None);
        let none_offered = json!({"modes": {"currentModeId": "auto", "availableModes": [{"id": "auto"}]}});
        assert_eq!(V1.ask_mode_params(&none_offered, "s"), None);
        assert_eq!(V1.ask_mode_params(&json!({"sessionId": "s"}), "s"), None);
    }

    #[test]
    fn the_offered_modes_are_the_ones_a_device_may_choose() {
        let claude = json!({"modes": {"currentModeId": "auto", "availableModes": [
            {"id": "auto"}, {"id": "plan"}, {"id": "default"}, {"id": "acceptEdits"}, {"id": "bypassPermissions"}]}});
        assert_eq!(
            V1.offered_modes(&claude),
            (vec![SessionMode::Default, SessionMode::AcceptEdits, SessionMode::Plan], Some("auto".to_owned()))
        );
        assert_eq!(V1.offered_modes(&json!({"sessionId": "s"})), (Vec::new(), None));
        assert_eq!(V1.mode_params(&claude, "s", SessionMode::Plan), Some(json!({"sessionId": "s", "modeId": "plan"})));
        let no_plan = json!({"modes": {"currentModeId": "default", "availableModes": [{"id": "default"}]}});
        assert_eq!(V1.mode_params(&no_plan, "s", SessionMode::Plan), None);
        assert_eq!(
            V1.set_mode_params("s", SessionMode::AcceptEdits),
            json!({"sessionId": "s", "modeId": "acceptEdits"})
        );
        let update =
            json!({"sessionId": "s", "update": {"sessionUpdate": "current_mode_update", "currentModeId": "plan"}});
        assert_eq!(V1.decode_update(&update), Some(Update::Mode("plan".into())));
        assert!(!Update::Mode("plan".into()).is_activity() && Update::Message("x".into()).is_activity());
    }

    #[test]
    fn outcomes_encode_as_the_protocol_wants() {
        assert_eq!(
            V1.encode_outcome(&Outcome::Selected("a".into())),
            json!({"outcome": {"outcome": "selected", "optionId": "a"}})
        );
        assert_eq!(V1.encode_outcome(&Outcome::Cancelled), json!({"outcome": {"outcome": "cancelled"}}));
    }

    #[test]
    fn only_version_one_is_known() {
        assert_eq!(for_version(1).unwrap().version(), 1);
        assert!(matches!(for_version(2), Err(AgentError::UnsupportedVersion(2))));
    }

    #[test]
    fn load_session_capability_and_params_follow_acp_v1() {
        assert!(V1.supports_load_session(&json!({"agentCapabilities": {"loadSession": true}})));
        assert!(!V1.supports_load_session(&json!({"agentCapabilities": {"loadSession": false}})));
        assert!(!V1.supports_load_session(&json!({})));
        let params = V1.load_session_params("sess-42", "/work/a1", &[json!({"name": "taco-present"})]);
        assert_eq!(params["sessionId"], "sess-42");
        assert_eq!(params["cwd"], "/work/a1");
        assert_eq!(params["mcpServers"].as_array().unwrap().len(), 1);
    }
}
