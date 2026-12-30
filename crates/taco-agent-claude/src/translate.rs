//! From the lines of `claude -p --output-format stream-json --verbose --include-partial-messages`
//! to ACP `session/update` payloads.
//!
//! The shape of each line was read from the CLI's own output in test runs (and the CLI's public
//! documentation of `stream-json`); nothing here is derived from Anthropic's SDK. The mapping of tool
//! names to ACP kinds, titles and diff content is translated from the Apache-2.0 adapter
//! `@agentclientprotocol/claude-agent-acp` (see `NOTICE`).
//!
//! [`Translator`] is pure state plus functions, so every line shape has a unit test without a CLI.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{Value, json};
use taco_agents::{StopReason, ToolKind};

/// What the adapter knows about a tool call it announced.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolInfo {
    /// The tool name and input as Claude Code sent them, to match a permission hook (which carries no call id).
    pub name: String,
    pub raw_input: Value,
    pub title: String,
    pub kind: ToolKind,
    /// Absolute paths the call touches.
    pub locations: Vec<String>,
    /// ACP tool call content (diffs of edits, the command of a shell call).
    pub content: Vec<Value>,
}

impl ToolInfo {
    /// The ACP tool call object (without `sessionUpdate`), as the announcement and the permission request carry it.
    pub fn call(&self, id: &str, status: &str, raw_input: &Value) -> Value {
        json!({
            "toolCallId": id,
            "title": self.title,
            "kind": self.kind.as_str(),
            "status": status,
            "locations": self.locations.iter().map(|p| json!({"path": p})).collect::<Vec<_>>(),
            "content": self.content,
            "rawInput": raw_input,
        })
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// `path` relative to `cwd` when it is inside it, for titles.
pub fn display_path(path: &str, cwd: &Path) -> String {
    Path::new(path).strip_prefix(cwd).map_or_else(|_| path.to_owned(), |p| p.to_string_lossy().replace('\\', "/"))
}

fn first_line(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or("");
    if line.chars().count() > max {
        let cut: String = line.chars().take(max).collect();
        format!("{cut}...")
    } else {
        line.to_owned()
    }
}

/// Kind, title, locations and content of a Claude Code tool call. `read_file` gives the current text of a file
/// (for the old side of a Write); tests pass a closure, the adapter reads the disk.
pub fn tool_info(name: &str, input: &Value, cwd: &Path, read_file: &dyn Fn(&str) -> Option<String>) -> ToolInfo {
    let shown = |key: &str| str_of(input, key).map(|p| display_path(p, cwd));
    let file = str_of(input, "file_path").or_else(|| str_of(input, "path"));
    let mut info = ToolInfo {
        name: name.to_owned(),
        raw_input: input.clone(),
        title: name.to_owned(),
        kind: ToolKind::Other,
        locations: vec![],
        content: vec![],
    };
    match name {
        "Read" => {
            info.kind = ToolKind::Read;
            info.title = format!("Read {}", shown("file_path").unwrap_or_default()).trim_end().to_owned();
            info.locations.extend(file.map(str::to_owned));
        }
        "Edit" => {
            info.kind = ToolKind::Edit;
            info.title = format!("Edit {}", shown("file_path").unwrap_or_default()).trim_end().to_owned();
            if let Some(path) = file {
                info.locations.push(path.to_owned());
                let old = str_of(input, "old_string").filter(|s| !s.is_empty());
                info.content.push(diff(path, old, str_of(input, "new_string").unwrap_or("")));
            }
        }
        "MultiEdit" => {
            info.kind = ToolKind::Edit;
            info.title = format!("Edit {}", shown("file_path").unwrap_or_default()).trim_end().to_owned();
            if let Some(path) = file {
                info.locations.push(path.to_owned());
                for e in input.get("edits").and_then(Value::as_array).into_iter().flatten() {
                    let old = str_of(e, "old_string").filter(|s| !s.is_empty());
                    info.content.push(diff(path, old, str_of(e, "new_string").unwrap_or("")));
                }
            }
        }
        "Write" => {
            info.kind = ToolKind::Edit;
            info.title = format!("Write {}", shown("file_path").unwrap_or_default()).trim_end().to_owned();
            if let Some(path) = file {
                info.locations.push(path.to_owned());
                info.content.push(diff(path, read_file(path).as_deref(), str_of(input, "content").unwrap_or("")));
            }
        }
        "NotebookEdit" => {
            info.kind = ToolKind::Edit;
            let path = str_of(input, "notebook_path");
            info.title = format!("Edit notebook {}", path.map(|p| display_path(p, cwd)).unwrap_or_default());
            info.locations.extend(path.map(str::to_owned));
        }
        "Bash" => {
            info.kind = ToolKind::Execute;
            let command = str_of(input, "command").unwrap_or("");
            info.title = first_line(command, 120);
            info.content.push(text_content(command));
        }
        "Grep" | "Glob" => {
            info.kind = ToolKind::Search;
            info.title = format!("{name} {}", str_of(input, "pattern").unwrap_or("")).trim_end().to_owned();
        }
        "WebFetch" => {
            info.kind = ToolKind::Fetch;
            info.title = format!("Fetch {}", str_of(input, "url").unwrap_or("")).trim_end().to_owned();
        }
        "WebSearch" => {
            info.kind = ToolKind::Fetch;
            info.title = format!("Search {}", str_of(input, "query").unwrap_or("")).trim_end().to_owned();
        }
        "Task" | "Agent" => {
            info.kind = ToolKind::Think;
            info.title = str_of(input, "description").unwrap_or(name).to_owned();
        }
        "TodoWrite" => info.title = "Update the task list".into(),
        "ExitPlanMode" => {
            info.kind = ToolKind::SwitchMode;
            info.title = "Ready to code?".into();
        }
        _ => {}
    }
    info
}

fn diff(path: &str, old: Option<&str>, new: &str) -> Value {
    json!({"type": "diff", "path": path, "oldText": old, "newText": new})
}

fn text_content(text: &str) -> Value {
    json!({"type": "content", "content": {"type": "text", "text": text}})
}

/// The plan of a `TodoWrite` call as an ACP `plan` update.
fn plan_update(input: &Value) -> Option<Value> {
    let todos = input.get("todos")?.as_array()?;
    let entries: Vec<Value> = todos
        .iter()
        .map(|t| {
            json!({
                "content": str_of(t, "content").unwrap_or(""),
                "status": str_of(t, "status").unwrap_or("pending"),
                "priority": "medium",
            })
        })
        .collect();
    Some(json!({"sessionUpdate": "plan", "entries": entries}))
}

/// How a turn ended, from the `result` line.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnEnd {
    pub stop: StopReason,
    /// The CLI reported a failure (not signed in, an API error): the prompt is answered with an error.
    pub error: Option<String>,
    /// ACP `usage` of the prompt response.
    pub usage: Value,
    /// A `usage_update` payload (context size and the cost of the session so far).
    pub usage_update: Value,
}

/// What one line of the CLI produced.
#[derive(Debug, Default, PartialEq)]
pub struct Step {
    /// `update` objects of `session/update` notifications, in order.
    pub updates: Vec<Value>,
    pub end: Option<TurnEnd>,
}

#[derive(Default)]
pub struct Translator {
    tools: HashMap<String, ToolInfo>,
    /// Calls announced and not yet finished, oldest first, and those a permission request was already attached to.
    open: Vec<String>,
    asked: HashSet<String>,
    /// Ids of API messages whose text arrived as deltas; the complete `assistant` line repeats it.
    streamed: HashSet<String>,
    current_message: Option<String>,
    /// Version the CLI reported in its `system/init` line.
    pub cli_version: Option<String>,
    pub model: Option<String>,
}

impl Translator {
    pub fn tool(&self, id: &str) -> Option<&ToolInfo> {
        self.tools.get(id)
    }

    /// The id of the announced call a permission hook is about. The hook's input has the tool name and input but no
    /// call id, so the oldest open call with the same name and input that has no request yet is taken.
    pub fn match_call(&mut self, name: &str, input: &Value) -> Option<String> {
        let id = self
            .open
            .iter()
            .find(|id| {
                !self.asked.contains(*id)
                    && self.tools.get(*id).is_some_and(|t| t.name == name && &t.raw_input == input)
            })?
            .clone();
        self.asked.insert(id.clone());
        Some(id)
    }

    /// Translates one decoded line. `cwd` and `read_file` are for tool titles and write diffs.
    pub fn line(&mut self, line: &Value, cwd: &Path, read_file: &dyn Fn(&str) -> Option<String>) -> Step {
        let mut step = Step::default();
        // A subagent's own text is not the agent's answer; its tool calls are still shown.
        let nested = line.get("parent_tool_use_id").is_some_and(|v| !v.is_null());
        match str_of(line, "type") {
            Some("system") => {
                if str_of(line, "subtype") == Some("init") {
                    self.cli_version = str_of(line, "claude_code_version").map(str::to_owned);
                    self.model = str_of(line, "model").map(str::to_owned);
                }
            }
            Some("stream_event") if !nested => self.stream_event(line, &mut step),
            Some("assistant") => self.assistant(line, nested, cwd, read_file, &mut step),
            Some("user") => self.user(line, &mut step),
            Some("result") => step.end = Some(turn_end(line)),
            _ => {}
        }
        step
    }

    fn stream_event(&mut self, line: &Value, step: &mut Step) {
        let Some(event) = line.get("event") else { return };
        match str_of(event, "type") {
            Some("message_start") => {
                self.current_message = event.get("message").and_then(|m| str_of(m, "id")).map(str::to_owned);
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                let (kind, text) = match str_of(delta, "type") {
                    Some("text_delta") => ("agent_message_chunk", str_of(delta, "text")),
                    Some("thinking_delta") => ("agent_thought_chunk", str_of(delta, "thinking")),
                    _ => return,
                };
                let Some(text) = text.filter(|t| !t.is_empty()) else { return };
                if let Some(id) =
                    str_of(line, "api_message_id").map(str::to_owned).or_else(|| self.current_message.clone())
                {
                    self.streamed.insert(id);
                }
                step.updates.push(json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}}));
            }
            _ => {}
        }
    }

    fn assistant(
        &mut self,
        line: &Value,
        nested: bool,
        cwd: &Path,
        read_file: &dyn Fn(&str) -> Option<String>,
        step: &mut Step,
    ) {
        let message = &line["message"];
        let streamed = str_of(message, "id").is_some_and(|id| self.streamed.contains(id));
        for block in message.get("content").and_then(Value::as_array).into_iter().flatten() {
            match str_of(block, "type") {
                Some("text") if !streamed && !nested => {
                    if let Some(t) = str_of(block, "text").filter(|t| !t.is_empty()) {
                        step.updates.push(
                            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": t}}),
                        );
                    }
                }
                Some("thinking") if !streamed && !nested => {
                    if let Some(t) = str_of(block, "thinking").filter(|t| !t.is_empty()) {
                        step.updates.push(
                            json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": t}}),
                        );
                    }
                }
                Some("tool_use") => {
                    let (Some(id), Some(name)) = (str_of(block, "id"), str_of(block, "name")) else { continue };
                    let input = block.get("input").cloned().unwrap_or(Value::Null);
                    let info = tool_info(name, &input, cwd, read_file);
                    let mut update = info.call(id, "pending", &input);
                    update["sessionUpdate"] = json!("tool_call");
                    step.updates.push(update);
                    if name == "TodoWrite" {
                        step.updates.extend(plan_update(&input));
                    }
                    self.tools.insert(id.to_owned(), info);
                    self.open.push(id.to_owned());
                }
                _ => {}
            }
        }
    }

    fn user(&mut self, line: &Value, step: &mut Step) {
        let Some(blocks) = line["message"].get("content").and_then(Value::as_array) else { return };
        for block in blocks {
            if str_of(block, "type") != Some("tool_result") {
                continue;
            }
            let Some(id) = str_of(block, "tool_use_id") else { continue };
            self.open.retain(|o| o != id);
            let failed = block.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            let mut update = json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": if failed { "failed" } else { "completed" },
            });
            if let Some(info) = self.tools.get(id) {
                update["title"] = json!(info.title);
            }
            // The output of a read is the file, and the result of an edit repeats the diff: only the
            // output of commands, searches and fetches is passed on.
            let shows_output = self.tools.get(id).is_none_or(|t| !matches!(t.kind, ToolKind::Read | ToolKind::Edit));
            if shows_output || failed {
                let text = result_text(block.get("content"));
                if !text.is_empty() {
                    update["content"] = json!([text_content(&clip(&text, 4000))]);
                }
            }
            step.updates.push(update);
        }
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[cut after {max} bytes]", &text[..end])
}

fn result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks.iter().filter_map(|b| str_of(b, "text")).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

fn turn_end(line: &Value) -> TurnEnd {
    let subtype = str_of(line, "subtype").unwrap_or("");
    let is_error = line.get("is_error").and_then(Value::as_bool).unwrap_or(false);
    let stop = match (subtype, str_of(line, "stop_reason")) {
        ("error_max_turns", _) => StopReason::MaxTurnRequests,
        ("error_max_budget_usd", _) => StopReason::MaxTokens,
        (_, Some("refusal")) => StopReason::Refusal,
        (_, Some("max_tokens")) => StopReason::MaxTokens,
        _ => StopReason::EndTurn,
    };
    let error = (is_error && !matches!(subtype, "error_max_turns" | "error_max_budget_usd")).then(|| {
        str_of(line, "result")
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("claude reported {subtype}"), str_of_owned)
    });
    let usage = &line["usage"];
    let n = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
    let (input, output, written, read) =
        (n("input_tokens"), n("output_tokens"), n("cache_creation_input_tokens"), n("cache_read_input_tokens"));
    let window = line
        .get("modelUsage")
        .and_then(Value::as_object)
        .and_then(|m| m.values().filter_map(|u| u.get("contextWindow").and_then(Value::as_u64)).max());
    let mut usage_update = json!({
        "sessionUpdate": "usage_update",
        "used": input + written + read + output,
        "size": window.unwrap_or(0),
    });
    if let Some(cost) = line.get("total_cost_usd").and_then(Value::as_f64) {
        usage_update["cost"] = json!({"amount": cost, "currency": "USD"});
    }
    TurnEnd {
        stop,
        error,
        usage: json!({
            "inputTokens": input + written + read,
            "outputTokens": output,
            "totalTokens": input + written + read + output,
            "cachedReadTokens": read,
            "cachedWriteTokens": written,
        }),
        usage_update,
    }
}

fn str_of_owned(s: &str) -> String {
    s.to_owned()
}

/// The user message the CLI reads on stdin, from the content blocks of an ACP prompt.
pub fn user_message(prompt: &[Value]) -> Value {
    let mut content = Vec::new();
    for block in prompt {
        match str_of(block, "type") {
            Some("text") => content.push(json!({"type": "text", "text": str_of(block, "text").unwrap_or("")})),
            Some("image") => {
                if let (Some(data), Some(mime)) = (str_of(block, "data"), str_of(block, "mimeType")) {
                    content
                        .push(json!({"type": "image", "source": {"type": "base64", "media_type": mime, "data": data}}));
                }
            }
            Some("resource") => {
                let r = &block["resource"];
                if let Some(text) = str_of(r, "text") {
                    let uri = str_of(r, "uri").unwrap_or("");
                    content
                        .push(json!({"type": "text", "text": format!("<context ref=\"{uri}\">\n{text}\n</context>")}));
                }
            }
            Some("resource_link") => {
                let uri = str_of(block, "uri").unwrap_or("");
                let name = str_of(block, "name").unwrap_or(uri);
                content.push(json!({"type": "text", "text": format!("[@{name}]({uri})")}));
            }
            _ => {}
        }
    }
    json!({"type": "user", "message": {"role": "user", "content": content}})
}

#[cfg(test)]
mod tests {
    use super::*;

    const CWD: &str = "/work/demo";

    fn run(lines: &[Value]) -> Vec<Step> {
        let mut t = Translator::default();
        lines.iter().map(|l| t.line(l, Path::new(CWD), &|_| None)).collect()
    }

    #[test]
    fn deltas_stream_and_the_complete_message_is_not_repeated() {
        let steps = run(&[
            json!({"type": "system", "subtype": "init", "claude_code_version": "2.1.311", "model": "m"}),
            json!({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "msg_1"}}}),
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "po"}}, "api_message_id": "msg_1", "parent_tool_use_id": null}),
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "ng"}}, "api_message_id": "msg_1", "parent_tool_use_id": null}),
            json!({"type": "assistant", "message": {"id": "msg_1", "content": [{"type": "text", "text": "pong"}]}, "parent_tool_use_id": null}),
        ]);
        let texts: Vec<_> =
            steps.iter().flat_map(|s| &s.updates).filter_map(|u| u["content"]["text"].as_str()).collect();
        assert_eq!(texts, ["po", "ng"]);
    }

    #[test]
    fn an_unstreamed_message_is_sent_whole() {
        let steps = run(&[
            json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "text", "text": "hello"}]}}),
        ]);
        assert_eq!(steps[0].updates[0]["sessionUpdate"], "agent_message_chunk");
        assert_eq!(steps[0].updates[0]["content"]["text"], "hello");
    }

    #[test]
    fn an_edit_is_announced_with_its_diff_and_closed_by_the_result() {
        let steps = run(&[
            json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "tool_use", "id": "toolu_1", "name": "Edit",
                "input": {"file_path": "/work/demo/src/lib.rs", "old_string": "{ 1 }", "new_string": "{ 2 }", "replace_all": false}}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "The file has been updated."}]}}),
        ]);
        let call = &steps[0].updates[0];
        assert_eq!(call["sessionUpdate"], "tool_call");
        assert_eq!(call["kind"], "edit");
        assert_eq!(call["title"], "Edit src/lib.rs");
        assert_eq!(call["locations"][0]["path"], "/work/demo/src/lib.rs");
        assert_eq!(
            call["content"][0],
            json!({"type": "diff", "path": "/work/demo/src/lib.rs", "oldText": "{ 1 }", "newText": "{ 2 }"})
        );
        let done = &steps[1].updates[0];
        assert_eq!((done["toolCallId"].as_str(), done["status"].as_str()), (Some("toolu_1"), Some("completed")));
        assert!(done.get("content").is_none(), "the diff is not replaced by the result text");
    }

    #[test]
    fn a_write_shows_the_old_text_of_an_existing_file() {
        let mut t = Translator::default();
        let line = json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "tool_use", "id": "t", "name": "Write",
            "input": {"file_path": "/work/demo/a.txt", "content": "new\n"}}]}});
        let step = t.line(&line, Path::new(CWD), &|p| (p == "/work/demo/a.txt").then(|| "old\n".to_owned()));
        assert_eq!(step.updates[0]["content"][0]["oldText"], "old\n");
        assert_eq!(step.updates[0]["content"][0]["newText"], "new\n");
        let step = t.line(&line, Path::new(CWD), &|_| None);
        assert!(step.updates[0]["content"][0]["oldText"].is_null());
    }

    #[test]
    fn commands_searches_and_unknown_tools() {
        let bash = tool_info("Bash", &json!({"command": "cargo test\n--quiet"}), Path::new(CWD), &|_| None);
        assert_eq!((bash.kind, bash.title.as_str()), (ToolKind::Execute, "cargo test"));
        let grep = tool_info("Grep", &json!({"pattern": "fn one"}), Path::new(CWD), &|_| None);
        assert_eq!((grep.kind, grep.title.as_str()), (ToolKind::Search, "Grep fn one"));
        let other = tool_info("mcp__x__y", &json!({}), Path::new(CWD), &|_| None);
        assert_eq!((other.kind, other.title.as_str()), (ToolKind::Other, "mcp__x__y"));
        let read = tool_info("Read", &json!({"file_path": "/elsewhere/a.rs"}), Path::new(CWD), &|_| None);
        assert_eq!(read.title, "Read /elsewhere/a.rs");
    }

    #[test]
    fn a_failed_command_passes_its_output_on() {
        let steps = run(&[
            json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "tool_use", "id": "b", "name": "Bash", "input": {"command": "false"}}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "b", "is_error": true, "content": [{"type": "text", "text": "exit 1"}]}]}}),
        ]);
        let done = &steps[1].updates[0];
        assert_eq!(done["status"], "failed");
        assert_eq!(done["content"][0]["content"]["text"], "exit 1");
    }

    #[test]
    fn todo_write_becomes_a_plan() {
        let steps = run(&[
            json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "tool_use", "id": "t", "name": "TodoWrite",
            "input": {"todos": [{"content": "one", "status": "in_progress", "activeForm": "Doing one"}]}}]}}),
        ]);
        assert_eq!(steps[0].updates[1]["sessionUpdate"], "plan");
        assert_eq!(steps[0].updates[1]["entries"][0]["status"], "in_progress");
    }

    #[test]
    fn a_result_ends_the_turn_with_usage_and_cost() {
        let steps = run(&[
            json!({"type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn",
            "total_cost_usd": 0.0036, "usage": {"input_tokens": 6, "output_tokens": 510, "cache_creation_input_tokens": 100, "cache_read_input_tokens": 1000},
            "modelUsage": {"m": {"contextWindow": 1000000}}}),
        ]);
        let end = steps[0].end.as_ref().unwrap();
        assert_eq!(end.stop, StopReason::EndTurn);
        assert_eq!(end.error, None);
        assert_eq!(end.usage["totalTokens"], 1616);
        assert_eq!(end.usage_update["size"], 1_000_000);
        assert_eq!(end.usage_update["cost"]["amount"], 0.0036);
    }

    #[test]
    fn failures_and_limits_are_told_apart() {
        let failed =
            turn_end(&json!({"type": "result", "subtype": "success", "is_error": true, "result": "Not logged in"}));
        assert_eq!(failed.error.as_deref(), Some("Not logged in"));
        let turns = turn_end(&json!({"type": "result", "subtype": "error_max_turns", "is_error": true}));
        assert_eq!((turns.stop, turns.error), (StopReason::MaxTurnRequests, None));
    }

    #[test]
    fn prompt_blocks_become_a_user_message() {
        let m = user_message(&[
            json!({"type": "text", "text": "look"}),
            json!({"type": "resource", "resource": {"uri": "file:///a.rs", "text": "fn a() {}"}}),
            json!({"type": "image", "data": "AAAA", "mimeType": "image/png"}),
            json!({"type": "resource_link", "uri": "file:///b.rs", "name": "b.rs"}),
        ]);
        assert_eq!(m["type"], "user");
        let content = m["message"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 4);
        assert_eq!(content[2]["source"]["media_type"], "image/png");
        assert!(content[1]["text"].as_str().unwrap().contains("fn a() {}"));
    }

    #[test]
    fn a_subagent_does_not_speak_for_the_agent() {
        let steps = run(&[
            json!({"type": "assistant", "parent_tool_use_id": "toolu_9", "message": {"id": "m", "content": [
            {"type": "text", "text": "inner"}, {"type": "tool_use", "id": "i", "name": "Read", "input": {"file_path": "/work/demo/x"}}]}}),
        ]);
        assert_eq!(steps[0].updates.len(), 1);
        assert_eq!(steps[0].updates[0]["kind"], "read");
    }

    #[test]
    fn a_hook_without_a_call_id_is_matched_by_name_and_input() {
        let mut t = Translator::default();
        let call = |id: &str, cmd: &str| json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "tool_use", "id": id, "name": "Bash", "input": {"command": cmd}}]}});
        t.line(&call("a", "ls"), Path::new(CWD), &|_| None);
        t.line(&call("b", "ls"), Path::new(CWD), &|_| None);
        t.line(&call("c", "pwd"), Path::new(CWD), &|_| None);
        assert_eq!(t.match_call("Bash", &json!({"command": "pwd"})).as_deref(), Some("c"));
        // Two identical calls are asked about in the order they were announced.
        assert_eq!(t.match_call("Bash", &json!({"command": "ls"})).as_deref(), Some("a"));
        assert_eq!(t.match_call("Bash", &json!({"command": "ls"})).as_deref(), Some("b"));
        assert_eq!(t.match_call("Bash", &json!({"command": "ls"})), None);
        assert_eq!(t.match_call("Edit", &json!({})), None);
    }
}
