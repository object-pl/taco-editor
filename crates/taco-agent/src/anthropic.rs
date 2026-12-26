//! The provider for the Anthropic Messages API: `POST <endpoint>/messages` with `stream: true` and
//! tools. The history goes out as `user` and `assistant` messages with `text`, `tool_use` and
//! `tool_result` blocks; the answer comes back as server-sent events (`message_start`,
//! `content_block_start`, `content_block_delta`, `message_delta`, `message_stop`).
//!
//! Extended thinking is not requested, so the answer holds no thinking blocks to send back.
//!
//! Prompt caching is on by default: the stable prefix (the system prompt and the tool definitions)
//! gets `cache_control: {"type": "ephemeral"}`, so later requests of a long conversation read it
//! from the provider's cache. The conversation history stays uncached, and `--no-prompt-cache`
//! turns the markers off. A prefix shorter than the model's minimum (512 to 4096 tokens, depending
//! on the model) is not cached; the API reports no error then.

use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};

use crate::config::Config;
use crate::provider::*;

/// The API version header the Messages API wants on every request.
const VERSION: &str = "2023-06-01";

pub struct Anthropic {
    http: ureq::Agent,
    url: String,
    key: String,
    model: String,
    max_tokens: usize,
    prompt_cache: bool,
}

impl Anthropic {
    pub fn new(config: &Config) -> Result<Anthropic, String> {
        let key = config.key().ok_or_else(|| {
            format!("the Anthropic provider needs an API key in the environment variable {}", config.key_env)
        })?;
        Ok(Anthropic {
            http: http_agent(),
            url: format!("{}/messages", config.endpoint),
            key: key.to_owned(),
            model: config.model.clone(),
            max_tokens: config.max_output_tokens,
            prompt_cache: config.prompt_cache,
        })
    }

    pub fn body(&self, system: &str, history: &[Msg], tools: &[ToolDef]) -> Value {
        let mut messages: Vec<Value> = Vec::new();
        // Consecutive entries of one role are one message: the results of several tool calls come back together.
        let mut push = |role: &str, blocks: Vec<Value>| {
            if let Some(last) = messages.last_mut()
                && last["role"] == role
                && let Some(content) = last["content"].as_array_mut()
            {
                content.extend(blocks);
                return;
            }
            messages.push(json!({"role": role, "content": blocks}));
        };
        for msg in history {
            match msg {
                Msg::User(text) => push("user", vec![json!({"type": "text", "text": text})]),
                Msg::Assistant { text, calls } => {
                    let mut blocks = Vec::new();
                    if !text.trim().is_empty() {
                        blocks.push(json!({"type": "text", "text": text}));
                    }
                    for c in calls {
                        let input: Value = serde_json::from_str(&c.arguments)
                            .ok()
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({}));
                        blocks.push(json!({"type": "tool_use", "id": c.id, "name": c.name, "input": input}));
                    }
                    if blocks.is_empty() {
                        blocks.push(json!({"type": "text", "text": "(no output)"}));
                    }
                    push("assistant", blocks);
                }
                Msg::ToolResult { call_id, text, error, .. } => {
                    let mut block = json!({"type": "tool_result", "tool_use_id": call_id, "content": text});
                    if *error {
                        block["is_error"] = json!(true);
                    }
                    push("user", vec![block]);
                }
            }
        }
        // A cache breakpoint on the system block caches the system prompt; the one on the last tool
        // covers the definitions before it. Both stay the same between turns.
        let system = if self.prompt_cache {
            json!([{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}])
        } else {
            json!(system)
        };
        let mut body = json!({
            "model": self.model,
            "max_tokens": self.max_tokens,
            "system": system,
            "messages": messages,
            "stream": true,
        });
        if !tools.is_empty() {
            let mut definitions: Vec<Value> = tools
                .iter()
                .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.parameters}))
                .collect();
            if self.prompt_cache
                && let Some(last) = definitions.last_mut()
            {
                last["cache_control"] = json!({"type": "ephemeral"});
            }
            body["tools"] = Value::Array(definitions);
        }
        body
    }
}

impl Provider for Anthropic {
    fn name(&self) -> &'static str {
        "anthropic"
    }

    fn chat(
        &self,
        system: &str,
        history: &[Msg],
        tools: &[ToolDef],
        cancel: &AtomicBool,
        on_delta: &mut dyn FnMut(Delta<'_>),
    ) -> Result<Completion, ChatError> {
        let payload = self.body(system, history, tools).to_string();
        let headers = vec![("x-api-key", self.key.clone()), ("anthropic-version", VERSION.to_owned())];
        let mut stream = Stream::default();
        let whole = post_stream(&self.http, &self.url, headers, payload, cancel, &mut |line| {
            let Some(data) = sse_data(line) else { return Ok(true) };
            let event: Value =
                serde_json::from_str(data).map_err(|e| ChatError::Protocol(format!("an event is not JSON: {e}")))?;
            stream.apply(&event, on_delta)
        })?;
        if let Some(text) = whole {
            let value: Value =
                serde_json::from_str(&text).map_err(|e| ChatError::Protocol(format!("the answer is not JSON: {e}")))?;
            return whole_answer(&value, on_delta);
        }
        Ok(stream.finish())
    }
}

#[derive(Default)]
struct Block {
    tool: bool,
    id: String,
    name: String,
    json: String,
}

#[derive(Default)]
struct Stream {
    done: Completion,
    blocks: Vec<Block>,
    usage: Usage,
    seen_usage: bool,
}

impl Stream {
    /// `Ok(false)` after `message_stop`.
    fn apply(&mut self, event: &Value, on_delta: &mut dyn FnMut(Delta<'_>)) -> Result<bool, ChatError> {
        match text_of(event, "type").unwrap_or("") {
            "message_start" => {
                if let Some(u) = event.get("message").and_then(|m| m.get("usage")) {
                    self.usage = usage_of(u);
                    self.seen_usage = true;
                }
            }
            "content_block_start" => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                while self.blocks.len() <= index {
                    self.blocks.push(Block::default());
                }
                if let Some(block) = event.get("content_block")
                    && text_of(block, "type") == Some("tool_use")
                {
                    let slot = &mut self.blocks[index];
                    slot.tool = true;
                    slot.id = text_of(block, "id").unwrap_or("").to_owned();
                    slot.name = text_of(block, "name").unwrap_or("").to_owned();
                }
            }
            "content_block_delta" => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let Some(delta) = event.get("delta") else { return Ok(true) };
                match text_of(delta, "type").unwrap_or("") {
                    "text_delta" => {
                        if let Some(t) = text_of(delta, "text") {
                            self.done.content.push_str(t);
                            on_delta(Delta::Content(t));
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = text_of(delta, "thinking") {
                            self.done.reasoning.push_str(t);
                            on_delta(Delta::Reasoning(t));
                        }
                    }
                    "input_json_delta" => {
                        if let (Some(t), Some(slot)) =
                            (delta.get("partial_json").and_then(Value::as_str), self.blocks.get_mut(index))
                        {
                            slot.json.push_str(t);
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(reason) = event.get("delta").and_then(|d| text_of(d, "stop_reason")) {
                    self.done.finish_reason = Some(reason.to_owned());
                }
                if let Some(n) = event.get("usage").and_then(|u| u.get("output_tokens")).and_then(Value::as_u64) {
                    self.usage.completion_tokens = n;
                    self.seen_usage = true;
                }
            }
            "message_stop" => return Ok(false),
            "error" => {
                let error = event.get("error").unwrap_or(event);
                let kind = text_of(error, "type").unwrap_or("error");
                let message = text_of(error, "message").unwrap_or("");
                return Err(ChatError::Protocol(format!("the server reported {kind}: {message}")));
            }
            // `ping` and block ends carry nothing the loop needs.
            _ => {}
        }
        Ok(true)
    }

    fn finish(mut self) -> Completion {
        self.done.tool_calls = self
            .blocks
            .into_iter()
            .filter(|b| b.tool && !b.name.is_empty())
            .map(|b| ToolCall {
                id: b.id,
                name: b.name,
                arguments: if b.json.trim().is_empty() { "{}".into() } else { b.json },
            })
            .collect();
        if self.seen_usage {
            self.done.usage = Some(self.usage);
        }
        self.done
    }
}

/// `input_tokens` counts only what was not cached; tokens written to or read from the cache are
/// prompt tokens of the request too.
fn usage_of(u: &Value) -> Usage {
    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    Usage {
        prompt_tokens: n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens"),
        completion_tokens: n("output_tokens"),
    }
}

/// A server that ignores `stream: true` answers with one `message` object.
fn whole_answer(value: &Value, on_delta: &mut dyn FnMut(Delta<'_>)) -> Result<Completion, ChatError> {
    if text_of(value, "type") == Some("error") {
        let message = value.get("error").and_then(|e| text_of(e, "message")).unwrap_or("an error");
        return Err(ChatError::Protocol(format!("the server reported: {message}")));
    }
    let blocks =
        value.get("content").and_then(Value::as_array).ok_or_else(|| ChatError::Protocol("no content".into()))?;
    let mut done =
        Completion { finish_reason: text_of(value, "stop_reason").map(str::to_owned), ..Completion::default() };
    for block in blocks {
        match text_of(block, "type") {
            Some("text") => {
                if let Some(t) = text_of(block, "text") {
                    done.content.push_str(t);
                    on_delta(Delta::Content(t));
                }
            }
            Some("tool_use") => done.tool_calls.push(ToolCall {
                id: text_of(block, "id").unwrap_or("").to_owned(),
                name: text_of(block, "name").unwrap_or("").to_owned(),
                arguments: block.get("input").map_or_else(|| "{}".to_owned(), Value::to_string),
            }),
            _ => {}
        }
    }
    if let Some(u) = value.get("usage") {
        done.usage = Some(usage_of(u));
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(list: &[&str]) -> (Completion, String) {
        let mut stream = Stream::default();
        let mut seen = String::new();
        for e in list {
            let v: Value = serde_json::from_str(e).unwrap();
            let more = stream
                .apply(&v, &mut |d| match d {
                    Delta::Content(t) => seen.push_str(t),
                    Delta::Reasoning(t) => seen.push_str(&format!("<think>{t}</think>")),
                })
                .unwrap();
            if !more {
                break;
            }
        }
        (stream.finish(), seen)
    }

    #[test]
    fn text_and_a_tool_use_block_stream_in_pieces() {
        let (done, seen) = events(&[
            r#"{"type":"message_start","message":{"usage":{"input_tokens":25,"output_tokens":1}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Let me "}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"look."}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"read_file","input":{}}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"a.rs\"}"}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":42}}"#,
            r#"{"type":"message_stop"}"#,
        ]);
        assert_eq!(seen, "Let me look.");
        assert_eq!(done.content, "Let me look.");
        assert_eq!(done.finish_reason.as_deref(), Some("tool_use"));
        assert_eq!(done.tool_calls.len(), 1);
        assert_eq!(done.tool_calls[0].id, "toolu_1");
        assert_eq!(done.tool_calls[0].arguments, "{\"path\":\"a.rs\"}");
        assert_eq!(done.usage, Some(Usage { prompt_tokens: 25, completion_tokens: 42 }));
    }

    #[test]
    fn a_tool_without_arguments_gets_an_empty_object() {
        let (done, _) = events(&[
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t","name":"list_dir","input":{}}}"#,
            r#"{"type":"message_stop"}"#,
        ]);
        assert_eq!(done.tool_calls[0].arguments, "{}");
    }

    #[test]
    fn an_error_event_fails_the_request_with_its_type() {
        let v: Value =
            serde_json::from_str(r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#)
                .unwrap();
        let err = Stream::default().apply(&v, &mut |_| {}).unwrap_err();
        assert!(err.to_string().contains("overloaded_error"));
    }

    #[test]
    fn a_whole_message_is_read_like_a_stream() {
        let v: Value = serde_json::from_str(
            r#"{"type":"message","stop_reason":"tool_use","content":[{"type":"text","text":"ok"},{"type":"tool_use","id":"t1","name":"list_dir","input":{"path":"."}}],"usage":{"input_tokens":7,"output_tokens":2}}"#,
        )
        .unwrap();
        let done = whole_answer(&v, &mut |_| {}).unwrap();
        assert_eq!(done.content, "ok");
        assert_eq!(done.tool_calls[0].arguments, r#"{"path":"."}"#);
        assert_eq!(done.usage.unwrap().prompt_tokens, 7);
    }

    fn client() -> Anthropic {
        let config = Config::new("https://api.example.com/v1", "claude-sonnet-5-5").with_key(Some("fake-key".into()));
        Anthropic::new(&config).unwrap()
    }

    #[test]
    fn tool_results_go_back_as_one_user_message_of_tool_result_blocks() {
        let history = [
            Msg::User("go".into()),
            Msg::Assistant {
                text: "two calls".into(),
                calls: vec![
                    ToolCall { id: "a".into(), name: "read_file".into(), arguments: r#"{"path":"x"}"#.into() },
                    ToolCall { id: "b".into(), name: "list_dir".into(), arguments: "not json".into() },
                ],
            },
            Msg::ToolResult { call_id: "a".into(), name: "read_file".into(), text: "1\tfn x()".into(), error: false },
            Msg::ToolResult { call_id: "b".into(), name: "list_dir".into(), text: "failed".into(), error: true },
        ];
        let tools = [ToolDef { name: "list_dir", description: "d", parameters: json!({"type": "object"}) }];
        let body = client().body("system text", &history, &tools);
        assert_eq!(body["system"][0]["text"], "system text");
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_tokens"], 8192);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["content"][0]["type"], "text");
        assert_eq!(messages[1]["content"][1]["type"], "tool_use");
        assert_eq!(messages[1]["content"][1]["input"]["path"], "x");
        // Arguments that are not JSON become an empty object, which the API requires to be an object.
        assert_eq!(messages[1]["content"][2]["input"], json!({}));
        let results = messages[2]["content"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(results[0]["tool_use_id"], "a");
        assert!(results[0].get("is_error").is_none());
        assert_eq!(results[1]["is_error"], true);
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
    }

    #[test]
    fn a_missing_key_is_refused_at_start() {
        let config = Config::new("https://api.example.com/v1", "m");
        assert!(Anthropic::new(&config).err().unwrap().contains("API key"));
    }

    fn tools() -> Vec<ToolDef> {
        vec![
            ToolDef { name: "read_file", description: "read", parameters: json!({"type": "object"}) },
            ToolDef { name: "list_dir", description: "list", parameters: json!({"type": "object", "properties": {}}) },
        ]
    }

    fn config_without_cache() -> Config {
        let args: Vec<String> = ["--provider", "anthropic", "--no-prompt-cache", "--key-env", "TEST_KEY"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let lookup = |name: &str| (name == "TEST_KEY").then(|| "fake-key".to_owned());
        match Config::parse(&args, &lookup).unwrap() {
            crate::config::Parsed::Run(config) => config,
            crate::config::Parsed::Print(_) => panic!("expected a runnable config"),
        }
    }

    #[test]
    fn prompt_caching_marks_the_system_block_and_the_last_tool() {
        let history = [Msg::User("hello".into())];
        let body = client().body("system text", &history, &tools());
        assert_eq!(
            body["system"],
            json!([{"type": "text", "text": "system text", "cache_control": {"type": "ephemeral"}}])
        );
        let listed = body["tools"].as_array().unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed[0].get("cache_control").is_none());
        // One breakpoint on the last tool caches the whole tools prefix.
        assert_eq!(listed[1]["cache_control"], json!({"type": "ephemeral"}));
        // Conversation messages are never marked.
        assert!(!body["messages"].to_string().contains("cache_control"));
    }

    #[test]
    fn cached_prompt_tokens_count_as_prompt_tokens_in_both_answer_forms() {
        let usage =
            r#"{"input_tokens":7,"cache_read_input_tokens":2000,"cache_creation_input_tokens":300,"output_tokens":5}"#;
        let start = format!(r#"{{"type":"message_start","message":{{"usage":{usage}}}}}"#);
        let (streamed, _) = events(&[&start, r#"{"type":"message_stop"}"#]);
        let whole: Value =
            serde_json::from_str(&format!(r#"{{"type":"message","content":[],"usage":{usage}}}"#)).unwrap();
        let whole = whole_answer(&whole, &mut |_| {}).unwrap();
        for usage in [streamed.usage.unwrap(), whole.usage.unwrap()] {
            assert_eq!(usage.prompt_tokens, 2307);
            assert_eq!(usage.completion_tokens, 5);
        }
    }

    #[test]
    fn prompt_caching_still_marks_the_system_without_tools() {
        let body = client().body("system text", &[], &[]);
        assert_eq!(body["system"][0]["cache_control"], json!({"type": "ephemeral"}));
        assert!(body.get("tools").is_none());
    }

    #[test]
    fn no_prompt_cache_leaves_the_body_exactly_as_before() {
        let config = config_without_cache();
        assert!(!config.prompt_cache);
        let client = Anthropic::new(&config).unwrap();
        let history = [
            Msg::User("go".into()),
            Msg::Assistant {
                text: "calling".into(),
                calls: vec![ToolCall { id: "a".into(), name: "read_file".into(), arguments: r#"{"path":"x"}"#.into() }],
            },
        ];
        let body = client.body("system text", &history, &tools());
        assert_eq!(body["system"], "system text");
        assert_eq!(body["model"], "claude-sonnet-5-5");
        assert_eq!(body["max_tokens"], 8192);
        assert_eq!(body["stream"], true);
        assert_eq!(
            body["tools"],
            json!([
                {"name": "read_file", "description": "read", "input_schema": {"type": "object"}},
                {"name": "list_dir", "description": "list", "input_schema": {"type": "object", "properties": {}}}
            ])
        );
        assert_eq!(
            body["messages"],
            json!([
                {"role": "user", "content": [{"type": "text", "text": "go"}]},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "calling"},
                    {"type": "tool_use", "id": "a", "name": "read_file", "input": {"path": "x"}}
                ]}
            ])
        );
        assert!(!body.to_string().contains("cache_control"));
    }

    #[test]
    fn cache_only_changes_the_system_and_tools_shape() {
        let history = [Msg::User("go".into())];
        let tools = tools();
        let cached = client().body("system text", &history, &tools);
        let plain_handle = Anthropic::new(&config_without_cache()).unwrap();
        let plain = plain_handle.body("system text", &history, &tools);
        assert_eq!(cached["model"], plain["model"]);
        assert_eq!(cached["max_tokens"], plain["max_tokens"]);
        assert_eq!(cached["stream"], plain["stream"]);
        assert_eq!(cached["messages"], plain["messages"]);
        assert_eq!(cached["system"][0]["text"], plain["system"]);
        for (i, tool) in plain["tools"].as_array().unwrap().iter().enumerate() {
            let mut copy = cached["tools"][i].clone();
            copy.as_object_mut().unwrap().remove("cache_control");
            assert_eq!(&copy, tool);
        }
    }
}
