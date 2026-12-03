//! The provider for OpenAI-compatible servers: `POST <endpoint>/chat/completions` with `stream: true`
//! and tools, answered as server-sent events (vLLM, Ollama, LM Studio and the OpenAI service do).

use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};

use crate::config::Config;
use crate::provider::*;

pub struct OpenAi {
    http: ureq::Agent,
    url: String,
    key: Option<String>,
    model: String,
    thinking: bool,
}

impl OpenAi {
    pub fn new(config: &Config) -> OpenAi {
        OpenAi {
            http: http_agent(),
            url: format!("{}/chat/completions", config.endpoint),
            key: config.key().map(str::to_owned),
            model: config.model.clone(),
            thinking: config.thinking,
        }
    }

    pub fn body(&self, system: &str, history: &[Msg], tools: &[ToolDef]) -> Value {
        let mut messages = vec![json!({"role": "system", "content": system})];
        for msg in history {
            messages.push(match msg {
                Msg::User(text) => json!({"role": "user", "content": text}),
                Msg::Assistant { text, calls } => {
                    let mut m = json!({"role": "assistant", "content": text});
                    if !calls.is_empty() {
                        m["tool_calls"] = calls
                            .iter()
                            .map(|c| {
                                json!({"id": c.id, "type": "function",
                                       "function": {"name": c.name, "arguments": c.arguments}})
                            })
                            .collect();
                    }
                    m
                }
                Msg::ToolResult { call_id, text, .. } => {
                    json!({"role": "tool", "tool_call_id": call_id, "content": text})
                }
            });
        }
        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "stream": true,
            "stream_options": {"include_usage": true},
        });
        if !tools.is_empty() {
            body["tools"] = tools
                .iter()
                .map(|t| {
                    json!({"type": "function", "function": {
                    "name": t.name, "description": t.description, "parameters": t.parameters}})
                })
                .collect();
            body["tool_choice"] = json!("auto");
        }
        if !self.thinking {
            body["chat_template_kwargs"] = json!({"enable_thinking": false});
        }
        body
    }
}

impl Provider for OpenAi {
    fn name(&self) -> &'static str {
        "openai"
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
        let mut headers = Vec::new();
        if let Some(key) = &self.key {
            headers.push(("Authorization", format!("Bearer {key}")));
        }
        let mut done = Completion::default();
        let mut partial: Vec<ToolCall> = Vec::new();
        let whole = post_stream(&self.http, &self.url, headers, payload, cancel, &mut |line| {
            let Some(data) = sse_data(line) else { return Ok(true) };
            if data == "[DONE]" {
                return Ok(false);
            }
            let chunk: Value =
                serde_json::from_str(data).map_err(|e| ChatError::Protocol(format!("a chunk is not JSON: {e}")))?;
            apply_chunk(&chunk, &mut done, &mut partial, on_delta)?;
            Ok(true)
        })?;
        if let Some(text) = whole {
            let value: Value =
                serde_json::from_str(&text).map_err(|e| ChatError::Protocol(format!("the answer is not JSON: {e}")))?;
            apply_whole(&value, &mut done, on_delta)?;
            return Ok(done);
        }
        done.tool_calls = partial.into_iter().filter(|c| !c.name.is_empty()).collect();
        for (i, call) in done.tool_calls.iter_mut().enumerate() {
            if call.id.is_empty() {
                call.id = format!("call_{i}");
            }
        }
        Ok(done)
    }
}

fn apply_usage(chunk: &Value, done: &mut Completion) {
    if let Some(u) = chunk.get("usage").filter(|u| u.is_object()) {
        done.usage = Some(Usage {
            prompt_tokens: u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0),
            completion_tokens: u.get("completion_tokens").and_then(Value::as_u64).unwrap_or(0),
        });
    }
}

fn server_error(chunk: &Value) -> Option<ChatError> {
    let error = chunk.get("error")?;
    let message = error.get("message").and_then(Value::as_str).or_else(|| error.as_str()).unwrap_or("an error");
    Some(ChatError::Protocol(format!("the server reported: {message}")))
}

fn apply_chunk(
    chunk: &Value,
    done: &mut Completion,
    partial: &mut Vec<ToolCall>,
    on_delta: &mut dyn FnMut(Delta<'_>),
) -> Result<(), ChatError> {
    if let Some(e) = server_error(chunk) {
        return Err(e);
    }
    apply_usage(chunk, done);
    let Some(choice) = chunk.get("choices").and_then(|c| c.get(0)) else { return Ok(()) };
    if let Some(reason) = text_of(choice, "finish_reason") {
        done.finish_reason = Some(reason.to_owned());
    }
    let Some(delta) = choice.get("delta") else { return Ok(()) };
    if let Some(t) = text_of(delta, "content") {
        done.content.push_str(t);
        on_delta(Delta::Content(t));
    }
    // vLLM and others name the thinking text differently.
    if let Some(t) = text_of(delta, "reasoning_content").or_else(|| text_of(delta, "reasoning")) {
        done.reasoning.push_str(t);
        on_delta(Delta::Reasoning(t));
    }
    if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let index = call.get("index").and_then(Value::as_u64).unwrap_or(partial.len().saturating_sub(1) as u64);
            while partial.len() <= index as usize {
                partial.push(ToolCall { id: String::new(), name: String::new(), arguments: String::new() });
            }
            let slot = &mut partial[index as usize];
            if let Some(id) = text_of(call, "id") {
                slot.id = id.to_owned();
            }
            if let Some(function) = call.get("function") {
                if let Some(name) = text_of(function, "name") {
                    slot.name.push_str(name);
                }
                if let Some(args) = function.get("arguments").and_then(Value::as_str) {
                    slot.arguments.push_str(args);
                }
            }
        }
    }
    Ok(())
}

/// A server that ignores `stream: true` answers with one `chat.completion` object.
fn apply_whole(value: &Value, done: &mut Completion, on_delta: &mut dyn FnMut(Delta<'_>)) -> Result<(), ChatError> {
    if let Some(e) = server_error(value) {
        return Err(e);
    }
    apply_usage(value, done);
    let choice = value.get("choices").and_then(|c| c.get(0)).ok_or_else(|| ChatError::Protocol("no choices".into()))?;
    done.finish_reason = text_of(choice, "finish_reason").map(str::to_owned);
    let message = choice.get("message").ok_or_else(|| ChatError::Protocol("no message".into()))?;
    if let Some(t) = text_of(message, "content") {
        done.content.push_str(t);
        on_delta(Delta::Content(t));
    }
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for (i, call) in calls.iter().enumerate() {
            let function = call.get("function").cloned().unwrap_or(Value::Null);
            let arguments = match function.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            done.tool_calls.push(ToolCall {
                id: text_of(call, "id").map_or_else(|| format!("call_{i}"), str::to_owned),
                name: text_of(&function, "name").unwrap_or("").to_owned(),
                arguments,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(chunks: &[&str]) -> (Completion, String) {
        let mut done = Completion::default();
        let mut partial = Vec::new();
        let mut seen = String::new();
        for c in chunks {
            let v: Value = serde_json::from_str(c).unwrap();
            apply_chunk(&v, &mut done, &mut partial, &mut |d| match d {
                Delta::Content(t) => seen.push_str(t),
                Delta::Reasoning(t) => seen.push_str(&format!("<think>{t}</think>")),
            })
            .unwrap();
        }
        done.tool_calls = partial;
        (done, seen)
    }

    #[test]
    fn text_and_thinking_deltas_are_told_apart() {
        let (done, seen) = feed(&[
            r#"{"choices":[{"delta":{"reasoning_content":"hm"}}]}"#,
            r#"{"choices":[{"delta":{"content":"Hel"}}]}"#,
            r#"{"choices":[{"delta":{"content":"lo"},"finish_reason":"stop"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":3}}"#,
        ]);
        assert_eq!(done.content, "Hello");
        assert_eq!(seen, "<think>hm</think>Hello");
        assert_eq!(done.finish_reason.as_deref(), Some("stop"));
        assert_eq!(done.usage, Some(Usage { prompt_tokens: 12, completion_tokens: 3 }));
    }

    #[test]
    fn tool_calls_arrive_in_pieces_and_are_joined_by_index() {
        let (done, _) = feed(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"read_file","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.rs\"}"}},{"index":1,"id":"b","function":{"name":"list_dir","arguments":"{}"}}]}}]}"#,
        ]);
        assert_eq!(done.tool_calls.len(), 2);
        assert_eq!(
            done.tool_calls[0],
            ToolCall { id: "a".into(), name: "read_file".into(), arguments: "{\"path\":\"a.rs\"}".into() }
        );
        assert_eq!(done.tool_calls[1].name, "list_dir");
    }

    #[test]
    fn a_whole_answer_is_read_like_a_stream() {
        let v: Value = serde_json::from_str(
            r#"{"choices":[{"finish_reason":"tool_calls","message":{"content":null,"tool_calls":[{"id":"x","function":{"name":"list_dir","arguments":{"path":"."}}}]}}],"usage":{"prompt_tokens":5,"completion_tokens":1}}"#,
        )
        .unwrap();
        let mut done = Completion::default();
        apply_whole(&v, &mut done, &mut |_| {}).unwrap();
        assert_eq!(done.tool_calls[0].name, "list_dir");
        assert_eq!(done.tool_calls[0].arguments, r#"{"path":"."}"#);
        assert_eq!(done.usage.unwrap().prompt_tokens, 5);
    }

    #[test]
    fn an_error_object_in_the_stream_fails_the_request() {
        let v: Value = serde_json::from_str(r#"{"error":{"message":"context length exceeded"}}"#).unwrap();
        let err = apply_chunk(&v, &mut Completion::default(), &mut Vec::new(), &mut |_| {}).unwrap_err();
        assert!(err.to_string().contains("context length exceeded"));
    }

    #[test]
    fn the_request_carries_the_history_and_the_tools() {
        let client = OpenAi::new(&Config::new("http://192.0.2.1/v1", "m"));
        let tools =
            [ToolDef { name: "list_dir", description: "d", parameters: json!({"type": "object", "properties": {}}) }];
        let history = [
            Msg::User("hi".into()),
            Msg::Assistant {
                text: String::new(),
                calls: vec![ToolCall { id: "c1".into(), name: "list_dir".into(), arguments: "{}".into() }],
            },
            Msg::ToolResult { call_id: "c1".into(), name: "list_dir".into(), text: "a.rs".into(), error: false },
        ];
        let body = client.body("be brief", &history, &tools);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][2]["tool_calls"][0]["function"]["name"], "list_dir");
        assert_eq!(body["messages"][3]["tool_call_id"], "c1");
        assert_eq!(body["tools"][0]["function"]["name"], "list_dir");
        assert!(client.body("s", &history, &[]).get("tools").is_none());
    }
}
