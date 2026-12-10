//! A scripted ACP agent for the tests of `taco-agents`. It speaks protocol version 1 on stdio
//! and never talks to a model. The prompt text picks what it does:
//!
//! - `say <text>`: sends a message chunk and ends the turn.
//! - `edit <file>`: announces an edit, asks permission, writes the file when allowed.
//! - `read <file>`: announces a read and asks permission.
//! - `escape`: asks permission to edit a file outside its worktree (and never writes it).
//! - `wait`: does nothing until the client cancels.
//! - `crash`: writes to stderr and exits with status 3.
//! - `unknown`: calls a client method that does not exist, then ends the turn.
//! - `run <command>`: asks permission to run a command (nothing is run).
//! - `present <tool> <json>`: calls the presentation MCP server (`TACO_PRESENT_MCP_URL`) and echoes its reply.
//! - `mode`: says the session mode (`TACO_FAKE_MODES=1` offers `auto` and `default`;
//!   `TACO_FAKE_MODES=claude` offers the modes of the Claude adapter, starting in `auto`).
//! - `background <ms> <text>`: ends the turn, then after `ms` milliseconds sends `text` as a
//!   message with no prompt open, as Claude Code does when a background task of its own ends.
//! - `env <NAME>`: says the value of the environment variable `NAME` (empty when unset).
//! - `session`: says `loaded:<id>` when started via `session/load`, or `new:<id>` otherwise.
//!
//! `edit <file> [text]` writes the text (a fixed line by default).
//!
//! `TACO_FAKE_VERSION` changes the protocol version it answers `initialize` with.
//! `TACO_FAKE_LOAD_SESSION=1` advertises `loadSession: true` and handles `session/load`.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use serde_json::{Value, json};

struct Fake {
    lines: io::Lines<io::StdinLock<'static>>,
    cwd: PathBuf,
    next_request: u64,
    cancelled: bool,
    /// The session mode, changed by `session/set_mode`.
    mode: String,
    /// Whether the active session was loaded through `session/load`.
    loaded: bool,
}

/// The `modes` of the answer to `session/new` and `session/load`, per `TACO_FAKE_MODES`.
fn modes() -> Option<Value> {
    match std::env::var("TACO_FAKE_MODES").ok()?.as_str() {
        "claude" => Some(json!({"currentModeId": "auto", "availableModes": [
            {"id": "auto", "name": "Auto"},
            {"id": "default", "name": "Default"},
            {"id": "acceptEdits", "name": "Accept Edits"},
            {"id": "plan", "name": "Plan Mode"},
            {"id": "bypassPermissions", "name": "Bypass Permissions"}]})),
        _ => Some(json!({"currentModeId": "auto", "availableModes": [
            {"id": "auto", "name": "Auto"}, {"id": "default", "name": "Ask before acting"}]})),
    }
}

fn send(value: Value) {
    let mut out = io::stdout().lock();
    writeln!(out, "{value}").unwrap();
    out.flush().unwrap();
}

fn result(id: &Value, result: Value) {
    send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

impl Fake {
    fn read(&mut self) -> Option<Value> {
        loop {
            let line = self.lines.next()?.ok()?;
            if line.trim().is_empty() {
                continue;
            }
            return serde_json::from_str(&line).ok();
        }
    }

    fn update(&self, session: &str, update: Value) {
        send(json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": update}}));
    }

    /// Sends a request to the client and waits for its answer. A cancel that arrives meanwhile
    /// is remembered.
    fn ask(&mut self, method: &str, params: Value) -> Option<Result<Value, Value>> {
        self.next_request += 1;
        let id = json!(1000 + self.next_request);
        send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let message = self.read()?;
            if message.get("method").and_then(Value::as_str) == Some("session/cancel") {
                self.cancelled = true;
                continue;
            }
            if message.get("id") == Some(&id) && message.get("method").is_none() {
                return Some(match message.get("error") {
                    Some(e) => Err(e.clone()),
                    None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                });
            }
        }
    }

    fn permission(&mut self, session: &str, call: Value) -> Option<bool> {
        let answer = self
            .ask(
                "session/request_permission",
                json!({
                    "sessionId": session,
                    "toolCall": call,
                    "options": [
                        {"optionId": "allow", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "allow-all", "name": "Always allow", "kind": "allow_always"},
                        {"optionId": "reject", "name": "Reject", "kind": "reject_once"}
                    ]
                }),
            )?
            .ok()?;
        let outcome = &answer["outcome"];
        Some(outcome["outcome"] == "selected" && outcome["optionId"].as_str().is_some_and(|o| o.starts_with("allow")))
    }

    fn turn(&mut self, session: &str, text: &str) -> &'static str {
        let (command, argument) = text.split_once(' ').unwrap_or((text, ""));
        match command {
            "background" => {
                let (delay, text) = argument.split_once(' ').unwrap_or((argument, "background task finished"));
                let delay = std::time::Duration::from_millis(delay.parse().unwrap_or(200));
                let (session, text) = (session.to_owned(), text.to_owned());
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    send(json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session,
                        "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}}}));
                });
            }
            "env" => {
                let text = std::env::var(argument).unwrap_or_default();
                self.update(
                    session,
                    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}),
                );
            }
            "say" => {
                self.update(
                    session,
                    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": argument}}),
                );
            }
            "stream" => {
                for (i, chunk) in argument.split('|').enumerate() {
                    if i > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    let text = chunk.replace("\\n", "\n");
                    self.update(
                        session,
                        json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}),
                    );
                }
            }
            "run" => {
                // A command the agent wants to run; nothing is executed.
                let call = json!({
                    "toolCallId": "call-1", "title": format!("run {argument}"), "kind": "execute",
                    "status": "pending", "content": [{"type": "content", "content": {"type": "text", "text": argument}}]
                });
                let mut announced = call.clone();
                announced["sessionUpdate"] = json!("tool_call");
                self.update(session, announced);
                let Some(allowed) = self.permission(session, call) else { return "cancelled" };
                let status = if allowed { "completed" } else { "failed" };
                self.update(
                    session,
                    json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": status}),
                );
            }
            "edit" | "read" | "escape" => {
                // `edit <file> [text]`: the text defaults to a fixed line.
                let (argument, body) = match (command, argument.split_once(' ')) {
                    ("edit", Some((file, text))) => (file, format!("{text}\n")),
                    _ => (argument, "edited by the fake agent\n".to_owned()),
                };
                let (kind, path) = match command {
                    "edit" => ("edit", self.cwd.join(argument)),
                    "read" => ("read", self.cwd.join(argument)),
                    _ => ("edit", self.cwd.join("..").join("outside.txt")),
                };
                let path_text = path.to_string_lossy().into_owned();
                let mut call = json!({
                    "toolCallId": "call-1", "title": format!("{kind} {argument}"), "kind": kind,
                    "status": "pending", "locations": [{"path": path_text}]
                });
                if kind == "edit" {
                    let before = std::fs::read_to_string(&path).ok();
                    call["content"] = json!([{"type": "diff", "path": path_text, "oldText": before, "newText": body}]);
                }
                let mut announced = call.clone();
                announced["sessionUpdate"] = json!("tool_call");
                self.update(session, announced);
                let Some(allowed) = self.permission(session, call) else { return "cancelled" };
                if self.cancelled {
                    return "cancelled";
                }
                let writes = allowed && command == "edit";
                if writes {
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent).unwrap();
                    }
                    std::fs::write(&path, &body).unwrap();
                }
                let status = if allowed { "completed" } else { "failed" };
                let mut done = json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": status});
                if writes {
                    done["content"] = json!([{"type": "diff", "path": path_text, "oldText": null, "newText": body}]);
                }
                self.update(session, done);
                self.update(
                    session,
                    json!({"sessionUpdate": "usage_update", "used": 1500, "size": 200000, "cost": {"amount": 0.0125, "currency": "USD"}}),
                );
            }
            "present" => {
                let (tool, raw_args) = argument.split_once(' ').unwrap_or((argument, "{}"));
                let args: Value = serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
                let url = std::env::var("TACO_PRESENT_MCP_URL").unwrap_or_default();
                let reply = match call_present_mcp(&url, tool, &args) {
                    Ok((text, is_err)) => format!("present {tool} ok={} {text}", !is_err),
                    Err(e) => format!("present {tool} err: {e}"),
                };
                self.update(
                    session,
                    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}}),
                );
            }
            "present_perm" => {
                // Mimics Claude Code ACP: requests ACP permission for `mcp__taco-present__<tool>`
                // (kind: "other", no paths/edits) before invoking the local MCP server.
                let (tool, raw_args) = argument.split_once(' ').unwrap_or((argument, "{}"));
                let args: Value = serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
                let mcp_name = format!("mcp__taco-present__{tool}");
                let call = json!({
                    "toolCallId": format!("mcp-{tool}"),
                    "title": mcp_name,
                    "kind": "other",
                    "status": "pending",
                    "_meta": {"claudeCode": {"toolName": mcp_name}}
                });
                let Some(allowed) = self.permission(session, call) else { return "cancelled" };
                let reply = if !allowed {
                    format!("present_perm {tool} denied")
                } else {
                    let url = std::env::var("TACO_PRESENT_MCP_URL").unwrap_or_default();
                    match call_present_mcp(&url, tool, &args) {
                        Ok((text, is_err)) => format!("present_perm {tool} ok={} {text}", !is_err),
                        Err(e) => format!("present_perm {tool} err: {e}"),
                    }
                };
                self.update(
                    session,
                    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}}),
                );
            }
            "mode" => {
                let text = format!("mode:{}", self.mode);
                self.update(
                    session,
                    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}),
                );
            }
            "session" => {
                let kind = if self.loaded { "loaded" } else { "new" };
                let text = format!("{kind}:{session}");
                self.update(
                    session,
                    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}),
                );
            }
            "wait" => {
                while !self.cancelled {
                    let Some(message) = self.read() else { return "cancelled" };
                    if message.get("method").and_then(Value::as_str) == Some("session/cancel") {
                        self.cancelled = true;
                    }
                }
            }
            "crash" => {
                eprintln!("fake agent crashed on purpose");
                std::process::exit(3);
            }
            "unknown" => {
                let _ = self.ask("terminal/create", json!({"sessionId": session, "command": "ls"}));
            }
            _ => {}
        }
        if self.cancelled { "cancelled" } else { "end_turn" }
    }
}

fn call_present_mcp(url: &str, tool: &str, args: &Value) -> io::Result<(String, bool)> {
    use std::io::Read;
    use std::net::TcpStream;
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidInput, m.to_owned());
    let rest = url.strip_prefix("http://127.0.0.1:").ok_or_else(|| bad("missing TACO_PRESENT_MCP_URL"))?;
    let (port, path) = rest.split_once('/').ok_or_else(|| bad("bad url"))?;
    let port: u16 = port.parse().map_err(|_| bad("bad port"))?;
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": tool, "arguments": args}
    })
    .to_string();
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    write!(
        stream,
        "POST /{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    let (_, raw) = response.split_once("\r\n\r\n").ok_or_else(|| bad("no body"))?;
    let v: Value = serde_json::from_str(raw.trim()).map_err(|e| bad(&e.to_string()))?;
    let is_err = v["result"]["isError"].as_bool().unwrap_or(false);
    let text = v["result"]["content"][0]["text"].as_str().unwrap_or("").to_owned();
    Ok((text, is_err))
}

struct ReplayScript {
    init_msgs: Vec<Value>,
    load_msgs: Vec<Value>,
    post_load_msgs: Vec<Value>,
    prompt_msgs: Vec<Value>,
    post_load_at_prompt: bool,
    chunk_delay_ms: u64,
    after_mcp_delay_ms: u64,
    prompt_replayed: bool,
}

impl ReplayScript {
    fn load(path: &str) -> Self {
        let raw = std::fs::read_to_string(path).expect("read TACO_FAKE_REPLAY_FILE");
        let lines: Vec<Value> = raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("valid JSON line in replay file"))
            .collect();
        let is_resp = |v: &Value, id: u64| v.get("method").is_none() && v.get("id").and_then(Value::as_u64) == Some(id);
        let init_end = lines.iter().position(|v| is_resp(v, 1)).map_or(0, |i| i + 1);
        let load_end = lines[init_end..].iter().position(|v| is_resp(v, 2)).map_or(init_end, |i| init_end + i + 1);
        let prompt_end = lines[load_end..].iter().position(|v| is_resp(v, 3)).map_or(lines.len(), |i| load_end + i + 1);
        // Split post-load notifications (commands, session info, MCP warning, auth, initial usage)
        // from the streamed prompt reply chunks (the first agent_message_chunk without mcpServerStatus).
        let is_reply_chunk = |v: &Value| {
            v.pointer("/params/update/sessionUpdate").and_then(Value::as_str) == Some("agent_message_chunk")
                && v.pointer("/params/update/_meta/claudeCode/kind").and_then(Value::as_str) != Some("mcpServerStatus")
        };
        let reply_start =
            lines[load_end..prompt_end].iter().position(is_reply_chunk).map_or(load_end, |i| load_end + i);
        Self {
            init_msgs: lines[..init_end].to_vec(),
            load_msgs: lines[init_end..load_end].to_vec(),
            post_load_msgs: lines[load_end..reply_start].to_vec(),
            prompt_msgs: lines[reply_start..prompt_end].to_vec(),
            post_load_at_prompt: std::env::var("TACO_FAKE_REPLAY_POST_LOAD_AT").is_ok_and(|v| v == "prompt"),
            chunk_delay_ms: std::env::var("TACO_FAKE_REPLAY_CHUNK_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0),
            after_mcp_delay_ms: std::env::var("TACO_FAKE_REPLAY_AFTER_MCP_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            prompt_replayed: false,
        }
    }

    fn emit_batch(
        msgs: &[Value],
        req_id: Option<&Value>,
        session: Option<&str>,
        chunk_delay_ms: u64,
        after_mcp_delay_ms: u64,
    ) {
        let mut chunk_idx = 0usize;
        for msg in msgs {
            let mut m = msg.clone();
            if let Some(s) = session {
                if let Some(params) = m.get_mut("params").and_then(Value::as_object_mut)
                    && params.contains_key("sessionId")
                {
                    params.insert("sessionId".into(), json!(s));
                }
                if let Some(res) = m.get_mut("result").and_then(Value::as_object_mut)
                    && res.contains_key("sessionId")
                {
                    res.insert("sessionId".into(), json!(s));
                }
            }
            if m.get("method").is_none()
                && m.get("id").is_some()
                && let Some(id) = req_id
            {
                m["id"] = id.clone();
            }
            if chunk_delay_ms > 0
                && m.pointer("/params/update/sessionUpdate").and_then(Value::as_str) == Some("agent_message_chunk")
            {
                if chunk_idx > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(chunk_delay_ms));
                }
                chunk_idx += 1;
            }
            send(m);
            if after_mcp_delay_ms > 0
                && msg.pointer("/params/update/_meta/claudeCode/kind").and_then(Value::as_str)
                    == Some("mcpServerStatus")
            {
                std::thread::sleep(std::time::Duration::from_millis(after_mcp_delay_ms));
            }
        }
    }
}

fn main() {
    let stdin: &'static io::Stdin = Box::leak(Box::new(io::stdin()));
    let mut fake = Fake {
        lines: stdin.lock().lines(),
        cwd: std::env::current_dir().unwrap(),
        next_request: 0,
        cancelled: false,
        mode: "auto".to_owned(),
        loaded: false,
    };
    let version: u64 = std::env::var("TACO_FAKE_VERSION").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let mut replay =
        std::env::var("TACO_FAKE_REPLAY_FILE").ok().filter(|p| !p.is_empty()).map(|p| ReplayScript::load(&p));
    let load_session =
        replay.is_some() || std::env::var("TACO_FAKE_LOAD_SESSION").is_ok_and(|v| v == "1" || v == "true");
    let mut session = std::env::var("TACO_FAKE_SESSION_ID").unwrap_or_else(|_| "fake-session-1".to_owned());
    while let Some(message) = fake.read() {
        let id = message.get("id").cloned();
        match (message.get("method").and_then(Value::as_str), id) {
            (Some("initialize"), Some(id)) => {
                if let Some(script) = &replay {
                    ReplayScript::emit_batch(&script.init_msgs, Some(&id), None, 0, 0);
                } else {
                    result(
                        &id,
                        json!({"protocolVersion": version, "agentCapabilities": {"loadSession": load_session}, "agentInfo": {"name": "fake", "version": "0"}}),
                    );
                }
            }
            (Some("session/new"), Some(id)) => {
                fake.loaded = false;
                let mut created = json!({"sessionId": session});
                if let Some(modes) = modes() {
                    created["modes"] = modes;
                }
                result(&id, created);
            }
            (Some("session/load"), Some(id)) if load_session => {
                if let Some(prev) = message.pointer("/params/sessionId").and_then(Value::as_str) {
                    session = prev.to_owned();
                }
                fake.loaded = true;
                if let Some(script) = &replay {
                    ReplayScript::emit_batch(&script.load_msgs, Some(&id), Some(&session), 0, 0);
                    if !script.post_load_at_prompt {
                        ReplayScript::emit_batch(&script.post_load_msgs, None, Some(&session), 0, 0);
                    }
                } else {
                    if std::env::var_os("TACO_FAKE_REPLAY").is_some() {
                        fake.update(
                            &session,
                            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "replayed history"}}),
                        );
                    }
                    let mut loaded = json!({});
                    if let Some(modes) = modes() {
                        loaded["modes"] = modes;
                    }
                    result(&id, loaded);
                }
            }
            (Some("session/set_mode"), Some(id)) => {
                let wanted = message["params"]["modeId"].as_str().unwrap_or("").to_owned();
                if wanted == "refused" {
                    send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": "no such mode"}}));
                    continue;
                }
                fake.mode = wanted;
                result(&id, json!({}));
                fake.update(&session, json!({"sessionUpdate": "current_mode_update", "currentModeId": fake.mode}));
            }
            (Some("session/prompt"), Some(id)) => {
                fake.cancelled = false;
                if let Some(script) = replay.as_mut().filter(|s| !s.prompt_replayed && fake.loaded) {
                    script.prompt_replayed = true;
                    if script.post_load_at_prompt {
                        ReplayScript::emit_batch(
                            &script.post_load_msgs,
                            None,
                            Some(&session),
                            0,
                            script.after_mcp_delay_ms,
                        );
                    }
                    ReplayScript::emit_batch(&script.prompt_msgs, Some(&id), Some(&session), script.chunk_delay_ms, 0);
                    continue;
                }
                let text = message["params"]["prompt"][0]["text"].as_str().unwrap_or("").to_owned();
                let stop = fake.turn(&session, &text);
                result(
                    &id,
                    json!({"stopReason": stop, "usage": {"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}}),
                );
            }
            (Some("session/cancel"), None) => {}
            (Some(_), Some(id)) => {
                send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}}));
            }
            _ => {}
        }
    }
}
