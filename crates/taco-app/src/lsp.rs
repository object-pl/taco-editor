//! A language server on this device, through `rustaco-lsp`'s client.
//!
//! The server is a child process on stdio. Starting it (the handshake of rust-analyzer takes
//! seconds) runs on a thread; the application polls for the result every frame. Open buffers of
//! the server's language are opened on it and kept in sync from the editor's edit log, and the
//! diagnostics it publishes become the problems list. Completion, hover, definitions,
//! references, signature help, rename, code actions and formatting are requested through
//! `requests` (without waiting on the UI thread) and shown by `features`.
//!
//! The same client can sit on a connection to a server on another node, which is why the
//! application holds an [`LspHandle`] and not a process.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use rustaco_lsp::{Connection, Document, JsonValue, LspClient, ServerMessage};
use taco_node::lsp::{LspConnector, LspTarget, NodeChoice};
use taco_ui::Cx;

use crate::app::{App, Problem};

mod requests;
pub(crate) use requests::Answer;

/// The program name that stands for the scripted server of `taco-fake-lsp` running inside this
/// process (cargo feature `fake-lsp`). It needs no process, so it also works on Android.
pub const FAKE_SERVER: &str = "taco-fake-lsp:in-process";

/// A started client, its process if it is local, and a new name for the handle's status line
/// when the place it ended up at is known only now.
type Started = io::Result<(LspClient, Option<Child>, Option<String>)>;

enum State {
    Starting(Receiver<Started>),
    // Boxed: the client is much larger than the other states.
    Ready { client: Box<LspClient>, child: Option<Child> },
    Failed,
}

/// A language server and the documents open on it.
pub struct LspHandle {
    pub program: String,
    pub language: &'static str,
    root: PathBuf,
    state: State,
    docs: HashMap<String, Document>,
    /// Diagnostics per file, as the server last published them.
    diagnostics: HashMap<String, Vec<Problem>>,
    /// Published diagnostics (file, params) the features have not put on the text yet.
    pub(crate) fresh: Vec<(String, JsonValue)>,
}

impl LspHandle {
    /// Starts `program` in `root` on a thread and performs the handshake there.
    pub fn start(program: &str, language: &'static str, root: &Path) -> LspHandle {
        let (tx, rx) = channel();
        let (prog, dir) = (program.to_owned(), root.to_owned());
        std::thread::spawn(move || {
            let result = connect(&prog, &dir).and_then(|(mut client, child)| {
                client.initialize(Some(&file_uri(&dir))).map_err(|e| io::Error::other(e.to_string()))?;
                Ok((client, child, None))
            });
            let _ = tx.send(result);
        });
        LspHandle {
            program: program.to_owned(),
            language,
            root: root.to_owned(),
            state: State::Starting(rx),
            docs: HashMap::new(),
            diagnostics: HashMap::new(),
            fresh: Vec::new(),
        }
    }

    /// A handle on a client whose handshake is done (a server reached another way).
    pub fn attach(client: LspClient, language: &'static str, root: &Path) -> LspHandle {
        LspHandle {
            program: "attached".to_owned(),
            language,
            root: root.to_owned(),
            state: State::Ready { client: Box::new(client), child: None },
            docs: HashMap::new(),
            diagnostics: HashMap::new(),
            fresh: Vec::new(),
        }
    }

    /// Asks `connector` for a server on a node and performs the handshake on a thread. With
    /// `fallback_local` a node that cannot be had (none answers, this device is the best place)
    /// leaves the server to a local process of the same program.
    pub fn start_remote(
        connector: Arc<dyn LspConnector>,
        choice: NodeChoice,
        program: &str,
        language: &'static str,
        root: &Path,
        fallback_local: bool,
    ) -> LspHandle {
        let (tx, rx) = channel();
        let (prog, dir) = (program.to_owned(), root.to_owned());
        std::thread::spawn(move || {
            let target = LspTarget { choice, program: prog.clone(), args: Vec::new(), root: dir.clone() };
            let result = match connector.connect(&target) {
                Ok(stream) => {
                    let mut client = LspClient::new(Connection::new(stream.reader, stream.writer));
                    client
                        .initialize(Some(&file_uri(&dir)))
                        .map_err(|e| io::Error::other(e.to_string()))
                        .map(|()| (client, None, Some(format!("{prog} on {}", stream.node))))
                }
                Err(e) if fallback_local => spawn_server(&prog, &dir).and_then(|(mut client, child)| {
                    client.initialize(Some(&file_uri(&dir))).map_err(|e| io::Error::other(e.to_string()))?;
                    Ok((client, Some(child), Some(format!("{prog} (here: {e})"))))
                }),
                Err(e) => Err(e),
            };
            let _ = tx.send(result);
        });
        LspHandle {
            program: program.to_owned(),
            language,
            root: root.to_owned(),
            state: State::Starting(rx),
            docs: HashMap::new(),
            diagnostics: HashMap::new(),
            fresh: Vec::new(),
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.state, State::Ready { .. })
    }

    pub(crate) fn is_starting(&self) -> bool {
        matches!(self.state, State::Starting(_))
    }

    /// Whether buffer `id` is open on the server.
    pub(crate) fn serves(&self, id: &str) -> bool {
        self.docs.contains_key(id)
    }

    /// Sends the edits of buffer `id` that the server does not have yet.
    pub(crate) fn sync(&mut self, id: &str, model: &rustaco_core::TextModel) {
        if let (State::Ready { client, .. }, Some(doc)) = (&self.state, self.docs.get_mut(id)) {
            let _ = client.sync(doc, model);
        }
    }

    /// Answers a request of the server.
    pub(crate) fn respond(&self, id: JsonValue, result: JsonValue) {
        if let State::Ready { client, .. } = &self.state {
            let _ = client.connection().respond(id, result);
        }
    }

    pub(crate) fn remap_paths(&mut self, map: &impl Fn(&str) -> Option<String>) {
        self.docs = self.docs.drain().map(|(k, v)| (map(&k).unwrap_or(k), v)).collect();
        self.diagnostics = self
            .diagnostics
            .drain()
            .map(|(k, mut list)| {
                let new_k = map(&k).unwrap_or(k);
                for p in &mut list {
                    if let Some(np) = map(&p.path) {
                        p.path = np;
                    }
                }
                (new_k, list)
            })
            .collect();
    }
}

impl Drop for LspHandle {
    fn drop(&mut self) {
        if let State::Ready { child: Some(child), .. } = &mut self.state {
            let _ = child.kill();
        }
    }
}

/// A client on the server `program` names: the scripted one in this process, or a program.
fn connect(program: &str, dir: &Path) -> io::Result<(LspClient, Option<Child>)> {
    #[cfg(feature = "fake-lsp")]
    if program == FAKE_SERVER {
        return taco_fake_lsp::in_process().map(|client| (client, None));
    }
    spawn_server(program, dir).map(|(client, child)| (client, Some(child)))
}

/// Starts a server and talks to it over its stdin and stdout.
fn spawn_server(program: &str, dir: &Path) -> io::Result<(LspClient, Child)> {
    let mut command = Command::new(program);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).current_dir(dir);
    no_console_window(&mut command);
    let mut child = command.spawn()?;
    let stdin = child.stdin.take().ok_or_else(|| io::Error::other("no stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| io::Error::other("no stdout"))?;
    Ok((LspClient::new(Connection::new(stdout, stdin)), child))
}

/// Keeps a console program from opening its own console window on Windows: the release
/// build is a GUI program without a console, and a child would otherwise get a new one.
fn no_console_window(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// `file:///C:/dir` or `file:///dir` for a local path.
pub fn file_uri(path: &Path) -> String {
    let p = path.to_string_lossy().replace('\\', "/");
    let p = p.strip_prefix("//?/").unwrap_or(&p);
    let mut out = String::from("file://");
    if !p.starts_with('/') {
        out.push('/');
    }
    for c in p.chars() {
        match c {
            ' ' => out.push_str("%20"),
            '#' => out.push_str("%23"),
            '%' => out.push_str("%25"),
            c => out.push(c),
        }
    }
    out
}

fn problems_of(path: &str, params: &JsonValue) -> Vec<Problem> {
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

impl App {
    /// Starts the server for the workspace's language when the workspace is local and the
    /// setting does not turn it off. Rust is the language with a server by default.
    ///
    /// `lsp.rust = "node:<name>"` or `"node:auto"` runs the server on a node of the group,
    /// through the connector the host gave (`set_lsp_connector`); on a device without a local
    /// server (Android) a group's connector makes `node:auto` the default. Without a
    /// connector Android starts nothing: there is no group to ask.
    pub(crate) fn start_language_server(&mut self) {
        self.start_language_server_with(false);
    }

    /// `quiet`: a retry, which says nothing in the status bar.
    fn start_language_server_with(&mut self, quiet: bool) {
        let Some(slot) = self.slots.get(self.active) else { return };
        let Some(root) = slot.root.clone() else { return };
        let has_cargo = slot.primary_ws().read(Path::new("Cargo.toml")).is_ok();
        let setting = self.settings.lsp_rust.clone();
        if setting.as_deref() == Some("off") {
            return;
        }
        let choice = setting
            .as_deref()
            .and_then(NodeChoice::parse)
            .or_else(|| (setting.is_none() && has_cargo && cfg!(target_os = "android")).then_some(NodeChoice::Auto));
        if let Some(choice) = choice {
            let Some(connector) = self.lsp_connector.clone() else {
                if cfg!(target_os = "android") {
                    return;
                }
                self.say("lsp.rust names a node, but this device has no group connection");
                return;
            };
            let handle = LspHandle::start_remote(
                connector,
                choice,
                "rust-analyzer",
                "rust",
                &root,
                !cfg!(target_os = "android"),
            );
            if let Some(live) = self.live_mut() {
                live.lsp = Some(handle);
            }
            if !quiet {
                self.say("Asking the group for a rust-analyzer");
            }
            return;
        }
        // Android starts no program; the scripted in-process server of tests is no program.
        if cfg!(target_os = "android") && setting.as_deref() != Some(FAKE_SERVER) {
            return;
        }
        let program = match setting.as_deref() {
            Some(p) => p.to_owned(),
            None if has_cargo => "rust-analyzer".to_owned(),
            None => return,
        };
        let handle = LspHandle::start(&program, "rust", &root);
        if let Some(live) = self.live_mut() {
            live.lsp = Some(handle);
        }
        self.say(format!("Starting {program}"));
    }

    /// Gives the application the way to language servers on other nodes (the host owns the
    /// node connection). A workspace that is open and has no server yet asks for one now.
    pub fn set_lsp_connector(&mut self, connector: Arc<dyn LspConnector>) {
        self.lsp_connector = Some(connector);
        if self.slots.get(self.active).and_then(|s| s.live.as_ref()).is_some_and(|l| l.lsp.is_none()) {
            self.start_language_server();
        }
    }

    /// Gives the application a server that is already connected.
    pub fn set_language_server(&mut self, cx: &mut Cx, handle: LspHandle) {
        if let Some(live) = self.live_mut() {
            live.lsp = Some(handle);
        }
        self.open_documents_on_server(cx);
    }

    /// The buffer id of a file the server names: under the folder the server runs in, or under
    /// another folder of the workspace. `None` for a file elsewhere. Where the file system
    /// folds case, an open buffer is found under any spelling.
    pub(crate) fn lsp_buffer_id(&self, uri: &str) -> Option<String> {
        let slot = self.active_slot()?;
        let live = slot.live.as_ref()?;
        let primary = live.lsp.as_ref()?.relative_path(uri);
        let id = match primary {
            Some(rel) => slot.primary_prefix().unwrap_or_default() + &rel,
            None => slot.local_roots().into_iter().find_map(|(key, root)| {
                let rel = requests::relative_path(&root, uri)?;
                Some(key.map_or(rel.clone(), |k| format!("{k}/{rel}")))
            })?,
        };
        let open =
            live.buffers.iter().find(|b| b.id == id || (cfg!(windows) && b.id.to_lowercase() == id.to_lowercase()));
        Some(open.map_or(id, |b| b.id.clone()))
    }

    fn open_documents_on_server(&mut self, cx: &mut Cx) {
        let primary_prefix = self.active_slot().and_then(|s| s.primary_prefix());
        let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else { return };
        let Some(lsp) = live.lsp.as_mut() else { return };
        let State::Ready { client, .. } = &lsp.state else { return };
        for b in &live.buffers {
            if b.language != Some(lsp.language) || lsp.docs.contains_key(&b.id) {
                continue;
            }
            let rel = match &primary_prefix {
                Some(prefix) => match b.id.strip_prefix(prefix) {
                    Some(rest) => rest,
                    None => continue,
                },
                None => b.id.as_str(),
            };
            let uri = file_uri(&lsp.root.join(rel));
            let opened = cx.read(&b.editor, |e| client.open(&uri, lsp.language, e.doc.model()));
            if let Ok(doc) = opened {
                lsp.docs.insert(b.id.clone(), doc);
            }
        }
    }

    pub(crate) fn lsp_did_open(&mut self, cx: &mut Cx, _path: &str) {
        self.open_documents_on_server(cx);
    }

    pub(crate) fn lsp_did_close(&mut self, path: &str) {
        let Some(live) = self.live_mut() else { return };
        let Some(lsp) = live.lsp.as_mut() else { return };
        if let (Some(doc), State::Ready { client, .. }) = (lsp.docs.remove(path), &lsp.state) {
            let _ = client.close(doc);
        }
    }

    /// Rebuilds the problems list from the language server's diagnostics and the compiler
    /// messages of the last task.
    pub(crate) fn refresh_problems(&mut self, cx: &mut Cx) {
        let extra = self.tasks.diagnostics.clone();
        let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else { return };
        let mut all: Vec<Problem> =
            live.lsp.as_ref().map(|l| l.diagnostics.values().flatten().cloned().collect()).unwrap_or_default();
        all.extend(extra);
        all.sort_by(|a, b| (&a.path, a.line, a.column).cmp(&(&b.path, b.line, b.column)));
        if all != live.problems {
            live.problems = all;
            cx.notify();
        }
    }

    pub(crate) fn lsp_did_save(&mut self, _path: &str) {}

    /// Picks up the handshake result, sends edits, and turns published diagnostics into the
    /// problems list. Touches the context only when something changed.
    pub(crate) fn poll_language_server(&mut self, cx: &mut Cx) {
        if self.lsp_retry.is_some_and(|at| cx.now() >= at) {
            self.lsp_retry = None;
            if self.live().is_some_and(|l| l.lsp.is_none()) {
                self.start_language_server_with(true);
            }
        }
        let mut message = None;
        let mut opened = false;
        let mut no_group = false;
        let mut edits = Vec::new();
        // The server is being asked for and a device is being dialed (it slept): said once, below.
        let mut waiting = false;
        let mut settled = false;
        let primary_prefix = self.active_slot().and_then(|s| s.primary_prefix());
        {
            let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else { return };
            let Some(lsp) = live.lsp.as_mut() else { return };
            if let State::Starting(rx) = &lsp.state {
                match rx.try_recv() {
                    Ok(Ok((client, child, label))) => {
                        if let Some(label) = label {
                            lsp.program = label;
                        }
                        message = Some(format!("{} is ready", lsp.program));
                        settled = true;
                        lsp.state = State::Ready { client: Box::new(client), child };
                        opened = true;
                    }
                    Ok(Err(e)) => {
                        settled = true;
                        if e.kind() == std::io::ErrorKind::NotConnected {
                            // No group yet (the tablet before it is paired): ask again in a while, quietly.
                            self.lsp_retry = Some(cx.now() + 5.0);
                            no_group = true;
                        } else {
                            message = Some(format!("{} could not start: {e}", lsp.program));
                            lsp.state = State::Failed;
                        }
                    }
                    Err(TryRecvError::Empty) => {
                        waiting = true;
                        let at = cx.now() + 0.25;
                        cx.request_frame_at(at);
                    }
                    Err(TryRecvError::Disconnected) => lsp.state = State::Failed,
                }
            }
            let mut changed = false;
            if let State::Ready { client, .. } = &lsp.state {
                for b in &live.buffers {
                    if let Some(doc) = lsp.docs.get_mut(&b.id) {
                        cx.read(&b.editor, |e| {
                            let _ = client.sync(doc, e.doc.model());
                        });
                    }
                }
                while let Ok(m) = client.connection().messages().try_recv() {
                    match m {
                        ServerMessage::Notification { method, params }
                            if method == "textDocument/publishDiagnostics" =>
                        {
                            if let Some(rel) =
                                params["uri"].as_str().and_then(|u| requests::relative_path(&lsp.root, u))
                            {
                                let id = match &primary_prefix {
                                    Some(prefix) => format!("{prefix}{rel}"),
                                    None => rel,
                                };
                                lsp.diagnostics.insert(id.clone(), problems_of(&id, &params));
                                lsp.fresh.push((id, params));
                                changed = true;
                            }
                        }
                        // Applied below, where the application is at hand; the answer says how it went.
                        ServerMessage::Request { id, method, params } if method == "workspace/applyEdit" => {
                            edits.push((id, params));
                        }
                        ServerMessage::Request { id, .. } => {
                            let _ = client.connection().respond(id, JsonValue::Null);
                        }
                        ServerMessage::Notification { .. } => {}
                    }
                }
                // The server speaks when it likes, so look again soon.
                let at = cx.now() + 0.25;
                cx.request_frame_at(at);
            }
            if changed {
                let mut all: Vec<Problem> = lsp.diagnostics.values().flatten().cloned().collect();
                all.extend(self.tasks.diagnostics.iter().cloned());
                all.sort_by(|a, b| (&a.path, a.line, a.column).cmp(&(&b.path, b.line, b.column)));
                if all != live.problems {
                    live.problems = all;
                    cx.notify();
                }
            }
        }
        for (id, params) in edits {
            self.apply_server_edit(cx, id, &params);
        }
        if no_group && let Some(live) = self.live_mut() {
            live.lsp = None;
        }
        if waiting {
            self.say_connecting_once("lsp");
        } else if settled {
            self.connecting_over("lsp");
        }
        if let Some(m) = message {
            self.say(m);
            cx.notify();
        }
        if opened {
            self.open_documents_on_server(cx);
        }
    }
}
