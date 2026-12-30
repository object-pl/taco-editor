//! The agent as a client sees it: the binary on stdio, a scripted model server behind it. What the
//! model asks for, what the client is asked and what the model is told afterwards are all checked
//! on the wire.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use taco_agent::fake_server::{FakeServer, Recorded, Reply, Wire};

/// A path without the `\\?\` prefix that `canonicalize` adds on Windows.
fn plain(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) => PathBuf::from(rest),
        None => p,
    }
}

struct Tmp(PathBuf);

impl Tmp {
    fn new() -> Tmp {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "taco-agent-acp-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n").unwrap();
        Tmp(plain(dir.canonicalize().unwrap()))
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Agent {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    stderr: Receiver<String>,
    next_id: u64,
    session: String,
    _sessions: Option<PathBuf>,
}

/// What a prompt did, as the client saw it.
struct Run {
    updates: Vec<Value>,
    asked: Vec<Value>,
    result: Value,
}

impl Run {
    fn text(&self) -> String {
        self.updates
            .iter()
            .filter(|u| u["update"]["sessionUpdate"] == "agent_message_chunk")
            .filter_map(|u| u["update"]["content"]["text"].as_str())
            .collect()
    }

    fn stop(&self) -> &str {
        self.result["result"]["stopReason"].as_str().unwrap_or_else(|| panic!("no stop reason: {}", self.result))
    }
}

fn agent_command(args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_taco-agent"));
    cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // The test machine's own settings must not reach the agent. A test run inside a Taco agent
    // session inherits that session's `TACO_PRESENT_MCP_URL`, which would give every session
    // here the editor tools of the outer one.
    for name in [
        "TACO_AGENT_KEY",
        "TACO_AGENT_ENDPOINT",
        "TACO_AGENT_MODEL",
        "TACO_AGENT_PROVIDER",
        "TACO_AGENT_CONTEXT_TOKENS",
        "TACO_AGENT_SESSION_DIR",
        "ANTHROPIC_API_KEY",
        taco_agents::present_mcp::ENV_VAR,
    ] {
        cmd.env_remove(name);
    }
    cmd.envs(env.iter().copied());
    cmd
}

impl Agent {
    fn start(server: &FakeServer, extra: &[&str], env: &[(&str, &str)], cwd: &Path) -> Agent {
        let mut agent = Agent::handshake_with(server, extra, env);
        agent.create_session(cwd);
        agent
    }

    /// Starts the agent and finishes `initialize`, with no session created yet.
    fn handshake_with(server: &FakeServer, extra: &[&str], env: &[(&str, &str)]) -> Agent {
        Agent::handshake_expecting(server, extra, env, true)
    }

    fn handshake_expecting(server: &FakeServer, extra: &[&str], env: &[(&str, &str)], load_session: bool) -> Agent {
        let url = server.url();
        let mut args = vec!["--endpoint", url.as_str(), "--model", "fake-model"];
        args.extend_from_slice(extra);
        Agent::spawn_expecting(agent_command(&args, env), load_session)
    }

    fn create_session(&mut self, cwd: &Path) {
        let session = self.call("session/new", json!({"cwd": cwd.to_string_lossy(), "mcpServers": []}));
        self.session =
            session["result"]["sessionId"].as_str().unwrap_or_else(|| panic!("no session: {session}")).to_owned();
    }

    fn spawn(cmd: Command) -> Agent {
        Agent::spawn_expecting(cmd, true)
    }

    fn spawn_expecting(mut cmd: Command, load_session: bool) -> Agent {
        static S: AtomicUsize = AtomicUsize::new(0);
        let has_session_arg = cmd.get_args().any(|a| a == "--session-dir" || a == "--no-save-sessions");
        let has_session_env = cmd.get_envs().any(|(k, v)| k == "TACO_AGENT_SESSION_DIR" && v.is_some());
        let sessions = (!has_session_arg && !has_session_env).then(|| {
            let dir = std::env::temp_dir().join(format!(
                "taco-agent-acp-sessions-{}-{}",
                std::process::id(),
                S.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            cmd.arg("--session-dir").arg(&dir);
            dir
        });
        let mut child = cmd.spawn().expect("the agent starts");
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let stdin = child.stdin.take();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let value: Value = serde_json::from_str(&line)
                    .unwrap_or_else(|e| panic!("stdout holds a line that is not JSON ({e}): {line}"));
                if tx.send(value).is_err() {
                    return;
                }
            }
        });
        let (etx, stderr_lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = etx.send(line);
            }
        });
        let mut agent = Agent {
            child,
            stdin,
            lines,
            stderr: stderr_lines,
            next_id: 0,
            session: String::new(),
            _sessions: sessions,
        };
        let init = agent.call("initialize", json!({"protocolVersion": 1, "clientCapabilities": {}}));
        assert_eq!(init["result"]["protocolVersion"], 1, "{init}");
        assert_eq!(init["result"]["agentCapabilities"]["loadSession"], load_session, "{init}");
        assert_eq!(init["result"]["agentCapabilities"]["promptCapabilities"]["image"], false);
        agent
    }

    fn write(&mut self, value: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        writeln!(stdin, "{value}").unwrap();
        stdin.flush().unwrap();
    }

    fn recv(&self, wait: Duration) -> Option<Value> {
        match self.lines.recv_timeout(wait) {
            Ok(v) => Some(v),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => panic!("the agent closed its output"),
        }
    }

    /// A request that is answered at once, also collecting any `session/update` notifications sent before the answer.
    fn call_with_updates(&mut self, method: &str, params: Value) -> (Vec<Value>, Value) {
        self.next_id += 1;
        let id = self.next_id;
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let mut updates = Vec::new();
        loop {
            let m = self.recv(Duration::from_secs(10)).unwrap_or_else(|| panic!("no answer to {method}"));
            if m["method"] == "session/update" {
                updates.push(m["params"].clone());
            } else if m["id"] == id && m.get("method").is_none() {
                return (updates, m);
            }
        }
    }

    /// A request that is answered at once.
    fn call(&mut self, method: &str, params: Value) -> Value {
        self.call_with_updates(method, params).1
    }

    fn send_prompt(&mut self, text: &str) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let session = self.session.clone();
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt",
            "params": {"sessionId": session, "prompt": [{"type": "text", "text": text}]}}));
        id
    }

    fn answer(&mut self, request: &Value, option: &str) {
        let outcome = if option == "cancelled" {
            json!({"outcome": "cancelled"})
        } else {
            json!({"outcome": "selected", "optionId": option})
        };
        self.write(&json!({"jsonrpc": "2.0", "id": request["id"], "result": {"outcome": outcome}}));
    }

    fn cancel(&mut self) {
        let session = self.session.clone();
        self.write(&json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}));
    }

    /// Runs a prompt to its end. `decide` answers each permission request with an option id.
    fn prompt(&mut self, text: &str, mut decide: impl FnMut(&Value) -> &'static str) -> Run {
        let id = self.send_prompt(text);
        let mut run = Run { updates: Vec::new(), asked: Vec::new(), result: Value::Null };
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            let Some(m) = self.recv(Duration::from_millis(200)) else { continue };
            if m["method"] == "session/update" {
                run.updates.push(m["params"].clone());
            } else if m["method"] == "session/request_permission" {
                let option = decide(&m["params"]);
                run.asked.push(m["params"].clone());
                self.answer(&m, option);
            } else if m["id"] == id {
                run.result = m;
                return run;
            }
        }
        panic!("the prompt did not end; updates so far: {:?}", run.updates);
    }

    /// Closes the agent's input and waits for it to end. Returns how long that took.
    fn close(&mut self) -> Duration {
        let at = Instant::now();
        drop(self.stdin.take());
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                assert!(status.success());
                return at.elapsed();
            }
            assert!(at.elapsed() < Duration::from_secs(20), "the agent did not exit");
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn errors(&self) -> String {
        std::thread::sleep(Duration::from_millis(100));
        self.stderr.try_iter().collect::<Vec<_>>().join("\n")
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut exited = false;
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if !exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(dir) = &self._sessions {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// A path with `/` between the folders, as the paths of two systems are compared.
fn norm(path: &str) -> String {
    path.replace('\\', "/")
}

fn messages(request: &Recorded) -> &Vec<Value> {
    request.body["messages"].as_array().expect("messages")
}

fn tool_text(request: &Recorded) -> String {
    messages(request)
        .iter()
        .filter(|m| m["role"] == "tool")
        .filter_map(|m| m["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn wait_for(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn a_prompt_is_answered_with_the_models_text_and_the_request_carries_the_tools() {
    let server = FakeServer::start(Wire::OpenAi, vec![Reply::Text("Hello from the scripted model.".into())]);
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let run = agent.prompt("say hello", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    assert_eq!(run.text(), "Hello from the scripted model.");
    let usage = &run.result["result"]["usage"];
    assert!(usage["inputTokens"].as_u64().unwrap() > 0 && usage["totalTokens"].as_u64().unwrap() > 0, "{usage}");
    assert!(run.updates.iter().any(|u| u["update"]["sessionUpdate"] == "usage_update" && u["update"]["size"] == 32768));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/v1/chat/completions");
    assert_eq!(requests[0].body["model"], "fake-model");
    assert_eq!(requests[0].body["stream"], true);
    assert_eq!(messages(&requests[0])[0]["role"], "system");
    assert!(messages(&requests[0])[0]["content"].as_str().unwrap().contains(tmp.0.to_str().unwrap()));
    assert_eq!(messages(&requests[0])[1]["content"], "say hello");
    let names: Vec<&str> =
        requests[0].body["tools"].as_array().unwrap().iter().filter_map(|t| t["function"]["name"].as_str()).collect();
    assert_eq!(names, ["read_file", "list_dir", "search_text", "edit_file", "create_file", "run_command"]);
    assert!(requests[0].header("authorization").is_none(), "no key, no Authorization header");
}

#[test]
fn reading_and_searching_happen_without_a_question_and_reach_the_model() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![
            Reply::Calls(
                "Looking.".into(),
                vec![
                    ("read_file".into(), json!({"path": "src/lib.rs"})),
                    ("search_text".into(), json!({"pattern": "fn add"})),
                ],
            ),
            Reply::Text("It adds.".into()),
        ],
    );
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let run = agent.prompt("what does add do", |_| panic!("a read inside the folder must not ask"));
    assert_eq!(run.stop(), "end_turn");
    assert!(run.asked.is_empty());
    let calls: Vec<&Value> = run.updates.iter().filter(|u| u["update"]["sessionUpdate"] == "tool_call").collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["update"]["kind"], "read");
    assert_eq!(calls[1]["update"]["kind"], "search");
    assert_eq!(
        norm(calls[0]["update"]["locations"][0]["path"].as_str().unwrap()),
        norm(&tmp.0.join("src/lib.rs").to_string_lossy())
    );
    let second = &server.requests()[1];
    let told = tool_text(second);
    assert!(
        told.contains("1\tpub fn add(a: i32, b: i32) -> i32 {") && told.contains("src/lib.rs:1: pub fn add"),
        "{told}"
    );
    // The assistant message with its calls is in the history the model got back.
    assert!(
        messages(second)
            .iter()
            .any(|m| m["role"] == "assistant" && m["tool_calls"].as_array().is_some_and(|c| c.len() == 2))
    );
}

#[test]
fn an_edit_waits_for_the_client_with_its_diff_and_is_written_after_allow() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![
            Reply::call(
                "edit_file",
                json!({"path": "src/lib.rs", "old_string": "a + b", "new_string": "a.wrapping_add(b)"}),
            ),
            Reply::Text("Done.".into()),
        ],
    );
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let lib = tmp.0.join("src/lib.rs");
    let run = agent.prompt("use wrapping add", |_| {
        assert!(std::fs::read_to_string(&lib).unwrap().contains("a + b"), "written before the answer");
        "once"
    });
    assert_eq!(run.stop(), "end_turn");
    assert_eq!(run.asked.len(), 1);
    let call = &run.asked[0]["toolCall"];
    assert_eq!(call["kind"], "edit");
    assert_eq!(call["status"], "pending");
    assert_eq!(norm(call["locations"][0]["path"].as_str().unwrap()), norm(&lib.to_string_lossy()));
    assert_eq!(call["content"][0]["type"], "diff");
    assert!(call["content"][0]["oldText"].as_str().unwrap().contains("a + b"));
    assert!(call["content"][0]["newText"].as_str().unwrap().contains("a.wrapping_add(b)"));
    let options = run.asked[0]["options"].as_array().unwrap();
    assert_eq!(options.iter().map(|o| o["kind"].as_str().unwrap()).collect::<Vec<_>>(), ["allow_once", "reject_once"]);
    // The id of the request is the id the update announced.
    let announced = run.updates.iter().find(|u| u["update"]["sessionUpdate"] == "tool_call").unwrap();
    assert_eq!(announced["update"]["toolCallId"], call["toolCallId"]);
    assert!(std::fs::read_to_string(&lib).unwrap().contains("a.wrapping_add(b)"));
    assert!(tool_text(&server.requests()[1]).contains("edited src/lib.rs"));
}

#[test]
fn a_rejected_edit_writes_nothing_and_the_model_is_told_not_to_insist() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![
            Reply::call("create_file", json!({"path": "src/new.rs", "content": "pub fn n() {}\n"})),
            Reply::Text("Understood.".into()),
        ],
    );
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let run = agent.prompt("add a file", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    assert!(!tmp.0.join("src/new.rs").exists());
    assert!(tool_text(&server.requests()[1]).contains("rejected"), "{}", tool_text(&server.requests()[1]));
    assert_eq!(run.text(), "Understood.");
}

#[test]
fn a_command_asks_as_execute_and_runs_only_after_allow() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![
            Reply::call("run_command", json!({"command": "echo hello-from-the-command"})),
            Reply::Text("It printed.".into()),
        ],
    );
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let run = agent.prompt("run echo", |_| "once");
    assert_eq!(run.stop(), "end_turn");
    let call = &run.asked[0]["toolCall"];
    assert_eq!(call["kind"], "execute");
    assert!(call["title"].as_str().unwrap().contains("echo hello-from-the-command"));
    let told = tool_text(&server.requests()[1]);
    assert!(told.contains("exit code: 0") && told.contains("hello-from-the-command"), "{told}");
}

#[test]
fn a_command_that_is_not_allowed_does_not_run() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![Reply::call("run_command", json!({"command": "echo ran > marker.txt"})), Reply::Text("Skipped.".into())],
    );
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let run = agent.prompt("run it", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    assert!(!tmp.0.join("marker.txt").exists());
    assert!(tool_text(&server.requests()[1]).contains("did not allow"));
}

#[test]
fn a_cancel_stops_a_long_answer_and_the_server_sees_the_connection_close() {
    let server = FakeServer::start(Wire::OpenAi, vec![Reply::Slow { words: 2000, delay_ms: 20 }]);
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let id = agent.send_prompt("write a long essay");
    // Wait until text is arriving, then cancel.
    let mut chunks = 0;
    let started = Instant::now();
    while chunks == 0 {
        assert!(started.elapsed() < Duration::from_secs(10), "no text arrived");
        if let Some(m) = agent.recv(Duration::from_millis(100))
            && m["method"] == "session/update"
            && m["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
        {
            chunks += 1;
        }
    }
    let cancelled_at = Instant::now();
    agent.cancel();
    let result = loop {
        let m = agent.recv(Duration::from_secs(5)).expect("the turn ended after the cancel");
        if m["id"] == id {
            break m;
        }
    };
    assert_eq!(result["result"]["stopReason"], "cancelled");
    assert!(cancelled_at.elapsed() < Duration::from_secs(3), "the cancel took {:?}", cancelled_at.elapsed());
    wait_for("the server to see the hang-up", || server.hung_up() >= 1);
    // The session is usable afterwards.
    server.push(Reply::Text("Back again.".into()));
    assert_eq!(agent.prompt("hello again", |_| "reject").text(), "Back again.");
}

/// The status updates of the tool calls, in order.
fn tool_statuses(run: &Run) -> Vec<&str> {
    run.updates
        .iter()
        .filter(|u| u["update"]["sessionUpdate"] == "tool_call_update")
        .map(|u| u["update"]["status"].as_str().unwrap())
        .collect()
}

#[test]
fn a_question_answered_with_cancelled_ends_the_turn_and_writes_nothing() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![
            Reply::call("create_file", json!({"path": "src/never.rs", "content": "x"})),
            Reply::Text("Going on.".into()),
        ],
    );
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let run = agent.prompt("add a file", |_| "cancelled");
    assert_eq!(run.asked.len(), 1);
    assert_eq!(run.stop(), "cancelled");
    assert!(!tmp.0.join("src/never.rs").exists());
    assert_eq!(server.requests().len(), 1, "the model was asked again after the cancel");
}

#[test]
fn the_client_sees_how_each_tool_call_ended() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![
            Reply::Calls(
                String::new(),
                vec![
                    ("read_file".into(), json!({"path": "src/lib.rs"})),
                    ("read_file".into(), json!({"path": "src/missing.rs"})),
                ],
            ),
            Reply::Text("Done.".into()),
        ],
    );
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let run = agent.prompt("read both", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    assert_eq!(tool_statuses(&run), ["completed", "failed"]);
}

#[test]
fn a_cancel_while_a_question_waits_ends_the_turn_and_writes_nothing() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![Reply::call("create_file", json!({"path": "src/never.rs", "content": "x"}))],
    );
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let id = agent.send_prompt("add a file");
    loop {
        let m = agent.recv(Duration::from_secs(10)).expect("a request for permission");
        if m["method"] == "session/request_permission" {
            break;
        }
    }
    agent.cancel();
    let result = loop {
        let m = agent.recv(Duration::from_secs(5)).expect("the turn ended");
        if m["id"] == id {
            break m;
        }
    };
    assert_eq!(result["result"]["stopReason"], "cancelled");
    assert!(!tmp.0.join("src/never.rs").exists());
    assert_eq!(server.requests().len(), 1, "no second request after the cancel");
}

#[test]
fn a_cancel_stops_a_running_command() {
    let command = if cfg!(windows) { "ping -n 60 127.0.0.1" } else { "sleep 60" };
    let server = FakeServer::start(Wire::OpenAi, vec![Reply::call("run_command", json!({"command": command}))]);
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let id = agent.send_prompt("run it");
    let request = loop {
        let m = agent.recv(Duration::from_secs(10)).expect("a request for permission");
        if m["method"] == "session/request_permission" {
            break m;
        }
    };
    // The command itself, for a client that checks it (`agents.auto_allow_read_only`).
    assert_eq!(request["params"]["toolCall"]["rawInput"]["command"], command);
    agent.answer(&request, "once");
    std::thread::sleep(Duration::from_millis(500));
    let at = Instant::now();
    agent.cancel();
    let result = loop {
        let m = agent.recv(Duration::from_secs(10)).expect("the turn ended");
        if m["id"] == id {
            break m;
        }
    };
    assert_eq!(result["result"]["stopReason"], "cancelled");
    assert!(at.elapsed() < Duration::from_secs(5), "{:?}", at.elapsed());
}

#[test]
fn the_key_is_sent_to_the_model_and_nowhere_else() {
    let key = "fake-key-0123456789";
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![
            Reply::call(
                "run_command",
                json!({"command": if cfg!(windows) { "echo [%TACO_AGENT_KEY%]" } else { "echo [$TACO_AGENT_KEY]" }}),
            ),
            Reply::Text("ok".into()),
        ],
    );
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[("TACO_AGENT_KEY", key)], &tmp.0);
    let run = agent.prompt("print the key variable", |_| "once");
    assert_eq!(run.stop(), "end_turn");
    let requests = server.requests();
    assert_eq!(requests[0].header("authorization"), Some(format!("Bearer {key}").as_str()));
    let everything = format!("{} {} {}", serde_json::to_string(&run.updates).unwrap(), run.result, agent.errors());
    assert!(!everything.contains(key), "the key leaked to the client or to stderr");
    assert!(!tool_text(&requests[1]).contains(key), "a command saw the key");
}

#[test]
fn a_server_that_refuses_tools_gets_a_session_without_them() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![
            Reply::Status(
                400,
                r#"{"error":{"message":"\"auto\" tool choice requires --enable-auto-tool-choice"}}"#.into(),
            ),
            Reply::Text("I can only answer from what you tell me.".into()),
        ],
    );
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let run = agent.prompt("what is a worktree", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    assert!(
        run.text().contains("does not accept tool calls") && run.text().contains("answer from what you tell me"),
        "{}",
        run.text()
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].body.get("tools").is_some());
    assert!(requests[1].body.get("tools").is_none());
    assert!(messages(&requests[1])[0]["content"].as_str().unwrap().contains("does not accept tool calls"));
}

#[test]
fn another_error_of_the_server_fails_the_prompt_with_its_text() {
    let server = FakeServer::start(Wire::OpenAi, vec![Reply::Status(500, "model is loading".into())]);
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let run = agent.prompt("hello", |_| "reject");
    let error = &run.result["error"];
    assert_eq!(error["code"], -32603, "{}", run.result);
    assert!(
        error["message"].as_str().unwrap().contains("HTTP 500")
            && error["message"].as_str().unwrap().contains("model is loading")
    );
}

#[test]
fn a_tool_call_written_as_text_is_run_like_a_structured_one() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![Reply::TextCall("list_dir".into(), json!({"path": "src"})), Reply::Text("There is lib.rs.".into())],
    );
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let run = agent.prompt("what is in src", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    assert!(!run.text().contains("<tool_call>"), "{}", run.text());
    assert!(tool_text(&server.requests()[1]).contains("lib.rs"));
}

#[test]
fn the_turn_stops_at_the_step_limit() {
    let script = (0..5).map(|_| Reply::call("list_dir", json!({}))).collect();
    let server = FakeServer::start(Wire::OpenAi, script);
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &["--max-steps", "3"], &[], &tmp.0);
    let run = agent.prompt("loop", |_| "reject");
    assert_eq!(run.stop(), "max_turn_requests");
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn old_tool_output_is_cut_down_when_the_context_window_fills() {
    let tmp = Tmp::new();
    std::fs::write(tmp.0.join("big.txt"), "line of text that fills the window\n".repeat(1500)).unwrap();
    let mut script: Vec<Reply> =
        (0..6).map(|_| Reply::call("read_file", json!({"path": "big.txt", "limit": 100}))).collect();
    script.push(Reply::Text("Read it six times.".into()));
    let server = FakeServer::start(Wire::OpenAi, script);
    let mut agent = Agent::start(&server, &["--context-tokens", "8192"], &[], &tmp.0);
    let run = agent.prompt("read big.txt over and over", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    let requests = server.requests();
    assert_eq!(requests.len(), 7);
    let last = tool_text(requests.last().unwrap());
    assert!(
        last.contains("removed to save context"),
        "the oldest outputs stayed whole: {:?}",
        messages(requests.last().unwrap())
            .iter()
            .map(|m| (m["role"].as_str().unwrap().to_owned(), m["content"].as_str().map_or(0, str::len)))
            .collect::<Vec<_>>()
    );
    // The newest result is whole.
    let newest = messages(requests.last().unwrap()).iter().rev().find(|m| m["role"] == "tool").unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(newest.starts_with("1\tline of text"), "{}", &newest[..60]);
    // And the task is still the first user message.
    assert_eq!(messages(requests.last().unwrap())[1]["content"], "read big.txt over and over");
}

#[test]
fn project_notes_from_agents_md_reach_the_system_prompt() {
    let tmp = Tmp::new();
    std::fs::write(tmp.0.join("AGENTS.md"), "Always run cargo fmt before you finish.\n").unwrap();
    let server = FakeServer::start(Wire::OpenAi, vec![Reply::Text("ok".into())]);
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    agent.prompt("hi", |_| "reject");
    assert!(messages(&server.requests()[0])[0]["content"].as_str().unwrap().contains("Always run cargo fmt"));
}

#[test]
fn a_second_agent_process_loads_the_session_replays_it_and_continues_the_conversation() {
    let key = "fake-session-secret-key-42";
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![
            Reply::Calls(
                "Checking.".into(),
                vec![
                    ("read_file".into(), json!({"path": "src/lib.rs"})),
                    ("run_command".into(), json!({"command": "echo skipped"})),
                ],
            ),
            Reply::Text("It adds a and b.".into()),
            Reply::Text("And now the second turn.".into()),
        ],
    );
    let project = Tmp::new();
    std::fs::write(project.0.join("AGENTS.md"), "Resumed notes.\n").unwrap();
    let sessions_holder = Tmp::new();
    let session_dir = sessions_holder.0.join("sessions");
    let session_dir_arg = session_dir.to_str().unwrap();

    let session_id = {
        let mut first = Agent::start(
            &server,
            &["--session-dir", session_dir_arg],
            &[("TACO_AGENT_KEY", key), ("EXTRA_SECRET_ENV", "never-in-session-file")],
            &project.0,
        );
        let id = first.session.clone();
        assert!(
            id.strip_prefix("taco-")
                .is_some_and(|h| h.len() == 32 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))),
            "unexpected session id: {id}"
        );
        let run = first.prompt("explain add", |_| "reject");
        assert_eq!(run.stop(), "end_turn");
        assert_eq!(run.text(), "Checking.It adds a and b.");
        id
    };

    let saved_file = session_dir.join(format!("{session_id}.json"));
    let raw_saved = std::fs::read_to_string(&saved_file).unwrap();
    assert!(!raw_saved.contains(key) && !raw_saved.contains("never-in-session-file"), "{raw_saved}");
    let saved_json: Value = serde_json::from_str(&raw_saved).unwrap();
    assert_eq!(saved_json["version"], 1);
    assert_eq!(saved_json["session_id"], session_id);

    // Second process loads from disk, receives the replay before `{}`, and continues with earlier messages.
    let mut second = Agent::handshake_with(&server, &["--session-dir", session_dir_arg], &[]);
    let (replayed, loaded) = second.call_with_updates(
        "session/load",
        json!({"sessionId": session_id, "cwd": project.0.to_string_lossy(), "mcpServers": []}),
    );
    assert_eq!(loaded["result"], json!({}), "{loaded}");
    assert!(replayed.iter().all(|u| u["sessionId"] == session_id), "{replayed:?}");
    let kinds: Vec<&str> = replayed.iter().map(|u| u["update"]["sessionUpdate"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["user_message_chunk", "agent_message_chunk", "tool_call", "tool_call", "agent_message_chunk"]);
    assert_eq!(replayed[0]["update"]["content"]["text"], "explain add");
    assert_eq!(replayed[1]["update"]["content"]["text"], "Checking.");
    assert_eq!(replayed[2]["update"]["kind"], "read");
    assert_eq!(replayed[2]["update"]["status"], "completed");
    assert_eq!(
        norm(replayed[2]["update"]["locations"][0]["path"].as_str().unwrap()),
        norm(&project.0.join("src/lib.rs").to_string_lossy())
    );
    assert_eq!(replayed[3]["update"]["kind"], "execute");
    assert_eq!(replayed[3]["update"]["status"], "failed");
    assert_eq!(replayed[4]["update"]["content"]["text"], "It adds a and b.");

    second.session = session_id.clone();
    let run = second.prompt("what next", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    assert_eq!(run.text(), "And now the second turn.");
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let sent = messages(&requests[2]);
    let roles: Vec<&str> = sent.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["system", "user", "assistant", "tool", "tool", "assistant", "user"]);
    assert!(sent[0]["content"].as_str().unwrap().contains("Resumed notes."));
    assert_eq!(sent[1]["content"], "explain add");
    assert_eq!(sent[5]["content"], "It adds a and b.");
    assert_eq!(sent[6]["content"], "what next");

    // Loading a live session in the same process keeps its in-memory history and replays both turns.
    let (live_replay, live_loaded) = second.call_with_updates(
        "session/load",
        json!({"sessionId": session_id, "cwd": project.0.to_string_lossy(), "mcpServers": []}),
    );
    assert_eq!(live_loaded["result"], json!({}));
    assert_eq!(live_replay.len(), 7);
    assert_eq!(live_replay[5]["update"]["content"]["text"], "what next");
    assert_eq!(live_replay[6]["update"]["content"]["text"], "And now the second turn.");
}

#[test]
fn session_load_rejects_bad_params_with_invalid_params() {
    let server = FakeServer::start(Wire::OpenAi, vec![]);
    let tmp = Tmp::new();
    let mut agent = Agent::handshake_with(&server, &[], &[]);
    let cwd = tmp.0.to_string_lossy().into_owned();
    let valid_id = "taco-0123456789abcdef0123456789abcdef";
    let refused = |agent: &mut Agent, params: Value| {
        let reply = agent.call("session/load", params);
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
    };
    refused(&mut agent, json!({"cwd": cwd, "mcpServers": []}));
    refused(&mut agent, json!({"sessionId": "", "cwd": cwd, "mcpServers": []}));
    refused(&mut agent, json!({"sessionId": 7, "cwd": cwd, "mcpServers": []}));
    refused(&mut agent, json!({"sessionId": valid_id, "mcpServers": []}));
    refused(&mut agent, json!({"sessionId": valid_id, "cwd": "relative/path", "mcpServers": []}));
    refused(
        &mut agent,
        json!({"sessionId": valid_id, "cwd": tmp.0.join("missing").to_string_lossy(), "mcpServers": []}),
    );
    refused(
        &mut agent,
        json!({"sessionId": valid_id, "cwd": tmp.0.join("src/lib.rs").to_string_lossy(), "mcpServers": []}),
    );
    // A refused load leaves no slot behind.
    let reply = agent.call("session/prompt", json!({"sessionId": valid_id, "prompt": []}));
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
}

#[test]
fn a_second_prompt_continues_the_conversation() {
    let server = FakeServer::start(Wire::OpenAi, vec![Reply::Text("First.".into()), Reply::Text("Second.".into())]);
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    agent.prompt("one", |_| "reject");
    agent.prompt("two", |_| "reject");
    let second = &server.requests()[1];
    let roles: Vec<&str> = messages(second).iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["system", "user", "assistant", "user"]);
}

#[test]
fn bad_requests_get_errors_not_silence() {
    let server = FakeServer::start(Wire::OpenAi, vec![]);
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    let reply = agent.call("session/new", json!({"cwd": "relative/path"}));
    assert_eq!(reply["error"]["code"], -32602);
    let reply = agent.call("session/prompt", json!({"sessionId": "nope", "prompt": []}));
    assert_eq!(reply["error"]["code"], -32602);
    let reply = agent.call("terminal/create", json!({}));
    assert_eq!(reply["error"]["code"], -32601);
    assert_eq!(agent.call("session/set_mode", json!({"sessionId": "x", "modeId": "default"}))["result"], json!({}));
}

#[test]
fn the_process_ends_at_once_when_the_client_closes_its_pipe() {
    let server = FakeServer::start(Wire::OpenAi, vec![]);
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    // Well under the five seconds a running turn is given.
    let took = agent.close();
    assert!(took < Duration::from_secs(4), "{took:?}");
}

#[test]
fn a_turn_still_running_when_the_client_closes_its_pipe_is_cancelled_and_saved() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![Reply::call("create_file", json!({"path": "src/never.rs", "content": "x"}))],
    );
    let project = Tmp::new();
    let holder = Tmp::new();
    let session_dir = holder.0.join("sessions");
    let mut agent = Agent::start(&server, &["--session-dir", session_dir.to_str().unwrap()], &[], &project.0);
    agent.send_prompt("add a file");
    while agent.recv(Duration::from_secs(10)).expect("a request for permission")["method"]
        != "session/request_permission"
    {}
    agent.close();
    assert!(!project.0.join("src/never.rs").exists());
    let saved = std::fs::read_to_string(session_dir.join(format!("{}.json", agent.session))).unwrap();
    let doc: Value = serde_json::from_str(&saved).unwrap();
    let roles: Vec<&str> = doc["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "tool"], "{doc}");
    assert_eq!(doc["messages"][2]["error"], true);
}

#[test]
fn a_new_session_needs_an_absolute_path_of_a_folder() {
    let server = FakeServer::start(Wire::OpenAi, vec![]);
    let tmp = Tmp::new();
    let mut agent = Agent::handshake_with(&server, &[], &[]);
    // `.` is a folder but not absolute, the file is absolute but not a folder.
    for cwd in [json!("."), json!(tmp.0.join("src/lib.rs").to_string_lossy()), json!(7), Value::Null] {
        let reply = agent.call("session/new", json!({"cwd": cwd, "mcpServers": []}));
        assert_eq!(reply["error"]["code"], -32602, "{cwd}: {reply}");
    }
}

#[test]
fn the_editor_tools_are_offered_only_when_the_client_or_the_environment_names_their_server() {
    let variable = taco_agents::present_mcp::ENV_VAR;
    let url = "http://127.0.0.1:9/mcp/fake";
    let editor = json!([{"name": "other", "url": url}, {"name": taco_agents::present_mcp::SERVER_NAME, "url": url}]);
    let cases = [
        (json!([]), None, false),
        (json!([{"name": "other", "url": url}]), None, false),
        (editor, None, true),
        (json!([]), Some(url), true),
        (json!([]), Some(""), false),
    ];
    for (servers, value, offered) in cases {
        let server = FakeServer::start(Wire::OpenAi, vec![Reply::Text("Hello.".into())]);
        let tmp = Tmp::new();
        let env: Vec<(&str, &str)> = value.map(|v| (variable, v)).into_iter().collect();
        let mut agent = Agent::handshake_with(&server, &[], &env);
        let reply = agent.call("session/new", json!({"cwd": tmp.0.to_string_lossy(), "mcpServers": servers}));
        agent.session = reply["result"]["sessionId"].as_str().unwrap().to_owned();
        assert_eq!(agent.prompt("hi", |_| "reject").stop(), "end_turn");
        let requests = server.requests();
        let tools = requests[0].body["tools"].as_array().unwrap();
        let found = tools.iter().any(|t| t["function"]["name"] == "taco_show_diff");
        assert_eq!(found, offered, "{servers} with {variable}={value:?}");
    }
}

#[test]
fn a_missing_endpoint_is_reported_on_stderr_with_exit_status_2() {
    let out = agent_command(&["--model", "m"], &[]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("endpoint"));
    assert!(out.stdout.is_empty());
}

// The Anthropic Messages API.

fn anthropic(server: &FakeServer, cwd: &Path) -> Agent {
    anthropic_with(server, &[], cwd)
}

fn anthropic_with(server: &FakeServer, extra: &[&str], cwd: &Path) -> Agent {
    let url = server.url();
    let mut args = vec!["--provider", "anthropic", "--endpoint", url.as_str()];
    args.extend_from_slice(extra);
    let mut agent = Agent::spawn(agent_command(&args, &[("ANTHROPIC_API_KEY", "fake-anthropic-key")]));
    agent.create_session(cwd);
    agent
}

#[test]
fn the_anthropic_provider_sends_messages_with_tools_and_reads_tool_use() {
    let server = FakeServer::start(
        Wire::Anthropic,
        vec![
            Reply::Calls("Let me look.".into(), vec![("read_file".into(), json!({"path": "src/lib.rs"}))]),
            Reply::Text("It adds two numbers.".into()),
        ],
    );
    let tmp = Tmp::new();
    let mut agent = anthropic(&server, &tmp.0);
    let run = agent.prompt("what does add do", |_| panic!("a read must not ask"));
    assert_eq!(run.stop(), "end_turn");
    assert_eq!(run.text(), "Let me look.It adds two numbers.");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let first = &requests[0];
    assert_eq!(first.path, "/v1/messages");
    assert_eq!(first.header("x-api-key"), Some("fake-anthropic-key"));
    assert_eq!(first.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(first.body["model"], "claude-sonnet-5-5");
    assert_eq!(first.body["stream"], true);
    assert_eq!(first.body["max_tokens"], 8192);
    assert!(first.body["system"][0]["text"].as_str().unwrap().contains("Taco's coding agent"));
    assert_eq!(first.body["system"][0]["cache_control"], json!({"type": "ephemeral"}));
    assert_eq!(first.body["messages"][0]["role"], "user");
    assert_eq!(first.body["tools"].as_array().unwrap().len(), 6);
    assert_eq!(first.body["tools"][0]["input_schema"]["type"], "object");
    assert_eq!(first.body["tools"][5]["cache_control"], json!({"type": "ephemeral"}));
    let second = &requests[1];
    // The cached prefix has to be the same in every request, or nothing is read from the cache.
    assert_eq!(second.body["system"], first.body["system"]);
    assert_eq!(second.body["tools"], first.body["tools"]);
    let m = second.body["messages"].as_array().unwrap();
    assert_eq!(m[1]["role"], "assistant");
    assert_eq!(m[1]["content"][0]["type"], "text");
    assert_eq!(m[1]["content"][1]["type"], "tool_use");
    assert_eq!(m[1]["content"][1]["input"]["path"], "src/lib.rs");
    assert_eq!(m[2]["role"], "user");
    assert_eq!(m[2]["content"][0]["type"], "tool_result");
    assert_eq!(m[2]["content"][0]["tool_use_id"], m[1]["content"][1]["id"]);
    assert!(m[2]["content"][0]["content"].as_str().unwrap().contains("pub fn add"));
    assert!(!agent.errors().contains("fake-anthropic-key"));
}

#[test]
fn no_prompt_cache_sends_no_cache_marker() {
    let server = FakeServer::start(Wire::Anthropic, vec![Reply::Text("Hello.".into())]);
    let tmp = Tmp::new();
    let mut agent = anthropic_with(&server, &["--no-prompt-cache"], &tmp.0);
    assert_eq!(agent.prompt("hello", |_| "reject").stop(), "end_turn");
    let requests = server.requests();
    assert!(requests[0].body["system"].as_str().unwrap().contains("Taco's coding agent"));
    assert!(!requests[0].body.to_string().contains("cache_control"));
}

#[test]
fn a_refused_cache_marker_is_reported_and_not_taken_for_missing_tool_support() {
    let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"tools.5.cache_control: Extra inputs are not permitted"}}"#;
    let server = FakeServer::start(Wire::Anthropic, vec![Reply::Status(400, body.into())]);
    let tmp = Tmp::new();
    let mut agent = anthropic(&server, &tmp.0);
    let run = agent.prompt("hello", |_| "reject");
    assert!(run.result["error"]["message"].as_str().unwrap().contains("cache_control"), "{}", run.result);
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn an_edit_through_the_anthropic_provider_asks_the_client_and_reports_a_rejection_as_an_error_result() {
    let server = FakeServer::start(
        Wire::Anthropic,
        vec![
            Reply::call("edit_file", json!({"path": "src/lib.rs", "old_string": "a + b", "new_string": "b + a"})),
            Reply::Text("Not changed.".into()),
        ],
    );
    let tmp = Tmp::new();
    let mut agent = anthropic(&server, &tmp.0);
    let run = agent.prompt("swap the operands", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    assert_eq!(run.asked[0]["toolCall"]["kind"], "edit");
    assert!(std::fs::read_to_string(tmp.0.join("src/lib.rs")).unwrap().contains("a + b"));
    let result = &server.requests()[1].body["messages"][2]["content"][0];
    assert_eq!(result["is_error"], true);
    assert!(result["content"].as_str().unwrap().contains("rejected"));
}

#[test]
fn an_allowed_edit_through_the_anthropic_provider_is_written() {
    let server = FakeServer::start(
        Wire::Anthropic,
        vec![
            Reply::call("create_file", json!({"path": "src/made.rs", "content": "pub fn made() {}\n"})),
            Reply::Text("Created.".into()),
        ],
    );
    let tmp = Tmp::new();
    let mut agent = anthropic(&server, &tmp.0);
    let run = agent.prompt("add made.rs", |_| "once");
    assert_eq!(run.stop(), "end_turn");
    assert_eq!(std::fs::read_to_string(tmp.0.join("src/made.rs")).unwrap(), "pub fn made() {}\n");
}

#[test]
fn a_cancel_stops_an_anthropic_stream_too() {
    let server = FakeServer::start(Wire::Anthropic, vec![Reply::Slow { words: 2000, delay_ms: 20 }]);
    let tmp = Tmp::new();
    let mut agent = anthropic(&server, &tmp.0);
    let id = agent.send_prompt("an essay");
    loop {
        let m = agent.recv(Duration::from_secs(10)).expect("text arrives");
        if m["params"]["update"]["sessionUpdate"] == "agent_message_chunk" {
            break;
        }
    }
    agent.cancel();
    let result = loop {
        let m = agent.recv(Duration::from_secs(5)).expect("the turn ended");
        if m["id"] == id {
            break m;
        }
    };
    assert_eq!(result["result"]["stopReason"], "cancelled");
    wait_for("the hang-up", || server.hung_up() >= 1);
}

#[test]
fn the_anthropic_provider_without_a_key_does_not_start() {
    let url = "http://127.0.0.1:9/v1";
    let out = agent_command(&["--provider", "anthropic", "--endpoint", url], &[]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("ANTHROPIC_API_KEY"));
}

#[test]
fn an_anthropic_error_response_fails_the_prompt_with_the_servers_words() {
    let server = FakeServer::start(
        Wire::Anthropic,
        vec![Reply::Status(
            401,
            r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#.into(),
        )],
    );
    let tmp = Tmp::new();
    let mut agent = anthropic(&server, &tmp.0);
    let run = agent.prompt("hello", |_| "reject");
    let message = run.result["error"]["message"].as_str().unwrap();
    assert!(message.contains("401") && message.contains("authentication_error"), "{message}");
}

#[test]
fn a_prompt_that_follows_the_previous_answer_at_once_is_not_refused() {
    // The session is free before the client hears that the turn ended, so no timing can refuse the next prompt.
    let server = FakeServer::start(Wire::OpenAi, (0..30).map(|i| Reply::Text(format!("answer {i}"))).collect());
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    for i in 0..30 {
        let run = agent.prompt(&format!("question {i}"), |_| "reject");
        assert_eq!(run.stop(), "end_turn", "prompt {i}: {}", run.result);
        assert_eq!(run.text(), format!("answer {i}"));
    }
}

#[test]
fn session_load_refuses_unknown_damaged_wrong_version_wrong_root_oversized_and_hostile_ids() {
    let server = FakeServer::start(Wire::OpenAi, vec![Reply::Text("Saved.".into())]);
    let project_a = Tmp::new();
    let project_b = Tmp::new();
    let holder = Tmp::new();
    let session_dir = holder.0.join("sessions");
    std::fs::create_dir_all(&session_dir).unwrap();
    let dir_arg = session_dir.to_str().unwrap();

    let real_id = {
        let mut first = Agent::start(&server, &["--session-dir", dir_arg], &[], &project_a.0);
        assert_eq!(first.prompt("remember this", |_| "reject").stop(), "end_turn");
        first.session.clone()
    };

    // Bait file one level up, in case `../x` ever built a path before validating the id.
    let cwd_a = project_a.0.to_string_lossy().into_owned();
    let cwd_b = project_b.0.to_string_lossy().into_owned();
    std::fs::write(
        holder.0.join("x.json"),
        json!({"version": 1, "session_id": "../x", "root": cwd_a, "messages": []}).to_string(),
    )
    .unwrap();

    let damaged_id = "taco-10000000000000000000000000000001";
    std::fs::write(session_dir.join(format!("{damaged_id}.json")), "{not valid json").unwrap();

    let bad_msg_id = "taco-10000000000000000000000000000002";
    std::fs::write(
        session_dir.join(format!("{bad_msg_id}.json")),
        json!({"version": 1, "session_id": bad_msg_id, "root": cwd_a, "messages": [{"role": "bogus"}]}).to_string(),
    )
    .unwrap();

    let wrong_ver_id = "taco-10000000000000000000000000000003";
    std::fs::write(
        session_dir.join(format!("{wrong_ver_id}.json")),
        json!({"version": 2, "session_id": wrong_ver_id, "root": cwd_a, "messages": []}).to_string(),
    )
    .unwrap();

    let oversized_id = "taco-10000000000000000000000000000004";
    std::fs::write(
        session_dir.join(format!("{oversized_id}.json")),
        json!({
            "version": 1,
            "session_id": oversized_id,
            "root": cwd_a,
            "messages": [{"role": "user", "text": "x".repeat(16 * 1024 * 1024)}],
        })
        .to_string(),
    )
    .unwrap();

    let unknown_id = "taco-10000000000000000000000000000005";

    let empty_call_id = "taco-10000000000000000000000000000006";
    std::fs::write(
        session_dir.join(format!("{empty_call_id}.json")),
        json!({
            "version": 1,
            "session_id": empty_call_id,
            "root": cwd_a,
            "messages": [
                {"role": "user", "text": "hi"},
                {"role": "assistant", "text": "", "calls": [{"id": "", "name": "list_dir", "arguments": "{}"}]},
            ],
        })
        .to_string(),
    )
    .unwrap();

    let empty_call_name = "taco-10000000000000000000000000000007";
    std::fs::write(
        session_dir.join(format!("{empty_call_name}.json")),
        json!({
            "version": 1,
            "session_id": empty_call_name,
            "root": cwd_a,
            "messages": [
                {"role": "user", "text": "hi"},
                {"role": "assistant", "text": "", "calls": [{"id": "c1", "name": "", "arguments": "{}"}]},
            ],
        })
        .to_string(),
    )
    .unwrap();

    let mut agent = Agent::handshake_with(&server, &["--session-dir", dir_arg], &[]);
    let long_id = format!("taco-{}", "a".repeat(5000));
    let abs_id = session_dir.join(&real_id).to_string_lossy().into_owned();
    for bad_id in [
        "",
        "../x",
        "../../x",
        "..\\x",
        "/etc/passwd",
        abs_id.as_str(),
        long_id.as_str(),
        "taco-1",
        "taco-1000000000000000000000000000000A",
        unknown_id,
        damaged_id,
        bad_msg_id,
        wrong_ver_id,
        empty_call_id,
        empty_call_name,
    ] {
        let (replayed, reply) =
            agent.call_with_updates("session/load", json!({"sessionId": bad_id, "cwd": cwd_a, "mcpServers": []}));
        assert!(replayed.is_empty(), "unexpected replay for {bad_id}: {replayed:?}");
        assert!(reply.get("error").is_some(), "expected error for {bad_id}, got {reply}");
        let prompt = agent.call("session/prompt", json!({"sessionId": bad_id, "prompt": []}));
        assert!(prompt.get("error").is_some(), "refused load created a slot for {bad_id}: {prompt}");
    }

    let (replayed, oversized_reply) =
        agent.call_with_updates("session/load", json!({"sessionId": oversized_id, "cwd": cwd_a, "mcpServers": []}));
    assert!(replayed.is_empty());
    assert!(oversized_reply["error"]["message"].as_str().unwrap().contains("exceeds 16 MiB"), "{oversized_reply}");
    assert!(agent.call("session/prompt", json!({"sessionId": oversized_id, "prompt": []})).get("error").is_some());

    // Wrong root on a saved session is refused and leaves no slot.
    let (replayed, wrong_root) =
        agent.call_with_updates("session/load", json!({"sessionId": real_id, "cwd": cwd_b, "mcpServers": []}));
    assert!(replayed.is_empty());
    assert!(wrong_root.get("error").is_some(), "{wrong_root}");
    assert!(agent.call("session/prompt", json!({"sessionId": real_id, "prompt": []})).get("error").is_some());

    // Correct root succeeds; wrong root on that now-live session is refused too.
    let (replayed, ok) =
        agent.call_with_updates("session/load", json!({"sessionId": real_id, "cwd": cwd_a, "mcpServers": []}));
    assert_eq!(ok["result"], json!({}));
    assert_eq!(replayed.len(), 2);
    let (_, live_wrong_root) =
        agent.call_with_updates("session/load", json!({"sessionId": real_id, "cwd": cwd_b, "mcpServers": []}));
    assert!(live_wrong_root.get("error").is_some(), "{live_wrong_root}");
}

#[test]
fn saving_off_or_an_unusable_folder_announces_load_session_false_and_save_failure_warns_once() {
    let server = FakeServer::start(
        Wire::OpenAi,
        ["One.", "Two.", "Three.", "Four."].map(|text| Reply::Text(text.into())).to_vec(),
    );
    let project = Tmp::new();
    let holder = Tmp::new();

    let untouched = holder.0.join("untouched-sessions");
    let mut off = Agent::handshake_expecting(
        &server,
        &["--session-dir", untouched.to_str().unwrap(), "--no-save-sessions"],
        &[],
        false,
    );
    off.create_session(&project.0);
    assert_eq!(off.prompt("hello", |_| "reject").stop(), "end_turn");
    let live_id = off.session.clone();
    let (replayed, refused_live) = off.call_with_updates(
        "session/load",
        json!({"sessionId": live_id, "cwd": project.0.to_string_lossy(), "mcpServers": []}),
    );
    assert!(replayed.is_empty());
    assert!(refused_live["error"]["message"].as_str().unwrap().contains("session saving is off"), "{refused_live}");
    assert!(!untouched.exists(), "--no-save-sessions touched the disk");
    assert!(!off.errors().contains("could not save session"));
    drop(off);

    let blocker = holder.0.join("not-a-folder");
    std::fs::write(&blocker, "file").unwrap();
    let mut broken = Agent::handshake_expecting(&server, &["--session-dir", blocker.to_str().unwrap()], &[], false);
    broken.create_session(&project.0);
    assert_eq!(broken.prompt("turn one", |_| "reject").stop(), "end_turn");
    assert_eq!(broken.prompt("turn two", |_| "reject").stop(), "end_turn");
    assert_eq!(broken.prompt("turn three", |_| "reject").stop(), "end_turn");
    let errors = broken.errors();
    assert_eq!(errors.matches("could not save session").count(), 1, "{errors}");
}

#[cfg(unix)]
#[test]
fn session_folder_and_files_have_private_permissions_on_unix() {
    use std::os::unix::fs::PermissionsExt;

    let server = FakeServer::start(
        Wire::OpenAi,
        vec![Reply::Text("First.".into()), Reply::Text("Second.".into()), Reply::Text("Third.".into())],
    );
    let project = Tmp::new();
    let holder = Tmp::new();

    // A new session folder is created with 0700 and its files with 0600.
    let created_dir = holder.0.join("created-state").join("sessions");
    let mut agent = Agent::start(&server, &["--session-dir", created_dir.to_str().unwrap()], &[], &project.0);
    assert_eq!(agent.prompt("one", |_| "reject").stop(), "end_turn");
    let file = created_dir.join(format!("{}.json", agent.session));
    assert_eq!(std::fs::metadata(&created_dir).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(agent.prompt("two", |_| "reject").stop(), "end_turn");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    drop(agent);

    // An existing folder keeps its own permissions while files written inside it are still 0600.
    let existing_dir = holder.0.join("existing-sessions");
    std::fs::create_dir_all(&existing_dir).unwrap();
    std::fs::set_permissions(&existing_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut agent = Agent::start(&server, &["--session-dir", existing_dir.to_str().unwrap()], &[], &project.0);
    assert_eq!(agent.prompt("three", |_| "reject").stop(), "end_turn");
    let file2 = existing_dir.join(format!("{}.json", agent.session));
    assert_eq!(std::fs::metadata(&existing_dir).unwrap().permissions().mode() & 0o777, 0o755);
    assert_eq!(std::fs::metadata(&file2).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn old_session_and_tmp_files_are_deleted_at_start_while_recent_foreign_and_symlinks_stay() {
    let holder = Tmp::new();
    let project = Tmp::new();
    let session_dir = holder.0.join("sessions");
    std::fs::create_dir_all(&session_dir).unwrap();

    let make_aged_with = |path: &Path, body: &str, days: u64| {
        std::fs::write(path, body).unwrap();
        let when = std::time::SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
    };
    let make_aged = |path: &Path, days: u64| make_aged_with(path, "{}", days);

    let old_session = session_dir.join("taco-11111111111111111111111111111111.json");
    let old_tmp = session_dir.join(".taco-11111111111111111111111111111111.0123456789abcdef.tmp");
    let old_check = session_dir.join(".check.0123456789abcdef.tmp");
    let fresh_session = session_dir.join("taco-22222222222222222222222222222222.json");
    let foreign_txt = session_dir.join("notes.txt");
    let foreign_json = session_dir.join("taco-1.json");
    let foreign_tmp = session_dir.join(".taco-11111111111111111111111111111111.short.tmp");
    let foreign_check = session_dir.join(".check.nothex.tmp");

    make_aged(&old_session, 31);
    make_aged(&old_tmp, 31);
    make_aged(&old_check, 31);
    make_aged(&fresh_session, 1);
    make_aged(&foreign_txt, 45);
    make_aged(&foreign_json, 45);
    make_aged(&foreign_tmp, 45);
    make_aged(&foreign_check, 45);

    #[cfg(unix)]
    let (link_path, link_id) = {
        let id = "taco-33333333333333333333333333333333";
        let target = holder.0.join("outside-target.json");
        let valid_doc = json!({
            "version": 1,
            "session_id": id,
            "root": project.0.to_string_lossy(),
            "messages": [{"role": "user", "text": "from outside"}],
        })
        .to_string();
        make_aged_with(&target, &valid_doc, 45);
        let link = session_dir.join(format!("{id}.json"));
        std::os::unix::fs::symlink(&target, &link).unwrap();
        (link, id)
    };

    let server = FakeServer::start(Wire::OpenAi, vec![]);
    let mut agent = Agent::handshake_with(&server, &[], &[("TACO_AGENT_SESSION_DIR", session_dir.to_str().unwrap())]);

    assert!(!old_session.exists(), "31-day-old session file was not deleted");
    assert!(!old_tmp.exists(), "31-day-old crashed .tmp file was not deleted");
    assert!(!old_check.exists(), "31-day-old .check probe file was not deleted");
    assert!(fresh_session.exists(), "recent session file was deleted");
    assert!(foreign_txt.exists(), "foreign text file was deleted");
    assert!(foreign_json.exists(), "foreign json file was deleted");
    assert!(foreign_tmp.exists(), "foreign tmp file was deleted");
    assert!(foreign_check.exists(), "foreign check file was deleted");

    #[cfg(unix)]
    {
        assert!(std::fs::symlink_metadata(&link_path).is_ok(), "symlink entry was followed and deleted");
        let (replayed, reply) = agent.call_with_updates(
            "session/load",
            json!({"sessionId": link_id, "cwd": project.0.to_string_lossy(), "mcpServers": []}),
        );
        assert!(replayed.is_empty());
        assert!(reply["error"]["message"].as_str().unwrap().contains("not a regular file"), "{reply}");
    }
    let _ = (&mut agent, &project);
}

#[test]
fn a_cancelled_turn_and_a_history_cut_mid_tool_call_load_for_both_providers() {
    let holder = Tmp::new();
    let session_dir = holder.0.join("sessions");
    let dir_arg = session_dir.to_str().unwrap();
    let project = Tmp::new();
    let cwd = project.0.to_string_lossy().into_owned();

    // 1. A real turn cancelled while waiting for permission on the first of two tool calls.
    let openai_server = FakeServer::start(
        Wire::OpenAi,
        vec![
            Reply::Calls(
                "Starting edits.".into(),
                vec![
                    ("create_file".into(), json!({"path": "src/never.rs", "content": "x"})),
                    ("read_file".into(), json!({"path": "src/lib.rs"})),
                ],
            ),
            Reply::Text("Recovered after cancel.".into()),
        ],
    );
    let cancelled_id = {
        let mut first = Agent::start(&openai_server, &["--session-dir", dir_arg], &[], &project.0);
        let prompt_id = first.send_prompt("make changes");
        loop {
            let m = first.recv(Duration::from_secs(10)).expect("permission request");
            if m["method"] == "session/request_permission" {
                break;
            }
        }
        first.cancel();
        let done = loop {
            let m = first.recv(Duration::from_secs(5)).expect("cancelled turn ends");
            if m["id"] == prompt_id {
                break m;
            }
        };
        assert_eq!(done["result"]["stopReason"], "cancelled");
        first.session.clone()
    };

    let mut resumed_openai = Agent::handshake_with(&openai_server, &["--session-dir", dir_arg], &[]);
    let (replayed, loaded) = resumed_openai
        .call_with_updates("session/load", json!({"sessionId": cancelled_id, "cwd": cwd, "mcpServers": []}));
    assert_eq!(loaded["result"], json!({}), "{loaded}");
    let statuses: Vec<(&str, Option<&str>)> = replayed
        .iter()
        .map(|u| (u["update"]["sessionUpdate"].as_str().unwrap(), u["update"]["status"].as_str()))
        .collect();
    assert_eq!(
        statuses,
        [
            ("user_message_chunk", None),
            ("agent_message_chunk", None),
            ("tool_call", Some("failed")),
            ("tool_call", Some("failed")),
        ]
    );
    resumed_openai.session = cancelled_id;
    let run = resumed_openai.prompt("continue now", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    assert_eq!(run.text(), "Recovered after cancel.");
    let req = &openai_server.requests()[1];
    let roles: Vec<&str> = messages(req).iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["system", "user", "assistant", "tool", "tool", "user"]);

    // 2. A session file cut mid-tool-call (one of two tool results missing) loaded by the Anthropic provider.
    let cut_id = "taco-44444444444444444444444444444444";
    std::fs::write(
        session_dir.join(format!("{cut_id}.json")),
        json!({
            "version": 1,
            "session_id": cut_id,
            "root": cwd,
            "messages": [
                {"role": "user", "text": "inspect repo"},
                {
                    "role": "assistant",
                    "text": "Reading two things.",
                    "calls": [
                        {"id": "c1", "name": "read_file", "arguments": "{\"path\":\"src/lib.rs\"}"},
                        {"id": "c2", "name": "list_dir", "arguments": "{}"}
                    ]
                },
                {"role": "tool", "call_id": "c1", "name": "read_file", "text": "1\tpub fn add", "error": false}
            ]
        })
        .to_string(),
    )
    .unwrap();

    let anthropic_server = FakeServer::start(Wire::Anthropic, vec![Reply::Text("Anthropic continued.".into())]);
    let url = anthropic_server.url();
    let mut resumed_anthropic = Agent::spawn(agent_command(
        &["--provider", "anthropic", "--endpoint", url.as_str(), "--session-dir", dir_arg],
        &[("ANTHROPIC_API_KEY", "fake-anthropic-key")],
    ));
    let (replayed, loaded) =
        resumed_anthropic.call_with_updates("session/load", json!({"sessionId": cut_id, "cwd": cwd, "mcpServers": []}));
    assert_eq!(loaded["result"], json!({}), "{loaded}");
    assert_eq!(replayed[2]["update"]["status"], "completed");
    assert_eq!(replayed[3]["update"]["status"], "failed");
    resumed_anthropic.session = cut_id.to_owned();
    let run = resumed_anthropic.prompt("finish up", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    assert_eq!(run.text(), "Anthropic continued.");
    let anth_requests = anthropic_server.requests();
    let anth_msgs = anth_requests[0].body["messages"].as_array().unwrap();
    assert_eq!(anth_msgs.len(), 3);
    assert_eq!(anth_msgs[1]["role"], "assistant");
    assert_eq!(anth_msgs[1]["content"].as_array().unwrap().len(), 3);
    let user_blocks = anth_msgs[2]["content"].as_array().unwrap();
    assert_eq!(user_blocks[0]["type"], "tool_result");
    assert_eq!(user_blocks[0]["tool_use_id"], "c1");
    assert!(user_blocks[0].get("is_error").is_none());
    assert_eq!(user_blocks[1]["type"], "tool_result");
    assert_eq!(user_blocks[1]["tool_use_id"], "c2");
    assert_eq!(user_blocks[1]["is_error"], true);
    assert_eq!(user_blocks[2]["type"], "text");
    assert_eq!(user_blocks[2]["text"], "finish up");
}

#[test]
fn empty_or_blank_prompt_is_refused_without_blocking_or_polluting_the_session() {
    let server = FakeServer::start(Wire::OpenAi, vec![Reply::Text("Good answer.".into())]);
    let project = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &project.0);
    let session = agent.session.clone();
    for bad_prompt in [json!([]), json!([{"type": "text", "text": ""}]), json!([{"type": "text", "text": "  \n\t "}])] {
        let reply = agent.call("session/prompt", json!({"sessionId": session, "prompt": bad_prompt}));
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
    }
    assert!(server.requests().is_empty());

    let run = agent.prompt("real question", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    assert_eq!(run.text(), "Good answer.");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let sent = messages(&requests[0]);
    let roles: Vec<&str> = sent.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["system", "user"]);
    assert_eq!(sent[1]["content"], "real question");
}

#[test]
fn a_failed_first_step_does_not_save_the_unanswered_question_and_the_next_prompt_works() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![Reply::Status(500, "temporary outage".into()), Reply::Text("Worked now.".into())],
    );
    let project = Tmp::new();
    let holder = Tmp::new();
    let session_dir = holder.0.join("sessions");
    let dir_arg = session_dir.to_str().unwrap();
    let mut agent = Agent::start(&server, &["--session-dir", dir_arg], &[], &project.0);

    let failed = agent.prompt("unanswered question", |_| "reject");
    assert_eq!(failed.result["error"]["code"], -32603, "{}", failed.result);

    let saved_path = session_dir.join(format!("{}.json", agent.session));
    let raw = std::fs::read_to_string(&saved_path).unwrap();
    assert!(!raw.contains("unanswered question"), "{raw}");
    let doc: Value = serde_json::from_str(&raw).unwrap();
    assert!(doc["messages"].as_array().unwrap().is_empty(), "{doc}");

    let ok = agent.prompt("answered question", |_| "reject");
    assert_eq!(ok.stop(), "end_turn");
    assert_eq!(ok.text(), "Worked now.");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let second_msgs = messages(&requests[1]);
    let roles: Vec<&str> = second_msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["system", "user"]);
    assert_eq!(second_msgs[1]["content"], "answered question");
}

#[test]
fn two_steps_with_text_tool_calls_get_distinct_call_ids_in_the_history() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![
            Reply::TextCall("list_dir".into(), json!({"path": "src"})),
            Reply::TextCall("read_file".into(), json!({"path": "src/lib.rs"})),
            Reply::Text("Inspected.".into()),
        ],
    );
    let project = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &project.0);
    let run = agent.prompt("inspect twice", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let ids: Vec<String> = messages(&requests[2])
        .iter()
        .filter(|m| m["role"] == "assistant")
        .filter_map(|m| m["tool_calls"].as_array())
        .flatten()
        .map(|c| c["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert_ne!(ids[0], ids[1], "text tool call ids collided across steps: {ids:?}");
}

#[test]
fn a_new_session_without_a_turn_loads_in_a_second_process_and_replays_nothing() {
    let server = FakeServer::start(Wire::OpenAi, vec![Reply::Text("First answer.".into())]);
    let project = Tmp::new();
    let holder = Tmp::new();
    let session_dir = holder.0.join("sessions");
    let dir_arg = session_dir.to_str().unwrap();

    let session_id = {
        let first = Agent::start(&server, &["--session-dir", dir_arg], &[], &project.0);
        first.session.clone()
    };

    let mut second = Agent::handshake_with(&server, &["--session-dir", dir_arg], &[]);
    let (replayed, loaded) = second.call_with_updates(
        "session/load",
        json!({"sessionId": session_id, "cwd": project.0.to_string_lossy(), "mcpServers": []}),
    );
    assert_eq!(loaded["result"], json!({}), "{loaded}");
    assert!(replayed.is_empty(), "{replayed:?}");
    second.session = session_id;
    let run = second.prompt("start now", |_| "reject");
    assert_eq!(run.stop(), "end_turn");
    assert_eq!(run.text(), "First answer.");
}

#[test]
fn the_first_finished_step_is_saved_to_disk_while_the_second_step_waits_for_permission() {
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![
            Reply::call("read_file", json!({"path": "src/lib.rs"})),
            Reply::call("create_file", json!({"path": "src/two.rs", "content": "pub fn two() {}\n"})),
            Reply::Text("Finished.".into()),
        ],
    );
    let project = Tmp::new();
    let holder = Tmp::new();
    let session_dir = holder.0.join("sessions");
    let dir_arg = session_dir.to_str().unwrap();
    let mut agent = Agent::start(&server, &["--session-dir", dir_arg], &[], &project.0);
    let saved_file = session_dir.join(format!("{}.json", agent.session));

    let prompt_id = agent.send_prompt("read first then edit");
    let request = {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline, "timed out waiting for permission request");
            if let Some(m) = agent.recv(Duration::from_millis(200))
                && m["method"] == "session/request_permission"
            {
                break m;
            }
        }
    };

    // Step 2 is still waiting for permission, and step 1 is already saved on disk.
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&saved_file).unwrap()).unwrap();
    let msgs = doc["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3, "{doc}");
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[2]["role"], "tool");
    assert!(msgs[2]["text"].as_str().unwrap().contains("pub fn add"), "{msgs:?}");

    agent.answer(&request, "reject");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for turn end");
        if let Some(m) = agent.recv(Duration::from_millis(200))
            && m["id"] == prompt_id
        {
            assert_eq!(m["result"]["stopReason"], "end_turn", "{m}");
            break;
        }
    }
}

#[cfg(unix)]
#[test]
fn a_symlinked_session_folder_supports_cleaning_saving_and_loading() {
    let holder = Tmp::new();
    let project = Tmp::new();
    let real_dir = holder.0.join("real-sessions");
    std::fs::create_dir_all(&real_dir).unwrap();
    let link_dir = holder.0.join("linked-sessions");
    std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

    let old = real_dir.join("taco-55555555555555555555555555555555.json");
    std::fs::write(&old, "{}").unwrap();
    let thirty_one_days_ago = std::time::SystemTime::now() - Duration::from_secs(31 * 24 * 60 * 60);
    std::fs::File::options().write(true).open(&old).unwrap().set_modified(thirty_one_days_ago).unwrap();

    let server = FakeServer::start(
        Wire::OpenAi,
        vec![Reply::Text("Saved via link.".into()), Reply::Text("Continued via link.".into())],
    );
    let link_arg = link_dir.to_str().unwrap();
    let session_id = {
        let mut first = Agent::start(&server, &["--session-dir", link_arg], &[], &project.0);
        assert!(!old.exists(), "30-day cleaning did not follow symlinked session folder");
        assert_eq!(first.prompt("through symlink", |_| "reject").stop(), "end_turn");
        first.session.clone()
    };
    assert!(real_dir.join(format!("{session_id}.json")).exists());

    let mut second = Agent::handshake_with(&server, &["--session-dir", link_arg], &[]);
    let (replayed, loaded) = second.call_with_updates(
        "session/load",
        json!({"sessionId": session_id, "cwd": project.0.to_string_lossy(), "mcpServers": []}),
    );
    assert_eq!(loaded["result"], json!({}), "{loaded}");
    assert_eq!(replayed.len(), 2);
    assert_eq!(replayed[0]["update"]["content"]["text"], "through symlink");
    assert_eq!(replayed[1]["update"]["content"]["text"], "Saved via link.");
    second.session = session_id;
    assert_eq!(second.prompt("next turn", |_| "reject").text(), "Continued via link.");
    let requests = server.requests();
    let roles: Vec<&str> = messages(&requests[1]).iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["system", "user", "assistant", "user"]);
}

#[test]
fn a_command_run_by_the_agent_does_not_inherit_provider_keys_or_present_mcp_url() {
    let anth = "fake-anth-secret-111";
    let oai = "fake-oai-secret-222";
    let mcp = "http://127.0.0.1:9/mcp/fake-secret-333";
    let command = if cfg!(windows) {
        "echo [%ANTHROPIC_API_KEY%][%OPENAI_API_KEY%][%TACO_PRESENT_MCP_URL%]"
    } else {
        "echo [$ANTHROPIC_API_KEY][$OPENAI_API_KEY][$TACO_PRESENT_MCP_URL]"
    };
    let server = FakeServer::start(
        Wire::OpenAi,
        vec![Reply::call("run_command", json!({"command": command})), Reply::Text("ok".into())],
    );
    let project = Tmp::new();
    let mut agent = Agent::start(
        &server,
        &[],
        &[("ANTHROPIC_API_KEY", anth), ("OPENAI_API_KEY", oai), (taco_agents::present_mcp::ENV_VAR, mcp)],
        &project.0,
    );
    let run = agent.prompt("check hidden env", |_| "once");
    assert_eq!(run.stop(), "end_turn");
    let told = tool_text(&server.requests()[1]);
    assert!(!told.contains(anth) && !told.contains(oai) && !told.contains(mcp), "secret leaked to command: {told}");
}
