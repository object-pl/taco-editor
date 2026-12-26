//! The local link between an editor and the node of its device.
//!
//! On a desktop the node is one process per device (the tray), and the editor reaches the group
//! through it: everything `taco_app::Connectors` gives the editor (language servers, agents,
//! tasks, the group view, shells on other nodes) is served here over a TCP port on `127.0.0.1`.
//! The port is never bound to another address, so the link stays on the machine.
//!
//! The server ([`IpcServer`]) is started by the node's host. It picks a free port and a random
//! secret on every start and writes both to `ipc.json` in the group directory, next to
//! `device.key`: whoever can read the device key can read the secret, nobody else. A client
//! ([`IpcClient`]) reads the file, connects and opens its first frame with the secret; a
//! connection that does not is closed without an answer.
//!
//! One connection serves one request or one stream. A frame is a 4-byte big-endian length
//! (tag and payload together) and a tag byte:
//!
//! ```text
//! 1 hello     client to server, JSON {"secret": hex, "op": {...}}; the first frame
//! 2 response  server to client, JSON {"ok": value} or {"err": text}; the answer to the hello
//! 3 bytes     either way: the agents request and response (the postcard encoding of
//!             `taco_agents::wire`), the output and the input of a terminal, the output of a task
//! 4 event     either way, JSON: placement and end of a task, cancel, resize, exit
//! ```
//!
//! The streams of a language server are the bytes of the connection after the response, with no
//! more framing. The connectors in [`IpcClient::connectors`] implement the same traits as the
//! in-process ones (`LspConnector`, `AgentsConnector`, `TaskLauncher`, `GroupConnector`,
//! `ShellConnector`), so the editor does not know which of the two it has.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::attention::{Attention, REPORT_EVERY, Timing};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use taco_agents::{AgentRequest, AgentResponse, AgentsConnector, wire};
use taco_exec::{Command, WorkKind};
use taco_node::group::{GroupConnector, GroupView};
use taco_node::launch::{LaunchEvent, LaunchHandle, LaunchSpec, LocalLauncher, RunReport, Snapshot, TaskLauncher};
use taco_node::lsp::{LspConnector, LspStream, LspTarget, NodeChoice};
use taco_node::shell::{RemoteTerminal, ShellConnector, TerminalEvent};

/// The file in the group directory that tells a client where the server is and what the secret is.
pub const ENDPOINT_FILE: &str = "ipc.json";

/// Current protocol version of the local editor-node IPC handshake. Older nodes that do not report
/// a protocol version in `Ping` are treated as version `1`. Bumped to `4` for agent UI control wire
/// fields and actions (`UiSnapshot`, `PresentCommand::UiAction`, `UiAction::ReadBuffer`, etc.).
pub const IPC_PROTOCOL_VERSION: u32 = 4;

/// Build version string carried in the handshake (`TACO_VERSION` in release builds, else crate version).
pub fn build_version() -> &'static str {
    option_env!("TACO_VERSION").filter(|s| !s.is_empty()).unwrap_or(env!("CARGO_PKG_VERSION"))
}

fn is_dev_version(v: Option<&str>) -> bool {
    match v.map(str::trim) {
        None | Some("") | Some("0.0.0") => true,
        Some(_) => false,
    }
}

/// Human-readable version string for error messages.
pub fn format_version_label(version: Option<&str>, protocol: u32) -> String {
    match version.map(str::trim).filter(|s| !s.is_empty() && *s != "0.0.0") {
        Some(v) => format!("{v} (protocol {protocol})"),
        None => format!("protocol {protocol}"),
    }
}

/// Whether a local node and editor speak compatible IPC and wire protocols.
pub fn versions_compatible(
    node_version: Option<&str>,
    node_protocol: u32,
    editor_version: &str,
    editor_protocol: u32,
) -> bool {
    if node_protocol != editor_protocol {
        return false;
    }
    if is_dev_version(node_version) || is_dev_version(Some(editor_version)) {
        return true;
    }
    node_version.map(str::trim) == Some(editor_version.trim())
}

/// Clear message shown when the local node runs a different version than the editor.
pub fn version_mismatch_message(
    node_version: Option<&str>,
    node_protocol: u32,
    editor_version: &str,
    editor_protocol: u32,
) -> String {
    let node_label = format_version_label(node_version, node_protocol);
    let editor_label = format_version_label(Some(editor_version), editor_protocol);
    format!("The Taco node on this machine is version {node_label}, the editor is {editor_label}; restart Taco")
}

const HELLO: u8 = 1;
const RESPONSE: u8 = 2;
const BYTES: u8 = 3;
const EVENT: u8 = 4;

const MAX_FRAME: usize = 16 * 1024 * 1024;
const HELLO_TIMEOUT: Duration = Duration::from_secs(3);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
/// Longest wait for read-only agent status/activity polls so a restarting node never stalls the UI.
const POLL_TIMEOUT: Duration = Duration::from_secs(3);
/// Longest wait for the answer of a node to a mutating agents request (start, resume, prompt, accept).
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// Longest wait for a host to leave the group (it stops the node first).
const LEAVE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CONNECTIONS: usize = 64;

fn bad(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn write_frame(w: &mut impl Write, tag: u8, payload: &[u8]) -> io::Result<()> {
    if payload.len() + 1 > MAX_FRAME {
        return Err(bad("the frame is too large"));
    }
    let mut frame = Vec::with_capacity(payload.len() + 5);
    frame.extend_from_slice(&((payload.len() + 1) as u32).to_be_bytes());
    frame.push(tag);
    frame.extend_from_slice(payload);
    w.write_all(&frame)?;
    w.flush()
}

fn read_frame(r: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(bad("the frame has a wrong length"));
    }
    let mut tag = [0u8; 1];
    r.read_exact(&mut tag)?;
    let mut payload = vec![0u8; len - 1];
    r.read_exact(&mut payload)?;
    Ok((tag[0], payload))
}

fn write_json(w: &mut impl Write, tag: u8, value: &impl Serialize) -> io::Result<()> {
    write_frame(w, tag, &serde_json::to_vec(value).map_err(|e| bad(e.to_string()))?)
}

fn from_json<T: for<'a> Deserialize<'a>>(payload: &[u8]) -> io::Result<T> {
    serde_json::from_slice(payload).map_err(|e| bad(e.to_string()))
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}

// ---- what is asked ----

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Op {
    Ping,
    GroupView,
    /// An editor of this device came to the front or left it (`editor` is its process id). The node
    /// follows the editors: with none in the front it behaves as in the background (see
    /// [`crate::attention`]). A node of an earlier version does not know it and answers
    /// with an error, which the editor ignores.
    Foreground {
        foreground: bool,
        editor: u32,
    },
    /// Take this device out of its group: the host stops the node and removes the membership files.
    Leave,
    /// Ask an editor-owned local node process to shut down cleanly so a newer editor can restart it.
    Shutdown,
    /// Give this device a new name in the group.
    Rename {
        name: String,
    },
    /// Take member lists signed with the recovery code into the group (`lists`: the bytes of
    /// `taco_identity::MemberLists` in hex). A node of an earlier version answers with an error.
    Remove {
        lists: String,
    },
    AgentsNodes,
    /// The request follows as a bytes frame; the answer is a response and a bytes frame.
    AgentsCall {
        node: String,
    },
    AgentsPlace {
        repo: String,
    },
    Launch(LaunchDto),
    ShellOpen {
        node: String,
        project: String,
        rows: u16,
        cols: u16,
    },
    LspConnect(LspDto),
}

/// The first frame as it arrives: the operation is decoded after the secret was checked, so that an
/// operation of a newer editor is answered with an error and not with a closed connection.
#[derive(Deserialize)]
struct Hello {
    secret: String,
    #[serde(default)]
    protocol: Option<u32>,
    #[serde(default)]
    version: Option<String>,
    op: Value,
}

#[derive(Serialize, Deserialize)]
struct LspDto {
    /// `auto`, or the name of the node.
    node: String,
    program: String,
    args: Vec<String>,
    root: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SnapshotDto {
    Head,
    Commit { id: String, refname: Option<String> },
}

#[derive(Serialize, Deserialize)]
struct LaunchDto {
    project: String,
    kind: WorkKind,
    command: Command,
    root: PathBuf,
    snapshot: SnapshotDto,
    remote: Option<String>,
    token: Option<String>,
    pin: Option<String>,
}

impl LaunchDto {
    fn of(spec: LaunchSpec) -> Self {
        LaunchDto {
            project: spec.project,
            kind: spec.kind,
            command: spec.command,
            root: spec.root,
            snapshot: match spec.snapshot {
                Snapshot::Head => SnapshotDto::Head,
                Snapshot::Commit { id, refname } => SnapshotDto::Commit { id, refname },
            },
            remote: spec.remote,
            token: spec.token,
            pin: spec.pin,
        }
    }

    fn into_spec(self) -> LaunchSpec {
        LaunchSpec {
            project: self.project,
            kind: self.kind,
            command: self.command,
            root: self.root,
            snapshot: match self.snapshot {
                SnapshotDto::Head => Snapshot::Head,
                SnapshotDto::Commit { id, refname } => Snapshot::Commit { id, refname },
            },
            remote: self.remote,
            token: self.token,
            pin: self.pin,
        }
    }
}

/// What the server tells about a task, besides its output.
#[derive(Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum TaskEvent {
    Placed {
        node: Option<String>,
        why_here: String,
    },
    Done {
        exit_code: i32,
        cancelled: bool,
        elapsed_ms: u64,
        node: Option<String>,
        why_here: String,
        error: Option<String>,
    },
}

/// What the client says during a task or a shell.
#[derive(Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum ClientEvent {
    Cancel,
    Resize { rows: u16, cols: u16 },
    Kill,
}

/// What the server says during a shell, besides its output.
#[derive(Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum ShellEvent {
    Exit { code: i32 },
}

// ---- the server ----

/// What a node offers the editor: the connectors of the node, and its name.
#[derive(Clone)]
pub struct Services {
    pub node: String,
    pub lsp: Arc<dyn LspConnector>,
    pub agents: Arc<dyn AgentsConnector>,
    pub tasks: Arc<dyn TaskLauncher>,
    pub group: Arc<dyn GroupConnector>,
    pub shell: Arc<dyn ShellConnector>,
}

impl Services {
    /// The connectors of a running node.
    pub fn of(node: &crate::node::Node) -> Services {
        Services {
            node: node.name().to_owned(),
            lsp: node.lsp_connector(),
            agents: node.agents_connector(),
            tasks: node.launcher(),
            group: node.group_connector(),
            shell: node.shell_connector(),
        }
    }
}

#[derive(Default)]
struct HubState {
    services: Option<Services>,
    reason: String,
    /// Requests of the editor to leave the group, until the host has taken them.
    leaving: Vec<Sender<Result<(), String>>>,
    /// Set when an editor asked an owned node to shut down cleanly (version upgrade).
    shutdown: bool,
    /// True when the editor started this node process and owns its lifecycle.
    editor_owned: bool,
    /// Which editors of this device are in the front.
    attention: Attention,
    /// What the node was last told about the foreground; `None` before it has been told.
    applied: Option<bool>,
}

/// A request to leave the group, as the host that owns the node sees it. The host stops the node,
/// removes the membership files (`taco_pair::identity::GroupDir::leave`) and answers.
pub struct LeaveRequest(Sender<Result<(), String>>);

impl LeaveRequest {
    pub fn answer(self, result: Result<(), String>) {
        let _ = self.0.send(result);
    }
}

/// Where the server finds the services. The host sets them when its node starts and takes them
/// back, with the reason, when the node is not running (no group yet, stopped, failed): the
/// server keeps answering, so the editor can tell that the tray is there and why there is no group.
#[derive(Clone, Default)]
pub struct Hub(Arc<RwLock<HubState>>);

impl Hub {
    pub fn new(reason: &str) -> Hub {
        let hub = Hub::default();
        hub.withdraw(reason);
        hub
    }

    /// A hub that decides the foreground with other waits than the real ones (tests).
    pub fn with_timing(reason: &str, timing: Timing) -> Hub {
        let hub = Hub::new(reason);
        hub.0.write().unwrap_or_else(|e| e.into_inner()).attention = Attention::new(timing);
        hub
    }

    /// The node runs: serve its connectors.
    pub fn serve(&self, services: Services) {
        {
            let mut s = self.0.write().unwrap_or_else(|e| e.into_inner());
            s.services = Some(services);
            s.reason.clear();
            // A node that starts (again) is told where the editors are.
            s.applied = None;
        }
        self.apply_attention();
    }

    /// An editor said that its window is in the front or not.
    fn editor_reported(&self, editor: u32, foreground: bool) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).attention.report(editor, foreground, Instant::now());
        self.apply_attention();
    }

    /// A client of the link spoke.
    fn contact(&self) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).attention.contact(Instant::now());
    }

    /// Tells the node when the editors changed where they are, or when a wait ran out (the last
    /// window lost the focus 30 s ago, an editor stopped reporting). The server calls it every second.
    pub fn apply_attention(&self) {
        let (group, foreground) = {
            let mut s = self.0.write().unwrap_or_else(|e| e.into_inner());
            let foreground = s.attention.foreground(Instant::now());
            let Some(services) = s.services.as_ref() else { return };
            if s.applied == Some(foreground) {
                return;
            }
            let group = services.group.clone();
            s.applied = Some(foreground);
            (group, foreground)
        };
        group.set_foreground(foreground);
    }

    /// The node does not run: answer with `reason`.
    pub fn withdraw(&self, reason: &str) {
        let mut s = self.0.write().unwrap_or_else(|e| e.into_inner());
        s.services = None;
        s.reason = reason.to_owned();
    }

    /// Marks whether this node process was started by the editor (so a newer editor may restart it).
    pub fn set_editor_owned(&self, owned: bool) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).editor_owned = owned;
    }

    pub fn is_editor_owned(&self) -> bool {
        self.0.read().unwrap_or_else(|e| e.into_inner()).editor_owned
    }

    /// Asks the host loop to shut down cleanly.
    pub fn request_shutdown(&self) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).shutdown = true;
    }

    /// Whether a client asked the host to shut down cleanly.
    pub fn shutdown_requested(&self) -> bool {
        self.0.read().unwrap_or_else(|e| e.into_inner()).shutdown
    }

    /// The oldest request of the editor to leave the group, if there is one. The host calls this in
    /// its loop; whoever asked waits for [`LeaveRequest::answer`].
    pub fn take_leave(&self) -> Option<LeaveRequest> {
        let mut s = self.0.write().unwrap_or_else(|e| e.into_inner());
        (!s.leaving.is_empty()).then(|| LeaveRequest(s.leaving.remove(0)))
    }

    fn ask_leave(&self) -> Receiver<Result<(), String>> {
        let (tx, rx) = mpsc::channel();
        self.0.write().unwrap_or_else(|e| e.into_inner()).leaving.push(tx);
        rx
    }

    fn services(&self) -> Result<Services, String> {
        let s = self.0.read().unwrap_or_else(|e| e.into_inner());
        s.services.clone().ok_or_else(|| s.reason.clone())
    }
}

/// The endpoint a client reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub port: u16,
    pub secret: String,
    pub pid: u32,
    #[serde(default)]
    pub protocol: u32,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub editor_owned: bool,
}

impl Endpoint {
    pub fn read(dir: &Path) -> io::Result<Endpoint> {
        from_json(&std::fs::read(dir.join(ENDPOINT_FILE))?)
    }

    fn addr(&self) -> SocketAddr {
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port))
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)
}

/// The listening side, on a thread of its own. Dropping it closes the port and removes the file.
pub struct IpcServer {
    endpoint: Endpoint,
    file: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    ticker: Option<JoinHandle<()>>,
}

impl IpcServer {
    /// Opens a port on the loopback address, makes a new secret and writes `ipc.json` in `dir`.
    pub fn start(dir: &Path, hub: Hub) -> io::Result<IpcServer> {
        let owned = hub.is_editor_owned();
        Self::start_with_version(dir, hub, IPC_PROTOCOL_VERSION, build_version().to_owned(), owned)
    }

    /// Like [`IpcServer::start`], with an explicit protocol/build version and ownership flag (used in tests).
    pub fn start_with_version(
        dir: &Path,
        hub: Hub,
        protocol: u32,
        version: String,
        editor_owned: bool,
    ) -> io::Result<IpcServer> {
        use rand::RngCore;
        hub.set_editor_owned(editor_owned);
        std::fs::create_dir_all(dir)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let mut secret = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut secret);
        let endpoint = Endpoint {
            port: listener.local_addr()?.port(),
            secret: hex(&secret),
            pid: std::process::id(),
            protocol,
            version: version.clone(),
            editor_owned,
        };
        let file = dir.join(ENDPOINT_FILE);
        write_private(&file, &serde_json::to_vec(&endpoint).map_err(|e| bad(e.to_string()))?)?;
        let stop = Arc::new(AtomicBool::new(false));
        let live = Arc::new(AtomicUsize::new(0));
        // The editors' attention is applied once a second on a thread of its own, so that the
        // listener can wait in `accept` instead of waking up to poll.
        let ticker = {
            let (stop, hub) = (stop.clone(), hub.clone());
            std::thread::Builder::new().name("taco-ipc-attention".into()).spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    std::thread::park_timeout(Duration::from_secs(1));
                    if !stop.load(Ordering::Relaxed) {
                        hub.apply_attention();
                    }
                }
            })?
        };
        let thread = {
            let (stop, secret) = (stop.clone(), endpoint.secret.clone());
            std::thread::Builder::new().name("taco-ipc".into()).spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        // The connection `Drop` makes to wake the wait.
                        Ok(_) if stop.load(Ordering::Relaxed) => break,
                        Ok((stream, _)) => {
                            if live.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                                live.fetch_sub(1, Ordering::SeqCst);
                                continue;
                            }
                            let (hub, secret, version, slot) =
                                (hub.clone(), secret.clone(), version.clone(), Slot(live.clone()));
                            let _ = std::thread::Builder::new().name("taco-ipc-conn".into()).spawn(move || {
                                let _slot = slot;
                                let _ = stream.set_nonblocking(false);
                                let _ = serve_connection(stream, &hub, &secret, protocol, &version);
                            });
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(200)),
                    }
                }
            })?
        };
        Ok(IpcServer { endpoint, file, stop, thread: Some(thread), ticker: Some(ticker) })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.ticker.take() {
            t.thread().unpark();
            let _ = t.join();
        }
        if let Some(t) = self.thread.take() {
            // The listener waits in `accept`: one connection wakes it to see the stop.
            let addr = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, self.endpoint.port));
            if TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok() {
                let _ = t.join();
            }
        }
        // Only a file that is still ours: a newer process may have written its own.
        if Endpoint::read(self.file.parent().unwrap_or(Path::new("."))).is_ok_and(|e| e == self.endpoint) {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

fn respond_ok(stream: &mut TcpStream, value: Value) -> io::Result<()> {
    write_json(stream, RESPONSE, &json!({ "ok": value }))
}

fn respond_err(stream: &mut TcpStream, text: &str) -> io::Result<()> {
    write_json(stream, RESPONSE, &json!({ "err": text }))
}

fn serve_connection(
    mut stream: TcpStream,
    hub: &Hub,
    secret: &str,
    server_protocol: u32,
    server_version: &str,
) -> io::Result<()> {
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(HELLO_TIMEOUT))?;
    let (tag, payload) = read_frame(&mut stream)?;
    if tag != HELLO {
        return Err(bad("the first frame is not a hello"));
    }
    let hello: Hello = from_json(&payload)?;
    if !same(hello.secret.as_bytes(), secret.as_bytes()) {
        // No answer: this is not a program that read the file.
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "wrong secret"));
    }
    stream.set_read_timeout(None)?;
    hub.contact();
    let op: Op = match serde_json::from_value(hello.op.clone()) {
        Ok(op) => op,
        Err(_) => {
            let name = hello.op.get("op").and_then(Value::as_str).unwrap_or("?");
            return respond_err(&mut stream, &format!("unknown operation `{name}`"));
        }
    };
    if !matches!(op, Op::Ping | Op::Shutdown)
        && let Some(client_protocol) = hello.protocol
        && !versions_compatible(
            Some(server_version),
            server_protocol,
            hello.version.as_deref().unwrap_or(""),
            client_protocol,
        )
    {
        let msg = version_mismatch_message(
            Some(server_version),
            server_protocol,
            hello.version.as_deref().unwrap_or(""),
            client_protocol,
        );
        return respond_err(&mut stream, &msg);
    }
    match op {
        Op::Foreground { foreground, editor } => {
            hub.editor_reported(editor, foreground);
            respond_ok(&mut stream, json!({}))
        }
        Op::Ping => {
            let services = hub.services();
            respond_ok(
                &mut stream,
                json!({
                    "node": services.as_ref().ok().map(|s| s.node.clone()),
                    "reason": services.err().unwrap_or_default(),
                    "protocol": server_protocol,
                    "version": server_version,
                    "editor_owned": hub.is_editor_owned(),
                }),
            )
        }
        Op::Shutdown => {
            hub.request_shutdown();
            respond_ok(&mut stream, json!({}))
        }
        Op::GroupView => {
            let view = match hub.services() {
                Ok(s) => s.group.view(),
                Err(reason) => GroupView { notes: vec![reason], ..GroupView::default() },
            };
            respond_ok(&mut stream, serde_json::to_value(view).map_err(|e| bad(e.to_string()))?)
        }
        Op::Leave => match hub.ask_leave().recv_timeout(LEAVE_TIMEOUT) {
            Ok(Ok(())) => respond_ok(&mut stream, json!({})),
            Ok(Err(e)) => respond_err(&mut stream, &e),
            Err(_) => respond_err(&mut stream, "the node of this device did not answer in time"),
        },
        Op::Rename { name } => match hub.services() {
            Ok(s) => match s.group.rename(&name) {
                Ok(()) => respond_ok(&mut stream, json!({})),
                Err(e) => respond_err(&mut stream, &e),
            },
            Err(reason) => respond_err(&mut stream, &reason),
        },
        Op::Remove { lists } => match (hub.services(), from_hex(&lists)) {
            (_, None) => respond_err(&mut stream, "the signed lists are not hex"),
            (Ok(s), Some(bytes)) => match s.group.remove(&bytes) {
                Ok(names) => respond_ok(&mut stream, json!({ "names": names })),
                Err(e) => respond_err(&mut stream, &e),
            },
            (Err(reason), _) => respond_err(&mut stream, &reason),
        },
        Op::AgentsNodes => {
            let nodes = hub.services().map(|s| s.agents.nodes()).unwrap_or_default();
            respond_ok(&mut stream, json!(nodes))
        }
        Op::AgentsCall { node } => {
            let (tag, request) = read_frame(&mut stream)?;
            if tag != BYTES {
                return Err(bad("the request is missing"));
            }
            let answer = hub.services().and_then(|s| {
                let request = wire::decode_request(&request).map_err(|e| e.to_string())?;
                let response = s.agents.call(&node, &request)?;
                wire::encode_response(&response).map_err(|e| e.to_string())
            });
            match answer {
                Ok(bytes) => {
                    respond_ok(&mut stream, json!({}))?;
                    write_frame(&mut stream, BYTES, &bytes)
                }
                Err(e) => respond_err(&mut stream, &e),
            }
        }
        Op::AgentsPlace { repo } => match hub.services().and_then(|s| s.agents.place(&repo)) {
            Ok(node) => respond_ok(&mut stream, json!(node)),
            Err(e) => respond_err(&mut stream, &e),
        },
        Op::Launch(dto) => match hub.services() {
            Ok(s) => serve_launch(stream, &s, dto),
            Err(e) => respond_err(&mut stream, &e),
        },
        Op::ShellOpen { node, project, rows, cols } => match hub.services() {
            Ok(s) => match s.shell.open(&node, &project, rows, cols) {
                Ok(term) => serve_shell(stream, term),
                Err(e) => respond_err(&mut stream, &e.to_string()),
            },
            Err(e) => respond_err(&mut stream, &e),
        },
        Op::LspConnect(dto) => {
            let choice = if dto.node == "auto" { NodeChoice::Auto } else { NodeChoice::Named(dto.node) };
            let target = LspTarget { choice, program: dto.program, args: dto.args, root: dto.root };
            match hub.services().map_err(io::Error::other).and_then(|s| s.lsp.connect(&target)) {
                Ok(lsp) => serve_lsp(stream, lsp),
                Err(e) => respond_err(&mut stream, &e.to_string()),
            }
        }
    }
}

fn serve_lsp(mut stream: TcpStream, lsp: LspStream) -> io::Result<()> {
    respond_ok(&mut stream, json!({ "node": lsp.node }))?;
    let LspStream { mut reader, mut writer, .. } = lsp;
    let mut to_client = stream.try_clone()?;
    let pump = std::thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if to_client.write_all(&buf[..n]).and_then(|()| to_client.flush()).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = to_client.shutdown(Shutdown::Both);
    });
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if writer.write_all(&buf[..n]).and_then(|()| writer.flush()).is_err() {
                    break;
                }
            }
        }
    }
    // Dropping the writer and the reader ends the server session on the node.
    drop(writer);
    let _ = stream.shutdown(Shutdown::Both);
    let _ = pump.join();
    Ok(())
}

fn serve_launch(mut stream: TcpStream, services: &Services, dto: LaunchDto) -> io::Result<()> {
    let handle = match services.tasks.launch(dto.into_spec()) {
        Ok(h) => h,
        Err(e) => return respond_err(&mut stream, &e.to_string()),
    };
    respond_ok(&mut stream, json!({}))?;
    let cancel = Arc::new(AtomicBool::new(false));
    let mut out = stream.try_clone()?;
    let pump = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            let mut cancelled = false;
            loop {
                if cancel.load(Ordering::SeqCst) && !cancelled {
                    cancelled = true;
                    handle.cancel();
                }
                match handle.events.recv_timeout(Duration::from_millis(100)) {
                    Ok(LaunchEvent::Placed { node, why_here }) => {
                        if write_json(&mut out, EVENT, &TaskEvent::Placed { node, why_here }).is_err() {
                            handle.cancel();
                            break;
                        }
                    }
                    Ok(LaunchEvent::Output(bytes)) => {
                        if write_frame(&mut out, BYTES, &bytes).is_err() {
                            handle.cancel();
                            break;
                        }
                    }
                    Ok(LaunchEvent::Done(r)) => {
                        let done = TaskEvent::Done {
                            exit_code: r.exit_code,
                            cancelled: r.cancelled,
                            elapsed_ms: r.elapsed_ms,
                            node: r.node,
                            why_here: r.why_here,
                            error: r.error,
                        };
                        let _ = write_json(&mut out, EVENT, &done);
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            let _ = out.shutdown(Shutdown::Both);
        })
    };
    // The client's side: a cancel, or the end of the connection, which cancels too.
    loop {
        match read_frame(&mut stream) {
            Ok((EVENT, payload)) => {
                if matches!(from_json::<ClientEvent>(&payload), Ok(ClientEvent::Cancel)) {
                    cancel.store(true, Ordering::SeqCst);
                }
            }
            Ok(_) => {}
            Err(_) => {
                cancel.store(true, Ordering::SeqCst);
                break;
            }
        }
    }
    let _ = pump.join();
    Ok(())
}

/// What the reading side of a shell connection tells the thread that owns the terminal.
enum ShellCommand {
    Write(Vec<u8>),
    Resize(u16, u16),
    Kill,
}

fn serve_shell(mut stream: TcpStream, term: Box<dyn RemoteTerminal>) -> io::Result<()> {
    respond_ok(&mut stream, json!({ "started": term.started() }))?;
    let mut out = stream.try_clone()?;
    let (commands, inbox) = mpsc::channel::<ShellCommand>();
    // One thread owns the terminal: it does what the editor asked and reads what the shell wrote, so
    // neither waits for a lock the other keeps.
    let owner = std::thread::spawn(move || {
        let mut term = term;
        'owner: loop {
            loop {
                match inbox.try_recv() {
                    Ok(ShellCommand::Write(bytes)) => {
                        let _ = term.write(&bytes);
                    }
                    Ok(ShellCommand::Resize(rows, cols)) => {
                        let _ = term.resize(rows, cols);
                    }
                    Ok(ShellCommand::Kill) => {
                        let _ = term.kill();
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        // The editor went away: the shell does not outlive the link.
                        let _ = term.kill();
                        break 'owner;
                    }
                }
            }
            match term.poll(Duration::from_millis(30)) {
                None => {}
                Some(TerminalEvent::Output(bytes)) => {
                    if write_frame(&mut out, BYTES, &bytes).is_err() {
                        let _ = term.kill();
                        break;
                    }
                }
                Some(TerminalEvent::Exit(code)) => {
                    let _ = write_json(&mut out, EVENT, &ShellEvent::Exit { code });
                    break;
                }
            }
        }
        let _ = out.shutdown(Shutdown::Both);
    });
    loop {
        let command = match read_frame(&mut stream) {
            Ok((BYTES, bytes)) => ShellCommand::Write(bytes),
            Ok((EVENT, payload)) => match from_json::<ClientEvent>(&payload) {
                Ok(ClientEvent::Resize { rows, cols }) => ShellCommand::Resize(rows, cols),
                Ok(ClientEvent::Kill) => ShellCommand::Kill,
                _ => continue,
            },
            Ok(_) => continue,
            Err(_) => break,
        };
        if commands.send(command).is_err() {
            break;
        }
    }
    drop(commands);
    let _ = owner.join();
    let _ = stream.shutdown(Shutdown::Both);
    Ok(())
}

// ---- the client ----

/// What the client does when the server is not there (the tray was closed): called before the
/// second and last attempt of a request. The editor starts the tray here; it may block for as long
/// as it waits for it.
pub type Revive = Arc<dyn Fn() + Send + Sync>;

/// A link to the server in the group directory of this device.
pub struct IpcClient {
    dir: PathBuf,
    revive: Revive,
    expected_protocol: u32,
    expected_version: String,
    /// Non-empty when the local node answers with an incompatible protocol or build version.
    mismatch: Mutex<Option<String>>,
    /// How often the link asks the node whether it is in a group; `None` for a client that does not.
    poll: Option<Duration>,
    /// The last answer to a ping, for the calls that cannot block (where tasks run): `None` before
    /// the first answer, then the name of the node, or `None` inside when the node is in no group.
    info: Mutex<Option<Option<String>>>,
    /// Where this editor says it is, for the node to follow (see [`crate::attention`]).
    report: Arc<Report>,
}

/// The foreground state an editor reports to the node of its device, and when it last did.
struct Report {
    state: Mutex<ReportState>,
    /// Wakes the thread of the link when the state changed, so that the node hears it at once.
    changed: Condvar,
}

struct ReportState {
    /// `None` for a client that is not an editor.
    foreground: Option<bool>,
    sent: Option<(bool, Instant)>,
    /// The state changed since the thread of the link looked at it.
    dirty: bool,
}

impl Report {
    fn new(foreground: Option<bool>) -> Arc<Report> {
        Arc::new(Report {
            state: Mutex::new(ReportState { foreground, sent: None, dirty: false }),
            changed: Condvar::new(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ReportState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl ReportState {
    /// The state to send now: it changed, or the last report is [`REPORT_EVERY`] old.
    fn due(&self) -> Option<bool> {
        let fg = self.foreground?;
        match self.sent {
            Some((sent, at)) if sent == fg && at.elapsed() < REPORT_EVERY => None,
            _ => Some(fg),
        }
    }
}

/// The connectors of an [`IpcClient`], in the shape `taco_app::Connectors` takes them.
pub struct LinkSet {
    pub lsp: Arc<dyn LspConnector>,
    pub agents: Arc<dyn AgentsConnector>,
    pub tasks: Arc<dyn TaskLauncher>,
    pub group: Arc<dyn GroupConnector>,
    pub shell: Arc<dyn ShellConnector>,
}

impl IpcClient {
    /// A client that asks the node every second whether it runs and is in a group, which is also how a
    /// tray that was closed is noticed and started again.
    pub fn new(dir: &Path, revive: Revive) -> Arc<IpcClient> {
        Self::with_version(dir, revive, IPC_PROTOCOL_VERSION, build_version().to_owned(), Some(Duration::from_secs(1)))
    }

    /// A client that asks only when it is used.
    pub fn quiet(dir: &Path, revive: Revive) -> Arc<IpcClient> {
        Self::with_version(dir, revive, IPC_PROTOCOL_VERSION, build_version().to_owned(), None)
    }

    /// Like [`IpcClient::new`] / [`IpcClient::quiet`] with an explicit expected version (for tests).
    pub fn with_version(
        dir: &Path,
        revive: Revive,
        expected_protocol: u32,
        expected_version: String,
        poll: Option<Duration>,
    ) -> Arc<IpcClient> {
        let foreground = poll.map(|_| true);
        Arc::new(IpcClient {
            dir: dir.to_owned(),
            revive,
            expected_protocol,
            expected_version,
            mismatch: Mutex::new(None),
            poll,
            info: Mutex::new(None),
            report: Report::new(foreground),
        })
    }

    /// The current local node version mismatch message, if one was observed.
    pub fn mismatch(&self) -> Option<String> {
        self.mismatch.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn connectors(self: &Arc<Self>) -> LinkSet {
        if let Some(every) = self.poll {
            // The first answer is there before the editor asks where a task runs.
            let _ = self.ping();
            let weak = Arc::downgrade(self);
            std::thread::spawn(move || {
                loop {
                    let Some(client) = weak.upgrade() else { return };
                    let _ = client.ping();
                    client.send_report();
                    let report = client.report.clone();
                    drop(client);
                    // Until the next look at the node, or until the editor says it came to the front or left.
                    let state = report.lock();
                    let _ = report.changed.wait_timeout_while(state, every, |s| !s.dirty);
                }
            });
        }
        LinkSet {
            lsp: Arc::new(IpcLsp(self.clone())),
            agents: Arc::new(IpcAgents(self.clone())),
            tasks: Arc::new(IpcTasks(self.clone())),
            group: Arc::new(IpcGroup::new(self.clone())),
            shell: Arc::new(IpcShell(self.clone())),
        }
    }

    fn connect_once(&self, op: &Op) -> io::Result<TcpStream> {
        let endpoint = Endpoint::read(&self.dir)?;
        let mut stream = TcpStream::connect_timeout(&endpoint.addr(), CONNECT_TIMEOUT)?;
        let _ = stream.set_nodelay(true);
        write_json(
            &mut stream,
            HELLO,
            &json!({
                "secret": endpoint.secret,
                "protocol": self.expected_protocol,
                "version": self.expected_version,
                "op": op,
            }),
        )?;
        Ok(stream)
    }

    /// Connects, sends the hello and, when `body` is given, the bytes the operation expects next.
    /// The response is not read yet.
    fn send(&self, op: &Op, body: Option<&[u8]>) -> io::Result<TcpStream> {
        let attempt = || -> io::Result<TcpStream> {
            let mut stream = self.connect_once(op)?;
            if let Some(body) = body {
                write_frame(&mut stream, BYTES, body)?;
            }
            Ok(stream)
        };
        match attempt() {
            Ok(s) => Ok(s),
            Err(_) => {
                (self.revive)();
                attempt()
            }
        }
    }

    /// Sends the request and reads its response; the stream is left for what follows.
    fn open(&self, op: &Op, body: Option<&[u8]>, timeout: Option<Duration>) -> io::Result<(TcpStream, Value)> {
        let mut stream = self.send(op, body)?;
        stream.set_read_timeout(Some(timeout.unwrap_or(Duration::from_secs(30))))?;
        let value = read_response(&mut stream)?;
        stream.set_read_timeout(None)?;
        Ok((stream, value))
    }

    /// This editor came to the front or left it. The link tells the node within a moment and again
    /// every [`REPORT_EVERY`]. A node of an earlier version does not know the operation; its error is ignored.
    pub fn set_foreground(&self, foreground: bool) {
        let mut state = self.report.lock();
        if state.foreground.is_some() {
            state.foreground = Some(foreground);
            state.dirty = true;
            self.report.changed.notify_all();
        }
    }

    fn send_report(&self) {
        let due = {
            let mut state = self.report.lock();
            state.dirty = false;
            state.due()
        };
        let Some(foreground) = due else { return };
        let op = Op::Foreground { foreground, editor: std::process::id() };
        // A node of an earlier version answers with an error or closes the connection: nothing to do
        // about that, and no reason to ask again every second. Only a node that cannot be reached is tried again.
        let unreachable = match self.open(&op, None, Some(POLL_TIMEOUT)) {
            Ok(_) => false,
            Err(e) => {
                matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut)
            }
        };
        if !unreachable {
            self.report.lock().sent = Some((foreground, Instant::now()));
        }
    }

    /// The name of the node behind the server, `None` when it is not running (and why, in the note).
    pub fn ping(&self) -> io::Result<(Option<String>, String)> {
        let (_, v) = self.open(&Op::Ping, None, Some(POLL_TIMEOUT))?;
        let node_protocol = v.get("protocol").and_then(Value::as_u64).map_or(1, |p| p as u32);
        let node_version = v.get("version").and_then(Value::as_str);
        if !versions_compatible(node_version, node_protocol, &self.expected_version, self.expected_protocol) {
            let msg =
                version_mismatch_message(node_version, node_protocol, &self.expected_version, self.expected_protocol);
            *self.mismatch.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
            return Err(io::Error::other(msg));
        }
        *self.mismatch.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let node = v.get("node").and_then(Value::as_str).map(str::to_owned);
        let reason = v.get("reason").and_then(Value::as_str).unwrap_or_default().to_owned();
        *self.info.lock().unwrap_or_else(|e| e.into_inner()) = Some(node.clone());
        Ok((node, reason))
    }

    fn check_mismatch(&self) -> Option<String> {
        if let Some(msg) = self.mismatch() {
            return Some(msg);
        }
        match probe_status_for(&self.dir, self.expected_protocol, &self.expected_version) {
            ProbeStatus::Mismatch { node_protocol, node_version, .. } => {
                let msg = version_mismatch_message(
                    node_version.as_deref(),
                    node_protocol,
                    &self.expected_version,
                    self.expected_protocol,
                );
                *self.mismatch.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
                Some(msg)
            }
            _ => None,
        }
    }

    /// What the last ping said: `None` when nothing is known, else the node (`None` inside: no group).
    fn last_node(&self) -> Option<Option<String>> {
        self.info.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn read_response(stream: &mut TcpStream) -> io::Result<Value> {
    let (tag, payload) = read_frame(stream)?;
    if tag != RESPONSE {
        return Err(bad("the server did not answer"));
    }
    let mut v: Value = from_json(&payload)?;
    if let Some(e) = v.get("err").and_then(Value::as_str) {
        return Err(io::Error::other(e.to_owned()));
    }
    Ok(v.get_mut("ok").map(Value::take).unwrap_or(Value::Null))
}

struct IpcLsp(Arc<IpcClient>);

impl LspConnector for IpcLsp {
    fn connect(&self, target: &LspTarget) -> io::Result<LspStream> {
        let node = match &target.choice {
            NodeChoice::Auto => "auto".to_owned(),
            NodeChoice::Named(n) => n.clone(),
        };
        let op = Op::LspConnect(LspDto {
            node,
            program: target.program.clone(),
            args: target.args.clone(),
            root: target.root.clone(),
        });
        let (stream, v) = self.0.open(&op, None, Some(Duration::from_secs(60)))?;
        let node = v.get("node").and_then(Value::as_str).unwrap_or_default().to_owned();
        Ok(LspStream { reader: Box::new(stream.try_clone()?), writer: Box::new(stream), node })
    }
}

struct IpcAgents(Arc<IpcClient>);

impl AgentsConnector for IpcAgents {
    fn nodes(&self) -> Vec<String> {
        if self.0.mismatch().is_some() {
            return vec!["this machine".into()];
        }
        match self.0.open(&Op::AgentsNodes, None, Some(POLL_TIMEOUT)) {
            Ok((_, v)) => serde_json::from_value(v).unwrap_or_default(),
            Err(_) if self.0.check_mismatch().is_some() => vec!["this machine".into()],
            Err(_) => Vec::new(),
        }
    }

    fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        if let Some(msg) = self.0.mismatch() {
            return Err(msg);
        }
        let timeout = match request {
            AgentRequest::Info
            | AgentRequest::List
            | AgentRequest::Approvals
            | AgentRequest::Activity { .. }
            | AgentRequest::ActivityLog { .. }
            | AgentRequest::PresentSync { .. } => POLL_TIMEOUT,
            _ => CALL_TIMEOUT,
        };
        let bytes = wire::encode_request(request).map_err(|e| e.to_string())?;
        let op = Op::AgentsCall { node: node.to_owned() };
        let (mut stream, _) = match self.0.open(&op, Some(&bytes), Some(timeout)) {
            Ok(s) => s,
            Err(e) => {
                let text = e.to_string();
                if wire::is_decode_error(&text)
                    && let Some(msg) = self.0.check_mismatch()
                {
                    return Err(msg);
                }
                return Err(text);
            }
        };
        stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        match read_frame(&mut stream) {
            Ok((BYTES, answer)) => match wire::decode_response(&answer) {
                Ok(AgentResponse::Error(msg)) if wire::is_decode_error(&msg) => {
                    if let Some(mismatch) = self.0.check_mismatch() {
                        Err(mismatch)
                    } else {
                        Ok(AgentResponse::Error(msg))
                    }
                }
                Ok(resp) => Ok(resp),
                Err(e) => {
                    if let Some(mismatch) = self.0.check_mismatch() {
                        Err(mismatch)
                    } else {
                        Err(e.to_string())
                    }
                }
            },
            Ok(_) => Err("the node link answered with something else than a response".into()),
            Err(e) => Err(format!("the link to the node was lost: {e}")),
        }
    }

    fn place(&self, repo: &str) -> Result<String, String> {
        if let Some(msg) = self.0.mismatch() {
            return Err(msg);
        }
        let (_, v) = self
            .0
            .open(&Op::AgentsPlace { repo: repo.to_owned() }, None, Some(CALL_TIMEOUT))
            .map_err(|e| e.to_string())?;
        v.as_str().map(str::to_owned).ok_or_else(|| "the node link gave no node".to_owned())
    }
}

struct IpcTasks(Arc<IpcClient>);

impl IpcTasks {
    /// A node that runs and is in no group has no one to bid with: a task runs on this device, as it
    /// does on a desktop that has no node at all.
    fn alone(&self) -> bool {
        matches!(self.0.last_node(), Some(None))
    }
}

impl TaskLauncher for IpcTasks {
    fn place(&self) -> String {
        match self.0.last_node() {
            Some(Some(node)) => format!("the group, through node {node}"),
            Some(None) => LocalLauncher::new("local").place(),
            None => "the group, through the node of this device".to_owned(),
        }
    }

    fn needs_snapshot(&self) -> bool {
        !self.alone()
    }

    fn max_parallel(&self) -> usize {
        if self.alone() { LocalLauncher::new("local").max_parallel() } else { 1 }
    }

    fn launch(&self, spec: LaunchSpec) -> io::Result<LaunchHandle> {
        if self.alone() {
            return LocalLauncher::new("local").launch(spec);
        }
        // The editor may call this on its UI thread, and starting the tray can take seconds: the
        // connection is made on a thread, and a failure arrives as the end of the task.
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let client = self.0.clone();
        let flag = cancel.clone();
        std::thread::spawn(move || run_task(&client, spec, &tx, &flag));
        Ok(LaunchHandle::new(rx, Arc::new(move || cancel.store(true, Ordering::SeqCst))))
    }
}

fn failed(error: String) -> LaunchEvent {
    LaunchEvent::Done(RunReport {
        exit_code: -1,
        cancelled: false,
        elapsed_ms: 0,
        node: None,
        why_here: String::new(),
        error: Some(error),
    })
}

fn run_task(client: &IpcClient, spec: LaunchSpec, tx: &Sender<LaunchEvent>, cancel: &Arc<AtomicBool>) {
    let (mut stream, _) = match client.open(&Op::Launch(LaunchDto::of(spec)), None, None) {
        Ok(s) => s,
        Err(e) => {
            let _ = tx.send(failed(e.to_string()));
            return;
        }
    };
    // A short read timeout lets the loop send a cancel that was asked for while no output came.
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let mut cancel_sent = false;
    let mut pending: Vec<u8> = Vec::new();
    loop {
        if cancel.load(Ordering::SeqCst) && !cancel_sent {
            cancel_sent = true;
            let _ = write_json(&mut stream, EVENT, &ClientEvent::Cancel);
        }
        match read_frame_partial(&mut stream, &mut pending) {
            Ok(Some((BYTES, bytes))) => {
                if tx.send(LaunchEvent::Output(bytes)).is_err() {
                    return;
                }
            }
            Ok(Some((EVENT, payload))) => match from_json::<TaskEvent>(&payload) {
                Ok(TaskEvent::Placed { node, why_here }) => {
                    let _ = tx.send(LaunchEvent::Placed { node, why_here });
                }
                Ok(TaskEvent::Done { exit_code, cancelled, elapsed_ms, node, why_here, error }) => {
                    let _ = tx.send(LaunchEvent::Done(RunReport {
                        exit_code,
                        cancelled,
                        elapsed_ms,
                        node,
                        why_here,
                        error,
                    }));
                    return;
                }
                Err(e) => {
                    let _ = tx.send(failed(e.to_string()));
                    return;
                }
            },
            Ok(Some(_)) => {}
            Ok(None) => {}
            Err(e) => {
                let _ = tx.send(failed(format!("the link to the node was lost: {e}")));
                return;
            }
        }
    }
}

/// Like [`read_frame`] on a stream with a short read timeout: bytes that arrived are kept in
/// `pending` until the frame is whole, and a timeout with no complete frame is `Ok(None)`.
fn read_frame_partial(stream: &mut TcpStream, pending: &mut Vec<u8>) -> io::Result<Option<(u8, Vec<u8>)>> {
    loop {
        if pending.len() >= 4 {
            let len = u32::from_be_bytes([pending[0], pending[1], pending[2], pending[3]]) as usize;
            if len == 0 || len > MAX_FRAME {
                return Err(bad("the frame has a wrong length"));
            }
            if pending.len() >= 4 + len {
                let tag = pending[4];
                let payload = pending[5..4 + len].to_vec();
                pending.drain(..4 + len);
                return Ok(Some((tag, payload)));
            }
        }
        let mut buf = [0u8; 8192];
        match stream.read(&mut buf) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the connection ended")),
            Ok(n) => pending.extend_from_slice(&buf[..n]),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Ok(None),
            Err(e) => return Err(e),
        }
    }
}

struct IpcShell(Arc<IpcClient>);

impl ShellConnector for IpcShell {
    fn open(&self, node: &str, project: &str, rows: u16, cols: u16) -> io::Result<Box<dyn RemoteTerminal>> {
        let op = Op::ShellOpen { node: node.to_owned(), project: project.to_owned(), rows, cols };
        let (stream, v) = self.0.open(&op, None, Some(Duration::from_secs(60)))?;
        let started = v.get("started").and_then(Value::as_str).unwrap_or_default().to_owned();
        let (tx, rx) = mpsc::channel();
        let mut reader = stream.try_clone()?;
        std::thread::spawn(move || {
            loop {
                match read_frame(&mut reader) {
                    Ok((BYTES, bytes)) => {
                        if tx.send(TerminalEvent::Output(bytes)).is_err() {
                            return;
                        }
                    }
                    Ok((EVENT, payload)) => {
                        if let Ok(ShellEvent::Exit { code }) = from_json(&payload) {
                            let _ = tx.send(TerminalEvent::Exit(code));
                            return;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => {
                        let _ = tx.send(TerminalEvent::Output(b"\r\n[the link to the node was lost]\r\n".to_vec()));
                        let _ = tx.send(TerminalEvent::Exit(-1));
                        return;
                    }
                }
            }
        });
        Ok(Box::new(IpcTerminal { stream, events: rx, started }))
    }
}

struct IpcTerminal {
    stream: TcpStream,
    events: Receiver<TerminalEvent>,
    started: String,
}

impl RemoteTerminal for IpcTerminal {
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        write_frame(&mut self.stream, BYTES, bytes)
    }

    fn resize(&mut self, rows: u16, cols: u16) -> io::Result<()> {
        write_json(&mut self.stream, EVENT, &ClientEvent::Resize { rows, cols })
    }

    fn poll(&mut self, timeout: Duration) -> Option<TerminalEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    fn kill(&mut self) -> io::Result<()> {
        write_json(&mut self.stream, EVENT, &ClientEvent::Kill)
    }

    fn started(&self) -> String {
        self.started.clone()
    }
}

impl Drop for IpcTerminal {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

/// The group view, read through the link at most once a second on a thread of its own, so that
/// `view()` never waits for the network of the link: the panel calls it on the UI thread.
struct IpcGroup {
    client: Arc<IpcClient>,
    cache: Arc<Mutex<GroupCache>>,
}

struct GroupCache {
    view: GroupView,
    at: Option<Instant>,
    reading: bool,
}

impl IpcGroup {
    fn new(client: Arc<IpcClient>) -> Self {
        let view =
            GroupView { notes: vec!["Connecting to the node of this device.".to_owned()], ..GroupView::default() };
        IpcGroup { client, cache: Arc::new(Mutex::new(GroupCache { view, at: None, reading: false })) }
    }
}

impl GroupConnector for IpcGroup {
    fn set_foreground(&self, foreground: bool) {
        self.client.set_foreground(foreground);
    }

    fn view(&self) -> GroupView {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let stale = cache.at.is_none_or(|t| t.elapsed() >= Duration::from_millis(900));
        if stale && !cache.reading {
            cache.reading = true;
            let (client, shared) = (self.client.clone(), self.cache.clone());
            std::thread::spawn(move || {
                let read = if let Some(mismatch) = client.mismatch() {
                    Ok(GroupView { notes: vec![mismatch], ..GroupView::default() })
                } else {
                    client
                        .open(&Op::GroupView, None, Some(POLL_TIMEOUT))
                        .and_then(|(_, v)| from_json_value::<GroupView>(v))
                };
                let mut cache = shared.lock().unwrap_or_else(|e| e.into_inner());
                cache.view = read.unwrap_or_else(|e| {
                    let note = if let Some(mismatch) = client.check_mismatch() {
                        mismatch
                    } else {
                        format!("The node of this device does not answer ({e}). The editor tries to start it again.")
                    };
                    GroupView { notes: vec![note], ..GroupView::default() }
                });
                cache.at = Some(Instant::now());
                cache.reading = false;
            });
        }
        cache.view.clone()
    }

    fn leave(&self) -> Result<(), String> {
        let result = self
            .client
            .open(&Op::Leave, None, Some(LEAVE_TIMEOUT + Duration::from_secs(5)))
            .map(|_| ())
            .map_err(|e| e.to_string());
        // The next look at the group must not show the old one.
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.at = None;
        result
    }

    fn rename(&self, name: &str) -> Result<(), String> {
        let result =
            self.client.open(&Op::Rename { name: name.to_owned() }, None, None).map(|_| ()).map_err(|e| e.to_string());
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).at = None;
        result
    }

    fn remove(&self, lists: &[u8]) -> Result<Vec<String>, String> {
        let lists = hex(lists);
        let result = self
            .client
            .open(&Op::Remove { lists }, None, None)
            .map(|(_, v)| {
                v.get("names")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                    .unwrap_or_default()
            })
            .map_err(|e| e.to_string());
        // The next look at the group must not show the removed devices.
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).at = None;
        result
    }
}

fn from_json_value<T: for<'a> Deserialize<'a>>(v: Value) -> io::Result<T> {
    serde_json::from_value(v).map_err(|e| bad(e.to_string()))
}

/// One of the connections counted against `MAX_CONNECTIONS`; leaves the count when dropped, also
/// when the thread could not be started.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Result of probing the local node's IPC endpoint for reachability and version compatibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeStatus {
    Unreachable,
    Compatible,
    Mismatch { pid: u32, node_protocol: u32, node_version: Option<String>, editor_owned: bool },
}

/// Checks whether a server answers in `dir` and whether its protocol and build version match this build.
pub fn probe_status(dir: &Path) -> ProbeStatus {
    probe_status_for(dir, IPC_PROTOCOL_VERSION, build_version())
}

/// Like [`probe_status`], comparing against an explicit expected protocol and build version.
pub fn probe_status_for(dir: &Path, expected_protocol: u32, expected_version: &str) -> ProbeStatus {
    let Ok(endpoint) = Endpoint::read(dir) else { return ProbeStatus::Unreachable };
    let client = IpcClient::with_version(dir, Arc::new(|| {}), expected_protocol, expected_version.to_owned(), None);
    let Ok(mut stream) = client.connect_once(&Op::Ping) else { return ProbeStatus::Unreachable };
    let _ = stream.set_read_timeout(Some(CONNECT_TIMEOUT));
    let Ok(v) = read_response(&mut stream) else { return ProbeStatus::Unreachable };
    let node_protocol = v.get("protocol").and_then(Value::as_u64).map_or(1, |p| p as u32);
    let node_version = v.get("version").and_then(Value::as_str).map(str::to_owned);
    let editor_owned = v.get("editor_owned").and_then(Value::as_bool).unwrap_or(endpoint.editor_owned)
        || crate::start::is_owned_pid(dir, endpoint.pid);
    if versions_compatible(node_version.as_deref(), node_protocol, expected_version, expected_protocol) {
        ProbeStatus::Compatible
    } else {
        ProbeStatus::Mismatch { pid: endpoint.pid, node_protocol, node_version, editor_owned }
    }
}

/// Sends a clean shutdown request to the local node over IPC. Returns `true` if acknowledged.
pub fn request_shutdown(dir: &Path) -> bool {
    let client = IpcClient::quiet(dir, Arc::new(|| {}));
    let Ok(mut stream) = client.connect_once(&Op::Shutdown) else { return false };
    let _ = stream.set_read_timeout(Some(CONNECT_TIMEOUT));
    read_response(&mut stream).is_ok()
}

/// Whether a compatible server answers in `dir`: the file is there, the port accepts, the secret is
/// right, and its version matches this build.
pub fn probe(dir: &Path) -> bool {
    matches!(probe_status(dir), ProbeStatus::Compatible)
}
