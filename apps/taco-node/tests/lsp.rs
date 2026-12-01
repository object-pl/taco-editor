//! A language server on a node, for a device that has none: two nodes in one process over real
//! iroh endpoints on loopback, and a scripted server (`taco-fake-lsp`) that reports what it was
//! given. Checked: the paths in both directions, the files the server reads (the snapshot), the
//! unsaved buffer, the server being reused by a client that comes back, the bidding that picks
//! the node, a link that loses requests and answers, and a server that is stopped when nobody
//! comes back.

use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustaco_lsp::{Connection, JsonValue, ServerMessage};
use serde_json::json;
use taco_identity::{DeviceId, DeviceKey};
use taco_net::lsp::{OpenSpec, RemoteLsp};
use taco_net::lsp_proxy::file_uri;
use taco_net::{Handler, NetError, PeerAddr, RelayChoice, Transport};
use taco_node::caps::FormFactor;
use taco_node::lsp::{LspTarget, NodeChoice};
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::log::Logger;
use taco_node_runner::lsp_host::{LspHost, LspHostConfig};
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_node_runner::worktree::WarmWorktrees;
use taco_policy::MachineSettings;

/// The scripted server by its bare name: a node runs only bare names from its allowlist, resolved
/// on its `PATH`, so the directory of the test binaries goes on the `PATH` of this process.
const FAKE: &str = "taco-fake-lsp";
const MISSING: &str = "taco-no-such-language-server";

fn fake_on_path() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let dir = Path::new(env!("CARGO_BIN_EXE_taco-fake-lsp")).parent().unwrap().to_owned();
        let mut paths = vec![dir];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
        // Before any node starts a thread that reads the environment.
        unsafe { std::env::set_var("PATH", std::env::join_paths(paths).unwrap()) };
    });
}

fn allow(c: &mut RunConfig, names: &[&str]) {
    c.lsp.programs.extend(names.iter().map(|n| (*n).to_owned()));
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taco-lsp-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn free_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// The client's checkout of a project called `demo`, with one commit.
fn client_project(tag: &str) -> PathBuf {
    let repo = temp(&format!("{tag}-client")).join("demo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() { ERROR }\n").unwrap();
    std::fs::write(repo.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    repo
}

fn config(dir: &Path, name: &str, port: u16, machine: &str, form: FormFactor) -> RunConfig {
    let mut c = RunConfig::new(GroupDir::new(dir), name);
    c.bind = Some(format!("127.0.0.1:{port}").parse().unwrap());
    c.relay = RelayChoice::None;
    c.form_factor = form;
    c.machine = MachineSettings::from_toml(machine).unwrap();
    c.gossip_interval = Duration::from_millis(150);
    c.peers_poll = Duration::from_millis(300);
    c.log = Logger::silent();
    c
}

struct Pair {
    client: Node,
    server: Node,
    root: PathBuf,
    server_dir: PathBuf,
    log: PathBuf,
}

/// A tablet-like node `a` (it excludes language servers) and a desktop `b` with the project's
/// remote mapped, both started and aware of each other.
fn pair(tag: &str, linger_secs: u64) -> Pair {
    let (a_dir, b_dir) = (temp(&format!("{tag}-a")), temp(&format!("{tag}-b")));
    let (a, b) = (GroupDir::new(&a_dir), GroupDir::new(&b_dir));
    let a_id = a.init("a").unwrap();
    let b_id = b.new_device().unwrap();
    a.enroll(b_id, "b").unwrap();
    std::fs::copy(a_dir.join("group.state"), b_dir.join("group.state")).unwrap();
    let (a_port, b_port) = (free_port(), free_port());
    std::fs::write(a_dir.join("peers.txt"), format!("{b_id} addr=127.0.0.1:{b_port}\n")).unwrap();
    std::fs::write(b_dir.join("peers.txt"), format!("{a_id} addr=127.0.0.1:{a_port}\n")).unwrap();
    let root = client_project(tag);

    fake_on_path();
    let mut b_config = config(&b_dir, "b", b_port, "", FormFactor::Desktop);
    allow(&mut b_config, &[FAKE, MISSING]);
    b_config.project_remotes.insert("demo".into(), root.to_string_lossy().into_owned());
    b_config.lsp.linger = Duration::from_secs(linger_secs);
    let server = Node::start(b_config).unwrap();
    let client = Node::start(config(&a_dir, "a", a_port, "[[exclude]]\nkind = \"lsp\"\n", FormFactor::Tablet)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while client.status().peers_online.is_empty() {
        assert!(Instant::now() < deadline, "a never heard b by gossip");
        std::thread::sleep(Duration::from_millis(100));
    }
    // The scripted server writes its log beside its worktree.
    let log = b_dir.join("work").join("fake-lsp.log");
    Pair { client, server, root, server_dir: b_dir, log }
}

impl Pair {
    fn target(&self, choice: NodeChoice) -> LspTarget {
        LspTarget { choice, program: FAKE.to_owned(), args: Vec::new(), root: self.root.clone() }
    }

    /// A connection to the server on b, initialized as an editor would.
    fn connect(&self, choice: NodeChoice) -> Connection {
        let stream = self.client.lsp_connector().connect(&self.target(choice)).expect("connected");
        assert_eq!(stream.node, "b");
        Connection::new(stream.reader, stream.writer)
    }

    fn initialize(&self, conn: &Connection) -> JsonValue {
        let result = conn
            .request(
                "initialize",
                json!({ "processId": 4242, "rootUri": file_uri(&self.root), "capabilities": {} }),
                Duration::from_secs(20),
            )
            .expect("initialize answered");
        conn.notify("initialized", json!({})).unwrap();
        result
    }

    fn uri(&self, rel: &str) -> String {
        format!("{}/{rel}", file_uri(&self.root))
    }

    fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn cleanup(self) {
        let dirs = [self.root.parent().unwrap().to_owned(), self.server_dir.clone()];
        drop(self.client);
        drop(self.server);
        for d in dirs {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// The next `publishDiagnostics` the server sends.
fn next_diagnostics(conn: &Connection) -> JsonValue {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match conn.messages().recv_timeout(left) {
            Ok(ServerMessage::Notification { method, params }) if method == "textDocument/publishDiagnostics" => {
                return params;
            }
            Ok(_) => {}
            Err(e) => panic!("no diagnostics in time: {e}"),
        }
    }
}

fn open_doc(conn: &Connection, uri: &str, text: &str) {
    conn.notify(
        "textDocument/didOpen",
        json!({ "textDocument": { "uri": uri, "languageId": "rust", "version": 1, "text": text } }),
    )
    .unwrap();
}

#[test]
fn diagnostics_come_back_with_the_clients_paths_and_the_server_reads_the_snapshot() {
    let pair = pair("paths", 120);
    let conn = pair.connect(NodeChoice::Named("b".into()));
    let result = pair.initialize(&conn);
    assert_eq!(result["root"], file_uri(&pair.root), "the root the server echoes is the client's again");
    assert_eq!(result["serverInfo"]["name"], "taco-fake-lsp");
    assert!(result["processId"].is_null(), "the client's pid is not the server's business");
    let seen = pair.log_text();
    let received = seen.lines().find(|l| l.starts_with("recv initialize")).expect("the server got initialize");
    assert!(received.contains("work/demo"), "the server was given the node's worktree: {received}");
    assert!(!received.contains(&file_uri(&pair.root)), "and not the client's path: {received}");
    assert!(seen.lines().next().unwrap().contains("cwd="), "{seen}");

    // The editor has an unsaved buffer; the server also reads the file from the snapshot.
    let main = pair.uri("src/main.rs");
    open_doc(&conn, &main, "fn main() { unsaved }\n");
    let published = next_diagnostics(&conn);
    assert_eq!(published["uri"], main);
    let d = &published["diagnostics"][0];
    assert_eq!(d["message"], "disk: fn main() { ERROR }; buffer: fn main() { unsaved }");
    assert_eq!(d["relatedInformation"][0]["location"]["uri"], pair.uri("src/lib.rs"));

    // An edit goes over didChange as usual.
    conn.notify(
        "textDocument/didChange",
        json!({ "textDocument": { "uri": main, "version": 2 }, "contentChanges": [{ "text": "fn main() { second }\n" }] }),
    )
    .unwrap();
    let again = next_diagnostics(&conn);
    assert_eq!(again["diagnostics"][0]["message"], "disk: fn main() { ERROR }; buffer: fn main() { second }");

    let status = pair.server.status();
    assert_eq!(status.language_servers.len(), 1);
    assert_eq!((status.language_servers[0].project.as_str(), status.language_servers[0].attached), ("demo", true));
    drop(conn);
    pair.cleanup();
}

#[test]
fn a_client_that_comes_back_finds_the_server_running_and_an_idle_server_is_stopped() {
    let pair = pair("reuse", 3);
    let first = pair.connect(NodeChoice::Named("b".into()));
    let result = pair.initialize(&first);
    let pid = result["serverInfo"]["version"].as_str().unwrap().to_owned();
    let main = pair.uri("src/main.rs");
    open_doc(&first, &main, "fn main() { one }\n");
    next_diagnostics(&first);
    drop(first);

    // The client restarts: a new connection, the whole handshake again.
    let second = pair.connect(NodeChoice::Named("b".into()));
    let again = pair.initialize(&second);
    assert_eq!(again["serverInfo"]["version"], pid.as_str(), "the same server process answered");
    assert_eq!(again["root"], file_uri(&pair.root));
    // The document is opened again; the server is told by didChange and the client gets diagnostics.
    open_doc(&second, &main, "fn main() { two }\n");
    let published = next_diagnostics(&second);
    assert_eq!(published["uri"], main);
    let pid_answer = second.request("taco/pid", json!({}), Duration::from_secs(10)).unwrap();
    assert_eq!(pid_answer.to_string(), pid);

    let log = pair.log_text();
    assert_eq!(log.lines().filter(|l| l.starts_with("start ")).count(), 1, "one server process: {log}");
    assert_eq!(log.lines().filter(|l| l.starts_with("recv initialize ")).count(), 1, "initialized once: {log}");
    assert_eq!(log.lines().filter(|l| l.starts_with("recv textDocument/didOpen")).count(), 1, "{log}");
    assert!(log.contains("recv textDocument/didChange"), "the second open became a change: {log}");
    assert_eq!(pair.server.status().language_servers[0].pid.to_string(), pid);

    // Nobody attached for longer than the linger time: the node stops the server.
    drop(second);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !pair.server.status().language_servers.is_empty() {
        assert!(Instant::now() < deadline, "the idle server was never stopped");
        std::thread::sleep(Duration::from_millis(200));
    }
    pair.cleanup();
}

#[test]
fn the_node_is_chosen_by_bidding_and_a_paused_or_unknown_node_is_not() {
    let pair = pair("bid", 120);
    let connector = pair.client.lsp_connector();

    // Auto: a excludes language servers and b offers, so b it is.
    let conn = pair.connect(NodeChoice::Auto);
    assert_eq!(pair.initialize(&conn)["serverInfo"]["name"], "taco-fake-lsp");
    drop(conn);

    let error = |r: std::io::Result<taco_node::lsp::LspStream>| r.err().expect("an error").to_string();
    pair.server.set_paused(true);
    let paused = error(connector.connect(&pair.target(NodeChoice::Auto)));
    assert!(paused.contains("paused"), "the reason is the owner's pause: {paused}");
    pair.server.set_paused(false);

    let unknown = error(connector.connect(&pair.target(NodeChoice::Named("nobody".into()))));
    assert!(unknown.contains("no node named `nobody`") && unknown.contains("online: b"), "{unknown}");
    let myself = connector.connect(&pair.target(NodeChoice::Named("a".into()))).err().expect("an error");
    assert_eq!(myself.kind(), std::io::ErrorKind::Unsupported, "this device is not a node to ask");

    // A program that is not there is the node's error, passed on.
    let mut missing = pair.target(NodeChoice::Named("b".into()));
    missing.program = MISSING.into();
    let failed = error(connector.connect(&missing));
    assert!(failed.contains("cannot start"), "{failed}");
    pair.cleanup();
}

/// A link that fails before a request reaches the host, or after the host has handled it and
/// before the answer gets back: what `Reconnecting` repeats on the real transport.
struct Flaky {
    host: Arc<LspHost>,
    caller: DeviceId,
    calls: AtomicU64,
}

impl Transport for Flaky {
    async fn call(&self, _peer: &PeerAddr, request: Vec<u8>) -> Result<Vec<u8>, NetError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n % 5 == 3 {
            return Err(NetError::Io("the link dropped before the request".into()));
        }
        let answer = self.host.handle(self.caller, request).await;
        if n % 5 == 1 {
            return Err(NetError::Io("the link dropped before the answer".into()));
        }
        answer
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_that_loses_requests_and_answers_loses_no_message_and_repeats_none() {
    let dir = temp("flaky");
    let work = dir.join("work");
    let root_on_node = work.join("demo");
    std::fs::create_dir_all(root_on_node.join("src")).unwrap();
    std::fs::write(root_on_node.join("src/main.rs"), "fn main() {}\n").unwrap();
    let log = work.join("fake-lsp.log");
    fake_on_path();
    let host = LspHost::new(
        Arc::new(WarmWorktrees::new(&work, Default::default(), None)),
        LspHostConfig { programs: [FAKE.to_owned()].into(), ..LspHostConfig::default() },
        Logger::silent(),
    );
    let caller = DeviceKey::generate().id();
    let transport = Arc::new(Flaky { host: host.clone(), caller, calls: AtomicU64::new(0) });
    let spec = OpenSpec {
        project: "demo".into(),
        program: FAKE.into(),
        args: Vec::new(),
        client_uri: "file:///C:/Users/me/demo".into(),
        client_path: "C:\\Users\\me\\demo".into(),
        snapshot: None,
        source: None,
    };
    let runtime = tokio::runtime::Handle::current();
    let outcome = tokio::task::spawn_blocking(move || {
        let opened = RemoteLsp::open(runtime, transport, PeerAddr::new(caller), spec).expect("opened");
        assert!(!opened.resumed);
        let conn = Connection::new(opened.reader, opened.writer);
        let result = conn
            .request(
                "initialize",
                json!({ "rootUri": "file:///C:/Users/me/demo", "capabilities": {} }),
                Duration::from_secs(30),
            )
            .expect("initialize");
        assert_eq!(result["root"], "file:///C:/Users/me/demo");
        let uri = "file:///C:/Users/me/demo/src/main.rs";
        conn.notify(
            "textDocument/didOpen",
            json!({ "textDocument": { "uri": uri, "languageId": "rust", "version": 0, "text": "start" } }),
        )
        .unwrap();
        for i in 1..=60 {
            conn.notify(
                "textDocument/didChange",
                json!({ "textDocument": { "uri": uri, "version": i }, "contentChanges": [{ "text": format!("text {i}") }] }),
            )
            .unwrap();
        }
        // One diagnostic for the open and one per change, in order, none twice.
        let mut buffers = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(60);
        while buffers.len() < 61 {
            let left = deadline.saturating_duration_since(Instant::now());
            match conn.messages().recv_timeout(left) {
                Ok(ServerMessage::Notification { method, params }) if method == "textDocument/publishDiagnostics" => {
                    assert_eq!(params["uri"], uri, "the path is the client's");
                    let message = params["diagnostics"][0]["message"].as_str().unwrap().to_owned();
                    buffers.push(message.rsplit("buffer: ").next().unwrap().to_owned());
                }
                Ok(_) => {}
                Err(e) => panic!("{} of 61 diagnostics arrived: {e}", buffers.len()),
            }
        }
        buffers
    })
    .await
    .unwrap();
    assert_eq!(outcome[0], "start");
    for (i, text) in outcome.iter().enumerate().skip(1) {
        assert_eq!(text, &format!("text {i}"), "diagnostic {i} out of order or repeated");
    }
    let seen = std::fs::read_to_string(&log).unwrap();
    assert_eq!(seen.lines().filter(|l| l.starts_with("recv textDocument/didChange")).count(), 60, "{seen}");
    host.stop_all();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_allowlist_is_closed_a_refusal_reaches_the_editor_and_the_node_log() {
    let pair = pair("allow", 120);
    let connector = pair.client.lsp_connector();
    let refused = |target: &LspTarget| connector.connect(target).err().expect("refused").to_string();

    let mut other = pair.target(NodeChoice::Named("b".into()));
    other.program = "git".into();
    let e = refused(&other);
    assert!(e.contains("does not run `git` for clients") && e.contains(FAKE), "{e}");

    // A name that points somewhere is refused, even when it is the listed program's full path.
    for path_like in [env!("CARGO_BIN_EXE_taco-fake-lsp"), "/bin/sh", "./taco-fake-lsp", "..\\evil.exe"] {
        let mut t = pair.target(NodeChoice::Named("b".into()));
        t.program = path_like.into();
        let e = refused(&t);
        assert!(e.contains("not a bare program name"), "{path_like}: {e}");
    }

    // The client gives no arguments.
    let mut with_args = pair.target(NodeChoice::Named("b".into()));
    with_args.args = vec!["--evil".into()];
    assert!(refused(&with_args).contains("arguments"));

    // The listed program still works, and the node's log says what it refused.
    let conn = pair.connect(NodeChoice::Named("b".into()));
    assert_eq!(pair.initialize(&conn)["serverInfo"]["name"], "taco-fake-lsp");
    let log = pair.server.handles().log.recent();
    assert!(log.iter().any(|l| l.contains("lsp: this node does not run `git` for clients")), "{log:?}");
    drop(conn);
    pair.cleanup();
}
