//! The language server of a node, for the page (spec 7.3: in the browser the server always runs on
//! a node).
//!
//! The editor's own client (`rustaco_lsp::LspClient`) reads the server on a thread, and a page has
//! no threads. This is the same protocol without them: `rustaco_lsp::Session` builds and decodes
//! the messages, [`run_pump`] carries the bytes to the node's `taco/lsp/1` service (`Send` and
//! `Poll`, the same exchange the desktop client uses), and [`WebLsp::poll`] runs once per frame
//! next to the editor: it answers the handshake, opens and syncs the buffers, and turns published
//! diagnostics into the problems list. Hover, completion and definitions are not wired yet; the
//! `Session` has them already.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use rustaco_lsp::{Document, Session};
use serde_json::{Value, json};
use taco_app::{App, BufferKind, Problem};
use taco_net::lsp::{LspRequest, LspResponse, OpenSpec, decode_response, encode_request};
use taco_net::lsp_proxy::{FrameReader, frame};
use taco_net::{PeerAddr, Transport};
use taco_ui::Cx;

/// The workspace root the page tells the server about. The node rewrites it into its own
/// directory in every message, so nothing here is a real path.
pub const ROOT_URI: &str = "file:///workspace";

/// The server the page asks for.
pub const PROGRAM: &str = "rust-analyzer";

const POLL_WAIT_MS: u32 = 1500;
const SEND_EVERY: Duration = Duration::from_millis(30);
const SEND_CHUNK: usize = 256 * 1024;
/// The page gives up on the node after this many failed calls in a row.
const GIVE_UP_AFTER: u32 = 60;

/// What the pump and [`WebLsp`] share. Single-threaded, so plain cells.
#[derive(Default)]
pub struct Shared {
    inbox: RefCell<VecDeque<Value>>,
    outbox: RefCell<Vec<u8>>,
    status: RefCell<String>,
    failed: RefCell<Option<String>>,
    session: Cell<Option<u64>>,
    stop: Cell<bool>,
}

impl Shared {
    pub fn new() -> Rc<Shared> {
        Rc::new(Shared::default())
    }

    fn fail(&self, why: impl Into<String>) {
        *self.failed.borrow_mut() = Some(why.into());
    }

    /// Ends the pump after its current call.
    pub fn stop(&self) {
        self.stop.set(true);
    }
}

fn call_error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

async fn call<T: Transport>(
    wire: &T,
    peer: &PeerAddr,
    request: &LspRequest,
) -> Result<LspResponse, taco_net::NetError> {
    let bytes = encode_request(request)?;
    decode_response(&wire.call(peer, bytes).await?)
}

/// Opens the server on the node and then carries bytes both ways until `shared.stop()` or the
/// node is lost. `wake` is called when something arrived for the next frame to pick up.
pub async fn run_pump<T: Transport>(
    wire: Rc<T>,
    peer: PeerAddr,
    project: String,
    shared: Rc<Shared>,
    wake: impl Fn() + 'static,
) {
    let spec = OpenSpec {
        project,
        program: PROGRAM.to_owned(),
        args: Vec::new(),
        client_uri: ROOT_URI.to_owned(),
        client_path: "/workspace".to_owned(),
        snapshot: None,
        source: None,
    };
    let mut failures = 0;
    let session = loop {
        match call(&*wire, &peer, &LspRequest::Open(spec.clone())).await {
            Ok(LspResponse::Opened { session, resumed, node_root }) => {
                *shared.status.borrow_mut() = if resumed {
                    format!("attached to the running server in {node_root}")
                } else {
                    format!("started in {node_root}")
                };
                break session;
            }
            Ok(_) => return shared.fail("the node answered Open with something else"),
            Err(e) if e.is_retryable() && failures < 5 => {
                failures += 1;
                n0_future::time::sleep(Duration::from_millis(500)).await;
            }
            Err(e) => return shared.fail(call_error(e)),
        }
    };
    shared.session.set(Some(session));
    wake();
    n0_future::future::zip(
        send_loop(&*wire, &peer, session, &shared),
        poll_loop(&*wire, &peer, session, &shared, &wake),
    )
    .await;
    let _ = call(&*wire, &peer, &LspRequest::Close { session }).await;
}

async fn send_loop<T: Transport>(wire: &T, peer: &PeerAddr, session: u64, shared: &Shared) {
    let mut sent = 0u64;
    let mut failures = 0;
    while !shared.stop.get() && shared.failed.borrow().is_none() {
        n0_future::time::sleep(SEND_EVERY).await;
        let chunk: Vec<u8> = {
            let out = shared.outbox.borrow();
            let n = out.len().min(SEND_CHUNK);
            out[..n].to_vec()
        };
        if chunk.is_empty() {
            continue;
        }
        match call(wire, peer, &LspRequest::Send { session, offset: sent, bytes: chunk.clone() }).await {
            Ok(LspResponse::Received(upto)) => {
                failures = 0;
                log::debug!("lsp: sent {} bytes at {sent}, the node has {upto}", chunk.len());
                // The node has the bytes up to `upto`; what was added meanwhile stays queued.
                let taken = (upto.saturating_sub(sent) as usize).min(chunk.len());
                shared.outbox.borrow_mut().drain(..taken);
                sent += taken as u64;
            }
            Ok(_) => return shared.fail("the node answered Send with something else"),
            Err(e) if e.is_retryable() && failures < GIVE_UP_AFTER => {
                failures += 1;
                n0_future::time::sleep(Duration::from_millis(500)).await;
            }
            Err(e) => return shared.fail(call_error(e)),
        }
    }
}

async fn poll_loop<T: Transport>(wire: &T, peer: &PeerAddr, session: u64, shared: &Shared, wake: &impl Fn()) {
    let mut acked = 0u64;
    let mut reader = FrameReader::default();
    let mut failures = 0;
    while !shared.stop.get() && shared.failed.borrow().is_none() {
        match call(wire, peer, &LspRequest::Poll { session, acked, wait_ms: POLL_WAIT_MS }).await {
            Ok(LspResponse::Data { offset, bytes, ended }) => {
                failures = 0;
                if !bytes.is_empty() || ended.is_some() {
                    log::debug!("lsp: {} bytes from the server at {offset}, ended {ended:?}", bytes.len());
                }
                // A repeated answer starts before what was already taken in.
                let skip = (acked.saturating_sub(offset) as usize).min(bytes.len());
                reader.push(&bytes[skip..]);
                acked = acked.max(offset + bytes.len() as u64);
                loop {
                    match reader.next_frame() {
                        Ok(Some(body)) => {
                            if let Ok(message) = serde_json::from_slice::<Value>(&body) {
                                shared.inbox.borrow_mut().push_back(message);
                            }
                        }
                        Ok(None) => break,
                        Err(e) => return shared.fail(format!("the server's output is not LSP: {e}")),
                    }
                }
                wake();
                if let Some(why) = ended {
                    return shared.fail(format!("the language server ended: {why}"));
                }
            }
            Ok(_) => return shared.fail("the node answered Poll with something else"),
            Err(e) if e.is_retryable() && failures < GIVE_UP_AFTER => {
                failures += 1;
                n0_future::time::sleep(Duration::from_millis(500)).await;
            }
            Err(e) => return shared.fail(call_error(e)),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The editor side

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Waiting for the node to start the server and answer `initialize`.
    Starting,
    Ready,
    Failed(String),
}

/// The document protocol for the buffers of the editor, driven once per frame.
pub struct WebLsp {
    shared: Rc<Shared>,
    session: Session,
    docs: HashMap<String, Document>,
    phase: Phase,
    init_id: i64,
    /// Diagnostics per path as the server last published them.
    diagnostics: BTreeMap<String, Vec<Problem>>,
    /// What was last put into the problems list, to touch the UI only when it changes.
    published: Vec<Problem>,
}

/// `file:///workspace/src/a.rs` for the path of a buffer.
fn uri_of(path: &str) -> String {
    let mut out = String::from(ROOT_URI);
    out.push('/');
    for c in path.chars() {
        match c {
            ' ' => out.push_str("%20"),
            '#' => out.push_str("%23"),
            '%' => out.push_str("%25"),
            c => out.push(c),
        }
    }
    out
}

fn path_of(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix(ROOT_URI)?.strip_prefix('/')?;
    Some(rest.replace("%20", " ").replace("%23", "#").replace("%25", "%"))
}

fn is_rust(path: &str) -> bool {
    path.ends_with(".rs")
}

fn problems_of(path: &str, params: &Value) -> Vec<Problem> {
    params["diagnostics"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|d| Problem {
                    path: path.to_owned(),
                    line: d["range"]["start"]["line"].as_u64().unwrap_or(0) as usize,
                    column: d["range"]["start"]["character"].as_u64().unwrap_or(0) as usize,
                    error: d["severity"].as_u64().is_none_or(|s| s == 1),
                    message: d["message"].as_str().unwrap_or("").lines().next().unwrap_or("").to_owned(),
                })
                .collect()
        })
        .unwrap_or_default()
}

impl WebLsp {
    /// Queues `initialize`; the pump sends it as soon as the server is open.
    pub fn new(shared: Rc<Shared>) -> WebLsp {
        let lsp = WebLsp {
            shared,
            session: Session::new(),
            docs: HashMap::new(),
            phase: Phase::Starting,
            init_id: 1,
            diagnostics: BTreeMap::new(),
            published: Vec::new(),
        };
        lsp.send(&json!({
            "jsonrpc": "2.0",
            "id": lsp.init_id,
            "method": "initialize",
            "params": Session::initialize_params(Some(ROOT_URI), None),
        }));
        lsp
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// What the node said when it opened the server, for the status line.
    pub fn status(&self) -> String {
        self.shared.status.borrow().clone()
    }

    fn send(&self, message: &Value) {
        self.shared.outbox.borrow_mut().extend(frame(message.to_string().as_bytes()));
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// Takes in what the server sent, syncs the open buffers and publishes the diagnostics. Call
    /// it every frame; it touches `cx` only when something changed.
    pub fn poll(&mut self, app: &mut App, cx: &mut Cx) {
        if let Some(why) = self.shared.failed.borrow().clone()
            && !matches!(self.phase, Phase::Failed(_))
        {
            self.phase = Phase::Failed(why);
        }
        let mut changed = false;
        let messages: Vec<Value> = self.shared.inbox.borrow_mut().drain(..).collect();
        for message in messages {
            changed |= self.take(message);
        }
        if self.phase == Phase::Ready {
            self.sync(app, cx);
        }
        if changed {
            self.publish(app, cx);
        }
    }

    fn take(&mut self, message: Value) -> bool {
        let method = message.get("method").and_then(Value::as_str).map(str::to_owned);
        let id = message.get("id").cloned();
        log::debug!("lsp: message {} id {:?}", method.as_deref().unwrap_or("(response)"), id);
        match (method, id) {
            (None, Some(id)) if id.as_i64() == Some(self.init_id) && self.phase == Phase::Starting => {
                match message.get("error") {
                    Some(e) => {
                        self.phase = Phase::Failed(e["message"].as_str().unwrap_or("initialize failed").to_owned())
                    }
                    None => {
                        self.session.initialized(&message["result"]);
                        log::info!("lsp: initialized");
                        self.notify("initialized", json!({}));
                        self.phase = Phase::Ready;
                    }
                }
                false
            }
            (Some(method), None) if method == "textDocument/publishDiagnostics" => {
                let params = &message["params"];
                match params["uri"].as_str().and_then(path_of) {
                    Some(path) => {
                        let problems = problems_of(&path, params);
                        log::info!("lsp: {} diagnostics for {path}", problems.len());
                        self.diagnostics.insert(path, problems);
                        true
                    }
                    None => false,
                }
            }
            // Requests of the server (configuration, progress) get an empty answer.
            (Some(_), Some(id)) => {
                self.send(&json!({ "jsonrpc": "2.0", "id": id, "result": Value::Null }));
                false
            }
            _ => false,
        }
    }

    /// Opens, changes and closes documents to match the editor's buffers.
    fn sync(&mut self, app: &mut App, cx: &mut Cx) {
        let Some(live) = app.slots.get(app.active).and_then(|s| s.live.as_ref()) else { return };
        let mut open = Vec::new();
        for b in &live.buffers {
            if !matches!(b.kind, BufferKind::File) || !is_rust(&b.id) {
                continue;
            }
            open.push(b.id.clone());
            match self.docs.get_mut(&b.id) {
                Some(doc) => {
                    let session = &self.session;
                    let update = cx.read(&b.editor, |e| session.change(doc, e.doc.model()));
                    if let Some(params) = update {
                        self.notify("textDocument/didChange", params);
                    }
                }
                None => {
                    let uri = uri_of(&b.id);
                    let session = &self.session;
                    let (doc, params) = cx.read(&b.editor, |e| session.open(&uri, "rust", e.doc.model()));
                    self.docs.insert(b.id.clone(), doc);
                    log::info!("lsp: opened {}", b.id);
                    self.notify("textDocument/didOpen", params);
                }
            }
        }
        let closed: Vec<String> = self.docs.keys().filter(|p| !open.contains(p)).cloned().collect();
        for path in closed {
            if let Some(doc) = self.docs.remove(&path) {
                self.notify("textDocument/didClose", Session::close_params(&doc));
            }
        }
    }

    fn publish(&mut self, app: &mut App, cx: &mut Cx) {
        let mut all: Vec<Problem> = self.diagnostics.values().flatten().cloned().collect();
        all.sort_by(|a, b| (&a.path, a.line, a.column).cmp(&(&b.path, b.line, b.column)));
        if all == self.published {
            return;
        }
        log::info!("lsp: {} problems published", all.len());
        let Some(live) = app.slots.get_mut(app.active).and_then(|s| s.live.as_mut()) else { return };
        live.problems = all.clone();
        self.published = all;
        cx.notify();
    }

    /// The number of problems the server published, for the status the page shows.
    pub fn problem_count(&self) -> usize {
        self.published.len()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use taco_identity::{DeviceId, DeviceKey};
    use taco_net::Handler;

    use super::*;

    #[test]
    fn uris_round_trip_with_awkward_names() {
        for path in ["src/main.rs", "a b/c#d.rs", "100%/x.rs"] {
            assert_eq!(path_of(&uri_of(path)).as_deref(), Some(path));
        }
        assert_eq!(path_of("file:///elsewhere/x.rs"), None);
        assert_eq!(uri_of("src/a.rs"), "file:///workspace/src/a.rs");
    }

    #[test]
    fn diagnostics_become_problems_with_the_first_line_of_the_message() {
        let params = json!({"uri": "file:///workspace/src/a.rs", "diagnostics": [
            {"range": {"start": {"line": 3, "character": 8}}, "severity": 1, "message": "mismatched types\nexpected `u32`"},
            {"range": {"start": {"line": 0, "character": 0}}, "severity": 2, "message": "unused import"},
        ]});
        let problems = problems_of("src/a.rs", &params);
        assert_eq!(problems.len(), 2);
        assert_eq!((problems[0].line, problems[0].column, problems[0].error), (3, 8, true));
        assert_eq!(problems[0].message, "mismatched types");
        assert!(!problems[1].error);
    }

    #[test]
    fn the_handshake_is_answered_and_a_server_request_gets_an_empty_answer() {
        let shared = Shared::new();
        let mut lsp = WebLsp::new(shared.clone());
        assert_eq!(*lsp.phase(), Phase::Starting);
        assert!(String::from_utf8_lossy(&shared.outbox.borrow()).contains("\"method\":\"initialize\""));
        shared.outbox.borrow_mut().clear();
        lsp.take(json!({"jsonrpc": "2.0", "id": 1, "result": {"capabilities": {}}}));
        assert_eq!(*lsp.phase(), Phase::Ready);
        assert!(String::from_utf8_lossy(&shared.outbox.borrow()).contains("\"method\":\"initialized\""));
        shared.outbox.borrow_mut().clear();
        lsp.take(json!({"jsonrpc": "2.0", "id": 7, "method": "workspace/configuration", "params": {}}));
        let sent = String::from_utf8_lossy(&shared.outbox.borrow()).into_owned();
        assert!(sent.contains("\"id\":7") && sent.contains("\"result\":null"), "{sent}");
    }

    #[test]
    fn published_diagnostics_are_kept_per_file_and_counted() {
        let mut lsp = WebLsp::new(Shared::new());
        let changed = lsp.take(json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {
            "uri": "file:///workspace/src/a.rs",
            "diagnostics": [{"range": {"start": {"line": 1, "character": 0}}, "severity": 1, "message": "boom"}]}}));
        assert!(changed);
        assert_eq!(lsp.diagnostics["src/a.rs"].len(), 1);
        // A file outside the workspace is none of the editor's business.
        assert!(!lsp.take(json!({"method": "textDocument/publishDiagnostics", "params": {"uri": "file:///other/x.rs", "diagnostics": []}})));
    }

    /// A node that opens a session, takes bytes, and answers `initialize` on the first poll.
    struct FakeNode {
        received: Mutex<Vec<u8>>,
        answered: Mutex<bool>,
    }

    impl Handler for FakeNode {
        async fn handle(&self, _from: DeviceId, request: Vec<u8>) -> taco_net::error::Result<Vec<u8>> {
            let response = match taco_net::lsp::decode_request(&request)? {
                LspRequest::Open(spec) => {
                    assert_eq!(spec.program, PROGRAM);
                    assert_eq!(spec.client_uri, ROOT_URI);
                    LspResponse::Opened { session: 5, resumed: false, node_root: "file:///node".into() }
                }
                LspRequest::Send { offset, bytes, .. } => {
                    let mut got = self.received.lock().unwrap();
                    assert_eq!(offset, got.len() as u64);
                    got.extend(bytes);
                    LspResponse::Received(got.len() as u64)
                }
                LspRequest::Poll { acked, .. } => {
                    let first = {
                        let saw_initialize =
                            String::from_utf8_lossy(&self.received.lock().unwrap()).contains("initialize");
                        let mut answered = self.answered.lock().unwrap();
                        let first = saw_initialize && !*answered;
                        *answered |= first;
                        first
                    };
                    if first {
                        let body = frame(br#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#);
                        LspResponse::Data { offset: 0, bytes: body, ended: None }
                    } else {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        LspResponse::Data { offset: acked, bytes: Vec::new(), ended: None }
                    }
                }
                LspRequest::Close { .. } => LspResponse::Closed,
            };
            taco_net::lsp::encode_response(&response)
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_pump_opens_the_server_sends_the_handshake_and_hands_back_the_answer() {
        let shared = Shared::new();
        let lsp = WebLsp::new(shared.clone());
        let node = FakeNode { received: Mutex::default(), answered: Mutex::default() };
        let wire = Rc::new(taco_net::Loopback::new(DeviceKey::generate().id(), node));
        let peer = PeerAddr::new(DeviceKey::generate().id());
        let local = tokio::task::LocalSet::new();
        let stopper = shared.clone();
        local
            .run_until(async move {
                let pump = tokio::task::spawn_local(run_pump(wire, peer, "demo".into(), shared.clone(), || {}));
                for _ in 0..200 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    if !shared.inbox.borrow().is_empty() {
                        break;
                    }
                }
                assert_eq!(shared.inbox.borrow().len(), 1, "the answer to initialize arrives");
                stopper.stop();
                pump.await.unwrap();
            })
            .await;
        drop(lsp);
    }
}
