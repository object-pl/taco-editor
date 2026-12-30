//! A scripted model server for tests. It listens on a loopback port, answers each chat request with
//! the next reply of its script, and keeps what it was sent. It speaks either wire format: the
//! OpenAI chat completions stream or the Anthropic Messages stream.
//!
//! Used by the tests of this crate and by the acceptance tests (`tests/features/agent_taco.feature`),
//! so the agent is exercised end to end without a model.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wire {
    OpenAi,
    Anthropic,
}

#[derive(Clone, Debug)]
pub enum Reply {
    /// An answer with text only.
    Text(String),
    /// An answer that asks for tools: optional leading text, then `(name, arguments)` calls.
    Calls(String, Vec<(String, Value)>),
    /// OpenAI only: the call is written into the text between `<tool_call>` tags, as some servers do.
    TextCall(String, Value),
    /// A long answer that goes on until the client hangs up: one word every `delay_ms`, at most `words` words.
    Slow { words: usize, delay_ms: u64 },
    /// An HTTP error with a body.
    Status(u16, String),
}

impl Reply {
    pub fn call(name: &str, args: Value) -> Reply {
        Reply::Calls(String::new(), vec![(name.to_owned(), args)])
    }
}

#[derive(Clone, Debug)]
pub struct Recorded {
    pub path: String,
    /// Header names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

struct State {
    wire: Wire,
    script: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<Recorded>>,
    hung_up: AtomicUsize,
}

pub struct FakeServer {
    addr: std::net::SocketAddr,
    state: Arc<State>,
}

impl FakeServer {
    pub fn start(wire: Wire, script: Vec<Reply>) -> FakeServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let addr = listener.local_addr().expect("the address");
        let state = Arc::new(State {
            wire,
            script: Mutex::new(script.into()),
            requests: Mutex::new(Vec::new()),
            hung_up: AtomicUsize::new(0),
        });
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = shared.clone();
                std::thread::spawn(move || handle(stream, &state));
            }
        });
        FakeServer { addr, state }
    }

    /// The base URL to give the agent as its endpoint.
    pub fn url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    pub fn push(&self, reply: Reply) {
        self.state.script.lock().expect("the script").push_back(reply);
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.state.requests.lock().expect("the requests").clone()
    }

    /// How many streams the client closed before the server had finished them.
    pub fn hung_up(&self) -> usize {
        self.state.hung_up.load(Ordering::SeqCst)
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Recorded> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.lines();
    let path = lines.next()?.split_whitespace().nth(1)?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let length: usize = headers.iter().find(|(k, _)| k == "content-length")?.1.parse().ok()?;
    while buf.len() < header_end + length {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = serde_json::from_slice(&buf[header_end..header_end + length]).unwrap_or(Value::Null);
    Some(Recorded { path, headers, body })
}

fn handle(mut stream: TcpStream, state: &State) {
    let Some(request) = read_request(&mut stream) else { return };
    let prompt_tokens = request.body.to_string().len() as u64 / 4;
    state.requests.lock().expect("the requests").push(request);
    let reply = state
        .script
        .lock()
        .expect("the script")
        .pop_front()
        .unwrap_or_else(|| Reply::Text("(the script has no more replies)".into()));
    match reply {
        Reply::Status(code, body) => {
            let _ = write!(
                stream,
                "HTTP/1.1 {code} Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        Reply::Slow { words, delay_ms } => {
            if start_stream(&mut stream).is_err() {
                return;
            }
            let mut frames = frames_open(state.wire, prompt_tokens);
            if state.wire == Wire::Anthropic {
                frames.push(sse(
                    state.wire,
                    "content_block_start",
                    &json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
                ));
            }
            if write_frames(&mut stream, &frames).is_err() {
                state.hung_up.fetch_add(1, Ordering::SeqCst);
                return;
            }
            for i in 0..words {
                let frame = frame_text(state.wire, 0, &format!("word{i} "));
                if write_frames(&mut stream, &[frame]).is_err() {
                    state.hung_up.fetch_add(1, Ordering::SeqCst);
                    return;
                }
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            let _ = write_frames(&mut stream, &frames_close(state.wire, "stop", 1, 1));
        }
        other => {
            if start_stream(&mut stream).is_err() {
                return;
            }
            let frames = answer_frames(state.wire, other, prompt_tokens);
            if write_frames(&mut stream, &frames).is_err() {
                state.hung_up.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
    let _ = stream.flush();
}

fn start_stream(stream: &mut TcpStream) -> std::io::Result<()> {
    stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
    )?;
    stream.flush()
}

fn write_frames(stream: &mut TcpStream, frames: &[String]) -> std::io::Result<()> {
    for f in frames {
        stream.write_all(f.as_bytes())?;
        stream.flush()?;
    }
    Ok(())
}

/// One server-sent event. The Anthropic stream names each event as well.
fn sse(wire: Wire, name: &str, data: &Value) -> String {
    match wire {
        Wire::OpenAi => format!("data: {data}\n\n"),
        Wire::Anthropic => format!("event: {name}\ndata: {data}\n\n"),
    }
}

fn frames_open(wire: Wire, prompt_tokens: u64) -> Vec<String> {
    match wire {
        Wire::OpenAi => {
            vec![sse(wire, "", &json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}}]}))]
        }
        Wire::Anthropic => vec![sse(
            wire,
            "message_start",
            &json!({"type": "message_start", "message": {"id": "msg_fake", "role": "assistant", "content": [],
                    "usage": {"input_tokens": prompt_tokens, "output_tokens": 1}}}),
        )],
    }
}

/// A text delta; `index` is the content block of the Anthropic stream.
fn frame_text(wire: Wire, index: usize, text: &str) -> String {
    match wire {
        Wire::OpenAi => sse(wire, "", &json!({"choices": [{"index": 0, "delta": {"content": text}}]})),
        Wire::Anthropic => sse(
            wire,
            "content_block_delta",
            &json!({"type": "content_block_delta", "index": index, "delta": {"type": "text_delta", "text": text}}),
        ),
    }
}

fn frames_close(wire: Wire, reason: &str, prompt_tokens: u64, completion_tokens: u64) -> Vec<String> {
    match wire {
        Wire::OpenAi => vec![
            sse(wire, "", &json!({"choices": [{"index": 0, "delta": {}, "finish_reason": reason}]})),
            sse(
                wire,
                "",
                &json!({"choices": [], "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": completion_tokens}}),
            ),
            "data: [DONE]\n\n".to_owned(),
        ],
        Wire::Anthropic => {
            let stop = if reason == "tool_calls" { "tool_use" } else { "end_turn" };
            vec![
                sse(wire, "content_block_stop", &json!({"type": "content_block_stop", "index": 0})),
                sse(
                    wire,
                    "message_delta",
                    &json!({"type": "message_delta", "delta": {"stop_reason": stop}, "usage": {"output_tokens": completion_tokens}}),
                ),
                sse(wire, "message_stop", &json!({"type": "message_stop"})),
            ]
        }
    }
}

fn split_in_two(text: &str) -> (&str, &str) {
    let mut mid = text.len() / 2;
    while !text.is_char_boundary(mid) {
        mid += 1;
    }
    text.split_at(mid)
}

fn answer_frames(wire: Wire, reply: Reply, prompt_tokens: u64) -> Vec<String> {
    let mut frames = frames_open(wire, prompt_tokens);
    match (wire, reply) {
        (_, Reply::Text(text)) => {
            let (a, b) = split_in_two(&text);
            match wire {
                Wire::OpenAi => {
                    frames.push(frame_text(wire, 0, a));
                    frames.push(frame_text(wire, 0, b));
                }
                Wire::Anthropic => {
                    frames.push(sse(wire, "content_block_start", &json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})));
                    for part in [a, b] {
                        frames.push(sse(wire, "content_block_delta", &json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": part}})));
                    }
                }
            }
            frames.extend(frames_close(wire, "stop", prompt_tokens, 5));
        }
        (Wire::OpenAi, Reply::TextCall(name, args)) => {
            let text = format!("<tool_call>\n{}\n</tool_call>", json!({"name": name, "arguments": args}));
            frames.push(frame_text(wire, 0, &text));
            frames.extend(frames_close(wire, "stop", prompt_tokens, 5));
        }
        (Wire::Anthropic, Reply::TextCall(..)) => panic!("the Anthropic wire has no text calls"),
        (Wire::OpenAi, Reply::Calls(text, calls)) => {
            if !text.is_empty() {
                frames.push(frame_text(wire, 0, &text));
            }
            for (i, (name, args)) in calls.iter().enumerate() {
                let arguments = args.to_string();
                let (a, b) = split_in_two(&arguments);
                frames.push(sse(wire, "", &json!({"choices": [{"index": 0, "delta": {"tool_calls": [
                    {"index": i, "id": format!("call_{i}"), "type": "function", "function": {"name": name, "arguments": a}}]}}]})));
                frames.push(sse(
                    wire,
                    "",
                    &json!({"choices": [{"index": 0, "delta": {"tool_calls": [
                    {"index": i, "function": {"arguments": b}}]}}]}),
                ));
            }
            frames.extend(frames_close(wire, "tool_calls", prompt_tokens, 12));
        }
        (Wire::Anthropic, Reply::Calls(text, calls)) => {
            let mut index = 0;
            if !text.is_empty() {
                frames.push(sse(
                    wire,
                    "content_block_start",
                    &json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
                ));
                frames.push(sse(
                    wire,
                    "content_block_delta",
                    &json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}),
                ));
                frames.push(sse(wire, "content_block_stop", &json!({"type": "content_block_stop", "index": 0})));
                index = 1;
            }
            for (i, (name, args)) in calls.iter().enumerate() {
                let n = index + i;
                let arguments = args.to_string();
                let (a, b) = split_in_two(&arguments);
                frames.push(sse(
                    wire,
                    "content_block_start",
                    &json!({"type": "content_block_start", "index": n,
                    "content_block": {"type": "tool_use", "id": format!("toolu_{i}"), "name": name, "input": {}}}),
                ));
                for part in [a, b] {
                    frames.push(sse(
                        wire,
                        "content_block_delta",
                        &json!({"type": "content_block_delta", "index": n,
                        "delta": {"type": "input_json_delta", "partial_json": part}}),
                    ));
                }
                if i + 1 < calls.len() {
                    frames.push(sse(wire, "content_block_stop", &json!({"type": "content_block_stop", "index": n})));
                }
            }
            frames.push(sse(
                wire,
                "content_block_stop",
                &json!({"type": "content_block_stop", "index": index + calls.len() - 1}),
            ));
            frames.push(sse(
                wire,
                "message_delta",
                &json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 12}}),
            ));
            frames.push(sse(wire, "message_stop", &json!({"type": "message_stop"})));
        }
        (_, Reply::Slow { .. } | Reply::Status(..)) => unreachable!("handled before"),
    }
    frames
}
