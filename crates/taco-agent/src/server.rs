//! The agent side of ACP version 1 on a pair of streams (stdin and stdout in the binary).
//!
//! One thread reads lines and dispatches them. A prompt runs on a thread of its own, so the reader
//! stays free for `session/cancel` and for the answers to the permission requests the turn sent.
//! Everything written to the client goes through one lock, so lines never mix.
//!
//! Methods answered: `initialize`, `session/new`, `session/load`, `session/prompt`, `session/set_mode`
//! (a no-op: the agent offers no modes) and the notification `session/cancel`. The agent asks the
//! client for `session/request_permission` and for nothing else; it uses neither the client's file
//! system nor its terminal (Taco offers neither), so edits and commands happen in the agent's own
//! process, after the client allowed them.
//!
//! Each session gets a random `taco-<32 hex>` id. Its file `<session-dir>/<id>.json` is created at
//! `session/new` and updated after every tool step and at the end of every turn through a `0600`
//! temporary file in the same folder, before `session/prompt` is answered; new folders get `0700`,
//! and existing ones are not changed. When the agent starts, its own session and `.tmp` files in
//! the session folder untouched for 30 days are removed without following symlinks inside the
//! folder. `initialize` announces `loadSession: true` only when saving is on and the folder can be
//! written. `session/load` keeps a live session or reads `<id>.json` (up to 16 MiB) when its
//! version and `cwd` match, repairs the history, replays the conversation as `session/update`
//! notifications, and answers `{}`.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use rand::RngCore;
use serde_json::{Value, json};
use taco_agents::rpc::{self, Message, RpcError};

use crate::config::Config;
use crate::provider::{Msg, Provider, ToolCall};
use crate::session::{self, Events, Session, Stop, Turn};
use crate::tools::{self, Approval, Approver, Ask, Described};

const NOTES_BYTES: usize = 8000;
const SESSION_FORMAT_VERSION: u64 = 1;
const SESSION_PREFIX: &str = "taco-";
const SESSION_HEX_LEN: usize = 32;
const TMP_HEX_LEN: usize = 16;
const MAX_SESSION_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SESSION_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn new_session_id() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("{SESSION_PREFIX}{}", to_hex(&bytes))
}

pub(crate) fn valid_session_id(id: &str) -> bool {
    id.strip_prefix(SESSION_PREFIX).is_some_and(|hex| is_hex(hex, SESSION_HEX_LEN))
}

fn is_own_session_file(name: &str) -> bool {
    if let Some(id) = name.strip_suffix(".json") {
        return valid_session_id(id);
    }
    if let Some(hex) = name.strip_prefix(".check.").and_then(|s| s.strip_suffix(".tmp")) {
        return is_hex(hex, TMP_HEX_LEN);
    }
    if let Some(rest) = name.strip_prefix('.').and_then(|s| s.strip_suffix(".tmp"))
        && let Some((id, hex)) = rest.rsplit_once('.')
    {
        return valid_session_id(id) && is_hex(hex, TMP_HEX_LEN);
    }
    false
}

fn encode_messages(history: &[Msg]) -> Vec<Value> {
    history
        .iter()
        .map(|msg| match msg {
            Msg::User(text) => json!({"role": "user", "text": text}),
            Msg::Assistant { text, calls } => json!({
                "role": "assistant",
                "text": text,
                "calls": calls
                    .iter()
                    .map(|c| json!({"id": c.id, "name": c.name, "arguments": c.arguments}))
                    .collect::<Vec<_>>(),
            }),
            Msg::ToolResult { call_id, name, text, error } => json!({
                "role": "tool",
                "call_id": call_id,
                "name": name,
                "text": text,
                "error": error,
            }),
        })
        .collect()
}

fn decode_message(item: &Value) -> Option<Msg> {
    match item.get("role")?.as_str()? {
        "user" => Some(Msg::User(item.get("text")?.as_str()?.to_owned())),
        "assistant" => {
            let text = item.get("text")?.as_str()?.to_owned();
            let raw_calls = item.get("calls")?.as_array()?;
            let mut calls = Vec::with_capacity(raw_calls.len());
            for c in raw_calls {
                let id = c.get("id")?.as_str().filter(|s| !s.is_empty())?.to_owned();
                let name = c.get("name")?.as_str().filter(|s| !s.is_empty())?.to_owned();
                let arguments = c.get("arguments")?.as_str()?.to_owned();
                calls.push(ToolCall { id, name, arguments });
            }
            Some(Msg::Assistant { text, calls })
        }
        "tool" => Some(Msg::ToolResult {
            call_id: item.get("call_id")?.as_str()?.to_owned(),
            name: item.get("name")?.as_str()?.to_owned(),
            text: item.get("text")?.as_str()?.to_owned(),
            error: item.get("error")?.as_bool()?,
        }),
        _ => None,
    }
}

fn ensure_session_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir)?;
    if !std::fs::metadata(dir)?.is_dir() {
        return Err(io::Error::other("the session folder is not a directory"));
    }
    Ok(())
}

#[cfg(unix)]
fn open_new_private_file(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}

#[cfg(not(unix))]
fn open_new_private_file(path: &Path) -> io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).create_new(true).open(path)
}

fn prune_old_sessions(dir: &Path, now: SystemTime) {
    if !std::fs::metadata(dir).is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else { continue };
        if !is_own_session_file(name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let Ok(modified) = meta.modified() else { continue };
        if let Ok(age) = now.duration_since(modified)
            && age > MAX_SESSION_AGE
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn prepare_session_dir(dir: &Path) -> bool {
    if ensure_session_dir(dir).is_err() {
        return false;
    }
    let mut rand_bytes = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut rand_bytes);
    let probe = dir.join(format!(".check.{}.tmp", to_hex(&rand_bytes)));
    let Ok(file) = open_new_private_file(&probe) else {
        return false;
    };
    drop(file);
    let _ = std::fs::remove_file(&probe);
    prune_old_sessions(dir, SystemTime::now());
    true
}

fn same_root(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn rename_session_file(from: &Path, to: &Path) -> io::Result<()> {
    let mut attempts = if cfg!(windows) { 5 } else { 1 };
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                attempts -= 1;
                if attempts == 0 {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

fn write_session_file(dir: &Path, session_id: &str, root: &Path, history: &[Msg]) -> io::Result<()> {
    if !valid_session_id(session_id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid session id"));
    }
    let root = root
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the session root is not valid UTF-8"))?;
    ensure_session_dir(dir)?;
    let payload = json!({
        "version": SESSION_FORMAT_VERSION,
        "session_id": session_id,
        "root": root,
        "messages": encode_messages(history),
    });
    let bytes = serde_json::to_vec(&payload).map_err(io::Error::other)?;
    let mut rand_bytes = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut rand_bytes);
    let tmp_path = dir.join(format!(".{session_id}.{}.tmp", to_hex(&rand_bytes)));
    let mut file = open_new_private_file(&tmp_path)?;
    let written = (|| -> io::Result<()> {
        file.write_all(&bytes)?;
        file.sync_all()
    })();
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    let final_path = dir.join(format!("{session_id}.json"));
    if let Err(e) = rename_session_file(&tmp_path, &final_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

fn read_session_file(dir: &Path, session_id: &str, expected_cwd: &Path) -> Result<Vec<Msg>, String> {
    if !valid_session_id(session_id) {
        return Err("invalid session id".into());
    }
    let path = dir.join(format!("{session_id}.json"));
    let meta = std::fs::symlink_metadata(&path).map_err(|_| "unknown session".to_owned())?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("session entry is not a regular file".into());
    }
    if meta.len() > MAX_SESSION_BYTES {
        return Err("session file exceeds 16 MiB".into());
    }
    let file = std::fs::File::open(&path).map_err(|e| format!("could not open session file: {e}"))?;
    let opened_meta = file.metadata().map_err(|e| format!("could not inspect session file: {e}"))?;
    if !opened_meta.is_file() {
        return Err("session entry is not a regular file".into());
    }
    if opened_meta.len() > MAX_SESSION_BYTES {
        return Err("session file exceeds 16 MiB".into());
    }
    let mut bytes = Vec::with_capacity(opened_meta.len() as usize);
    file.take(MAX_SESSION_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("could not read session file: {e}"))?;
    if bytes.len() as u64 > MAX_SESSION_BYTES {
        return Err("session file exceeds 16 MiB".into());
    }
    let doc: Value = serde_json::from_slice(&bytes).map_err(|_| "damaged session file".to_owned())?;
    let Some(version) = doc.get("version").and_then(Value::as_u64) else {
        return Err("damaged session file: missing version".into());
    };
    if version != SESSION_FORMAT_VERSION {
        return Err(format!("unsupported session format version {version}"));
    }
    let Some(saved_id) = doc.get("session_id").and_then(Value::as_str) else {
        return Err("damaged session file: missing session_id".into());
    };
    if saved_id != session_id {
        return Err("damaged session file: session_id mismatch".into());
    }
    let Some(saved_root) = doc.get("root").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Err("damaged session file: missing root".into());
    };
    let saved_root_path = PathBuf::from(saved_root);
    if !saved_root_path.is_absolute() {
        return Err("damaged session file: root is not absolute".into());
    }
    if !same_root(&saved_root_path, expected_cwd) {
        return Err("session belongs to another root folder".into());
    }
    let Some(items) = doc.get("messages").and_then(Value::as_array) else {
        return Err("damaged session file: missing messages".into());
    };
    let mut history = Vec::with_capacity(items.len());
    for item in items {
        history.push(decode_message(item).ok_or_else(|| "damaged session file: invalid message".to_owned())?);
    }
    session::repair_history(&mut history);
    Ok(history)
}

fn replay_history(out: &Out, session_id: &str, root: &Path, history: &[Msg]) {
    let mut i = 0;
    while i < history.len() {
        match &history[i] {
            Msg::User(text) => {
                out.update(
                    session_id,
                    json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": text}}),
                );
                i += 1;
            }
            Msg::Assistant { text, calls } => {
                if !text.is_empty() {
                    out.update(
                        session_id,
                        json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}),
                    );
                }
                let mut j = i + 1;
                while j < history.len() && matches!(history[j], Msg::ToolResult { .. }) {
                    j += 1;
                }
                let results = &history[i + 1..j];
                for call in calls {
                    let failed = results
                        .iter()
                        .find_map(|r| match r {
                            Msg::ToolResult { call_id, error, .. } if call_id == &call.id => Some(*error),
                            _ => None,
                        })
                        .unwrap_or(true);
                    let arguments = if call.arguments.trim().is_empty() { "{}" } else { call.arguments.as_str() };
                    let args: Value =
                        serde_json::from_str(arguments).ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
                    let described = tools::describe(root, &call.name, &args);
                    let locations: Vec<Value> = described.paths.iter().map(|p| json!({"path": p})).collect();
                    out.update(
                        session_id,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": call.id,
                            "title": described.title,
                            "kind": described.kind,
                            "status": if failed { "failed" } else { "completed" },
                            "locations": locations,
                        }),
                    );
                }
                i = j;
            }
            Msg::ToolResult { .. } => {
                i += 1;
            }
        }
    }
}

struct Out(Mutex<Box<dyn Write + Send>>);

impl Out {
    fn send(&self, value: &Value) {
        if let Ok(mut w) = self.0.lock() {
            // A closed pipe ends the reader too; there is nobody left to tell.
            let _ = writeln!(w, "{value}");
            let _ = w.flush();
        }
    }

    fn finish_turn(&self, busy: &AtomicBool, value: &Value) {
        let guard = self.0.lock();
        busy.store(false, Ordering::SeqCst);
        if let Ok(mut w) = guard {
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
    can_load: bool,
    sessions: Mutex<HashMap<String, Arc<Slot>>>,
    waiting: Waiting,
    next_request: AtomicU64,
    running: AtomicUsize,
    save_warned: AtomicBool,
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

/// Turns Windows verbatim prefixes (`\\?\C:\...` and `\\?\UNC\server\share`) into plain paths:
/// a verbatim path does not read `/` as a separator.
fn plain_cwd(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        PathBuf::from(rest)
    } else {
        PathBuf::from(raw)
    }
}

/// The `cwd` of `session/new` and `session/load`: an absolute path of an existing folder.
fn cwd_param(params: &Value) -> Option<PathBuf> {
    let path = plain_cwd(params.get("cwd").and_then(Value::as_str)?);
    (path.is_absolute() && path.is_dir()).then_some(path)
}

fn present_mcp_url(params: &Value) -> Option<String> {
    params
        .get("mcpServers")
        .and_then(Value::as_array)
        .and_then(|servers| {
            servers.iter().find_map(|s| {
                (s.get("name").and_then(Value::as_str) == Some(taco_agents::present_mcp::SERVER_NAME))
                    .then(|| s.get("url").and_then(Value::as_str).map(str::to_owned))
                    .flatten()
            })
        })
        .or_else(|| std::env::var(taco_agents::present_mcp::ENV_VAR).ok().filter(|u| !u.is_empty()))
}

fn make_slot(cwd: PathBuf, present_mcp_url: Option<String>, history: Vec<Msg>) -> Slot {
    let system = session::system_prompt(&cwd, project_notes(&cwd).as_deref());
    let has_present = present_mcp_url.is_some();
    let mut session = Session::new_with_present(system, has_present);
    session.history = history;
    Slot {
        root: cwd,
        present_mcp_url,
        session: Mutex::new(session),
        cancel: AtomicBool::new(false),
        busy: AtomicBool::new(false),
    }
}

impl Shared {
    fn new_session(&self, id: &Value, params: &Value) {
        let Some(cwd) = cwd_param(params) else {
            self.out.error(id, rpc::INVALID_PARAMS, "session/new needs cwd, the absolute path of an existing folder");
            return;
        };
        let present_mcp_url = present_mcp_url(params);
        let name = {
            let Ok(mut sessions) = self.sessions.lock() else {
                self.out.error(id, -32603, "the session table is broken");
                return;
            };
            let name = loop {
                let candidate = new_session_id();
                if !sessions.contains_key(&candidate) {
                    break candidate;
                }
            };
            sessions.insert(name.clone(), Arc::new(make_slot(cwd.clone(), present_mcp_url, Vec::new())));
            name
        };
        if self.can_load {
            self.save_session(&name, &cwd, &[]);
        }
        self.out.result(id, json!({"sessionId": name}));
    }

    fn slot(&self, name: &str) -> Option<Arc<Slot>> {
        self.sessions.lock().ok()?.get(name).cloned()
    }

    fn save_session(&self, session_id: &str, root: &Path, history: &[Msg]) {
        let Some(dir) = self.config.active_session_dir() else { return };
        match write_session_file(dir, session_id, root, history) {
            Ok(()) => self.save_warned.store(false, Ordering::Relaxed),
            Err(e) => {
                if !self.save_warned.swap(true, Ordering::Relaxed) {
                    eprintln!("taco-agent: could not save session {session_id}: {e}");
                }
            }
        }
    }

    fn load_session(&self, id: &Value, params: &Value) {
        let Some(name) = params.get("sessionId").and_then(Value::as_str).filter(|s| valid_session_id(s)) else {
            self.out.error(id, rpc::INVALID_PARAMS, "session/load needs a sessionId made by taco-agent");
            return;
        };
        let Some(cwd) = cwd_param(params) else {
            self.out.error(id, rpc::INVALID_PARAMS, "session/load needs cwd, the absolute path of an existing folder");
            return;
        };
        let Some(dir) = self.config.active_session_dir().filter(|_| self.can_load) else {
            self.out.error(id, rpc::INVALID_PARAMS, "session saving is off");
            return;
        };
        let present_mcp_url = present_mcp_url(params);
        if let Some(slot) = self.slot(name) {
            if !same_root(&slot.root, &cwd) {
                self.out.error(id, rpc::INVALID_PARAMS, "session belongs to another root folder");
                return;
            }
            if slot.busy.load(Ordering::SeqCst) {
                self.out.error(id, rpc::INVALID_PARAMS, "a turn of this session is still running");
                return;
            }
            let Ok(session) = slot.session.lock() else {
                self.out.error(id, -32603, "the session is broken");
                return;
            };
            let history = session.history.clone();
            drop(session);
            replay_history(&self.out, name, &slot.root, &history);
            self.out.result(id, json!({}));
            return;
        }
        let history = match read_session_file(dir, name, &cwd) {
            Ok(history) => history,
            Err(why) => {
                self.out.error(id, rpc::INVALID_PARAMS, &why);
                return;
            }
        };
        let slot = Arc::new(make_slot(cwd, present_mcp_url, history.clone()));
        let Ok(mut sessions) = self.sessions.lock() else {
            self.out.error(id, -32603, "the session table is broken");
            return;
        };
        sessions.insert(name.to_owned(), slot.clone());
        drop(sessions);
        replay_history(&self.out, name, &slot.root, &history);
        self.out.result(id, json!({}));
    }
}

fn start_prompt(shared: &Arc<Shared>, id: Value, params: &Value) {
    let name = params.get("sessionId").and_then(Value::as_str).unwrap_or("").to_owned();
    let Some(slot) = shared.slot(&name) else {
        shared.out.error(&id, rpc::INVALID_PARAMS, "unknown session");
        return;
    };
    let text = prompt_text(params);
    if text.trim().is_empty() {
        shared.out.error(&id, rpc::INVALID_PARAMS, "session/prompt needs text");
        return;
    }
    if slot.busy.swap(true, Ordering::SeqCst) {
        shared.out.error(&id, rpc::INVALID_PARAMS, "a turn of this session is still running");
        return;
    }
    slot.cancel.store(false, Ordering::SeqCst);
    shared.running.fetch_add(1, Ordering::SeqCst);
    let shared = shared.clone();
    std::thread::spawn(move || {
        let events = AcpEvents { out: &shared.out, session: &name };
        let approver = AcpApprover { shared: &shared, session: &name, cancel: &slot.cancel };
        let outcome = match slot.session.lock() {
            Ok(mut session) => {
                let checkpoint = |history: &[Msg]| shared.save_session(&name, &slot.root, history);
                let turn = Turn {
                    provider: shared.provider.as_ref(),
                    config: &shared.config,
                    root: &slot.root,
                    events: &events,
                    approver: &approver,
                    cancel: &slot.cancel,
                    present_mcp_url: slot.present_mcp_url.as_deref(),
                    checkpoint: &checkpoint,
                };
                let outcome = session::run_turn(&mut session, &text, &turn).map_err(|e| e.to_string());
                shared.save_session(&name, &slot.root, &session.history);
                outcome
            }
            Err(_) => Err("the session is broken".to_owned()),
        };
        // Clear `busy` under `Out`'s lock right before writing the answer, so the next prompt is
        // never refused while no `session/load` replay can slip in ahead of this answer.
        let reply = match outcome {
            Ok(end) => {
                let reason = match end.stop {
                    Stop::EndTurn => "end_turn",
                    Stop::Cancelled => "cancelled",
                    Stop::MaxTurnRequests => "max_turn_requests",
                };
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "stopReason": reason,
                        "usage": {
                            "inputTokens": end.input_tokens,
                            "outputTokens": end.output_tokens,
                            "totalTokens": end.input_tokens + end.output_tokens,
                        },
                    },
                })
            }
            Err(why) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": why}}),
        };
        shared.out.finish_turn(&slot.busy, &reply);
        shared.running.fetch_sub(1, Ordering::SeqCst);
    });
}

/// Serves one client until its output ends. A turn still running then is cancelled and given a few
/// seconds to stop (a command it started is killed with it).
pub fn serve(config: Config, provider: Arc<dyn Provider>, reader: impl Read, writer: impl Write + Send + 'static) {
    let can_load = config.active_session_dir().is_some_and(prepare_session_dir);
    let shared = Arc::new(Shared {
        out: Out(Mutex::new(Box::new(writer))),
        provider,
        config,
        can_load,
        sessions: Mutex::new(HashMap::new()),
        waiting: Mutex::new(HashMap::new()),
        next_request: AtomicU64::new(1),
        running: AtomicUsize::new(0),
        save_warned: AtomicBool::new(false),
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
                        "agentCapabilities": {"loadSession": shared.can_load,
                            "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false}},
                        "agentInfo": {"name": "taco-agent", "title": "Taco agent", "version": taco_agents::build_version()},
                        "authMethods": []
                    }),
                ),
                "session/new" => shared.new_session(&id, &params),
                "session/load" => shared.load_session(&id, &params),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_cwd_strips_windows_verbatim_drive_and_unc_prefixes() {
        assert_eq!(plain_cwd(r"\\?\UNC\server\share\repo"), PathBuf::from(r"\\server\share\repo"));
        assert_eq!(plain_cwd(r"\\?\C:\Users\me\repo"), PathBuf::from(r"C:\Users\me\repo"));
        assert_eq!(plain_cwd("/home/me/repo"), PathBuf::from("/home/me/repo"));
    }

    const ID: &str = "taco-0123456789abcdef0123456789abcdef";

    /// A folder of its own for each test, removed at the end.
    struct Tmp(PathBuf);

    impl Tmp {
        fn new() -> Tmp {
            static N: AtomicUsize = AtomicUsize::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("taco-agent-files-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Tmp(dir)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_private_file_is_new_and_never_replaces_what_is_there() {
        let tmp = Tmp::new();
        let path = tmp.0.join("private");
        open_new_private_file(&path).unwrap().write_all(b"first").unwrap();
        assert_eq!(open_new_private_file(&path).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"first");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);

            // A link planted under the name is refused, and nothing appears where it points.
            let target = tmp.0.join("target");
            let link = tmp.0.join("link");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert_eq!(open_new_private_file(&link).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
            assert!(!target.exists());
        }
    }

    #[test]
    fn a_session_file_is_removed_only_after_more_than_thirty_days() {
        let tmp = Tmp::new();
        let path = tmp.0.join(format!("{ID}.json"));
        assert_eq!(MAX_SESSION_AGE.as_secs(), 2_592_000);
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        open_new_private_file(&path).unwrap().set_modified(modified).unwrap();

        prune_old_sessions(&tmp.0, modified - Duration::from_secs(1));
        prune_old_sessions(&tmp.0, modified + MAX_SESSION_AGE);
        assert!(path.exists(), "a file untouched for exactly thirty days was removed");
        prune_old_sessions(&tmp.0, modified + MAX_SESSION_AGE + Duration::from_secs(1));
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_under_the_name_of_a_session_is_neither_removed_nor_opened() {
        let tmp = Tmp::new();
        let path = tmp.0.join(format!("{ID}.json"));
        let _socket = std::os::unix::net::UnixListener::bind(&path).unwrap();
        prune_old_sessions(&tmp.0, SystemTime::now() + 2 * MAX_SESSION_AGE);
        assert!(std::fs::symlink_metadata(&path).is_ok(), "the socket was removed");
        assert_eq!(read_session_file(&tmp.0, ID, &tmp.0).unwrap_err(), "session entry is not a regular file");
    }

    #[test]
    fn a_root_is_the_same_folder_under_another_spelling_and_no_other_folder() {
        let tmp = Tmp::new();
        let (a, b) = (tmp.0.join("a"), tmp.0.join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        assert!(same_root(&a, &a));
        assert!(same_root(&a, &b.join("..").join("a")));
        assert!(!same_root(&a, &b));
        assert!(!same_root(&a, &tmp.0.join("missing")));
        assert!(!same_root(&tmp.0.join("missing"), &tmp.0.join("missing too")));

        #[cfg(unix)]
        {
            let link = tmp.0.join("link");
            std::os::unix::fs::symlink(&a, &link).unwrap();
            assert!(same_root(&link, &a));
            assert!(!same_root(&link, &b));
        }
    }

    #[test]
    fn a_rename_that_cannot_succeed_ends_with_its_error() {
        let tmp = Tmp::new();
        let (from, to) = (tmp.0.join("from"), tmp.0.join("to"));
        assert_eq!(rename_session_file(&from, &to).unwrap_err().kind(), io::ErrorKind::NotFound);
        std::fs::write(&from, "new").unwrap();
        std::fs::write(&to, "old").unwrap();
        rename_session_file(&from, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        assert!(!from.exists());
    }

    #[test]
    fn a_save_that_cannot_replace_the_session_file_leaves_no_temporary_file() {
        let tmp = Tmp::new();
        let name = format!("{ID}.json");
        // A folder with something in it cannot be replaced by a file on any system.
        std::fs::create_dir_all(tmp.0.join(&name).join("kept")).unwrap();
        assert!(write_session_file(&tmp.0, ID, &tmp.0, &[]).is_err());
        assert_eq!(tmp.names(), [name]);
    }

    #[test]
    fn a_session_file_of_exactly_the_size_limit_loads_and_one_byte_more_does_not() {
        let tmp = Tmp::new();
        assert_eq!(MAX_SESSION_BYTES, 16_777_216);
        let history = [Msg::User("hello".into())];
        write_session_file(&tmp.0, ID, &tmp.0, &history).unwrap();
        let path = tmp.0.join(format!("{ID}.json"));
        let document = std::fs::read(&path).unwrap();
        // Spaces before the document are valid JSON, so only the size decides; its end is the last byte.
        let mut bytes = vec![b' '; MAX_SESSION_BYTES as usize - document.len()];
        bytes.extend(document);
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(read_session_file(&tmp.0, ID, &tmp.0).unwrap(), history);

        bytes.insert(0, b' ');
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(read_session_file(&tmp.0, ID, &tmp.0).unwrap_err(), "session file exceeds 16 MiB");
    }

    /// Keeps what the agent writes to the client.
    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<u8>>>);

    impl Write for Written {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Written {
        fn out(&self) -> Out {
            Out(Mutex::new(Box::new(self.clone())))
        }

        /// The `update` of every `session/update` for the session [`ID`], in order.
        fn updates(&self) -> Vec<Value> {
            let bytes = self.0.lock().unwrap().clone();
            String::from_utf8(bytes)
                .unwrap()
                .lines()
                .map(|line| {
                    let message: Value = serde_json::from_str(line).unwrap();
                    assert_eq!(message["method"], "session/update");
                    assert_eq!(message["params"]["sessionId"], ID);
                    message["params"]["update"].clone()
                })
                .collect()
        }
    }

    #[test]
    fn a_replayed_call_shows_the_result_that_follows_it_and_stray_results_show_nothing() {
        let step = |text: &str| Msg::Assistant {
            text: text.into(),
            calls: vec![ToolCall { id: "c1".into(), name: "list_dir".into(), arguments: "{}".into() }],
        };
        let result = |error| Msg::ToolResult { call_id: "c1".into(), name: "list_dir".into(), text: "x".into(), error };
        // Two steps with the same call id (some servers count from one again), and results without a call.
        let history = [
            result(false),
            Msg::User("look".into()),
            result(false),
            step("one"),
            result(true),
            step("two"),
            result(false),
        ];
        let written = Written::default();
        replay_history(&written.out(), ID, Path::new("/"), &history);
        let seen: Vec<_> = written
            .updates()
            .iter()
            .map(|u| u["content"]["text"].as_str().or(u["status"].as_str()).unwrap().to_owned())
            .collect();
        assert_eq!(seen, ["look", "one", "failed", "two", "completed"]);
    }

    #[test]
    fn a_thought_reaches_the_client_as_a_thought_and_not_as_the_answer() {
        let written = Written::default();
        AcpEvents { out: &written.out(), session: ID }.thought("Let me see.");
        assert_eq!(
            written.updates(),
            [json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Let me see."}})]
        );
    }
}
