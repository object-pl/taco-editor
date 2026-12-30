//! The local link between an editor and the node: the connectors of `IpcClient` against an
//! `IpcServer` in this process, with scripted services behind it. Nothing here starts a node or
//! uses the network beyond the loopback address.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use taco_agents::{AgentRequest, AgentResponse, AgentsConnector};
use taco_exec::{Command, WorkKind};
use taco_node::group::{DeviceView, GroupConnector, GroupView};
use taco_node::launch::{LaunchEvent, LaunchHandle, LaunchSpec, Snapshot, TaskLauncher};
use taco_node::lsp::{LspConnector, LspStream, LspTarget, NodeChoice};
use taco_node::shell::{RemoteTerminal, ShellConnector, TerminalEvent};
use taco_node_runner::attention::Timing;
use taco_node_runner::ipc::{
    ENDPOINT_FILE, Endpoint, Hub, IPC_PROTOCOL_VERSION, IpcClient, IpcServer, ProbeStatus, Services, probe,
    probe_status_for, request_shutdown,
};

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taco-ipc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

// ---- the scripted services ----

struct ChanReader(Receiver<Vec<u8>>, Vec<u8>);

impl Read for ChanReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.1.is_empty() {
            match self.0.recv() {
                Ok(bytes) => self.1 = bytes,
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.1.len());
        out[..n].copy_from_slice(&self.1[..n]);
        self.1.drain(..n);
        Ok(n)
    }
}

/// Answers every write with the same bytes in capitals.
struct ShoutWriter(Sender<Vec<u8>>);

impl Write for ShoutWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.send(bytes.to_ascii_uppercase()).map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct FakeLsp {
    targets: Mutex<Vec<LspTarget>>,
}

impl LspConnector for FakeLsp {
    fn connect(&self, target: &LspTarget) -> io::Result<LspStream> {
        self.targets.lock().unwrap().push(target.clone());
        if matches!(&target.choice, NodeChoice::Named(n) if n == "missing") {
            return Err(io::Error::other("no node named `missing` answers in the group"));
        }
        let (tx, rx) = mpsc::channel();
        Ok(LspStream {
            reader: Box::new(ChanReader(rx, Vec::new())),
            writer: Box::new(ShoutWriter(tx)),
            node: "desk".into(),
        })
    }
}

struct FakeAgents;

impl AgentsConnector for FakeAgents {
    fn nodes(&self) -> Vec<String> {
        vec!["desk".into(), "tower".into()]
    }

    fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        match (node, request) {
            ("gone", _) => Err("no node named `gone` answers in the group".into()),
            (_, AgentRequest::Stop { agent }) => Ok(AgentResponse::Error(format!("`{agent}` is not running"))),
            _ => Ok(AgentResponse::Done),
        }
    }

    fn place(&self, repo: &str) -> Result<String, String> {
        if repo.is_empty() { Err("no node offered to host the agent".into()) } else { Ok(format!("tower for {repo}")) }
    }
}

struct FakeTasks {
    specs: Mutex<Vec<LaunchSpec>>,
    cancelled: Arc<AtomicBool>,
}

impl TaskLauncher for FakeTasks {
    fn place(&self) -> String {
        "the fake group".into()
    }

    fn launch(&self, spec: LaunchSpec) -> io::Result<LaunchHandle> {
        use taco_node::launch::RunReport;
        let waits = spec.command.program == "wait";
        self.specs.lock().unwrap().push(spec);
        let (tx, rx) = mpsc::channel();
        let cancelled = self.cancelled.clone();
        let flag = cancelled.clone();
        std::thread::spawn(move || {
            let _ = tx.send(LaunchEvent::Placed { node: Some("desk".into()), why_here: "the only bidder".into() });
            let _ = tx.send(LaunchEvent::Output(b"hello \x1b[1mworld\x1b[0m\r\n".to_vec()));
            if waits {
                let until = Instant::now() + Duration::from_secs(10);
                while !flag.load(Ordering::SeqCst) && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            let cancelled = flag.load(Ordering::SeqCst);
            let _ = tx.send(LaunchEvent::Done(RunReport {
                exit_code: if cancelled { 130 } else { 0 },
                cancelled,
                elapsed_ms: 7,
                node: Some("desk".into()),
                why_here: "the only bidder".into(),
                error: None,
            }));
        });
        Ok(LaunchHandle::new(rx, Arc::new(move || cancelled.store(true, Ordering::SeqCst))))
    }
}

struct FakeGroup;

impl GroupConnector for FakeGroup {
    fn view(&self) -> GroupView {
        let mut me = DeviceView::named("desk");
        me.this = true;
        me.online = true;
        me.id = "0a1b2c3d".into();
        GroupView { group: "feedbeef".into(), devices: vec![me], notes: Vec::new() }
    }
}

struct FakeShell;

struct Term {
    events: Receiver<TerminalEvent>,
    out: Sender<TerminalEvent>,
    size: Arc<Mutex<(u16, u16)>>,
}

impl ShellConnector for FakeShell {
    fn open(&self, node: &str, _project: &str, rows: u16, cols: u16) -> io::Result<Box<dyn RemoteTerminal>> {
        if node == "bad" {
            return Err(io::Error::other("the node refuses shells"));
        }
        let (out, events) = mpsc::channel();
        Ok(Box::new(Term { events, out, size: Arc::new(Mutex::new((rows, cols))) }))
    }
}

impl RemoteTerminal for Term {
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let size = *self.size.lock().unwrap();
        let mut echo = format!("{}x{}:", size.0, size.1).into_bytes();
        echo.extend_from_slice(bytes);
        let _ = self.out.send(TerminalEvent::Output(echo));
        Ok(())
    }

    fn resize(&mut self, rows: u16, cols: u16) -> io::Result<()> {
        *self.size.lock().unwrap() = (rows, cols);
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> Option<TerminalEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    fn kill(&mut self) -> io::Result<()> {
        let _ = self.out.send(TerminalEvent::Exit(0));
        Ok(())
    }

    fn started(&self) -> String {
        "bash in /home/demo".into()
    }
}

struct Fixture {
    dir: PathBuf,
    hub: Hub,
    server: Option<IpcServer>,
    lsp: Arc<FakeLsp>,
    tasks: Arc<FakeTasks>,
}

fn services(f: &Fixture) -> Services {
    Services {
        node: "desk".into(),
        lsp: f.lsp.clone(),
        agents: Arc::new(FakeAgents),
        tasks: f.tasks.clone(),
        group: Arc::new(FakeGroup),
        shell: Arc::new(FakeShell),
    }
}

fn fixture(name: &str) -> Fixture {
    let dir = temp(name);
    let hub = Hub::new("this device is not in a group yet");
    let lsp = Arc::new(FakeLsp { targets: Mutex::new(Vec::new()) });
    let tasks = Arc::new(FakeTasks { specs: Mutex::new(Vec::new()), cancelled: Arc::new(AtomicBool::new(false)) });
    let mut f = Fixture { dir: dir.clone(), hub: hub.clone(), server: None, lsp, tasks };
    f.server = Some(IpcServer::start(&dir, hub).unwrap());
    let s = services(&f);
    f.hub.serve(s);
    f
}

fn client(f: &Fixture) -> Arc<IpcClient> {
    IpcClient::new(&f.dir, Arc::new(|| {}))
}

fn spec(program: &str) -> LaunchSpec {
    LaunchSpec {
        project: "demo".into(),
        kind: WorkKind::Build,
        command: Command::new(program, &["--flag"]),
        root: PathBuf::from("/work/demo"),
        snapshot: Snapshot::Commit { id: "abc1234".into(), refname: Some("refs/taco/x/wip/main".into()) },
        remote: Some("ssh://example.invalid/demo.git".into()),
        token: Some("fake-token".into()),
        pin: Some("tower".into()),
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---- tests ----

#[test]
fn a_language_server_stream_runs_through_the_link_both_ways() {
    let f = fixture("lsp");
    let link = client(&f).connectors();
    let target = LspTarget {
        choice: NodeChoice::Named("desk".into()),
        program: "rust-analyzer".into(),
        args: vec!["--stdio".into()],
        root: PathBuf::from("/work/demo"),
    };
    let mut stream = link.lsp.connect(&target).unwrap();
    assert_eq!(stream.node, "desk");
    stream.writer.write_all(b"content-length: 2\r\n\r\nhi").unwrap();
    stream.writer.flush().unwrap();
    let mut got = vec![0u8; 23];
    stream.reader.read_exact(&mut got).unwrap();
    assert_eq!(got, b"CONTENT-LENGTH: 2\r\n\r\nHI");
    let seen = f.lsp.targets.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].choice, NodeChoice::Named("desk".into()));
    assert_eq!((seen[0].program.as_str(), seen[0].args.clone()), ("rust-analyzer", vec!["--stdio".to_owned()]));
    assert_eq!(seen[0].root, PathBuf::from("/work/demo"));
    // Automatic choice travels as such.
    let auto = LspTarget { choice: NodeChoice::Auto, ..target.clone() };
    drop(link.lsp.connect(&auto).unwrap());
    wait_for("the second target", || f.lsp.targets.lock().unwrap().len() == 2);
    assert_eq!(f.lsp.targets.lock().unwrap()[1].choice, NodeChoice::Auto);
}

#[test]
fn a_refusal_of_the_node_reaches_the_editor_as_the_error() {
    let f = fixture("lsp-refused");
    let link = client(&f).connectors();
    let target = LspTarget {
        choice: NodeChoice::Named("missing".into()),
        program: "rust-analyzer".into(),
        args: vec![],
        root: PathBuf::from("/work/demo"),
    };
    let Err(e) = link.lsp.connect(&target) else { panic!("connected") };
    assert!(e.to_string().contains("no node named `missing`"), "{e}");
}

#[test]
fn agents_requests_are_relayed_with_their_answers_and_refusals() {
    let f = fixture("agents");
    let agents = client(&f).connectors().agents;
    assert_eq!(agents.nodes(), ["desk", "tower"]);
    assert_eq!(agents.call("desk", &AgentRequest::Info), Ok(AgentResponse::Done));
    // A refusal of the host is an answer; a node that cannot be reached is an error.
    assert_eq!(
        agents.call("desk", &AgentRequest::Stop { agent: "a1".into() }),
        Ok(AgentResponse::Error("`a1` is not running".into()))
    );
    assert_eq!(agents.call("gone", &AgentRequest::List), Err("no node named `gone` answers in the group".into()));
    assert_eq!(agents.place("demo"), Ok("tower for demo".into()));
    assert_eq!(agents.place(""), Err("no node offered to host the agent".into()));
}

#[test]
fn the_group_view_arrives_and_is_not_waited_for() {
    let f = fixture("group");
    let group = client(&f).connectors().group;
    // The first call returns at once with a note that the link is being made.
    let first = group.view();
    assert!(first.devices.is_empty() || first.devices[0].name == "desk");
    wait_for("the view of the node", || group.view().devices.len() == 1);
    let view = group.view();
    assert_eq!(view.group, "feedbeef");
    assert!(view.devices[0].this && view.devices[0].online);
    assert!(view.notes.is_empty());
}

#[test]
fn a_task_streams_its_placement_output_and_end_and_carries_the_whole_spec() {
    let f = fixture("tasks");
    let tasks = client(&f).connectors().tasks;
    let handle = tasks.launch(spec("cargo")).unwrap();
    let mut events = Vec::new();
    loop {
        let e = handle.events.recv_timeout(Duration::from_secs(5)).expect("an event");
        let done = matches!(e, LaunchEvent::Done(_));
        events.push(e);
        if done {
            break;
        }
    }
    assert!(
        matches!(&events[0], LaunchEvent::Placed { node: Some(n), why_here } if n == "desk" && why_here == "the only bidder")
    );
    assert!(matches!(&events[1], LaunchEvent::Output(b) if b == b"hello \x1b[1mworld\x1b[0m\r\n"));
    let LaunchEvent::Done(report) = &events[2] else { panic!("{events:?}") };
    assert_eq!((report.exit_code, report.cancelled, report.elapsed_ms), (0, false, 7));
    assert_eq!(report.node.as_deref(), Some("desk"));
    let seen = f.tasks.specs.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let s = &seen[0];
    assert_eq!((s.project.as_str(), s.kind, s.command.program.as_str()), ("demo", WorkKind::Build, "cargo"));
    assert_eq!(s.command.args, ["--flag"]);
    assert_eq!(s.root, PathBuf::from("/work/demo"));
    assert_eq!(s.snapshot, Snapshot::Commit { id: "abc1234".into(), refname: Some("refs/taco/x/wip/main".into()) });
    assert_eq!(s.remote.as_deref(), Some("ssh://example.invalid/demo.git"));
    assert_eq!(s.token.as_deref(), Some("fake-token"));
    assert_eq!(s.pin.as_deref(), Some("tower"));
}

#[test]
fn a_task_is_cancelled_through_the_link() {
    let f = fixture("cancel");
    let tasks = client(&f).connectors().tasks;
    let handle = tasks.launch(spec("wait")).unwrap();
    // Output has started: the task is running on the node.
    loop {
        if matches!(handle.events.recv_timeout(Duration::from_secs(5)).unwrap(), LaunchEvent::Output(_)) {
            break;
        }
    }
    handle.cancel();
    loop {
        if let LaunchEvent::Done(r) = handle.events.recv_timeout(Duration::from_secs(5)).expect("the end") {
            assert!(r.cancelled && r.exit_code == 130, "{r:?}");
            break;
        }
    }
    assert!(f.tasks.cancelled.load(Ordering::SeqCst));
}

#[test]
fn a_task_whose_link_cannot_be_made_ends_with_the_reason() {
    let dir = temp("tasks-nolink");
    let tasks = IpcClient::quiet(&dir, Arc::new(|| {})).connectors().tasks;
    let handle = tasks.launch(spec("cargo")).unwrap();
    let LaunchEvent::Done(r) = handle.events.recv_timeout(Duration::from_secs(5)).unwrap() else { panic!() };
    assert_eq!(r.exit_code, -1);
    assert!(r.error.is_some());
}

#[test]
fn a_shell_echoes_input_resizes_and_ends_when_asked() {
    let f = fixture("shell");
    let shell = client(&f).connectors().shell;
    let mut term = shell.open("tower", "demo", 24, 80).unwrap();
    assert_eq!(term.started(), "bash in /home/demo");
    term.write(b"ls\r").unwrap();
    assert_eq!(term.poll(Duration::from_secs(5)), Some(TerminalEvent::Output(b"24x80:ls\r".to_vec())));
    term.resize(40, 100).unwrap();
    term.write(b"x").unwrap();
    assert_eq!(term.poll(Duration::from_secs(5)), Some(TerminalEvent::Output(b"40x100:x".to_vec())));
    assert_eq!(term.poll(Duration::from_millis(50)), None, "nothing more to say");
    term.kill().unwrap();
    assert_eq!(term.poll(Duration::from_secs(5)), Some(TerminalEvent::Exit(0)));
    let Err(e) = shell.open("bad", "demo", 24, 80) else { panic!("opened") };
    assert!(e.to_string().contains("refuses shells"), "{e}");
}

#[test]
fn a_node_that_is_not_running_answers_with_its_reason_and_serves_once_it_runs() {
    let f = fixture("no-node");
    f.hub.withdraw("this device is not in a group yet");
    let c = client(&f);
    let (node, reason) = c.ping().unwrap();
    assert_eq!((node, reason.as_str()), (None, "this device is not in a group yet"));
    let link = c.connectors();
    assert!(link.agents.nodes().is_empty());
    assert!(link.agents.call("desk", &AgentRequest::Info).unwrap_err().contains("not in a group"));
    let target = LspTarget { choice: NodeChoice::Auto, program: "ra".into(), args: vec![], root: "/w".into() };
    assert!(link.lsp.connect(&target).is_err());
    wait_for("the note", || link.group.view().notes.iter().any(|n| n.contains("not in a group yet")));
    assert!(link.group.view().devices.is_empty());
    // The group appears (the editor paired this device): the same connectors work, no reconnect.
    let s = services(&f);
    f.hub.serve(s);
    assert_eq!(link.agents.nodes(), ["desk", "tower"]);
    assert_eq!(c.ping().unwrap().0.as_deref(), Some("desk"));
    wait_for("the devices", || link.group.view().devices.len() == 1);
}

#[test]
fn a_connection_without_the_secret_gets_no_answer_and_serves_nothing() {
    let f = fixture("secret");
    let endpoint = Endpoint::read(&f.dir).unwrap();
    let hello = |secret: &str| {
        let json = format!(r#"{{"secret":"{secret}","op":{{"op":"agents_nodes"}}}}"#);
        let mut frame = ((json.len() + 1) as u32).to_be_bytes().to_vec();
        frame.push(1);
        frame.extend_from_slice(json.as_bytes());
        frame
    };
    let ask = |frame: Vec<u8>| -> Vec<u8> {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", endpoint.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(&frame).unwrap();
        let mut got = Vec::new();
        let _ = s.read_to_end(&mut got);
        got
    };
    assert!(ask(hello("00")).is_empty(), "a wrong secret is closed without an answer");
    assert!(ask(hello(&"0".repeat(endpoint.secret.len()))).is_empty());
    assert!(ask(b"GET / HTTP/1.0\r\n\r\n".to_vec()).is_empty(), "so is anything that is not a frame");
    assert!(!ask(hello(&endpoint.secret)).is_empty(), "the right one is answered");
}

#[test]
fn the_endpoint_is_loopback_only_new_on_every_start_and_gone_with_the_server() {
    let dir = temp("endpoint");
    let first = IpcServer::start(&dir, Hub::new("x")).unwrap();
    let a = Endpoint::read(&dir).unwrap();
    assert_eq!(&a, first.endpoint());
    assert_eq!(a.secret.len(), 64);
    assert!(probe(&dir));
    // The port is bound to the loopback address only.
    let ip = std::net::TcpStream::connect(("127.0.0.1", a.port)).unwrap().peer_addr().unwrap().ip();
    assert!(ip.is_loopback());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join(ENDPOINT_FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "only the owner reads the secret");
    }
    drop(first);
    assert!(!dir.join(ENDPOINT_FILE).exists());
    assert!(!probe(&dir));
    let second = IpcServer::start(&dir, Hub::new("x")).unwrap();
    assert_ne!(second.endpoint().secret, a.secret, "a secret lives for one start");
    // A file left by a process that died points at a closed port: nobody answers.
    let stale = Endpoint {
        port: 1,
        secret: "00".repeat(32),
        pid: 1,
        protocol: IPC_PROTOCOL_VERSION,
        version: String::new(),
        editor_owned: false,
    };
    std::fs::write(dir.join(ENDPOINT_FILE), serde_json::to_vec(&stale).unwrap()).unwrap();
    assert!(!probe(&dir));
}

#[test]
fn a_request_that_finds_no_server_asks_for_it_once_and_tries_again() {
    let dir = temp("revive");
    let revived = Arc::new(AtomicUsize::new(0));
    let server: Arc<Mutex<Option<IpcServer>>> = Arc::new(Mutex::new(None));
    let revive: Arc<dyn Fn() + Send + Sync> = {
        let (dir, revived, server) = (dir.clone(), revived.clone(), server.clone());
        Arc::new(move || {
            revived.fetch_add(1, Ordering::SeqCst);
            // What the editor does here: start the tray, which opens the port.
            *server.lock().unwrap() = Some(IpcServer::start(&dir, Hub::new("x")).unwrap());
        })
    };
    let agents = IpcClient::quiet(&dir, revive).connectors().agents;
    assert!(agents.nodes().is_empty(), "the node behind the server serves nothing yet, but the server is there");
    assert_eq!(revived.load(Ordering::SeqCst), 1);
    assert!(probe(&dir));
    // Now that it is up, no further asks.
    let _ = agents.nodes();
    assert_eq!(revived.load(Ordering::SeqCst), 1);
    // The server goes away (the tray was quit) and a request brings it back.
    *server.lock().unwrap() = None;
    let _ = agents.nodes();
    assert_eq!(revived.load(Ordering::SeqCst), 2);
    assert!(probe(&dir));
}

#[test]
fn a_node_without_a_group_leaves_tasks_to_this_device_and_a_node_in_one_takes_them() {
    let f = fixture("alone");
    f.hub.withdraw("this device is not in a group yet");
    let c = client(&f);
    let tasks = c.connectors().tasks;
    // The link asked once while it was made: there is a node and no group.
    assert!(!tasks.needs_snapshot());
    assert!(tasks.place().contains("this device"), "{}", tasks.place());
    // The group appears; the next look of the link (every second) moves tasks to the group.
    let s = services(&f);
    f.hub.serve(s);
    wait_for("the tasks to go to the group", || tasks.needs_snapshot());
    assert_eq!(tasks.place(), "the group, through node desk");
}

#[test]
fn leaving_the_group_through_the_link_waits_for_the_host_and_reports_its_answer() {
    let f = fixture("leave");
    let link = client(&f).connectors();
    // The host: a thread that takes the request like the tray's loop does and answers.
    let hub = f.hub.clone();
    let host = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(request) = hub.take_leave() {
                hub.withdraw("this device is not in a group yet");
                request.answer(Ok(()));
                return true;
            }
            if Instant::now() > until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    link.group.leave().expect("the host answered");
    assert!(host.join().unwrap(), "the host saw the request");
    // The node no longer runs: the link says why.
    let (node, reason) = client(&f).ping().unwrap();
    assert_eq!(node, None);
    assert_eq!(reason, "this device is not in a group yet");

    // A host that fails to leave passes its reason on.
    let f = fixture("leave-fails");
    let link = client(&f).connectors();
    let hub = f.hub.clone();
    let host = std::thread::spawn(move || {
        while hub.take_leave().map(|r| r.answer(Err("group.state was not removed".into()))).is_none() {
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let e = link.group.leave().unwrap_err();
    assert!(e.contains("group.state was not removed"), "{e}");
    host.join().unwrap();
}

// ---- the editor tells the node whether it is in the front ----

/// A group connector that records what the node was told about the foreground.
struct Recording(Mutex<Vec<bool>>);

impl GroupConnector for Recording {
    fn view(&self) -> GroupView {
        FakeGroup.view()
    }

    fn set_foreground(&self, foreground: bool) {
        self.0.lock().unwrap().push(foreground);
    }
}

fn timing() -> Timing {
    Timing {
        background_after: Duration::from_millis(300),
        report_ttl: Duration::from_secs(20),
        legacy_ttl: Duration::from_millis(1500),
    }
}

/// A fixture whose group records the foreground calls, and a hub that waits only a moment.
fn recording_fixture(name: &str) -> (Fixture, Arc<Recording>) {
    let mut f = fixture(name);
    f.server = None;
    let hub = Hub::with_timing("this device is not in a group yet", timing());
    let group = Arc::new(Recording(Mutex::new(Vec::new())));
    f.hub = hub.clone();
    f.server = Some(IpcServer::start(&f.dir, hub).unwrap());
    let mut s = services(&f);
    s.group = group.clone();
    f.hub.serve(s);
    (f, group)
}

fn told(group: &Recording) -> Vec<bool> {
    group.0.lock().unwrap().clone()
}

#[test]
fn a_node_with_no_editor_is_told_it_is_in_the_background_when_it_starts() {
    let (_f, group) = recording_fixture("fg-start");
    assert_eq!(told(&group), [false], "nobody is in the front of a node that was just started");
}

#[test]
fn an_editor_in_the_front_wakes_the_node_and_one_that_leaves_puts_it_to_sleep_after_a_while() {
    let (f, group) = recording_fixture("fg-editor");
    let link = client(&f).connectors();
    // The editor starts in the front: the first report arrives within the first look at the node.
    wait_for("the node to be told it is in the front", || told(&group) == [false, true]);
    // The window loses the focus: the node waits (a look at another window) and then sleeps.
    link.group.set_foreground(false);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(told(&group), [false, true], "not at once");
    wait_for("the node to be told it is in the background", || told(&group) == [false, true, false]);
    // Focus again: at once.
    link.group.set_foreground(true);
    wait_for("the node to be told it is in the front", || told(&group) == [false, true, false, true]);
}

#[test]
fn an_editor_that_reports_nothing_holds_the_foreground_by_polling_and_loses_it_when_it_stops() {
    let (f, group) = recording_fixture("fg-legacy");
    // An editor of an earlier version only asks the node every second whether it runs.
    let c = IpcClient::quiet(&f.dir, Arc::new(|| {}));
    c.ping().unwrap();
    wait_for("the node to be told it is in the front", || told(&group) == [false, true]);
    // It stops polling (closed): after the legacy wait the node is in the background again.
    wait_for("the node to be told it is in the background", || told(&group) == [false, true, false]);
}

#[test]
fn an_operation_the_node_does_not_know_is_answered_with_an_error_and_not_with_silence() {
    let f = fixture("unknown-op");
    let endpoint = Endpoint::read(&f.dir).unwrap();
    let json = format!(r#"{{"secret":"{}","op":{{"op":"from_the_future","x":1}}}}"#, endpoint.secret);
    let mut frame = ((json.len() + 1) as u32).to_be_bytes().to_vec();
    frame.push(1);
    frame.extend_from_slice(json.as_bytes());
    let mut s = std::net::TcpStream::connect(("127.0.0.1", endpoint.port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(&frame).unwrap();
    let mut got = Vec::new();
    let _ = s.read_to_end(&mut got);
    let text = String::from_utf8_lossy(&got);
    assert!(text.contains("unknown operation `from_the_future`") && text.contains("err"), "{text}");
    // The link still works for the operations it knows.
    assert!(client(&f).ping().is_ok());
}

#[test]
fn a_report_to_a_node_that_does_not_know_it_changes_nothing_for_the_editor() {
    // `Hub::serve` was given a group that ignores the call, as the default `set_foreground` does.
    let f = fixture("fg-ignored");
    let link = client(&f).connectors();
    link.group.set_foreground(false);
    std::thread::sleep(Duration::from_millis(300));
    wait_for("the link to keep working", || link.group.view().devices.len() == 1);
}

#[test]
fn version_mismatch_against_unowned_node_reports_clear_message_instead_of_decode_error() {
    let dir = temp("ver-mismatch-unowned");
    let hub = Hub::new("no group");
    let _server = IpcServer::start_with_version(&dir, hub.clone(), 1, "0.1.0".into(), false).unwrap();
    let lsp = Arc::new(FakeLsp { targets: Mutex::new(Vec::new()) });
    let tasks = Arc::new(FakeTasks { specs: Mutex::new(Vec::new()), cancelled: Arc::new(AtomicBool::new(false)) });
    hub.serve(Services {
        node: "desk".into(),
        lsp,
        agents: Arc::new(FakeAgents),
        tasks,
        group: Arc::new(FakeGroup),
        shell: Arc::new(FakeShell),
    });

    assert!(matches!(
        probe_status_for(&dir, 2, "0.2.0"),
        ProbeStatus::Mismatch { node_protocol: 1, editor_owned: false, ref node_version, .. }
            if node_version.as_deref() == Some("0.1.0")
    ));

    let c = IpcClient::with_version(&dir, Arc::new(|| {}), 2, "0.2.0".into(), None);
    let err = c.ping().unwrap_err().to_string();
    assert_eq!(
        err,
        "The Taco node on this machine is version 0.1.0 (protocol 1), the editor is 0.2.0 (protocol 2); restart Taco"
    );

    let link = c.connectors();
    assert_eq!(link.agents.nodes(), ["this machine"]);
    let agent_err = link.agents.call("this machine", &AgentRequest::Info).unwrap_err();
    assert_eq!(
        agent_err,
        "The Taco node on this machine is version 0.1.0 (protocol 1), the editor is 0.2.0 (protocol 2); restart Taco"
    );
    wait_for("group view carries mismatch note", || {
        link.group.view().notes.iter().any(|n| n.contains("The Taco node on this machine is version 0.1.0"))
    });
}

#[test]
fn editor_owned_stale_node_accepts_shutdown_and_is_replaced() {
    let dir = temp("ver-mismatch-owned");
    let old_hub = Hub::new("no group");
    let old_server = Arc::new(Mutex::new(Some(
        IpcServer::start_with_version(&dir, old_hub.clone(), 1, "0.1.0".into(), true).unwrap(),
    )));

    assert!(matches!(
        probe_status_for(&dir, 2, "0.2.0"),
        ProbeStatus::Mismatch { node_protocol: 1, editor_owned: true, .. }
    ));

    // Simulate the editor stopping the owned stale node via IPC Shutdown, then launching the new build.
    assert!(request_shutdown(&dir));
    assert!(old_hub.shutdown_requested(), "owned node received shutdown request");
    *old_server.lock().unwrap() = None;
    assert_eq!(probe_status_for(&dir, 2, "0.2.0"), ProbeStatus::Unreachable);

    let new_hub = Hub::new("no group");
    let _new_server = IpcServer::start_with_version(&dir, new_hub, 2, "0.2.0".into(), true).unwrap();
    assert_eq!(probe_status_for(&dir, 2, "0.2.0"), ProbeStatus::Compatible);
}

#[test]
fn restarted_node_restored_stopped_session_appears_under_five_seconds() {
    use taco_agents::{AgentSnapshot, AgentStatus, NodeInfo};

    struct PhaseAgents {
        stopped: bool,
    }

    impl AgentsConnector for PhaseAgents {
        fn nodes(&self) -> Vec<String> {
            vec!["desk".into()]
        }
        fn call(&self, _node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
            Ok(match request {
                AgentRequest::Info => AgentResponse::Info(NodeInfo {
                    node: "desk".into(),
                    repos: vec!["demo".into()],
                    kinds: vec!["claude".into()],
                }),
                AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                    name: "owoce".into(),
                    node: "desk".into(),
                    repo: "demo".into(),
                    branch: "agent/owoce".into(),
                    status: if self.stopped { AgentStatus::Stopped } else { AgentStatus::Idle },
                    task: None,
                    changed_files: Vec::new(),
                    tokens: None,
                    cost: None,
                    pending_approvals: 0,
                    version: if self.stopped { 0 } else { 4 },
                    present_connected: false,
                    title: Some("Owoce".into()),
                    kind: Some("claude".into()),
                    mode: None,
                    modes: Vec::new(),
                }]),
                AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
                AgentRequest::ActivityLog { since, .. } => {
                    AgentResponse::ActivityLog { entries: Vec::new(), next: *since }
                }
                _ => AgentResponse::Done,
            })
        }
        fn place(&self, _repo: &str) -> Result<String, String> {
            Ok("desk".into())
        }
    }

    let dir = temp("restart-latency");
    let make_services = |stopped: bool| Services {
        node: "desk".into(),
        lsp: Arc::new(FakeLsp { targets: Mutex::new(Vec::new()) }),
        agents: Arc::new(PhaseAgents { stopped }),
        tasks: Arc::new(FakeTasks { specs: Mutex::new(Vec::new()), cancelled: Arc::new(AtomicBool::new(false)) }),
        group: Arc::new(FakeGroup),
        shell: Arc::new(FakeShell),
    };

    let hub1 = Hub::new("starting");
    let server1 = IpcServer::start(&dir, hub1.clone()).unwrap();
    hub1.serve(make_services(false));

    let client = IpcClient::new(&dir, Arc::new(|| {}));
    let link = client.connectors();

    // Confirm initial live session is visible.
    let AgentResponse::Agents(initial) = link.agents.call("desk", &AgentRequest::List).unwrap() else {
        panic!("expected agents list");
    };
    assert_eq!(initial[0].status, AgentStatus::Idle);

    // Stop the first node (leaving a brief outage window as in a manual restart), then start a new
    // node server on a new loopback port with the restored Stopped session.
    let started = Instant::now();
    drop(server1);
    assert!(link.agents.nodes().is_empty(), "offline node reports no agents hosts");

    std::thread::sleep(Duration::from_millis(200));
    let hub2 = Hub::new("starting");
    let _server2 = IpcServer::start(&dir, hub2.clone()).unwrap();
    hub2.serve(make_services(true));

    wait_for("restored stopped session after node restart", || {
        link.agents.nodes().iter().any(|n| n == "desk")
            && matches!(
                link.agents.call("desk", &AgentRequest::List),
                Ok(AgentResponse::Agents(ref list))
                    if list.iter().any(|a| a.name == "owoce" && a.status == AgentStatus::Stopped)
            )
    });
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "restarted node took too long to surface restored stopped session: {elapsed:?}"
    );
}
