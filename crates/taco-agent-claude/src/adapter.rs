//! The ACP agent: JSON-RPC lines from the client on stdin, one `claude -p` process per session.
//!
//! One thread owns all state and handles [`Event`]s in order; reader threads (the client's stdin, each
//! CLI's stdout and stderr, the MCP server's connections) only post events. Nothing blocks the loop except
//! the writes to the client.
//!
//! The CLI is driven with documented options only: `-p`, `--input-format stream-json`, `--output-format
//! stream-json`, `--verbose`, `--include-partial-messages`, `--permission-prompt-tool`, `--mcp-config`,
//! `--session-id`, `--resume`, plus whatever flags the machine's configuration passes through (`--model`,
//! `--allowedTools`, `--disallowedTools`, ...). Interrupting a turn is SIGINT, which the CLI's headless
//! documentation names; where that cannot be sent (Windows) or does not end the turn in five seconds,
//! the process is killed and the next prompt resumes the session with `--resume`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use taco_agents::model::OptionKind;
use taco_agents::rpc::{self, Message};
use taco_agents::{StopReason, ToolKind};

use crate::mcp::{self, McpServer};
use crate::translate::{self, Translator};

/// How long a cancelled turn may take to end by itself before the CLI is killed.
const CANCEL_GRACE: Duration = Duration::from_secs(5);

const MODES: [(&str, &str, &str); 2] = [
    ("default", "Default", "Asks before it edits or runs a command."),
    ("acceptEdits", "Accept edits", "Edits files without asking; commands still ask."),
];

/// How the CLI's permission prompts reach the adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    /// A `PermissionRequest` hook given with `--settings`: a command hook that is this binary (`hook URL`). It works
    /// where an organization's managed settings (`disableSideloadFlags`) reject `--mcp-config`. The default.
    Hook,
    /// `--permission-prompt-tool` with an MCP server given with `--mcp-config`.
    Mcp,
}

pub struct Config {
    /// The `claude` program (`TACO_CLAUDE_PATH`, else `claude` on the PATH).
    pub claude: PathBuf,
    /// Options passed to every CLI process as they are.
    pub extra_args: Vec<String>,
    pub approval: Approval,
    /// This binary, which the hook command runs.
    pub hook_exe: PathBuf,
}

enum Event {
    Client(Message),
    ClientClosed,
    Claude { session: String, generation: u64, line: Value },
    ClaudeExited { session: String, generation: u64 },
    Approval { token: String, arguments: Value, reply: Sender<String> },
}

struct Proc {
    generation: u64,
    child: Child,
    stdin: ChildStdin,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
}

struct Turn {
    request_id: Value,
    cancelled: bool,
    kill_at: Option<Instant>,
}

struct Session {
    id: String,
    cwd: PathBuf,
    token: String,
    mode: String,
    model: Option<String>,
    client_mcp: Vec<(String, Value)>,
    /// The next process continues a conversation that the CLI has stored.
    resume: bool,
    proc: Option<Proc>,
    turn: Option<Turn>,
    translator: Translator,
    always: HashSet<String>,
}

struct PendingApproval {
    session: String,
    reply: Sender<String>,
}

struct Adapter {
    config: Config,
    out: Arc<Mutex<Box<dyn Write + Send>>>,
    events: Sender<Event>,
    mcp: McpServer,
    sessions: HashMap<String, Session>,
    pending: HashMap<u64, PendingApproval>,
    /// For a pending approval: the key "always allow" remembers and the tool input to hand back.
    approval_context: HashMap<u64, (String, Value)>,
    next_request: u64,
    next_generation: u64,
}

/// Runs the agent until the client closes its output.
pub fn run(
    config: Config,
    input: impl Read + Send + 'static,
    output: impl Write + Send + 'static,
) -> std::io::Result<()> {
    let (tx, rx) = mpsc::channel();
    let handler_tx = tx.clone();
    let mcp = mcp::start(Arc::new(move |token: &str, arguments: &Value| {
        let (reply, answer) = mpsc::channel();
        let sent = handler_tx.send(Event::Approval { token: token.to_owned(), arguments: arguments.clone(), reply });
        // No answer (the adapter is gone, or the session ended) is a refusal.
        match sent.ok().and_then(|()| answer.recv().ok()) {
            Some(text) => text,
            None => deny("the editor is not available"),
        }
    }))?;
    let input_tx = tx.clone();
    thread::spawn(move || {
        for line in BufReader::new(input).lines() {
            let Ok(line) = line else { break };
            match rpc::decode(&line) {
                Ok(Some(message)) => {
                    if input_tx.send(Event::Client(message)).is_err() {
                        return;
                    }
                }
                Ok(None) => {}
                Err(why) => eprintln!("taco-agent-claude: ignoring a line from the client: {why}"),
            }
        }
        let _ = input_tx.send(Event::ClientClosed);
    });
    let mut adapter = Adapter {
        config,
        out: Arc::new(Mutex::new(Box::new(output))),
        events: tx,
        mcp,
        sessions: HashMap::new(),
        pending: HashMap::new(),
        approval_context: HashMap::new(),
        next_request: 1000,
        next_generation: 0,
    };
    adapter.event_loop(rx);
    adapter.shutdown();
    Ok(())
}

fn deny(message: &str) -> String {
    json!({"behavior": "deny", "message": message}).to_string()
}

fn uuid() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

fn token() -> String {
    let b: [u8; 16] = rand::random();
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Adapter {
    fn event_loop(&mut self, rx: Receiver<Event>) {
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::ClientClosed) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(event) => self.handle(event),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.enforce_cancel_deadlines();
        }
    }

    fn shutdown(&mut self) {
        for s in self.sessions.values_mut() {
            if let Some(mut p) = s.proc.take() {
                drop(p.stdin);
                let _ = p.child.kill();
                let _ = p.child.wait();
            }
        }
    }

    fn send(&self, value: &Value) {
        let mut out = self.out.lock().unwrap();
        let _ = writeln!(out, "{value}");
        let _ = out.flush();
    }

    fn respond(&self, id: &Value, result: Value) {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn respond_error(&self, id: &Value, code: i64, message: &str) {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}));
    }

    fn update(&self, session: &str, update: &Value) {
        self.send(
            &json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": update}}),
        );
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Client(Message::Request { id, method, params }) => self.request(&id, &method, &params),
            Event::Client(Message::Notification { method, params }) => {
                if method == "session/cancel"
                    && let Some(id) = params.get("sessionId").and_then(Value::as_str)
                {
                    self.cancel(id);
                }
            }
            Event::Client(Message::Response { id, result }) => self.permission_answer(&id, result),
            Event::Client(Message::Closed(_)) | Event::ClientClosed => {}
            Event::Claude { session, generation, line } => self.claude_line(&session, generation, &line),
            Event::ClaudeExited { session, generation } => self.claude_exited(&session, generation),
            Event::Approval { token, arguments, reply } => self.approval(&token, &arguments, reply),
        }
    }

    // ---- ACP requests ----

    fn request(&mut self, id: &Value, method: &str, params: &Value) {
        match method {
            "initialize" => self.respond(
                id,
                json!({
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": true,
                        "promptCapabilities": {"image": true, "embeddedContext": true},
                        "mcpCapabilities": {"http": true, "sse": true},
                        "sessionCapabilities": {"resume": {}},
                    },
                    "agentInfo": {
                        "name": "taco-agent-claude",
                        "title": "Claude Code (Rust adapter)",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "authMethods": [],
                }),
            ),
            "session/new" => self.new_session(id, params, false),
            "session/load" | "session/resume" => self.new_session(id, params, true),
            "session/prompt" => self.prompt(id, params),
            "session/set_mode" => self.set_mode(id, params),
            "session/set_model" => self.set_model(id, params),
            other => self.respond_error(id, rpc::METHOD_NOT_FOUND, &format!("method not found: {other}")),
        }
    }

    fn modes(current: &str) -> Value {
        json!({
            "currentModeId": current,
            "availableModes": MODES.iter().map(|(id, name, d)| json!({"id": id, "name": name, "description": d})).collect::<Vec<_>>(),
        })
    }

    fn new_session(&mut self, id: &Value, params: &Value, load: bool) {
        let Some(cwd) = params.get("cwd").and_then(Value::as_str) else {
            return self.respond_error(id, rpc::INVALID_PARAMS, "cwd is missing");
        };
        let session_id = if load {
            match params.get("sessionId").and_then(Value::as_str) {
                Some(s) if is_uuid(s) => s.to_owned(),
                _ => return self.respond_error(id, rpc::INVALID_PARAMS, "sessionId is missing or not a UUID"),
            }
        } else {
            uuid()
        };
        let client_mcp = params
            .get("mcpServers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(client_mcp_server)
            .collect();
        let session = Session {
            id: session_id.clone(),
            cwd: PathBuf::from(cwd),
            token: token(),
            mode: "default".into(),
            model: std::env::var("TACO_CLAUDE_MODEL").ok().filter(|m| !m.is_empty()),
            client_mcp,
            resume: load,
            proc: None,
            turn: None,
            translator: Translator::default(),
            always: HashSet::new(),
        };
        self.sessions.insert(session_id.clone(), session);
        if load {
            // The conversation itself is not replayed to the client (see docs/claude-adapter-spike.md).
            self.respond(id, json!({"modes": Self::modes("default")}));
        } else {
            self.respond(id, json!({"sessionId": session_id, "modes": Self::modes("default")}));
        }
    }

    fn set_mode(&mut self, id: &Value, params: &Value) {
        let (Some(sid), Some(mode)) =
            (params.get("sessionId").and_then(Value::as_str), params.get("modeId").and_then(Value::as_str))
        else {
            return self.respond_error(id, rpc::INVALID_PARAMS, "sessionId or modeId is missing");
        };
        if !MODES.iter().any(|(m, ..)| *m == mode) {
            return self.respond_error(id, rpc::INVALID_PARAMS, "unknown mode");
        }
        let Some(session) = self.sessions.get_mut(sid) else {
            return self.respond_error(id, rpc::INVALID_PARAMS, "unknown session");
        };
        session.mode = mode.to_owned();
        self.respond(id, json!({}));
        self.update(sid, &json!({"sessionUpdate": "current_mode_update", "currentModeId": mode}));
    }

    fn set_model(&mut self, id: &Value, params: &Value) {
        let (Some(sid), Some(model)) =
            (params.get("sessionId").and_then(Value::as_str), params.get("modelId").and_then(Value::as_str))
        else {
            return self.respond_error(id, rpc::INVALID_PARAMS, "sessionId or modelId is missing");
        };
        let Some(session) = self.sessions.get_mut(sid) else {
            return self.respond_error(id, rpc::INVALID_PARAMS, "unknown session");
        };
        session.model = Some(model.to_owned());
        // `--model` is a start option: an idle process is replaced, and the next prompt resumes the conversation.
        if session.turn.is_none()
            && let Some(mut p) = session.proc.take()
        {
            session.resume = true;
            drop(p.stdin);
            let _ = p.child.kill();
            let _ = p.child.wait();
        }
        self.respond(id, json!({}));
    }

    fn prompt(&mut self, id: &Value, params: &Value) {
        let Some(sid) = params.get("sessionId").and_then(Value::as_str).map(str::to_owned) else {
            return self.respond_error(id, rpc::INVALID_PARAMS, "sessionId is missing");
        };
        let blocks = params.get("prompt").and_then(Value::as_array).cloned().unwrap_or_default();
        if !self.sessions.contains_key(&sid) {
            return self.respond_error(id, rpc::INVALID_PARAMS, "unknown session");
        }
        if self.sessions[&sid].turn.is_some() {
            return self.respond_error(id, rpc::INVALID_PARAMS, "a prompt is already running in this session");
        }
        if let Err(why) = self.ensure_process(&sid) {
            return self.respond_error(id, -32000, &format!("cannot start claude: {why}"));
        }
        let message = translate::user_message(&blocks);
        let session = self.sessions.get_mut(&sid).unwrap();
        let proc = session.proc.as_mut().unwrap();
        let written = writeln!(proc.stdin, "{message}").and_then(|()| proc.stdin.flush());
        if let Err(why) = written {
            return self.respond_error(id, -32000, &format!("cannot write to claude: {why}"));
        }
        session.turn = Some(Turn { request_id: id.clone(), cancelled: false, kill_at: None });
    }

    // ---- the CLI process ----

    fn ensure_process(&mut self, sid: &str) -> std::io::Result<()> {
        let generation = self.next_generation + 1;
        let url = self.mcp.url(&self.sessions[sid].token);
        let session = self.sessions.get_mut(sid).unwrap();
        if session.proc.is_some() {
            return Ok(());
        }
        let mut servers = serde_json::Map::new();
        for (name, config) in &session.client_mcp {
            servers.insert(name.clone(), config.clone());
        }
        let mut command = Command::new(&self.config.claude);
        command
            .current_dir(&session.cwd)
            .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
            .arg("--include-partial-messages");
        match self.config.approval {
            Approval::Mcp => {
                servers.insert(mcp::SERVER_NAME.into(), json!({"type": "http", "url": url}));
                command.args(["--permission-prompt-tool", &mcp::tool_ref()]);
            }
            Approval::Hook => {
                let hook_url = url.replace("/mcp/", "/hook/");
                let hook = json!({"hooks": {"PermissionRequest": [{"matcher": "*", "hooks": [{
                    "type": "command",
                    "command": self.config.hook_exe.to_string_lossy(),
                    "args": ["hook", hook_url],
                    // A person decides; the default timeout of a command hook is ten minutes.
                    "timeout": 3600,
                }]}]}});
                command.args(["--settings", &hook.to_string()]);
            }
        }
        if !servers.is_empty() {
            command.args(["--mcp-config", &json!({"mcpServers": servers}).to_string()]);
        }
        command.args([if session.resume { "--resume" } else { "--session-id" }, &session.id]);
        if let Some(model) = &session.model {
            command.args(["--model", model]);
        }
        command.args(&self.config.extra_args);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn()?;
        self.next_generation = generation;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");

        let (tx, sid_owned) = (self.events.clone(), sid.to_owned());
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                match serde_json::from_str::<Value>(&line) {
                    Ok(value) => {
                        let event = Event::Claude { session: sid_owned.clone(), generation, line: value };
                        if tx.send(event).is_err() {
                            return;
                        }
                    }
                    Err(_) if line.trim().is_empty() => {}
                    Err(_) => eprintln!("claude (stdout, not JSON): {line}"),
                }
            }
            let _ = tx.send(Event::ClaudeExited { session: sid_owned, generation });
        });
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let tail_writer = tail.clone();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("claude: {line}");
                let mut t = tail_writer.lock().unwrap();
                t.push_back(line);
                if t.len() > 8 {
                    t.pop_front();
                }
            }
        });
        session.proc = Some(Proc { generation, child, stdin, stderr_tail: tail });
        Ok(())
    }

    fn claude_line(&mut self, sid: &str, generation: u64, line: &Value) {
        debug(format_args!(
            "line {} {} {}",
            line.get("type").and_then(Value::as_str).unwrap_or("?"),
            line.get("subtype").and_then(Value::as_str).unwrap_or(""),
            line.get("terminal_reason").and_then(Value::as_str).unwrap_or("")
        ));
        let Some(session) = self.sessions.get_mut(sid) else { return };
        if session.proc.as_ref().is_none_or(|p| p.generation != generation) {
            return;
        }
        let step = {
            let read = |p: &str| std::fs::read_to_string(p).ok();
            let cwd = session.cwd.clone();
            session.translator.line(line, &cwd, &read)
        };
        for update in &step.updates {
            self.update(sid, update);
        }
        let Some(end) = step.end else { return };
        debug(format_args!(
            "result for {sid}: turn={:?}",
            self.sessions.get(sid).map(|s| s.turn.as_ref().map(|t| t.cancelled))
        ));
        let session = self.sessions.get_mut(sid).unwrap();
        // The conversation is stored now: a new process can resume it.
        session.resume = true;
        let Some(turn) = session.turn.take() else { return };
        if turn.cancelled
            && let Some(mut p) = session.proc.take()
        {
            // SIGINT ends the turn and then the process (observed with Claude Code 2.1.311: a result with
            // `terminal_reason` `aborted_tools`, then exit status 0). The next prompt starts a new process that
            // resumes the conversation; a prompt written to this one would be lost.
            drop(p.stdin);
            let _ = p.child.kill();
            let _ = p.child.wait();
        }
        self.update(sid, &end.usage_update);
        if let Some(why) = end.error.filter(|_| !turn.cancelled) {
            return self.respond_error(&turn.request_id, -32000, &why);
        }
        let stop = if turn.cancelled { StopReason::Cancelled } else { end.stop };
        let stop = serde_json::to_value(stop).unwrap_or(json!("end_turn"));
        self.respond(&turn.request_id, json!({"stopReason": stop, "usage": end.usage}));
    }

    fn claude_exited(&mut self, sid: &str, generation: u64) {
        let Some(session) = self.sessions.get_mut(sid) else { return };
        if session.proc.as_ref().is_none_or(|p| p.generation != generation) {
            return;
        }
        let mut proc = session.proc.take().unwrap();
        let status = proc.child.wait().ok();
        let turn = session.turn.take();
        // Pending approvals of this session can never be answered.
        let gone: Vec<u64> = self.pending.iter().filter(|(_, p)| p.session == sid).map(|(k, _)| *k).collect();
        for key in gone {
            self.pending.remove(&key);
            self.approval_context.remove(&key);
        }
        let Some(turn) = turn else { return };
        if turn.cancelled {
            // The process was killed; the next prompt continues the conversation.
            self.sessions.get_mut(sid).unwrap().resume = true;
            return self.respond(&turn.request_id, json!({"stopReason": "cancelled"}));
        }
        let tail = proc.stderr_tail.lock().unwrap().iter().cloned().collect::<Vec<_>>().join(" | ");
        let status = status.map_or_else(|| "unknown status".to_owned(), |s| s.to_string());
        self.respond_error(
            &turn.request_id,
            -32000,
            &format!("claude ended ({status}) before the turn finished: {tail}"),
        );
    }

    // ---- cancellation ----

    fn cancel(&mut self, sid: &str) {
        debug(format_args!(
            "cancel {sid}: session known={} turn={}",
            self.sessions.contains_key(sid),
            self.sessions.get(sid).is_some_and(|s| s.turn.is_some())
        ));
        let Some(session) = self.sessions.get_mut(sid) else { return };
        let Some(turn) = session.turn.as_mut() else { return };
        if turn.cancelled {
            return;
        }
        turn.cancelled = true;
        turn.kill_at = Some(Instant::now() + CANCEL_GRACE);
        if let Some(proc) = session.proc.as_mut() {
            interrupt(&mut proc.child);
        }
        // A waiting approval is a refusal; the CLI then ends the turn.
        let waiting: Vec<u64> = self.pending.iter().filter(|(_, p)| p.session == sid).map(|(k, _)| *k).collect();
        for key in waiting {
            if let Some(p) = self.pending.remove(&key) {
                self.approval_context.remove(&key);
                let _ = p.reply.send(deny("the user cancelled the turn"));
            }
        }
    }

    fn enforce_cancel_deadlines(&mut self) {
        let now = Instant::now();
        for session in self.sessions.values_mut() {
            let due = session.turn.as_ref().and_then(|t| t.kill_at).is_some_and(|at| now >= at);
            if due {
                if let Some(p) = session.proc.as_mut() {
                    let _ = p.child.kill();
                }
                if let Some(t) = session.turn.as_mut() {
                    t.kill_at = None;
                }
            }
        }
    }

    // ---- approvals ----

    fn approval(&mut self, token: &str, arguments: &Value, reply: Sender<String>) {
        let Some(sid) = self.sessions.values().find(|s| s.token == token).map(|s| s.id.clone()) else {
            let _ = reply.send(deny("unknown session"));
            return;
        };
        let session = self.sessions.get_mut(&sid).unwrap();
        let name = arguments.get("tool_name").and_then(Value::as_str).unwrap_or("").to_owned();
        let input = arguments.get("input").cloned().unwrap_or(Value::Null);
        if session.turn.as_ref().is_some_and(|t| t.cancelled) {
            let _ = reply.send(deny("the user cancelled the turn"));
            return;
        }
        let allow = |input: &Value| json!({"behavior": "allow", "updatedInput": input}).to_string();
        let read = |p: &str| std::fs::read_to_string(p).ok();
        let info = translate::tool_info(&name, &input, &session.cwd, &read);
        let always_key = always_key(&name, &input);
        if session.always.contains(&always_key) || (session.mode == "acceptEdits" && info.kind == ToolKind::Edit) {
            let _ = reply.send(allow(&input));
            return;
        }
        // The permission tool is given the id of the call; a hook is not, and is matched to the announced call by
        // name and input. A request that matches nothing gets an id of its own and is shown on its own.
        let call_id = arguments
            .get("tool_use_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| session.translator.match_call(&name, &input))
            .unwrap_or_else(|| format!("approval-{}", self.next_request));
        self.next_request += 1;
        let request_id = self.next_request;
        let options = json!([
            {"optionId": "allow_once", "name": "Allow once", "kind": serde_json::to_value(OptionKind::AllowOnce).unwrap()},
            {"optionId": "allow_always", "name": "Always allow", "kind": serde_json::to_value(OptionKind::AllowAlways).unwrap()},
            {"optionId": "reject_once", "name": "Reject", "kind": serde_json::to_value(OptionKind::RejectOnce).unwrap()},
        ]);
        self.send(&json!({
            "jsonrpc": "2.0", "id": request_id, "method": "session/request_permission",
            "params": {"sessionId": sid, "toolCall": info.call(&call_id, "pending", &input), "options": options},
        }));
        self.pending.insert(request_id, PendingApproval { session: sid.clone(), reply });
        // What an answer means is decided when it arrives; the input and the key are needed then.
        self.approval_context.insert(request_id, (always_key, input));
    }

    fn permission_answer(&mut self, id: &Value, result: Result<Value, rpc::RpcError>) {
        let Some(request_id) = id.as_u64() else { return };
        let Some(pending) = self.pending.remove(&request_id) else { return };
        let (key, input) = self.approval_context.remove(&request_id).unwrap_or_default();
        let selected = result.ok().and_then(|r| {
            let outcome = r.get("outcome")?;
            (outcome.get("outcome").and_then(Value::as_str) == Some("selected"))
                .then(|| outcome.get("optionId").and_then(Value::as_str).map(str::to_owned))
                .flatten()
        });
        let text = match selected.as_deref() {
            Some("allow_always") => {
                if let Some(s) = self.sessions.get_mut(&pending.session) {
                    s.always.insert(key);
                }
                json!({"behavior": "allow", "updatedInput": input}).to_string()
            }
            Some("allow_once") => json!({"behavior": "allow", "updatedInput": input}).to_string(),
            Some(_) => deny("the user rejected this action"),
            None => deny("the user dismissed the request"),
        };
        let _ = pending.reply.send(text);
    }
}

/// What "always allow" remembers: a command exactly, any other tool by name.
fn always_key(name: &str, input: &Value) -> String {
    match name {
        "Bash" => format!("Bash:{}", input.get("command").and_then(Value::as_str).unwrap_or("")),
        other => other.to_owned(),
    }
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// An ACP MCP server entry as a `--mcp-config` entry.
fn client_mcp_server(server: &Value) -> Option<(String, Value)> {
    let name = server.get("name")?.as_str()?.to_owned();
    if name == mcp::SERVER_NAME {
        return None;
    }
    let pairs = |key: &str| -> serde_json::Map<String, Value> {
        server
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|e| Some((e.get("name")?.as_str()?.to_owned(), e.get("value")?.clone())))
            .collect()
    };
    let config = match server.get("type").and_then(Value::as_str) {
        Some(kind @ ("http" | "sse")) => json!({"type": kind, "url": server.get("url")?, "headers": pairs("headers")}),
        _ => {
            json!({"command": server.get("command")?, "args": server.get("args").cloned().unwrap_or(json!([])), "env": pairs("env")})
        }
    };
    Some((name, config))
}

/// SIGINT ends the turn of a headless run (the CLI's documentation says so). Where it cannot be sent the
/// process is killed, and the conversation is resumed by the next prompt.
fn interrupt(child: &mut Child) {
    #[cfg(unix)]
    {
        let sent = Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if sent {
            return;
        }
    }
    let _ = child.kill();
}

/// A line on stderr when `TACO_CLAUDE_DEBUG` is set.
fn debug(args: std::fmt::Arguments) {
    if std::env::var_os("TACO_CLAUDE_DEBUG").is_some() {
        eprintln!("taco-agent-claude: {args}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuids_are_valid_and_distinct() {
        let (a, b) = (uuid(), uuid());
        assert!(is_uuid(&a) && is_uuid(&b));
        assert_ne!(a, b);
        assert!(!is_uuid("not-a-uuid"));
    }

    #[test]
    fn client_mcp_servers_become_cli_entries() {
        let (name, c) = client_mcp_server(
            &json!({"name": "docs", "command": "/bin/x", "args": ["a"], "env": [{"name": "K", "value": "v"}]}),
        )
        .unwrap();
        assert_eq!(name, "docs");
        assert_eq!(c["command"], "/bin/x");
        assert_eq!(c["env"]["K"], "v");
        let (_, h) =
            client_mcp_server(&json!({"type": "http", "name": "w", "url": "http://example.com/mcp", "headers": []}))
                .unwrap();
        assert_eq!(h["type"], "http");
        // The name of the permission server is reserved.
        assert!(client_mcp_server(&json!({"name": "taco", "command": "x"})).is_none());
    }

    #[test]
    fn always_allow_is_exact_for_commands() {
        assert_ne!(always_key("Bash", &json!({"command": "ls"})), always_key("Bash", &json!({"command": "rm -rf /"})));
        assert_eq!(always_key("Edit", &json!({})), "Edit");
    }
}
