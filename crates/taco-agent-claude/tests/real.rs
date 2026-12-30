//! Runs against a real, signed-in `claude` (`TACO_CLAUDE_PATH`, default `claude` on the PATH) and spends a few
//! thousand tokens of the owner's account on a tiny fake crate, so every test here is ignored by default:
//!
//! ```text
//! TACO_CLAUDE_MODEL=haiku cargo test -p taco-agent-claude --test real -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! - `direct_acp_flow`: a scripted ACP client talks to the binary: a streamed reply, a file read, an edit behind
//!   a permission request, a shell command behind a permission request, a rejection, a cancellation and the resume of a
//!   session in a second process.
//! - `through_the_taco_agent_host`: the same binary as an agent kind of `taco_agents::AgentHost`, so the request reaches
//!   the approvals inbox, the edit lands in the agent's worktree, and the review and its acceptance work.
//!
//! The data is fake: a crate `demo` with one function.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const ADAPTER: &str = env!("CARGO_BIN_EXE_taco-agent-claude");

fn fixture(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
        .unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub fn one() -> u32 { 1 }\n").unwrap();
    dir
}

/// What a scripted client does with a message of the agent while a request is open.
enum Reply {
    Nothing,
    /// The answer to a request of the agent.
    Respond(Value),
    /// A notification of the client to the agent.
    Notify(&'static str, Value),
}

struct Client {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    next: u64,
}

struct Answer {
    response: Value,
    updates: Vec<Value>,
    requests: Vec<Value>,
}

impl Answer {
    fn text(&self) -> String {
        self.updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
            .filter_map(|u| u["content"]["text"].as_str())
            .collect()
    }

    fn tool_calls(&self) -> Vec<&Value> {
        self.updates.iter().filter(|u| u["sessionUpdate"] == "tool_call").collect()
    }
}

impl Client {
    fn start() -> Self {
        let mut child = Command::new(ADAPTER)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    let _ = tx.send(v);
                }
            }
        });
        Self { child, stdin, rx, next: 0 }
    }

    fn write(&mut self, v: Value) {
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// Sends a request and returns everything until its response. `on` sees every message of the agent.
    fn call(&mut self, method: &str, params: Value, mut on: impl FnMut(&Value) -> Reply) -> Answer {
        self.next += 1;
        let id = self.next;
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = Instant::now() + Duration::from_secs(150);
        let (mut updates, mut requests) = (vec![], vec![]);
        loop {
            // Every half second without a message the callback gets a null tick, so a script can act on time.
            let msg = match self.rx.recv_timeout(Duration::from_millis(500)) {
                Ok(m) => m,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    assert!(Instant::now() < deadline, "the agent answers in time");
                    if let Reply::Notify(m, p) = on(&Value::Null) {
                        self.write(json!({"jsonrpc": "2.0", "method": m, "params": p}));
                    }
                    continue;
                }
                Err(e) => panic!("the agent is gone: {e}"),
            };
            if msg.get("method").is_none() && msg["id"] == json!(id) {
                return Answer { response: msg, updates, requests };
            }
            let reply = on(&msg);
            if msg["method"] == "session/update" {
                updates.push(msg["params"]["update"].clone());
            } else if msg.get("method").is_some() && msg.get("id").is_some() {
                requests.push(msg.clone());
            }
            match reply {
                Reply::Nothing => {}
                Reply::Respond(result) => self.write(json!({"jsonrpc": "2.0", "id": msg["id"], "result": result})),
                Reply::Notify(m, p) => self.write(json!({"jsonrpc": "2.0", "method": m, "params": p})),
            }
        }
    }

    fn prompt(&mut self, session: &str, text: &str, on: impl FnMut(&Value) -> Reply) -> Answer {
        self.call("session/prompt", json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}), on)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn select(option: &str) -> Reply {
    Reply::Respond(json!({"outcome": {"outcome": "selected", "optionId": option}}))
}

fn is_permission(m: &Value) -> bool {
    m["method"] == "session/request_permission"
}

#[test]
#[ignore = "needs a signed-in claude and spends tokens"]
fn direct_acp_flow() {
    let dir = fixture("direct");
    let cwd = dir.to_string_lossy().into_owned();
    let mut client = Client::start();

    let init = client.call("initialize", json!({"protocolVersion": 1, "clientCapabilities": {}}), |_| Reply::Nothing);
    assert_eq!(init.response["result"]["protocolVersion"], 1);
    assert_eq!(init.response["result"]["agentCapabilities"]["loadSession"], true);
    let new = client.call("session/new", json!({"cwd": cwd, "mcpServers": []}), |_| Reply::Nothing);
    let session = new.response["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_eq!(new.response["result"]["modes"]["currentModeId"], "default");

    // 1. A prompt with a streamed reply.
    let a =
        client.prompt(&session, "Reply with the single word pong and nothing else. Use no tools.", |_| Reply::Nothing);
    println!("reply: {:?}", a.text());
    assert!(a.text().to_lowercase().contains("pong"), "{}", a.text());
    assert_eq!(a.response["result"]["stopReason"], "end_turn");
    assert!(a.updates.iter().filter(|u| u["sessionUpdate"] == "agent_message_chunk").count() >= 1);
    assert!(
        a.updates
            .iter()
            .any(|u| u["sessionUpdate"] == "usage_update" && u["cost"]["amount"].as_f64().is_some_and(|c| c > 0.0))
    );
    assert!(a.response["result"]["usage"]["totalTokens"].as_u64().is_some_and(|t| t > 0));

    // 2. A file read: announced as a read, no permission request.
    let a =
        client.prompt(&session, "Read src/lib.rs with the Read tool and say what one() returns, in one word.", is_none);
    assert!(a.requests.is_empty(), "a read in the working directory needs no approval: {:?}", a.requests);
    assert!(
        a.tool_calls().iter().any(|c| c["kind"] == "read" && c["title"] == "Read src/lib.rs"),
        "{:?}",
        a.tool_calls()
    );
    assert!(a.tool_calls().iter().all(|c| c["status"] == "pending"));
    assert!(a.updates.iter().any(|u| u["sessionUpdate"] == "tool_call_update" && u["status"] == "completed"));

    // 3. An edit: a permission request with the diff, allowed once, then the file changed.
    let a = client.prompt(
        &session,
        "Change one() in src/lib.rs to return 2, using the Edit tool. Do not run any command. Be terse.",
        |m| if is_permission(m) { select("allow_once") } else { Reply::Nothing },
    );
    assert_eq!(a.requests.len(), 1, "{:?}", a.requests);
    let call = &a.requests[0]["params"]["toolCall"];
    assert_eq!(call["kind"], "edit");
    assert_eq!(call["content"][0]["type"], "diff");
    assert!(call["content"][0]["newText"].as_str().unwrap().contains("2"), "{call}");
    assert!(call["locations"][0]["path"].as_str().unwrap().ends_with("src/lib.rs"));
    let kinds: Vec<_> =
        a.requests[0]["params"]["options"].as_array().unwrap().iter().map(|o| o["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["allow_once", "allow_always", "reject_once"]);
    assert_eq!(std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(), "pub fn one() -> u32 { 2 }\n");

    // 4. A shell command behind approval, rejected: nothing runs.
    let a = client.prompt(
        &session,
        "Run `touch rejected.txt` with the Bash tool. If it is refused, say so and stop.",
        |m| if is_permission(m) { select("reject_once") } else { Reply::Nothing },
    );
    assert_eq!(a.requests.len(), 1, "{:?}", a.requests);
    assert_eq!(a.requests[0]["params"]["toolCall"]["kind"], "execute");
    assert!(!dir.join("rejected.txt").exists());

    // The same command, allowed once.
    let a = client.prompt(&session, "Run `touch allowed.txt` with the Bash tool and say done.", |m| {
        if is_permission(m) { select("allow_once") } else { Reply::Nothing }
    });
    assert_eq!(a.requests.len(), 1);
    assert!(dir.join("allowed.txt").exists());
}

fn new_session(client: &mut Client, cwd: &str) -> String {
    client.call("initialize", json!({"protocolVersion": 1, "clientCapabilities": {}}), |_| Reply::Nothing);
    let new = client.call("session/new", json!({"cwd": cwd, "mcpServers": []}), |_| Reply::Nothing);
    new.response["result"]["sessionId"].as_str().unwrap().to_owned()
}

/// The command is allowed and runs; the turn is cancelled three seconds later.
#[test]
#[ignore = "needs a signed-in claude and spends tokens"]
fn cancellation_of_a_running_command() {
    let dir = fixture("cancel-run");
    let cwd = dir.to_string_lossy().into_owned();
    let mut client = Client::start();
    let session = new_session(&mut client, &cwd);
    let started = Instant::now();
    // The cancel is sent six seconds after the command was announced, whether or not it needed an approval.
    let mut announced_at: Option<Instant> = None;
    let mut cancelled = false;
    let task = "Run this exact command with the Bash tool and wait for it, with a timeout of 200000 ms: sh -c 'sleep 100; touch slept.txt'";
    let a = client.prompt(&session, task, |m| {
        if is_permission(m) {
            return select("allow_once");
        }
        if m["params"]["update"]["sessionUpdate"] == "tool_call" && announced_at.is_none() {
            announced_at = Some(Instant::now());
        }
        if !cancelled && announced_at.is_some_and(|t| t.elapsed() > Duration::from_secs(6)) {
            cancelled = true;
            return Reply::Notify("session/cancel", json!({"sessionId": session}));
        }
        Reply::Nothing
    });
    println!("cancelled after {:?}: {}", started.elapsed(), a.response);
    assert!(cancelled);
    assert_eq!(a.response["result"]["stopReason"], "cancelled", "{}", a.response);
    assert!(started.elapsed() < Duration::from_secs(40));
    assert!(!dir.join("slept.txt").exists());
    // The session still works after a cancellation.
    let a = client.prompt(&session, "Reply with the single word ready. Use no tools.", |_| Reply::Nothing);
    println!("after the cancellation: {:?} {}", a.text(), a.response);
    assert!(a.text().to_lowercase().contains("ready"), "{}", a.text());
}

/// The turn is cancelled while the request waits for the user.
#[test]
#[ignore = "needs a signed-in claude and spends tokens"]
fn cancellation_while_a_request_waits() {
    let dir = fixture("cancel-ask");
    let cwd = dir.to_string_lossy().into_owned();
    let mut client = Client::start();
    let session = new_session(&mut client, &cwd);
    let mut cancelled = false;
    let a = client.prompt(&session, "Run `touch never.txt` with the Bash tool.", |m| {
        if is_permission(m) && !cancelled {
            cancelled = true;
            // No answer to the request: the cancel is the answer.
            return Reply::Notify("session/cancel", json!({"sessionId": session}));
        }
        Reply::Nothing
    });
    assert!(cancelled);
    assert_eq!(a.response["result"]["stopReason"], "cancelled", "{}", a.response);
    assert!(!dir.join("never.txt").exists());
}

/// A second adapter process continues the conversation of the first with `session/load`.
#[test]
#[ignore = "needs a signed-in claude and spends tokens"]
fn resume_in_a_second_process() {
    let dir = fixture("resume");
    let cwd = dir.to_string_lossy().into_owned();
    let mut first = Client::start();
    let session = new_session(&mut first, &cwd);
    let a =
        first.prompt(&session, "Remember the word pomegranate. Reply with the single word ok. Use no tools.", |_| {
            Reply::Nothing
        });
    assert_eq!(a.response["result"]["stopReason"], "end_turn");
    drop(first);

    let mut second = Client::start();
    second.call("initialize", json!({"protocolVersion": 1, "clientCapabilities": {}}), |_| Reply::Nothing);
    let load =
        second.call("session/load", json!({"sessionId": session, "cwd": cwd, "mcpServers": []}), |_| Reply::Nothing);
    assert!(load.response.get("error").is_none(), "{}", load.response);
    let a =
        second.prompt(&session, "Which word did I ask you to remember? Reply with that word only.", |_| Reply::Nothing);
    println!("after the resume: {:?}", a.text());
    assert!(a.text().to_lowercase().contains("pomegranate"), "the conversation was not resumed: {}", a.text());
}

fn is_none(_: &Value) -> Reply {
    Reply::Nothing
}
// ---- through Taco's agent host ----

use taco_agents::model::OptionKind;
use taco_agents::review::ChangeKind;
use taco_agents::{
    AgentHost, AgentRequest, AgentResponse, AgentStatus, AgentsConnector, HostConfig, InProcess, Outcome, StartSpec,
};
use taco_identity::{DeviceKey, GroupState, RecoveryKey};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test User", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
#[ignore = "needs a signed-in claude and spends tokens"]
fn through_the_taco_agent_host() {
    let root = fixture("host");
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    for f in ["Cargo.toml", "src"] {
        let _ = Command::new("cp").arg("-r").arg(root.join(f)).arg(&repo).status().unwrap();
    }
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let recovery = RecoveryKey::generate();
    let desktop = DeviceKey::generate();
    let mut group = GroupState::create(&recovery, &desktop, "desktop", 1).unwrap();
    let tablet = DeviceKey::generate();
    group.add_device(&desktop, tablet.id(), "tablet", 2).unwrap();
    let mut command = taco_exec::Command::new(ADAPTER, &[]);
    command
        .env
        .push(("TACO_CLAUDE_MODEL".into(), std::env::var("TACO_CLAUDE_MODEL").unwrap_or_else(|_| "haiku".into())));
    let config = HostConfig::new("node-a", root.join("worktrees"), std::sync::Arc::new(move || group.clone()))
        .repo("demo", &repo)
        .kind("claude-rs", command);
    let host = AgentHost::start(config);
    let connector = InProcess::new(vec![host.clone()]);
    let call = |r: AgentRequest| connector.call("node-a", &r).unwrap();
    let wait = |what: &str, check: &mut dyn FnMut() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(150);
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let snapshot = || {
        let AgentResponse::Agents(all) = call(AgentRequest::List) else { panic!("not a list") };
        all.into_iter().find(|a| a.name == "rs").expect("listed")
    };

    let started = call(AgentRequest::Start(StartSpec {
        name: "rs".into(),
        kind: "claude-rs".into(),
        repo: "demo".into(),
        base: String::new(),
        task: "Read src/lib.rs, then change one() to return 2 using the Edit tool. Do not run any command. Be terse."
            .into(),
        title: None,
    }));
    assert_eq!(started, AgentResponse::Done, "start");

    let mut view = None;
    wait("a pending request", &mut || {
        let AgentResponse::Approvals(p) = call(AgentRequest::Approvals) else { return false };
        view = p.into_iter().next();
        view.is_some()
    });
    let view = view.unwrap();
    println!("request: kind={} paths={:?} edits={:?}", view.kind, view.paths, view.edits);
    assert_eq!(view.kind, "edit");
    assert_eq!(view.paths, ["src/lib.rs"]);
    assert!(view.edits[0].new.contains('2'));
    assert_eq!(snapshot().status, AgentStatus::WaitingForApproval);
    let worktree = root.join("worktrees/demo/rs");
    assert_eq!(std::fs::read_to_string(worktree.join("src/lib.rs")).unwrap(), "pub fn one() -> u32 { 1 }\n");

    let option = view.option(OptionKind::AllowOnce).expect("offered");
    let signed = view.sign(&tablet, Outcome::Selected(option.id.clone())).unwrap();
    assert_eq!(call(AgentRequest::Decide { signed }), AgentResponse::Decided(view.id));
    wait("the turn to end", &mut || snapshot().status == AgentStatus::Idle);
    assert_eq!(std::fs::read_to_string(worktree.join("src/lib.rs")).unwrap(), "pub fn one() -> u32 { 2 }\n");
    let snap = snapshot();
    println!(
        "snapshot: branch={} files={:?} tokens={:?} cost={:?}",
        snap.branch, snap.changed_files, snap.tokens, snap.cost
    );
    assert_eq!(snap.changed_files, ["src/lib.rs"]);
    assert!(snap.tokens.is_some_and(|t| t.spent > 0));
    assert!(snap.cost.is_some());

    let AgentResponse::Review(review) = call(AgentRequest::Review { agent: "rs".into() }) else { panic!("no review") };
    assert_eq!(review.files.len(), 1);
    assert_eq!((review.files[0].path.as_str(), review.files[0].kind), ("src/lib.rs", ChangeKind::Modified));
    let AgentResponse::Accepted(done) =
        call(AgentRequest::Accept { agent: "rs".into(), message: "one() returns 2".into() })
    else {
        panic!("not accepted")
    };
    assert_eq!(done.files, 1);
    assert_eq!(std::fs::read_to_string(repo.join("src/lib.rs")).unwrap(), "pub fn one() -> u32 { 2 }\n");
    call(AgentRequest::Stop { agent: "rs".into() });
    drop(host);
    let _ = std::fs::remove_dir_all(&root);
}
