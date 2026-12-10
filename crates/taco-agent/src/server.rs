//! The agent side of ACP version 1 on a pair of streams (stdin and stdout in the binary).
//!
//! One thread reads lines and dispatches them. A prompt runs on a thread of its own, so the reader
//! stays free for `session/cancel` and for the answers to the permission requests the turn sent.
//! Everything written to the client goes through one lock, so lines never mix.
//!
//! Methods answered: `initialize`, `session/new`, `session/prompt`, `session/set_mode` (a no-op:
//! the agent offers no modes) and the notification `session/cancel`. The agent asks the client for
//! `session/request_permission` and for nothing else; it uses neither the client's file system nor
//! its terminal (Taco offers neither), so edits and commands happen in the agent's own process,
//! after the client allowed them.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use taco_agents::rpc::{self, Message, RpcError};

use crate::config::Config;
use crate::provider::Provider;
use crate::session::{self, Events, Session, Stop, Turn};
use crate::tools::{Approval, Approver, Ask, Described};

const NOTES_BYTES: usize = 8000;

struct Out(Mutex<Box<dyn Write + Send>>);

impl Out {
    fn send(&self, value: &Value) {
        if let Ok(mut w) = self.0.lock() {
            // A closed pipe ends the reader too; there is nobody left to tell.
            let _ = writeln!(w, "{value}");
            let _ = w.flush();
        }
    }

    fn result(&self, id: &Value, result: Value) {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn error(&self, id: &Value, code: i64, message: &str) {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}));
    }

    fn update(&self, session: &str, update: Value) {
        self.send(
            &json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": update}}),
        );
    }
}

struct Slot {
    root: PathBuf,
    present_mcp_url: Option<String>,
    session: Mutex<Session>,
    cancel: AtomicBool,
    busy: AtomicBool,
}

type Waiting = Mutex<HashMap<u64, Sender<Result<Value, RpcError>>>>;

struct Shared {
    out: Out,
    provider: Arc<dyn Provider>,
    config: Config,
    sessions: Mutex<HashMap<String, Arc<Slot>>>,
    waiting: Waiting,
    next_request: AtomicU64,
    next_session: AtomicU64,
    running: AtomicUsize,
}

struct AcpEvents<'a> {
    out: &'a Out,
    session: &'a str,
}

impl Events for AcpEvents<'_> {
    fn message(&self, text: &str) {
        self.out.update(
            self.session,
            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}),
        );
    }

    fn thought(&self, text: &str) {
        self.out.update(
            self.session,
            json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": text}}),
        );
    }

    fn tool_call(&self, id: &str, call: &Described) {
        let locations: Vec<Value> = call.paths.iter().map(|p| json!({"path": p})).collect();
        self.out.update(
            self.session,
            json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": call.title, "kind": call.kind,
                   "status": "in_progress", "locations": locations}),
        );
    }

    fn tool_update(&self, id: &str, status: &str) {
        self.out.update(self.session, json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": status}));
    }

    fn usage(&self, used: u64, size: u64) {
        self.out.update(self.session, json!({"sessionUpdate": "usage_update", "used": used, "size": size}));
    }
}

/// Asks the client with `session/request_permission` and waits for the answer or a cancel.
struct AcpApprover<'a> {
    shared: &'a Shared,
    session: &'a str,
    cancel: &'a AtomicBool,
}

impl Approver for AcpApprover<'_> {
    fn ask(&self, ask: Ask<'_>) -> Approval {
        let id = self.shared.next_request.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        if let Ok(mut waiting) = self.shared.waiting.lock() {
            waiting.insert(id, tx);
        }
        let locations: Vec<Value> = ask.paths.iter().map(|p| json!({"path": p})).collect();
        let mut tool_call = json!({"toolCallId": ask.call_id, "title": ask.title, "kind": ask.kind,
                                   "status": "pending", "locations": locations, "content": ask.content});
        if let Some(raw) = ask.raw_input {
            tool_call["rawInput"] = raw;
        }
        self.shared.out.send(&json!({
            "jsonrpc": "2.0", "id": id, "method": "session/request_permission",
            "params": {
                "sessionId": self.session,
                "toolCall": tool_call,
                "options": [
                    {"optionId": "once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject", "name": "Reject", "kind": "reject_once"}
                ]
            }
        }));
        let outcome = loop {
            if self.cancel.load(Ordering::Relaxed) {
                break None;
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(answer) => break Some(answer),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break None,
            }
        };
        if let Ok(mut waiting) = self.shared.waiting.lock() {
            waiting.remove(&id);
        }
        match outcome {
            None => Approval::Cancelled,
            // A client that cannot be asked is a client that did not allow it.
            Some(Err(e)) => {
                Approval::Rejected(format!("the client could not be asked ({}): nothing was done", e.message))
            }
            Some(Ok(result)) => {
                let outcome = &result["outcome"];
                match (outcome["outcome"].as_str(), outcome["optionId"].as_str()) {
                    (Some("selected"), Some("once")) => Approval::Allowed,
                    (Some("cancelled"), _) => Approval::Cancelled,
                    _ => Approval::Rejected("the user did not allow it".to_owned()),
                }
            }
        }
    }
}

fn prompt_text(params: &Value) -> String {
    params
        .get("prompt")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn project_notes(root: &std::path::Path) -> Option<String> {
    let mut bytes = std::fs::read(root.join("AGENTS.md")).ok()?;
    bytes.truncate(NOTES_BYTES);
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

impl Shared {
    fn new_session(&self, id: &Value, params: &Value) {
        // The verbatim prefix of Windows (`\\?\C:\...`) is dropped: a path with it does not read `/` as a separator.
        let plain = |s: &str| match s.strip_prefix(r"\\?\") {
            Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_owned(),
            _ => s.to_owned(),
        };
        let Some(cwd) = params
            .get("cwd")
            .and_then(Value::as_str)
            .map(|s| PathBuf::from(plain(s)))
            .filter(|p| p.is_absolute() && p.is_dir())
        else {
            self.out.error(id, rpc::INVALID_PARAMS, "session/new needs cwd, the absolute path of an existing folder");
            return;
        };
        let present_mcp_url = params
            .get("mcpServers")
            .and_then(Value::as_array)
            .and_then(|servers| {
                servers.iter().find_map(|s| {
                    (s.get("name").and_then(Value::as_str) == Some(taco_agents::present_mcp::SERVER_NAME))
                        .then(|| s.get("url").and_then(Value::as_str).map(str::to_owned))
                        .flatten()
                })
            })
            .or_else(|| std::env::var(taco_agents::present_mcp::ENV_VAR).ok().filter(|u| !u.is_empty()));
        let name = format!("taco-{}", self.next_session.fetch_add(1, Ordering::Relaxed) + 1);
        let system = session::system_prompt(&cwd, project_notes(&cwd).as_deref());
        let has_present = present_mcp_url.is_some();
        let slot = Slot {
            root: cwd,
            present_mcp_url,
            session: Mutex::new(Session::new_with_present(system, has_present)),
            cancel: AtomicBool::new(false),
            busy: AtomicBool::new(false),
        };
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.insert(name.clone(), Arc::new(slot));
        }
        self.out.result(id, json!({"sessionId": name}));
    }

    fn slot(&self, name: &str) -> Option<Arc<Slot>> {
        self.sessions.lock().ok()?.get(name).cloned()
    }
}

fn start_prompt(shared: &Arc<Shared>, id: Value, params: &Value) {
    let name = params.get("sessionId").and_then(Value::as_str).unwrap_or("").to_owned();
    let Some(slot) = shared.slot(&name) else {
        shared.out.error(&id, rpc::INVALID_PARAMS, "unknown session");
        return;
    };
    if slot.busy.swap(true, Ordering::SeqCst) {
        shared.out.error(&id, rpc::INVALID_PARAMS, "a turn of this session is still running");
        return;
    }
    slot.cancel.store(false, Ordering::SeqCst);
    shared.running.fetch_add(1, Ordering::SeqCst);
    let text = prompt_text(params);
    let shared = shared.clone();
    std::thread::spawn(move || {
        let events = AcpEvents { out: &shared.out, session: &name };
        let approver = AcpApprover { shared: &shared, session: &name, cancel: &slot.cancel };
        let outcome = match slot.session.lock() {
            Ok(mut session) => {
                let turn = Turn {
                    provider: shared.provider.as_ref(),
                    config: &shared.config,
                    root: &slot.root,
                    events: &events,
                    approver: &approver,
                    cancel: &slot.cancel,
                    present_mcp_url: slot.present_mcp_url.as_deref(),
                };
                session::run_turn(&mut session, &text, &turn).map_err(|e| e.to_string())
            }
            Err(_) => Err("the session is broken".to_owned()),
        };
        // Free the session before the client hears that the turn ended: its next prompt may follow at once.
        slot.busy.store(false, Ordering::SeqCst);
        match outcome {
            Ok(end) => {
                let reason = match end.stop {
                    Stop::EndTurn => "end_turn",
                    Stop::Cancelled => "cancelled",
                    Stop::MaxTurnRequests => "max_turn_requests",
                };
                shared.out.result(
                    &id,
                    json!({"stopReason": reason, "usage": {
                        "inputTokens": end.input_tokens, "outputTokens": end.output_tokens,
                        "totalTokens": end.input_tokens + end.output_tokens}}),
                );
            }
            Err(why) => shared.out.error(&id, -32603, &why),
        }
        shared.running.fetch_sub(1, Ordering::SeqCst);
    });
}

/// Serves one client until its output ends. A turn still running then is cancelled and given a few
/// seconds to stop (a command it started is killed with it).
pub fn serve(config: Config, provider: Arc<dyn Provider>, reader: impl Read, writer: impl Write + Send + 'static) {
    let shared = Arc::new(Shared {
        out: Out(Mutex::new(Box::new(writer))),
        provider,
        config,
        sessions: Mutex::new(HashMap::new()),
        waiting: Mutex::new(HashMap::new()),
        next_request: AtomicU64::new(1),
        next_session: AtomicU64::new(0),
        running: AtomicUsize::new(0),
    });
    let mut lines = BufReader::new(reader);
    let mut line = String::new();
    loop {
        line.clear();
        match lines.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let message = match rpc::decode(&line) {
            Ok(Some(m)) => m,
            Ok(None) => continue,
            Err(why) => {
                eprintln!("taco-agent: ignoring a line that is not JSON-RPC: {why}");
                continue;
            }
        };
        match message {
            Message::Request { id, method, params } => match method.as_str() {
                "initialize" => shared.out.result(
                    &id,
                    json!({
                        "protocolVersion": 1,
                        "agentCapabilities": {"loadSession": false,
                            "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false}},
                        "agentInfo": {"name": "taco-agent", "title": "Taco agent", "version": env!("CARGO_PKG_VERSION")},
                        "authMethods": []
                    }),
                ),
                "session/new" => shared.new_session(&id, &params),
                "session/prompt" => start_prompt(&shared, id, &params),
                "session/set_mode" => shared.out.result(&id, json!({})),
                other => shared.out.error(&id, rpc::METHOD_NOT_FOUND, &format!("method not found: {other}")),
            },
            Message::Notification { method, params } => {
                if method == "session/cancel"
                    && let Some(slot) = params.get("sessionId").and_then(Value::as_str).and_then(|s| shared.slot(s))
                {
                    slot.cancel.store(true, Ordering::SeqCst);
                }
            }
            Message::Response { id, result } => {
                let tx = id.as_u64().and_then(|n| shared.waiting.lock().ok()?.remove(&n));
                if let Some(tx) = tx {
                    let _ = tx.send(result);
                }
            }
            Message::Closed(_) => break,
        }
    }
    if let Ok(sessions) = shared.sessions.lock() {
        for slot in sessions.values() {
            slot.cancel.store(true, Ordering::SeqCst);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while shared.running.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}
