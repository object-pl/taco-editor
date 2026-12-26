//! The agent loop: send the history to the model, run the tool calls it asks for, send the results
//! back, and repeat until the model answers without a call, the step limit is reached or the turn is
//! cancelled.
//!
//! The loop talks to the client through [`Events`] and to the user through the [`Approver`] of the
//! tools, so it runs the same way in the ACP server and in the tests.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::Config;
use crate::context;
use crate::provider::*;
use crate::tools::{self, Approver, Described, ToolCtx};

/// What the loop tells the client while a turn runs.
pub trait Events: Sync {
    fn message(&self, text: &str);
    fn thought(&self, text: &str);
    fn tool_call(&self, id: &str, call: &Described);
    fn tool_update(&self, id: &str, status: &str);
    /// Tokens in the context now and the size of the window.
    fn usage(&self, used: u64, size: u64);
}

pub struct Turn<'a> {
    pub provider: &'a dyn Provider,
    pub config: &'a Config,
    pub root: &'a Path,
    pub events: &'a dyn Events,
    pub approver: &'a dyn Approver,
    pub cancel: &'a AtomicBool,
    pub present_mcp_url: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    EndTurn,
    Cancelled,
    /// The step limit was reached with the model still asking for tools.
    MaxTurnRequests,
}

#[derive(Debug)]
pub struct TurnEnd {
    pub stop: Stop,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

pub struct Session {
    pub history: Vec<Msg>,
    system: String,
    tools: Vec<ToolDef>,
}

const NO_TOOLS: &str = "\n\nThis model server does not accept tool calls, so in this session you cannot read or change files or run \
commands. Answer from the conversation alone, and say so when a task needs the project's files.";

pub fn system_prompt(root: &Path, project_notes: Option<&str>) -> String {
    let mut text = format!(
        "You are Taco's coding agent. You work in the project folder {} on a git branch of your own; the user reviews your \
changes before they are merged.\n\n\
- Look before you change: use list_dir, search_text and read_file first.\n\
- Make the smallest change that does the task. Edit with edit_file, copying the old text exactly from the file; use create_file only for new files.\n\
- Run a command (a build, the tests) only when the task needs it. The user has to allow each command. Never use a command to read or write files.\n\
- When the user rejects an edit or a command, do not try to get around it. Say what you would do instead.\n\
- When you are done, say in a few plain sentences what you changed and what you did not check.",
        root.display()
    );
    if let Some(notes) = project_notes.filter(|n| !n.trim().is_empty()) {
        text.push_str("\n\nNotes from the project (AGENTS.md):\n");
        text.push_str(notes);
    }
    text
}

impl Session {
    pub fn new(system: String) -> Session {
        Self::new_with_present(system, false)
    }

    pub fn new_with_present(system: String, include_present: bool) -> Session {
        Session { history: Vec::new(), system, tools: tools::definitions_with_present(include_present) }
    }

    pub fn has_tools(&self) -> bool {
        !self.tools.is_empty()
    }

    fn fixed_tokens(&self) -> usize {
        let tools: usize =
            self.tools.iter().map(|t| t.description.len() + t.parameters.to_string().len() + t.name.len()).sum();
        (self.system.len() + tools) / 3
    }
}

/// Batches the small pieces a model streams into messages the client can show without a flood of
/// events: one message per 150 ms or 160 characters.
struct Batcher<'a> {
    events: &'a dyn Events,
    text: String,
    thought: bool,
    /// A `<tool_call>` tag began: the rest of the answer is a call written as text, not for the client.
    hidden: bool,
    since: Instant,
}

const CALL_TAG: &str = "<tool_call>";

impl<'a> Batcher<'a> {
    fn new(events: &'a dyn Events) -> Self {
        Batcher { events, text: String::new(), thought: false, hidden: false, since: Instant::now() }
    }

    fn push(&mut self, thought: bool, piece: &str) {
        if thought != self.thought {
            self.flush(true);
            self.thought = thought;
        }
        if self.hidden && !thought {
            return;
        }
        self.text.push_str(piece);
        if !thought && let Some(at) = self.text.find(CALL_TAG) {
            self.text.truncate(at);
            self.hidden = true;
            self.flush(true);
            return;
        }
        if self.text.len() >= 160 || self.since.elapsed() >= Duration::from_millis(150) {
            self.flush(false);
        }
    }

    /// Sends what is buffered. Unless `all`, a tail that could be the start of the call tag stays back.
    fn flush(&mut self, all: bool) {
        let mut keep = 0;
        if !all && !self.thought && !self.hidden {
            keep = (1..CALL_TAG.len()).rev().find(|&n| self.text.ends_with(&CALL_TAG[..n])).unwrap_or(0);
        }
        let send = self.text.len() - keep;
        if send > 0 {
            let text: String = self.text.drain(..send).collect();
            if self.thought {
                self.events.thought(&text);
            } else {
                self.events.message(&text);
            }
        }
        self.since = Instant::now();
    }
}

/// A server that does not accept tools says so with a 400 or 422 that mentions them. One that refuses
/// the cache marker names `tools.N.cache_control`; it can call tools, so that error is shown instead.
fn rejects_tools(e: &ChatError) -> bool {
    let ChatError::Http { status: 400 | 422, body } = e else { return false };
    let body = body.to_ascii_lowercase();
    body.contains("tool") && !body.contains("cache_control")
}

/// Some servers hand the model's tool call back as text between `<tool_call>` tags (the Hermes format
/// that Qwen models write) instead of as a structured call. The calls are taken out of the text.
pub fn text_calls(content: &str) -> (String, Vec<ToolCall>) {
    const OPEN: &str = "<tool_call>";
    const CLOSE: &str = "</tool_call>";
    let mut rest = content;
    let mut kept = String::new();
    let mut calls = Vec::new();
    while let Some(start) = rest.find(OPEN) {
        kept.push_str(&rest[..start]);
        let after = &rest[start + OPEN.len()..];
        let (body, next) = match after.find(CLOSE) {
            Some(end) => (&after[..end], &after[end + CLOSE.len()..]),
            None => (after, ""),
        };
        if let Ok(value) = serde_json::from_str::<Value>(body.trim())
            && let Some(name) = value.get("name").and_then(Value::as_str)
        {
            let arguments = match value.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => "{}".to_owned(),
            };
            calls.push(ToolCall { id: format!("text_call_{}", calls.len()), name: name.to_owned(), arguments });
        } else {
            kept.push_str(&rest[start..start + OPEN.len() + body.len()]);
        }
        rest = next;
    }
    kept.push_str(rest);
    (kept.trim().to_owned(), calls)
}

pub fn run_turn(session: &mut Session, prompt: &str, turn: &Turn<'_>) -> Result<TurnEnd, ChatError> {
    session.history.push(Msg::User(prompt.to_owned()));
    let mut end = TurnEnd { stop: Stop::EndTurn, input_tokens: 0, output_tokens: 0 };
    let hidden = [turn.config.key_env.clone(), "TACO_AGENT_KEY".to_owned()];
    let mut steps = 0;
    while steps < turn.config.max_steps {
        if turn.cancel.load(Ordering::Relaxed) {
            end.stop = Stop::Cancelled;
            return Ok(end);
        }
        let budget = turn.config.context_tokens * 3 / 4;
        let fixed = session.fixed_tokens();
        context::fit(&mut session.history, budget, fixed);

        let mut batch = Batcher::new(turn.events);
        let answer =
            turn.provider.chat(&session.system, &session.history, &session.tools, turn.cancel, &mut |d| match d {
                Delta::Content(t) => batch.push(false, t),
                Delta::Reasoning(t) => batch.push(true, t),
            });
        batch.flush(true);
        let mut done = match answer {
            Ok(done) => done,
            Err(ChatError::Cancelled) => {
                end.stop = Stop::Cancelled;
                return Ok(end);
            }
            Err(e) if session.has_tools() && rejects_tools(&e) => {
                // A model without tool calling can still answer questions.
                session.tools.clear();
                session.system.push_str(NO_TOOLS);
                turn.events.message("(The model server does not accept tool calls. This session continues without tools, so the agent can answer but cannot read, edit or run anything.)\n");
                continue;
            }
            Err(e) => return Err(e),
        };
        steps += 1;
        let usage = done.usage.unwrap_or_else(|| Usage {
            prompt_tokens: context::estimate(&session.history, session.fixed_tokens()) as u64,
            completion_tokens: (done.content.len() / 3) as u64,
        });
        end.input_tokens += usage.prompt_tokens;
        end.output_tokens += usage.completion_tokens;
        turn.events.usage(usage.prompt_tokens + usage.completion_tokens, turn.config.context_tokens as u64);

        if done.tool_calls.is_empty() && session.has_tools() && done.content.contains("<tool_call>") {
            let (text, calls) = text_calls(&done.content);
            done.content = text;
            done.tool_calls = calls;
        }
        session.history.push(Msg::Assistant { text: done.content.clone(), calls: done.tool_calls.clone() });
        if done.tool_calls.is_empty() {
            if matches!(done.finish_reason.as_deref(), Some("length" | "max_tokens")) {
                turn.events.message("\n(The answer stopped at the model's output limit.)\n");
            }
            return Ok(end);
        }

        let mut calls = done.tool_calls.into_iter();
        for call in calls.by_ref() {
            let (text, ok, cancelled) = run_call(&call, turn, &hidden);
            session.history.push(Msg::ToolResult { call_id: call.id, name: call.name, text, error: !ok });
            if cancelled {
                // The rest of the calls get a result too, so the history stays valid for a later turn.
                for rest in calls.by_ref() {
                    session.history.push(Msg::ToolResult {
                        call_id: rest.id,
                        name: rest.name,
                        text: "cancelled before it ran".into(),
                        error: true,
                    });
                }
                end.stop = Stop::Cancelled;
                return Ok(end);
            }
        }
    }
    end.stop = Stop::MaxTurnRequests;
    Ok(end)
}

/// Runs one call and tells the client about it. Returns the text for the model, whether it worked and
/// whether the turn was cancelled meanwhile.
fn run_call(call: &ToolCall, turn: &Turn<'_>, hidden: &[String]) -> (String, bool, bool) {
    let arguments = if call.arguments.trim().is_empty() { "{}" } else { call.arguments.as_str() };
    let args: Value = match serde_json::from_str(arguments) {
        Ok(v @ Value::Object(_)) => v,
        Ok(_) => {
            return ("The arguments have to be one JSON object.".to_owned(), false, false);
        }
        Err(e) => {
            return (format!("The arguments are not valid JSON ({e}). Send them as one JSON object."), false, false);
        }
    };
    turn.events.tool_call(&call.id, &tools::describe(turn.root, &call.name, &args));
    let ctx = ToolCtx {
        root: turn.root,
        approver: turn.approver,
        cancel: turn.cancel,
        command_timeout: turn.config.command_timeout,
        hidden_env: hidden,
        present_mcp_url: turn.present_mcp_url,
    };
    let result = tools::execute(&call.id, &call.name, &args, &ctx);
    turn.events.tool_update(&call.id, if result.ok { "completed" } else { "failed" });
    (result.text, result.ok, result.cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_written_as_text_is_taken_out_of_the_answer() {
        let (text, calls) = text_calls(
            "I will look.\n<tool_call>\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.rs\"}}\n</tool_call>",
        );
        assert_eq!(text, "I will look.");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments, "{\"path\":\"a.rs\"}");
    }

    #[test]
    fn two_text_calls_and_a_broken_one() {
        let (text, calls) = text_calls(
            "<tool_call>{\"name\":\"list_dir\",\"arguments\":{}}</tool_call><tool_call>{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"x\\\"}\"}</tool_call>and <tool_call>not json</tool_call>",
        );
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].arguments, "{\"path\":\"x\"}");
        assert!(text.contains("not json"), "{text}");
    }

    struct Collect(std::sync::Mutex<String>);
    impl Events for Collect {
        fn message(&self, text: &str) {
            self.0.lock().unwrap().push_str(text);
        }
        fn thought(&self, _: &str) {}
        fn tool_call(&self, _: &str, _: &Described) {}
        fn tool_update(&self, _: &str, _: &str) {}
        fn usage(&self, _: u64, _: u64) {}
    }

    #[test]
    fn a_call_written_as_text_never_reaches_the_client_even_when_the_tag_is_split() {
        let seen = Collect(Default::default());
        let mut batch = Batcher::new(&seen);
        for piece in ["Looking at ", "it. <to", "ol_", "call>{\"name\":", "\"list_dir\"}</tool_call>"] {
            batch.push(false, piece);
        }
        batch.flush(true);
        assert_eq!(seen.0.lock().unwrap().as_str(), "Looking at it. ");
        // A tail that only looks like the tag is sent in the end.
        let seen = Collect(Default::default());
        let mut batch = Batcher::new(&seen);
        batch.push(false, "a <tool");
        batch.flush(true);
        assert_eq!(seen.0.lock().unwrap().as_str(), "a <tool");
    }

    #[test]
    fn only_a_400_that_mentions_tools_means_no_tool_calling() {
        let tools =
            ChatError::Http { status: 400, body: "\"auto\" tool choice requires --enable-auto-tool-choice".into() };
        assert!(rejects_tools(&tools));
        assert!(!rejects_tools(&ChatError::Http { status: 400, body: "context length exceeded".into() }));
        assert!(!rejects_tools(&ChatError::Http { status: 500, body: "tool".into() }));
        assert!(!rejects_tools(&ChatError::Transport("tool".into())));
    }

    #[test]
    fn the_system_prompt_names_the_folder_and_carries_the_project_notes() {
        let text = system_prompt(Path::new("/work/demo"), Some("Run cargo fmt."));
        assert!(text.contains("/work/demo") && text.contains("Run cargo fmt."));
        assert!(!system_prompt(Path::new("/w"), None).contains("AGENTS.md"));
    }
}
