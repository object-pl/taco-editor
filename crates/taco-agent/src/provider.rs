//! What a model provider has to offer the agent loop, and what the providers share: the neutral
//! message history, the answer of one request and the streaming HTTP exchange.
//!
//! A provider turns the history into its own wire format (OpenAI chat completions or the Anthropic
//! Messages API), streams the answer and returns it as a [`Completion`]. The loop in
//! [`crate::session`] knows nothing about either wire format.
//!
//! The exchange runs on its own thread and hands lines to the caller over a channel. The caller
//! waits with a short timeout and looks at the cancel flag between lines, so a cancel ends the wait
//! at once. When it does, the channel is dropped, the thread stops at the next line and closes the
//! connection, and the server stops generating. The HTTP agent has no proxy: nothing but the
//! endpoint is contacted.

use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use serde_json::Value;

/// One entry of the conversation, as the loop keeps it. The system prompt is not part of it.
#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    User(String),
    Assistant {
        text: String,
        calls: Vec<ToolCall>,
    },
    /// The answer to one tool call of the assistant before it. `error` marks a failure.
    ToolResult {
        call_id: String,
        name: String,
        text: String,
        error: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// The JSON text the model wrote; it may be invalid.
    pub arguments: String,
}

/// A tool as the model is told about it; `parameters` is a JSON schema.
#[derive(Clone, Debug)]
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

#[derive(Debug, Default)]
pub struct Completion {
    pub content: String,
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    /// As the provider names it (`stop`, `tool_calls`, `length`, `end_turn`, `max_tokens`, ...).
    pub finish_reason: Option<String>,
    pub usage: Option<Usage>,
}

pub enum Delta<'a> {
    Content(&'a str),
    Reasoning(&'a str),
}

#[derive(Debug)]
pub enum ChatError {
    /// The caller's cancel flag went up while the answer was coming.
    Cancelled,
    /// The server answered with a status other than 2xx.
    Http { status: u16, body: String },
    /// No connection, or the connection ended in the middle of an answer.
    Transport(String),
    /// The server answered with something that is not what the API describes.
    Protocol(String),
}

impl std::fmt::Display for ChatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChatError::Cancelled => write!(f, "cancelled"),
            ChatError::Http { status, body } => {
                let body: String = body.chars().take(400).collect();
                write!(f, "the model server answered HTTP {status}: {body}")
            }
            ChatError::Transport(why) => write!(f, "the model server could not be reached: {why}"),
            ChatError::Protocol(why) => write!(f, "the model server sent something unexpected: {why}"),
        }
    }
}

pub trait Provider: Send + Sync {
    fn name(&self) -> &'static str;

    /// One request. `tools` may be empty (a model without tool calling). `on_delta` gets the text as
    /// it arrives.
    fn chat(
        &self,
        system: &str,
        history: &[Msg],
        tools: &[ToolDef],
        cancel: &AtomicBool,
        on_delta: &mut dyn FnMut(Delta<'_>),
    ) -> Result<Completion, ChatError>;
}

pub(crate) fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        // Only the endpoint is ever contacted, whatever the environment says about proxies.
        .proxy(None)
        .timeout_connect(Some(Duration::from_secs(15)))
        // A long context takes minutes to read before the first token.
        .timeout_recv_response(Some(Duration::from_secs(900)))
        .timeout_recv_body(Some(Duration::from_secs(1800)))
        .build()
        .new_agent()
}

enum Event {
    Line(String),
    /// A body that is not a stream: the whole answer.
    Whole(String),
    End,
    Failed(ChatError),
}

/// Posts `payload` and feeds every line of a server-sent event stream to `on_line` (it returns
/// `Ok(false)` to stop early). A body that is not an event stream is returned whole instead.
pub(crate) fn post_stream(
    http: &ureq::Agent,
    url: &str,
    headers: Vec<(&'static str, String)>,
    payload: String,
    cancel: &AtomicBool,
    on_line: &mut dyn FnMut(&str) -> Result<bool, ChatError>,
) -> Result<Option<String>, ChatError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(ChatError::Cancelled);
    }
    let (tx, rx) = mpsc::channel::<Event>();
    let (http, url) = (http.clone(), url.to_owned());
    std::thread::spawn(move || exchange(&http, &url, &headers, &payload, &tx));
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(ChatError::Cancelled);
        }
        let event = match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(ChatError::Transport("the connection ended without an answer".into()));
            }
        };
        match event {
            Event::Failed(e) => return Err(e),
            Event::End => return Ok(None),
            Event::Whole(text) => return Ok(Some(text)),
            Event::Line(line) => {
                if !on_line(&line)? {
                    return Ok(None);
                }
            }
        }
    }
}

fn exchange(
    http: &ureq::Agent,
    url: &str,
    headers: &[(&'static str, String)],
    payload: &str,
    tx: &mpsc::Sender<Event>,
) {
    let mut request = http.post(url).header("Content-Type", "application/json").header("Accept", "text/event-stream");
    for (name, value) in headers {
        request = request.header(*name, value.as_str());
    }
    let response = match request.send(payload.as_bytes()) {
        Ok(r) => r,
        // The text of the error names the address and the cause, never a header, so a key stays out of it.
        Err(e) => {
            let _ = tx.send(Event::Failed(ChatError::Transport(e.to_string())));
            return;
        }
    };
    let status = response.status().as_u16();
    let streamed = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/event-stream"));
    let mut body = response.into_body();
    let reader = body.as_reader();
    if !(200..300).contains(&status) {
        let mut text = String::new();
        let _ = reader.take(16 * 1024).read_to_string(&mut text);
        let _ = tx.send(Event::Failed(ChatError::Http { status, body: text }));
        return;
    }
    if !streamed {
        let mut text = String::new();
        let sent = match reader.take(32 * 1024 * 1024).read_to_string(&mut text) {
            Ok(_) => Event::Whole(text),
            Err(e) => Event::Failed(ChatError::Transport(e.to_string())),
        };
        let _ = tx.send(sent);
        return;
    }
    let mut lines = BufReader::new(reader);
    let mut line = String::new();
    loop {
        line.clear();
        match lines.read_line(&mut line) {
            Ok(0) => {
                let _ = tx.send(Event::End);
                return;
            }
            Ok(_) => {
                // A closed channel means the caller cancelled; dropping `lines` closes the connection.
                if tx.send(Event::Line(line.trim_end().to_owned())).is_err() {
                    return;
                }
            }
            Err(e) => {
                let _ = tx.send(Event::Failed(ChatError::Transport(e.to_string())));
                return;
            }
        }
    }
}

/// The `data:` payload of an event-stream line, or `None` for other lines (`event:`, comments, blanks).
pub(crate) fn sse_data(line: &str) -> Option<&str> {
    line.strip_prefix("data:").map(str::trim)
}

pub(crate) fn text_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}
