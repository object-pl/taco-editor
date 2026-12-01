//! Language servers on this node, for devices that cannot run one (service `taco/lsp/1`, see
//! `taco_net::lsp` for the protocol).
//!
//! A server is a child process in the project's warm worktree (the snapshot the client names,
//! or the worktree as it is). One server belongs to one device and one project and program, and
//! outlives its attachments: a client that reconnects (a new `Open` with the same names) finds
//! the server running, and gets the answer to `initialize` and the last diagnostics from the
//! node instead of a cold start. A server nobody has attached to for [`LspHostConfig::linger`] is
//! stopped. The node rewrites the paths of the client's workspace root into the worktree and
//! back in every message.
//!
//! Trust: the allowlist is closed. A client names a program, and the node runs it only if the
//! name is a bare name on the list ([`LspHostConfig::programs`], from `machine.toml` and
//! `--lsp-program`; `rust-analyzer` when nothing is configured), resolved on the node's own
//! `PATH`. Names with path separators and arguments from the client are refused.

use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use taco_exec::{Command as TaskCommand, Task, WorkKind};
use taco_identity::DeviceId;
use taco_net::lsp::{LspRequest, LspResponse, OpenSpec, decode_request, encode_response};
use taco_net::lsp_proxy::{FrameReader, PathMap, file_uri, frame};
use taco_net::{Handler, NetError};
use tokio::sync::Notify;

use crate::log::Logger;
use crate::worktree::WarmWorktrees;

#[derive(Clone)]
pub struct LspHostConfig {
    /// How long a server without a client stays alive.
    pub linger: Duration,
    /// The programs clients may start, besides nothing else: bare names resolved on the node's
    /// `PATH`. Empty means the default, [`DEFAULT_PROGRAM`] only.
    pub programs: BTreeSet<String>,
    /// The longest a `Poll` waits for output, whatever the client asks.
    pub max_wait: Duration,
}

impl Default for LspHostConfig {
    fn default() -> Self {
        Self { linger: Duration::from_secs(120), programs: BTreeSet::new(), max_wait: Duration::from_secs(5) }
    }
}

/// The only program a node runs for clients when its owner lists none.
pub const DEFAULT_PROGRAM: &str = "rust-analyzer";

/// Whether a client may have `program` with `args` started, given the owner's list.
pub fn check_program(allowed: &BTreeSet<String>, program: &str, args: &[String]) -> Result<(), String> {
    let list = || {
        if allowed.is_empty() {
            DEFAULT_PROGRAM.to_owned()
        } else {
            allowed.iter().cloned().collect::<Vec<_>>().join(", ")
        }
    };
    if program.is_empty() || program.contains(['/', '\\', ':']) || program.starts_with('-') {
        return Err(format!(
            "`{program}` is not a bare program name: a client may name only a program on the node's allowlist ({})",
            list()
        ));
    }
    if !args.is_empty() {
        return Err("a client may not give arguments to a language server on a node".to_owned());
    }
    let ok = if allowed.is_empty() { program == DEFAULT_PROGRAM } else { allowed.contains(program) };
    if ok { Ok(()) } else { Err(format!("this node does not run `{program}` for clients (allowed: {})", list())) }
}

/// What the tray shows about a language server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspSessionInfo {
    pub project: String,
    pub program: String,
    pub device: DeviceId,
    pub attached: bool,
    /// The process id of the server, to tell a reused one from a new one.
    pub pid: u32,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Key = (DeviceId, String, String);

/// The bytes the server wrote for the attached client, from `base` on.
#[derive(Default)]
struct Outbox {
    base: u64,
    bytes: Vec<u8>,
}

impl Outbox {
    fn end(&self) -> u64 {
        self.base + self.bytes.len() as u64
    }

    fn acknowledge(&mut self, upto: u64) {
        let cut = upto.saturating_sub(self.base).min(self.bytes.len() as u64) as usize;
        self.bytes.drain(..cut);
        self.base += cut as u64;
    }
}

/// One client's connection to a server.
struct Attachment {
    id: u64,
    map: PathMap,
    state: Mutex<AttachmentState>,
    wake: Notify,
}

#[derive(Default)]
struct AttachmentState {
    frames: FrameReader,
    received: u64,
    out: Outbox,
    /// The client's `initialize` was answered from the node's copy, so its `initialized` must
    /// not reach a server that has had one already.
    swallow_initialized: bool,
}

struct Server {
    pid: u32,
    project: String,
    program: String,
    device: DeviceId,
    child: Mutex<Child>,
    to_server: Sender<Vec<u8>>,
    attachment: Mutex<Option<Arc<Attachment>>>,
    /// The id of the client's `initialize` request while the answer is awaited.
    init_id: Mutex<Option<Value>>,
    /// The server's answer to `initialize` (the `result`, in the node's paths).
    init_result: Mutex<Option<Value>>,
    open_docs: Mutex<HashMap<String, i64>>,
    /// The last diagnostics per document, in the node's paths, replayed to a client that attaches.
    diagnostics: Mutex<HashMap<String, Value>>,
    ended: Mutex<Option<String>>,
    stderr_tail: Mutex<Vec<String>>,
    last_seen: Mutex<Instant>,
}

impl Server {
    fn attachment(&self) -> Option<Arc<Attachment>> {
        lock(&self.attachment).clone()
    }

    fn touch(&self) {
        *lock(&self.last_seen) = Instant::now();
    }

    fn is_alive(&self) -> bool {
        lock(&self.ended).is_none()
    }

    /// Sends a message to the server.
    fn send(&self, message: &Value) {
        if let Ok(body) = serde_json::to_vec(message) {
            let _ = self.to_server.send(frame(&body));
        }
    }

    /// Queues a message, already in the client's paths, for the attached client.
    fn deliver(attachment: &Attachment, message: &Value) {
        if let Ok(body) = serde_json::to_vec(message) {
            lock(&attachment.state).out.bytes.extend_from_slice(&frame(&body));
            attachment.wake.notify_one();
        }
    }

    /// What the server wrote: cached where the node needs it, rewritten for the client.
    fn on_server_message(&self, mut message: Value) {
        if message.get("method").is_none()
            && message.get("id").is_some()
            && message.get("result").is_some()
            && lock(&self.init_id).as_ref() == message.get("id")
        {
            *lock(&self.init_id) = None;
            *lock(&self.init_result) = Some(message["result"].clone());
        }
        if message["method"] == "textDocument/publishDiagnostics"
            && let Some(uri) = message["params"]["uri"].as_str()
        {
            lock(&self.diagnostics).insert(uri.to_owned(), message.clone());
        }
        let Some(attachment) = self.attachment() else { return };
        attachment.map.to_client(&mut message);
        Self::deliver(&attachment, &message);
    }

    /// What the client wrote, already in the node's paths. Returns what to send the server and
    /// what to answer the client directly.
    fn on_client_message(&self, attachment: &Attachment, mut message: Value) {
        let method = message["method"].as_str().map(str::to_owned);
        let id = message.get("id").cloned();
        match method.as_deref() {
            Some("initialize") => {
                if let Some(result) = lock(&self.init_result).clone() {
                    // The server has been through this; the client gets the same answer.
                    let mut reply = json!({ "jsonrpc": "2.0", "id": id, "result": result });
                    attachment.map.to_client(&mut reply);
                    lock(&attachment.state).swallow_initialized = true;
                    Self::deliver(attachment, &reply);
                    return;
                }
                // The client's process is not the server's to watch.
                message["params"]["processId"] = Value::Null;
                *lock(&self.init_id) = id;
            }
            Some("initialized") if std::mem::take(&mut lock(&attachment.state).swallow_initialized) => return,
            Some("shutdown") => {
                // The server is shared with the next attachment: only this client is done.
                Self::deliver(attachment, &json!({ "jsonrpc": "2.0", "id": id, "result": null }));
                return;
            }
            Some("exit") => return,
            Some("textDocument/didOpen") => {
                let doc = &message["params"]["textDocument"];
                let (uri, version) =
                    (doc["uri"].as_str().unwrap_or("").to_owned(), doc["version"].as_i64().unwrap_or(0));
                let reopened = lock(&self.open_docs).insert(uri.clone(), version).is_some();
                if reopened {
                    // Already open from an earlier attachment: bring the text up to date instead.
                    message = json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/didChange",
                        "params": {
                            "textDocument": { "uri": uri, "version": version },
                            "contentChanges": [{ "text": doc["text"] }],
                        }
                    });
                    // The editor of the new attachment has not seen this document's diagnostics.
                    if let Some(published) = lock(&self.diagnostics).get(&uri).cloned() {
                        let mut published = published;
                        attachment.map.to_client(&mut published);
                        Self::deliver(attachment, &published);
                    }
                }
            }
            Some("textDocument/didClose") => {
                if let Some(uri) = message["params"]["textDocument"]["uri"].as_str() {
                    lock(&self.open_docs).remove(uri);
                }
            }
            _ => {}
        }
        self.send(&message);
    }

    fn kill(&self, why: &str) {
        let mut child = lock(&self.child);
        let _ = child.kill();
        let _ = child.wait();
        lock(&self.ended).get_or_insert_with(|| why.to_owned());
        if let Some(a) = self.attachment() {
            a.wake.notify_one();
        }
    }
}

/// The service: sessions of language servers, keyed by device, project and program.
pub struct LspHost {
    worktrees: Arc<WarmWorktrees>,
    config: LspHostConfig,
    log: Logger,
    servers: Mutex<HashMap<Key, Arc<Server>>>,
    sessions: Mutex<HashMap<u64, Arc<Server>>>,
    next_session: Mutex<u64>,
}

impl LspHost {
    /// The host and its reaper, which stops servers that have lingered too long. Call from
    /// inside the runtime.
    pub fn new(worktrees: Arc<WarmWorktrees>, config: LspHostConfig, log: Logger) -> Arc<Self> {
        let host = Arc::new(Self {
            worktrees,
            config,
            log,
            servers: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            next_session: Mutex::new(1),
        });
        let weak: Weak<Self> = Arc::downgrade(&host);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                match weak.upgrade() {
                    Some(host) => host.reap(),
                    None => break,
                }
            }
        });
        host
    }

    /// The servers that are running, for the tray.
    pub fn sessions(&self) -> Vec<LspSessionInfo> {
        let mut out: Vec<LspSessionInfo> = lock(&self.servers)
            .values()
            .filter(|s| s.is_alive())
            .map(|s| LspSessionInfo {
                project: s.project.clone(),
                program: s.program.clone(),
                device: s.device,
                attached: s.attachment().is_some(),
                pid: s.pid,
            })
            .collect();
        out.sort_by(|a, b| (&a.project, &a.program).cmp(&(&b.project, &b.program)));
        out
    }

    /// Stops every server. Called when the node ends.
    pub fn stop_all(&self) {
        let servers: Vec<Arc<Server>> = lock(&self.servers).drain().map(|(_, s)| s).collect();
        lock(&self.sessions).clear();
        for s in servers {
            s.kill("the node stopped");
        }
    }

    fn reap(&self) {
        let mut gone = Vec::new();
        {
            let mut servers = lock(&self.servers);
            servers.retain(|key, s| {
                let idle = lock(&s.last_seen).elapsed();
                let dead = !s.is_alive();
                let lingered = idle > self.config.linger;
                if dead || lingered {
                    gone.push((key.clone(), s.clone(), dead));
                }
                !(dead || lingered)
            });
        }
        for (key, server, dead) in gone {
            lock(&self.sessions).retain(|_, s| !Arc::ptr_eq(s, &server));
            if !dead {
                self.log.say(format!("lsp: stopping {} for {} (no client for {:?})", key.2, key.1, self.config.linger));
            }
            server.kill("no client for a while");
        }
    }

    fn open(&self, from: DeviceId, spec: OpenSpec) -> Result<LspResponse, String> {
        check_program(&self.config.programs, &spec.program, &spec.args)?;
        let key: Key = (from, spec.project.clone(), spec.program.clone());
        let worktree = self.worktree_for(&spec)?;
        let root = canonical(&worktree);
        let map = PathMap::new(&spec.client_uri, &spec.client_path, &file_uri(&root), &root.to_string_lossy());
        let node_root = map.node_uri().to_owned();

        let mut servers = lock(&self.servers);
        if let Some(existing) = servers.get(&key)
            && !existing.is_alive()
        {
            servers.remove(&key);
        }
        let (server, resumed) = match servers.get(&key) {
            Some(s) => (s.clone(), true),
            None => {
                let started = start_server(&spec, &root, from)?;
                self.log.say(format!(
                    "lsp: started {} for {} in {} (pid {})",
                    spec.program,
                    spec.project,
                    root.display(),
                    started.pid
                ));
                servers.insert(key, started.clone());
                (started, false)
            }
        };
        drop(servers);
        let session = {
            let mut next = lock(&self.next_session);
            *next += 1;
            *next - 1
        };
        let attachment = Arc::new(Attachment { id: session, map, state: Mutex::default(), wake: Notify::new() });
        if let Some(old) = lock(&server.attachment).replace(attachment) {
            lock(&self.sessions).remove(&old.id);
            old.wake.notify_one();
        }
        lock(&self.sessions).insert(session, server.clone());
        server.touch();
        if resumed {
            self.log.say(format!("lsp: a client attached to the running {} for {}", server.program, server.project));
        }
        Ok(LspResponse::Opened { session, resumed, node_root })
    }

    /// The directory the server runs in: the snapshot's worktree, or the worktree as it is.
    fn worktree_for(&self, spec: &OpenSpec) -> Result<PathBuf, String> {
        match &spec.snapshot {
            Some(snapshot) => {
                let mut task =
                    Task::new(0, &spec.project, snapshot, WorkKind::Lsp, TaskCommand::new(&spec.program, &[]));
                if let Some(source) = &spec.source {
                    task = task.with_source(source.clone());
                }
                // The lock on the worktree is released at once: a server is not a task, and a build
                // of the same project must not wait for it.
                self.worktrees.prepare(&task).map(|p| p.path)
            }
            None => {
                let path = self.worktrees.path_of(&spec.project);
                if path.is_dir() {
                    Ok(path)
                } else {
                    Err(format!("this node has no worktree of `{}` and the client named no snapshot", spec.project))
                }
            }
        }
    }

    fn server_of(&self, session: u64) -> Result<(Arc<Server>, Arc<Attachment>), String> {
        let server = lock(&self.sessions)
            .get(&session)
            .cloned()
            .ok_or_else(|| "no such language server session (it ended or was taken over)".to_owned())?;
        let attachment = server
            .attachment()
            .filter(|a| a.id == session)
            .ok_or_else(|| "this session was taken over by another client".to_owned())?;
        server.touch();
        Ok((server, attachment))
    }

    fn send(&self, session: u64, offset: u64, bytes: Vec<u8>) -> Result<LspResponse, String> {
        let (server, attachment) = self.server_of(session)?;
        let mut messages = Vec::new();
        let received = {
            let mut st = lock(&attachment.state);
            if offset > st.received {
                return Err(format!("bytes are missing: the node has {} and the call starts at {offset}", st.received));
            }
            // A repeated call (its answer was lost) starts before what the node already has.
            let skip = (st.received - offset) as usize;
            if skip < bytes.len() {
                st.received += (bytes.len() - skip) as u64;
                st.frames.push(&bytes[skip..]);
            }
            loop {
                match st.frames.next_frame() {
                    Ok(Some(body)) => messages.push(body),
                    Ok(None) => break,
                    Err(e) => return Err(format!("the client's stream is not the protocol: {e}")),
                }
            }
            st.received
        };
        for body in messages {
            match serde_json::from_slice::<Value>(&body) {
                Ok(mut message) => {
                    attachment.map.to_node(&mut message);
                    server.on_client_message(&attachment, message);
                }
                Err(e) => self.log.say(format!("lsp: a message from the client is not JSON: {e}")),
            }
        }
        Ok(LspResponse::Received(received))
    }

    async fn poll(&self, session: u64, acked: u64, wait: Duration) -> Result<LspResponse, String> {
        let (server, attachment) = self.server_of(session)?;
        let deadline = tokio::time::Instant::now() + wait.min(self.config.max_wait);
        loop {
            {
                let mut st = lock(&attachment.state);
                st.out.acknowledge(acked);
                let ended = lock(&server.ended).clone().map(|why| {
                    let tail = lock(&server.stderr_tail).join(" | ");
                    if tail.is_empty() { why } else { format!("{why}: {tail}") }
                });
                if !st.out.bytes.is_empty() || ended.is_some() {
                    return Ok(LspResponse::Data { offset: st.out.base, bytes: st.out.bytes.clone(), ended });
                }
            }
            if tokio::time::timeout_at(deadline, attachment.wake.notified()).await.is_err() {
                let st = lock(&attachment.state);
                return Ok(LspResponse::Data { offset: st.out.end(), bytes: Vec::new(), ended: None });
            }
            server.touch();
        }
    }

    fn close(&self, session: u64) {
        let Some(server) = lock(&self.sessions).remove(&session) else { return };
        let mut slot = lock(&server.attachment);
        if slot.as_ref().is_some_and(|a| a.id == session) {
            *slot = None;
        }
        server.touch();
    }
}

impl Handler for LspHost {
    async fn handle(&self, from: DeviceId, request: Vec<u8>) -> taco_net::error::Result<Vec<u8>> {
        let request = decode_request(&request)?;
        let answer = match request {
            LspRequest::Open(spec) => {
                // Git and the process start block.
                let host: &LspHost = self;
                tokio::task::block_in_place(|| host.open(from, spec))
            }
            LspRequest::Send { session, offset, bytes } => self.send(session, offset, bytes),
            LspRequest::Poll { session, acked, wait_ms } => {
                self.poll(session, acked, Duration::from_millis(u64::from(wait_ms))).await
            }
            LspRequest::Close { session } => {
                self.close(session);
                Ok(LspResponse::Closed)
            }
        };
        match answer {
            Ok(response) => encode_response(&response),
            Err(message) => {
                self.log.say(format!("lsp: {message}"));
                Err(NetError::Remote(message))
            }
        }
    }
}

/// The path with symlinks resolved (a server reports the real paths of the files it reads),
/// without the `\\?\` prefix Windows adds.
fn canonical(path: &Path) -> PathBuf {
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let text = real.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => real,
    }
}

fn start_server(spec: &OpenSpec, root: &Path, device: DeviceId) -> Result<Arc<Server>, String> {
    let mut command = Command::new(&spec.program);
    command.args(&spec.args).current_dir(root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // No console window for a server started by the tray process.
    taco_exec::quiet(&mut command);
    let mut child = command.spawn().map_err(|e| format!("cannot start `{}`: {e}", spec.program))?;
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (Some(mut stdin), Some(mut stdout), Some(stderr)) = (stdin, stdout, stderr) else {
        let _ = child.kill();
        return Err("the server has no standard streams".into());
    };
    let (to_server, from_clients) = mpsc::channel::<Vec<u8>>();
    let server = Arc::new(Server {
        pid: child.id(),
        project: spec.project.clone(),
        program: spec.program.clone(),
        device,
        child: Mutex::new(child),
        to_server,
        attachment: Mutex::new(None),
        init_id: Mutex::new(None),
        init_result: Mutex::new(None),
        open_docs: Mutex::new(HashMap::new()),
        diagnostics: Mutex::new(HashMap::new()),
        ended: Mutex::new(None),
        stderr_tail: Mutex::new(Vec::new()),
        last_seen: Mutex::new(Instant::now()),
    });
    std::thread::Builder::new()
        .name("taco-lsp-in".into())
        .spawn(move || {
            while let Ok(bytes) = from_clients.recv() {
                if stdin.write_all(&bytes).and_then(|()| stdin.flush()).is_err() {
                    break;
                }
            }
        })
        .map_err(|e| e.to_string())?;
    let reader = Arc::downgrade(&server);
    std::thread::Builder::new()
        .name("taco-lsp-out".into())
        .spawn(move || {
            let mut frames = FrameReader::default();
            let mut buf = [0u8; 16 * 1024];
            loop {
                let n = match stdout.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                let Some(server) = reader.upgrade() else { return };
                frames.push(&buf[..n]);
                while let Ok(Some(body)) = frames.next_frame() {
                    if let Ok(message) = serde_json::from_slice::<Value>(&body) {
                        server.on_server_message(message);
                    }
                }
            }
            if let Some(server) = reader.upgrade() {
                let status = lock(&server.child).wait().map(|s| s.to_string()).unwrap_or_else(|e| e.to_string());
                *lock(&server.ended) = Some(format!("the server exited ({status})"));
                if let Some(a) = server.attachment() {
                    a.wake.notify_one();
                }
            }
        })
        .map_err(|e| e.to_string())?;
    let errors = Arc::downgrade(&server);
    std::thread::Builder::new()
        .name("taco-lsp-err".into())
        .spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
                let Some(server) = errors.upgrade() else { return };
                let mut tail = lock(&server.stderr_tail);
                tail.push(line);
                if tail.len() > 5 {
                    tail.remove(0);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(server)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn with_nothing_configured_only_rust_analyzer_is_allowed() {
        let none = BTreeSet::new();
        assert_eq!(check_program(&none, "rust-analyzer", &[]), Ok(()));
        let refused = check_program(&none, "taplo", &[]).unwrap_err();
        assert!(refused.contains("allowed: rust-analyzer"), "{refused}");
    }

    #[test]
    fn a_configured_list_replaces_the_default() {
        let set = list(&["taplo", "marksman"]);
        assert_eq!(check_program(&set, "taplo", &[]), Ok(()));
        assert!(check_program(&set, "rust-analyzer", &[]).is_err());
    }

    #[test]
    fn path_like_names_and_client_arguments_are_refused_even_when_listed() {
        let set = list(&["rust-analyzer", "/bin/sh", "..\\evil"]);
        for name in ["/bin/sh", "./rust-analyzer", "..\\evil", "C:evil", "bin/rust-analyzer", "-x", ""] {
            let e = check_program(&set, name, &[]).unwrap_err();
            assert!(e.contains("bare program name"), "{name}: {e}");
        }
        let e = check_program(&set, "rust-analyzer", &["--help".into()]).unwrap_err();
        assert!(e.contains("arguments"), "{e}");
    }

    #[test]
    fn the_outbox_forgets_what_is_acknowledged_and_keeps_offsets() {
        let mut out = Outbox { base: 0, bytes: b"abcdef".to_vec() };
        out.acknowledge(2);
        assert_eq!((out.base, out.bytes.as_slice(), out.end()), (2, b"cdef".as_slice(), 6));
        out.acknowledge(1);
        assert_eq!(out.base, 2, "an older acknowledgement changes nothing");
        out.acknowledge(100);
        assert_eq!((out.base, out.bytes.len()), (6, 0));
    }
}
