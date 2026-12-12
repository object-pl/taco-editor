//! What the node adds for the browser client (spec 6.4, roadmap phase 9): the working tree of a
//! session served to the group's devices (`taco/workspace/1`), pairing by code over the same
//! endpoint (`taco/pair/1`), and a small static file server for the web bundle.
//!
//! The browser is a device of the group like the others. It reaches this node through a relay
//! (a page cannot send UDP), pairs with the one-time code the node writes to `pair.code` in the
//! group directory, and from then on every request it makes is refused unless its device key is
//! in the signed list. The static server hands out only files of the bundle; nothing about the
//! group goes through it.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use taco_identity::{DeviceId, GroupKey, GroupState, Pairing};
use taco_net::join::PAIR_ALPN;
use taco_net::join::{PairingService, unix_now};
use taco_net::lsp::LSP_ALPN;
use taco_net::{
    Compressed, Handler, Logged, Membership, NetError, PeerAddr, ServerBuilder, WORKSPACE_ALPN, WorkspaceService,
};
use taco_node::Workspace;

use crate::groupdir::GroupDir;
use crate::log::Logger;

/// How the node serves the browser.
#[derive(Clone, Debug)]
pub struct WebConfig {
    /// The directory the session works on. The browser reads and writes files here, and a language
    /// server started for the browser runs here.
    pub workspace: PathBuf,
    /// The name of the project: shown in the page and the key of its language server.
    pub project: String,
    /// Where the static server listens; `None` serves no bundle.
    pub listen: Option<SocketAddr>,
    /// The built bundle (`scripts/build-web.sh` writes `web/dist`).
    pub assets: Option<PathBuf>,
    /// Offer a pairing code that works this many seconds; `None` offers none.
    pub pair_ttl: Option<u64>,
}

impl WebConfig {
    pub fn new(workspace: impl Into<PathBuf>, project: &str) -> Self {
        Self { workspace: workspace.into(), project: project.to_owned(), listen: None, assets: None, pair_ttl: None }
    }
}

// ---------------------------------------------------------------------------------------------
// The working tree

/// A directory as a `Workspace`: what the browser edits. Paths come in relative (the service has
/// checked them for `..`), and a link that leads out of the directory is refused as well.
pub struct DirWorkspace {
    root: PathBuf,
}

impl DirWorkspace {
    pub fn open(root: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self { root: fs::canonicalize(root)? })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn inside(&self, path: &Path) -> io::Result<PathBuf> {
        if path.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir)) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "path must be relative to the workspace root"));
        }
        Ok(self.root.join(path))
    }

    /// Fails when `path` resolves outside the root (a symbolic link).
    fn check_resolved(&self, path: &Path) -> io::Result<()> {
        // The deepest ancestor that exists decides: a file about to be created has none of its own.
        let mut probe = path;
        loop {
            match fs::canonicalize(probe) {
                Ok(real) if real.starts_with(&self.root) => return Ok(()),
                Ok(_) => return Err(io::Error::new(io::ErrorKind::PermissionDenied, "path leaves the workspace")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => match probe.parent() {
                    Some(parent) => probe = parent,
                    None => return Err(e),
                },
                Err(e) => return Err(e),
            }
        }
    }
}

impl Workspace for DirWorkspace {
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        let full = self.inside(dir)?;
        self.check_resolved(&full)?;
        let mut out = Vec::new();
        for entry in fs::read_dir(full)? {
            out.push(dir.join(entry?.file_name()));
        }
        out.sort();
        Ok(out)
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let full = self.inside(path)?;
        self.check_resolved(&full)?;
        fs::read(full)
    }

    fn write(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        let full = self.inside(path)?;
        self.check_resolved(&full)?;
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        // Next to the file and renamed over it, so a language server or a build never reads half of it.
        let name = full.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let temp = full.with_file_name(format!(".{name}.taco-tmp"));
        fs::write(&temp, contents)?;
        fs::rename(&temp, &full).inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.inside(path).is_ok_and(|p| p.is_dir())
    }
}

// ---------------------------------------------------------------------------------------------
// Pairing

/// Called with the new group state after a device joined.
type JoinedHook = Box<dyn Fn(&GroupState, DeviceId) + Send + Sync>;

/// The pairing service with a new code after each join, so one running node can pair a browser
/// after another. The code is in `pair.code` of the group directory and never goes over HTTP.
/// It stops for good when this device no longer holds the current group key (it was removed):
/// a code it made could never be accepted.
pub struct PairHub {
    keys: HubKeys,
    membership: Membership,
    introducer: DeviceId,
    hints: Vec<String>,
    ttl: u64,
    /// `None` once the hub stopped.
    current: Mutex<Option<Arc<PairingService>>>,
    on_joined: JoinedHook,
    on_code: Box<dyn Fn(&str) + Send + Sync>,
    on_stop: Box<dyn Fn() + Send + Sync>,
}

/// The secrets a code's service is made from; a `GroupKey` is not `Clone`, and each code gets its
/// own service. The group key of `group.key` and this device's key: a code is served with the key
/// of the current epoch, worked out from both when the code is made (`GroupState::group_key`).
struct HubKeys {
    group: [u8; 32],
    device: [u8; 32],
}

impl HubKeys {
    /// The key of the current epoch, or `None` when this device holds none: `group.key` is of an
    /// earlier epoch and the last rotation left this device no share.
    fn current(&self, state: &GroupState) -> Option<GroupKey> {
        let held = GroupKey::from_secret_bytes(self.group);
        state.group_key(&taco_identity::DeviceKey::from_secret_bytes(self.device), Some(&held))
    }
}

/// What a [`PairHub`] tells the node about its code.
pub struct PairHooks {
    /// Each new code (the node writes the file).
    pub on_code: Box<dyn Fn(&str) + Send + Sync>,
    /// The hub stopped because this device holds no current key (the node removes the file).
    pub on_stop: Box<dyn Fn() + Send + Sync>,
    /// The new group state after a device joined (the node saves it).
    pub on_joined: JoinedHook,
}

impl PairHub {
    /// Starts the first code, or returns `None` (and makes no code) when this device holds no key of
    /// the current epoch. `device` is this node's device key, which opens its share of a rotated
    /// group key.
    pub fn start(
        group_key: GroupKey,
        device: &taco_identity::DeviceKey,
        membership: Membership,
        introducer: DeviceId,
        addr: &PeerAddr,
        ttl: u64,
        hooks: PairHooks,
    ) -> Option<Arc<PairHub>> {
        let hints = addr.to_hints();
        let keys = HubKeys { group: group_key.secret_bytes(), device: device.secret_bytes() };
        let service = Self::new_service(&keys, &membership, introducer, &hints, ttl, &*hooks.on_code)?;
        Some(Arc::new(PairHub {
            keys,
            membership,
            introducer,
            hints,
            ttl,
            current: Mutex::new(Some(Arc::new(service))),
            on_joined: hooks.on_joined,
            on_code: hooks.on_code,
            on_stop: hooks.on_stop,
        }))
    }

    /// A service with a new code, or `None` when this device holds no current key.
    fn new_service(
        keys: &HubKeys,
        membership: &Membership,
        introducer: DeviceId,
        hints: &[String],
        ttl: u64,
        on_code: &(dyn Fn(&str) + Send + Sync),
    ) -> Option<PairingService> {
        let state = membership.snapshot();
        let key = keys.current(&state)?;
        let pairing = Pairing::start(state.group(), introducer, hints.to_vec(), unix_now(), ttl);
        on_code(&pairing.offer().encode());
        Some(PairingService::new(key, membership.clone(), pairing).0)
    }

    /// Stops the hub when this device no longer holds the current group key: the code is dropped
    /// and `on_stop` is told once. Returns whether the hub still serves a code.
    pub fn refresh(&self) -> bool {
        let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if current.is_some() && self.keys.current(&self.membership.snapshot()).is_none() {
            *current = None;
            (self.on_stop)();
        }
        current.is_some()
    }

    /// Checks the hub on every change of the group state, until the hub is dropped or stops.
    pub fn watch(hub: &Arc<PairHub>) {
        let weak = Arc::downgrade(hub);
        let mut changes = hub.membership.changes();
        tokio::spawn(async move {
            while changes.changed().await.is_ok() {
                match weak.upgrade() {
                    Some(hub) if hub.refresh() => {}
                    _ => break,
                }
            }
        });
    }
}

impl Handler for PairHub {
    async fn handle(&self, from: DeviceId, request: Vec<u8>) -> Result<Vec<u8>, NetError> {
        let stopped = || NetError::Identity(taco_identity::IdentityError::NotCurrentKey);
        if !self.refresh() {
            return Err(stopped());
        }
        let service = self.current.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(stopped)?;
        let known_before = self.membership.snapshot().members().map(|m| m.len()).unwrap_or(0);
        let answer = service.handle(from, request).await?;
        let state = self.membership.snapshot();
        if state.members().map(|m| m.len()).unwrap_or(0) > known_before {
            // The code worked once; the next browser needs a new one.
            (self.on_joined)(&state, from);
            let next =
                Self::new_service(&self.keys, &self.membership, self.introducer, &self.hints, self.ttl, &*self.on_code);
            let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
            let stops = next.is_none() && current.is_some();
            *current = next.map(Arc::new);
            if stops {
                (self.on_stop)();
            }
        }
        Ok(answer)
    }
}

// ---------------------------------------------------------------------------------------------
// The static server

/// The content type of a bundle file, by extension.
pub fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("ttf") => "font/ttf",
        Some("woff2") => "font/woff2",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The file of the bundle a request path names, or `None` when it names nothing the server
/// may give out (a `..`, a backslash, a hidden file, a path that is not under the root).
pub fn resolve(root: &Path, request_path: &str) -> Option<PathBuf> {
    let path = request_path.split(['?', '#']).next().unwrap_or("");
    let path = path.strip_prefix('/')?;
    let mut out = root.to_path_buf();
    if path.is_empty() {
        out.push("index.html");
        return Some(out);
    }
    for part in path.split('/') {
        let bad = part.is_empty() || part.starts_with('.') || part.contains(['\\', ':', '\0', '%']);
        if bad {
            return None;
        }
        out.push(part);
    }
    if out.is_dir() {
        out.push("index.html");
    }
    Some(out)
}

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8], head_only: bool) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    if !head_only {
        stream.write_all(body)?;
    }
    stream.flush()
}

fn handle_connection(mut stream: TcpStream, root: &Path) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream.try_clone()?.take(16 * 1024));
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    // The headers are read and ignored: nothing in them changes the answer.
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
    }
    let mut parts = request_line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let head_only = method == "HEAD";
    if method != "GET" && !head_only {
        return respond(&mut stream, "405 Method Not Allowed", "text/plain", b"GET only\n", false);
    }
    let Some(file) = resolve(root, target) else {
        return respond(&mut stream, "404 Not Found", "text/plain", b"not found\n", head_only);
    };
    match fs::read(&file) {
        Ok(bytes) => respond(&mut stream, "200 OK", content_type(&file), &bytes, head_only),
        Err(_) => respond(&mut stream, "404 Not Found", "text/plain", b"not found\n", head_only),
    }
}

/// Serves `root` on `listener` until the process ends. One thread per connection: a few
/// browsers on a LAN, files of a few megabytes.
pub fn serve_static(listener: TcpListener, root: PathBuf) -> io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name("taco-web".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let root = root.clone();
            let _ = std::thread::Builder::new().name("taco-web-conn".into()).spawn(move || {
                let _ = handle_connection(stream, &root);
            });
        }
    })
}

// ---------------------------------------------------------------------------------------------
// Putting it on the node

/// What `attach` needs from the node that is starting.
pub struct AttachContext<'a> {
    pub group_dir: &'a GroupDir,
    pub group_key: Option<GroupKey>,
    /// This node's device key, which opens its share of a rotated group key.
    pub device: taco_identity::DeviceKey,
    pub membership: Membership,
    pub me: DeviceId,
    /// The node's own address, which the pairing code carries.
    pub addr: PeerAddr,
    pub log: &'a Logger,
}

/// Adds the workspace service and, when asked for, pairing to the server of the node, and
/// starts the static file server.
pub fn attach(server: ServerBuilder, web: &WebConfig, cx: AttachContext<'_>) -> io::Result<ServerBuilder> {
    let workspace = Arc::new(DirWorkspace::open(&web.workspace)?);
    cx.log.say(format!("web: serving {} as project `{}`", workspace.root().display(), web.project));
    let service = Compressed(Logged::new("workspace", WorkspaceService::new(workspace).named(&web.project)));
    let mut server = server.service(WORKSPACE_ALPN, service);
    let _ = LSP_ALPN;
    if let Some(ttl) = web.pair_ttl {
        let code_file = cx.group_dir.path().join("pair.code");
        // A code left from an earlier run is of no use: a new one is made, or none.
        let _ = fs::remove_file(&code_file);
        let state = cx.membership.snapshot();
        let held = cx.group_key.or_else(|| state.group_key(&cx.device, None));
        let had_key = held.is_some();
        let current = held.filter(|key| state.group_key(&cx.device, Some(key)).is_some());
        match current {
            Some(group_key) => {
                let (log_code, log_stop, log_joined) = (cx.log.clone(), cx.log.clone(), cx.log.clone());
                let stop_file = code_file.clone();
                let dir = GroupDir::new(cx.group_dir.path());
                let hooks = PairHooks {
                    on_code: Box::new(move |code| {
                        // The code is a secret for `ttl` seconds: a file only the owner reads.
                        let _ = write_private(&code_file, code);
                        log_code.say(format!("web: pairing code written to {}", code_file.display()));
                    }),
                    on_stop: Box::new(move || {
                        let _ = fs::remove_file(&stop_file);
                        log_stop.say(
                            "web: pairing stopped: this device no longer holds the current group key (it was \
                             removed from the group)",
                        );
                    }),
                    on_joined: Box::new(move |state, device| {
                        if let Err(e) = dir.save_state(state) {
                            log_joined.say(format!("web: could not save group.state: {e}"));
                        }
                        log_joined.say(format!("web: device {} joined the group", device.short()));
                    }),
                };
                if let Some(hub) = PairHub::start(group_key, &cx.device, cx.membership, cx.me, &cx.addr, ttl, hooks) {
                    PairHub::watch(&hub);
                    server = server.open_service(PAIR_ALPN, hub);
                }
            }
            None if had_key || state.key_epoch() > 0 => cx.log.say(
                "web: this node holds no key of the current epoch (it was removed from the group), so it cannot pair \
                 a browser",
            ),
            None => cx.log.say("web: this node has no group.key, so it cannot pair a browser"),
        }
    }
    if let (Some(listen), Some(assets)) = (web.listen, web.assets.clone()) {
        let listener = TcpListener::bind(listen)?;
        if !listener.local_addr()?.ip().is_loopback() {
            // Nothing private goes through this port, but the bundle is code the browser runs with its
            // device key in storage: a page altered on the way would read the key.
            cx.log.say(format!(
                "web: WARNING {listen} is reachable over plain http, so the bundle can be altered on the way; \
                 serve it on 127.0.0.1 behind an https proxy or tunnel, or only on a network you trust"
            ));
        }
        cx.log.say(format!("web: serving {} on http://{}/", assets.display(), listener.local_addr()?));
        serve_static(listener, assets)?;
    }
    Ok(server)
}

fn write_private(path: &Path, text: &str) -> io::Result<()> {
    fs::write(path, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("taco-web-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn request_paths_stay_inside_the_bundle() {
        let root = Path::new("/srv/dist");
        assert_eq!(resolve(root, "/"), Some(root.join("index.html")));
        assert_eq!(resolve(root, "/taco_web_bg.wasm?v=1"), Some(root.join("taco_web_bg.wasm")));
        assert_eq!(resolve(root, "/fonts/a.ttf"), Some(root.join("fonts").join("a.ttf")));
        for bad in ["/../secret", "/a/../b", "/.git/config", "/a\\b", "//x", "/%2e%2e/x", "x"] {
            assert_eq!(resolve(root, bad), None, "{bad}");
        }
    }

    #[test]
    fn content_types_include_wasm() {
        assert_eq!(content_type(Path::new("a.wasm")), "application/wasm");
        assert_eq!(content_type(Path::new("a.JS")), "text/javascript; charset=utf-8");
        assert_eq!(content_type(Path::new("a.bin")), "application/octet-stream");
    }

    #[test]
    fn the_server_gives_out_bundle_files_and_nothing_else() {
        let root = temp("static");
        fs::write(root.join("index.html"), "<p>taco</p>").unwrap();
        fs::write(root.join("a.wasm"), [0, b'a', b's', b'm']).unwrap();
        let outside = root.parent().unwrap().join(format!("taco-web-secret-{}", std::process::id()));
        fs::write(&outside, "secret").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        serve_static(listener, root.clone()).unwrap();
        let get = |path: &str, method: &str| {
            let mut s = TcpStream::connect(addr).unwrap();
            write!(s, "{method} {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
            let mut text = Vec::new();
            s.read_to_end(&mut text).unwrap();
            String::from_utf8_lossy(&text).into_owned()
        };
        let index = get("/", "GET");
        assert!(index.starts_with("HTTP/1.1 200"), "{index}");
        assert!(index.ends_with("<p>taco</p>"));
        assert!(get("/a.wasm", "GET").contains("Content-Type: application/wasm"));
        assert!(get("/nothing", "GET").starts_with("HTTP/1.1 404"));
        let name = outside.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(get(&format!("/../{name}"), "GET").starts_with("HTTP/1.1 404"));
        assert!(get("/", "POST").starts_with("HTTP/1.1 405"));
        let head = get("/", "HEAD");
        assert!(head.starts_with("HTTP/1.1 200") && head.ends_with("\r\n\r\n"));
        let _ = fs::remove_file(outside);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_workspace_reads_writes_and_refuses_to_leave_its_directory() {
        let root = temp("ws");
        let ws = DirWorkspace::open(&root).unwrap();
        ws.write(Path::new("src/main.rs"), b"fn main() {}").unwrap();
        assert_eq!(ws.read(Path::new("src/main.rs")).unwrap(), b"fn main() {}");
        assert_eq!(ws.list(Path::new("")).unwrap(), [PathBuf::from("src")]);
        assert!(ws.is_dir(Path::new("src")));
        assert!(!ws.is_dir(Path::new("src/main.rs")));
        assert!(!root.join("src").join(".main.rs.taco-tmp").exists());
        assert_eq!(ws.read(Path::new("../x")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(ws.write(Path::new("/etc/x"), b"").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(ws.read(Path::new("missing")).unwrap_err().kind(), io::ErrorKind::NotFound);
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn a_removed_device_stops_pairing_and_makes_no_code_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use taco_identity::DeviceKey;
        let k0 = GroupKey::generate();
        let (a, me) = (DeviceKey::generate(), DeviceKey::generate());
        let mut state = GroupState::create(&k0, &a, "desk-a", 1).unwrap();
        state.add_device(&k0, me.id(), "laptop", 2).unwrap();
        let membership = Membership::new(state.clone());
        let addr = PeerAddr::from_hints(me.id(), &["addr=192.0.2.7:4433".into()]);
        let (codes, stops) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let hooks = || {
            let (codes, stops) = (codes.clone(), stops.clone());
            PairHooks {
                on_code: Box::new(move |_| {
                    codes.fetch_add(1, Ordering::SeqCst);
                }),
                on_stop: Box::new(move || {
                    stops.fetch_add(1, Ordering::SeqCst);
                }),
                on_joined: Box::new(|_, _| {}),
            }
        };
        let held = || GroupKey::from_secret_bytes(k0.secret_bytes());
        let hub = PairHub::start(held(), &me, membership.clone(), me.id(), &addr, 300, hooks()).expect("a code");
        PairHub::watch(&hub);
        assert_eq!(codes.load(Ordering::SeqCst), 1);
        assert!(hub.refresh());

        // a removes this device; the state reaches it, and the hub stops by itself, once.
        let mut at_a = state;
        at_a.remove_device(&a, &k0, me.id(), 3).unwrap();
        membership.update(|s| s.merge(&at_a)).unwrap();
        for _ in 0..200 {
            if stops.load(Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert!(!hub.refresh());
        assert_eq!(stops.load(Ordering::SeqCst), 1, "told once");
        let refused = hub.handle(DeviceKey::generate().id(), b"anything".to_vec()).await;
        assert!(matches!(refused, Err(NetError::Identity(taco_identity::IdentityError::NotCurrentKey))));
        // Started again with the old group.key, it makes no code at all.
        assert!(PairHub::start(held(), &me, membership, me.id(), &addr, 300, hooks()).is_none());
        assert_eq!(codes.load(Ordering::SeqCst), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_directory_is_refused() {
        let root = temp("link");
        let outside = temp("link-outside");
        fs::write(outside.join("secret.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("out")).unwrap();
        let ws = DirWorkspace::open(&root).unwrap();
        assert_eq!(ws.read(Path::new("out/secret.txt")).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(ws.write(Path::new("out/new.txt"), b"x").unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(!outside.join("new.txt").exists());
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(outside);
    }
}
