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
        let url = server.url();
        let mut args = vec!["--endpoint", url.as_str(), "--model", "fake-model"];
        args.extend_from_slice(extra);
        Agent::spawn(agent_command(&args, env), cwd)
    }

    fn spawn(mut cmd: Command, cwd: &Path) -> Agent {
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
        let mut agent = Agent { child, stdin, lines, stderr: stderr_lines, next_id: 0, session: String::new() };
        let init = agent.call("initialize", json!({"protocolVersion": 1, "clientCapabilities": {}}));
        assert_eq!(init["result"]["protocolVersion"], 1, "{init}");
        assert_eq!(init["result"]["agentCapabilities"]["loadSession"], false);
        let session = agent.call("session/new", json!({"cwd": cwd.to_string_lossy(), "mcpServers": []}));
        agent.session =
            session["result"]["sessionId"].as_str().unwrap_or_else(|| panic!("no session: {session}")).to_owned();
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

    /// A request that is answered at once.
    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let m = self.recv(Duration::from_secs(10)).unwrap_or_else(|| panic!("no answer to {method}"));
            if m["id"] == id && m.get("method").is_none() {
                return m;
            }
        }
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

    fn errors(&self) -> String {
        std::thread::sleep(Duration::from_millis(100));
        self.stderr.try_iter().collect::<Vec<_>>().join("\n")
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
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
fn the_process_ends_when_the_client_closes_its_pipe() {
    let server = FakeServer::start(Wire::OpenAi, vec![]);
    let tmp = Tmp::new();
    let mut agent = Agent::start(&server, &[], &[], &tmp.0);
    drop(agent.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(Some(status)) = agent.child.try_wait() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "the agent did not exit");
        std::thread::sleep(Duration::from_millis(30));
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
    Agent::spawn(agent_command(&args, &[("ANTHROPIC_API_KEY", "fake-anthropic-key")]), cwd)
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
