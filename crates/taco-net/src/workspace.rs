//! A `Workspace` on another node (spec 10): [`RemoteWorkspace`] is the proxy the UI holds,
//! [`WorkspaceService`] is the handler that runs next to the real `Workspace` on the node that
//! owns the checkout. The proxy and the local workspace implement the same trait.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use taco_identity::DeviceId;
use taco_node::Workspace;
use tokio::runtime::Handle;

use crate::error::{NetError, Result};
use crate::peers::PeerAddr;
use crate::transport::{Handler, Transport};

/// The ALPN of this service.
pub const WORKSPACE_ALPN: &[u8] = b"taco/workspace/1";

#[derive(Debug, Serialize, Deserialize)]
enum Request {
    List(String),
    Read(String),
    Write(String, Vec<u8>),
    /// The name of the workspace.
    Info,
    /// The whole tree in one answer, for a client that cannot ask file by file (the browser).
    Snapshot {
        max_file: u64,
        max_total: u64,
    },
}

#[derive(Debug, Serialize, Deserialize)]
enum Response {
    Entries(Vec<String>),
    Data(Vec<u8>),
    Done,
    Failed(Kind, String),
    Info(String),
    Tree(Vec<TreeEntry>),
}

/// One file or folder of a [`Request::Snapshot`] answer. Paths are relative with `/`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TreeEntry {
    Dir(String),
    /// A file and its bytes; `None` when it is binary or over the limits, with its size.
    File {
        path: String,
        size: u64,
        data: Option<Vec<u8>>,
    },
}

/// The `io::ErrorKind`s that survive the trip. Anything else arrives as `Other`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum Kind {
    NotFound,
    PermissionDenied,
    AlreadyExists,
    InvalidInput,
    Other,
}

impl From<io::ErrorKind> for Kind {
    fn from(kind: io::ErrorKind) -> Self {
        match kind {
            io::ErrorKind::NotFound => Kind::NotFound,
            io::ErrorKind::PermissionDenied => Kind::PermissionDenied,
            io::ErrorKind::AlreadyExists => Kind::AlreadyExists,
            io::ErrorKind::InvalidInput => Kind::InvalidInput,
            _ => Kind::Other,
        }
    }
}

impl From<Kind> for io::ErrorKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::NotFound => io::ErrorKind::NotFound,
            Kind::PermissionDenied => io::ErrorKind::PermissionDenied,
            Kind::AlreadyExists => io::ErrorKind::AlreadyExists,
            Kind::InvalidInput => io::ErrorKind::InvalidInput,
            Kind::Other => io::ErrorKind::Other,
        }
    }
}

/// A path as it travels: components joined by `/`, relative to the workspace root, with no
/// `..`. The empty string is the root.
fn to_wire(path: &Path) -> io::Result<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                let part = part.to_str().ok_or_else(|| invalid("path is not valid UTF-8"))?;
                parts.push(part);
            }
            _ => return Err(invalid("path must be relative to the workspace root")),
        }
    }
    Ok(parts.join("/"))
}

/// Checked again on the serving side: a peer cannot name a path outside the workspace.
fn from_wire(text: &str) -> io::Result<PathBuf> {
    let mut path = PathBuf::new();
    if text.is_empty() {
        return Ok(path);
    }
    for part in text.split('/') {
        let bad = part.is_empty() || part == "." || part == ".." || part.contains(['\\', ':', '\0']);
        if bad {
            return Err(invalid("path escapes the workspace root"));
        }
        path.push(part);
    }
    Ok(path)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    postcard::to_stdvec(value).map_err(|_| NetError::Frame("does not encode"))
}

/// Runs workspace requests of admitted devices against a local `Workspace`.
pub struct WorkspaceService<W> {
    workspace: Arc<W>,
    name: String,
}

impl<W> WorkspaceService<W> {
    pub fn new(workspace: Arc<W>) -> Self {
        Self { workspace, name: String::new() }
    }

    /// The name clients show for the workspace (the project).
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }
}

fn run<W: Workspace>(workspace: &W, name: &str, request: Request) -> io::Result<Response> {
    Ok(match request {
        Request::List(dir) => {
            let entries = workspace.list(&from_wire(&dir)?)?;
            let entries = entries.iter().map(|p| to_wire(p)).collect::<io::Result<_>>()?;
            Response::Entries(entries)
        }
        Request::Read(path) => Response::Data(workspace.read(&from_wire(&path)?)?),
        Request::Write(path, data) => {
            workspace.write(&from_wire(&path)?, &data)?;
            Response::Done
        }
        Request::Info => Response::Info(name.to_owned()),
        Request::Snapshot { max_file, max_total } => Response::Tree(snapshot(workspace, max_file, max_total)?),
    })
}

/// Folders a snapshot leaves out: version control, build output and dependency folders.
const SKIPPED: &[&str] = &[".git", ".hg", "target", "node_modules"];

/// Walks the tree through the `Workspace` trait. Text files within `max_file` bytes carry their
/// bytes until `max_total` is used up; the rest is listed with its size only.
fn snapshot<W: Workspace>(workspace: &W, max_file: u64, max_total: u64) -> io::Result<Vec<TreeEntry>> {
    let mut out = Vec::new();
    let mut total = 0u64;
    let mut pending = vec![PathBuf::new()];
    while let Some(dir) = pending.pop() {
        let mut entries = workspace.list(&dir)?;
        entries.sort();
        for path in entries {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if SKIPPED.contains(&name) {
                continue;
            }
            let wire = to_wire(&path)?;
            if workspace.is_dir(&path) {
                out.push(TreeEntry::Dir(wire));
                pending.push(path);
                continue;
            }
            let (size, data) = match workspace.read(&path) {
                Ok(bytes) => {
                    let size = bytes.len() as u64;
                    let text = size <= max_file && !bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok();
                    if text && total + size <= max_total {
                        total += size;
                        (size, Some(bytes))
                    } else {
                        (size, None)
                    }
                }
                Err(_) => (0, None),
            };
            out.push(TreeEntry::File { path: wire, size, data });
        }
    }
    Ok(out)
}

impl<W: Workspace + Send + Sync + 'static> Handler for WorkspaceService<W> {
    async fn handle(&self, _from: DeviceId, request: Vec<u8>) -> Result<Vec<u8>> {
        let request: Request = postcard::from_bytes(&request).map_err(|_| NetError::Frame("workspace request"))?;
        let workspace = self.workspace.clone();
        // The Workspace trait is blocking, so it runs off the async threads.
        let name = self.name.clone();
        let response = tokio::task::spawn_blocking(move || run(&*workspace, &name, request))
            .await
            .map_err(|e| NetError::Io(e.to_string()))?
            .unwrap_or_else(|e| Response::Failed(e.kind().into(), e.to_string()));
        encode(&response)
    }
}

/// The UI's handle on a workspace that lives on another node.
///
/// The `Workspace` trait is synchronous, so each call blocks on the runtime given at
/// construction. Call it from a thread that is not a runtime worker (the UI thread, or
/// `spawn_blocking`); on a worker thread tokio panics.
pub struct RemoteWorkspace<T> {
    transport: T,
    peer: PeerAddr,
    runtime: Handle,
}

impl<T: Transport> RemoteWorkspace<T> {
    pub fn new(transport: T, peer: PeerAddr, runtime: Handle) -> Self {
        Self { transport, peer, runtime }
    }

    fn call(&self, request: &Request) -> io::Result<Response> {
        let bytes = encode(request).map_err(to_io)?;
        let answer = self.runtime.block_on(self.transport.call(&self.peer, bytes)).map_err(to_io)?;
        match postcard::from_bytes(&answer)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "workspace response"))?
        {
            Response::Failed(kind, message) => Err(io::Error::new(kind.into(), message)),
            ok => Ok(ok),
        }
    }
}

fn to_io(e: NetError) -> io::Error {
    let kind = match &e {
        NetError::Refused(_) => io::ErrorKind::PermissionDenied,
        NetError::Connect { .. } | NetError::Io(_) | NetError::NoPath(_) => io::ErrorKind::ConnectionAborted,
        NetError::Frame(_) | NetError::TooLarge(_) => io::ErrorKind::InvalidData,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, e)
}

fn unexpected() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unexpected workspace response")
}

impl<T: Transport> Workspace for RemoteWorkspace<T> {
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        match self.call(&Request::List(to_wire(dir)?))? {
            Response::Entries(entries) => entries.iter().map(|e| from_wire(e)).collect(),
            _ => Err(unexpected()),
        }
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        match self.call(&Request::Read(to_wire(path)?))? {
            Response::Data(data) => Ok(data),
            _ => Err(unexpected()),
        }
    }

    fn write(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        match self.call(&Request::Write(to_wire(path)?, contents.to_vec()))? {
            Response::Done => Ok(()),
            _ => Err(unexpected()),
        }
    }
}

/// The calling side for a client that cannot block (the browser): the same requests as
/// [`RemoteWorkspace`], as async calls.
pub struct WorkspaceClient<T> {
    transport: T,
    peer: PeerAddr,
}

impl<T: Transport> WorkspaceClient<T> {
    pub fn new(transport: T, peer: PeerAddr) -> Self {
        Self { transport, peer }
    }

    async fn call(&self, request: &Request) -> io::Result<Response> {
        let bytes = encode(request).map_err(to_io)?;
        let answer = self.transport.call(&self.peer, bytes).await.map_err(to_io)?;
        match postcard::from_bytes(&answer)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "workspace response"))?
        {
            Response::Failed(kind, message) => Err(io::Error::new(kind.into(), message)),
            ok => Ok(ok),
        }
    }

    /// The name of the workspace on the node.
    pub async fn info(&self) -> io::Result<String> {
        match self.call(&Request::Info).await? {
            Response::Info(name) => Ok(name),
            _ => Err(unexpected()),
        }
    }

    /// The tree with the contents of its text files (see [`Request::Snapshot`]).
    pub async fn snapshot(&self, max_file: u64, max_total: u64) -> io::Result<Vec<TreeEntry>> {
        match self.call(&Request::Snapshot { max_file, max_total }).await? {
            Response::Tree(entries) => Ok(entries),
            _ => Err(unexpected()),
        }
    }

    pub async fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        match self.call(&Request::Read(to_wire(path)?)).await? {
            Response::Data(data) => Ok(data),
            _ => Err(unexpected()),
        }
    }

    pub async fn write(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        match self.call(&Request::Write(to_wire(path)?, contents.to_vec())).await? {
            Response::Done => Ok(()),
            _ => Err(unexpected()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use taco_identity::DeviceKey;

    use super::*;
    use crate::layers::Compressed;
    use crate::transport::Loopback;

    #[derive(Default)]
    struct Memory(Mutex<BTreeMap<PathBuf, Vec<u8>>>);

    impl Workspace for Memory {
        fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
            let files = self.0.lock().unwrap();
            Ok(files.keys().filter(|p| p.parent() == Some(dir)).cloned().collect())
        }
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            self.0
                .lock()
                .unwrap()
                .get(path)
                .cloned()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file"))
        }
        fn write(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
            self.0.lock().unwrap().insert(path.to_owned(), contents.to_vec());
            Ok(())
        }
    }

    #[test]
    fn wire_paths_are_checked() {
        assert_eq!(to_wire(Path::new("src/lib.rs")).unwrap(), "src/lib.rs");
        assert_eq!(to_wire(Path::new("./a")).unwrap(), "a");
        assert_eq!(to_wire(Path::new("")).unwrap(), "");
        assert!(to_wire(Path::new("../a")).is_err());
        assert!(to_wire(Path::new("/etc/passwd")).is_err());
        for bad in ["..", "a/../b", "/a", "a//b", "a\\b", "C:", "a/./b"] {
            assert!(from_wire(bad).is_err(), "{bad} should be refused");
        }
        assert_eq!(from_wire("a/b").unwrap(), PathBuf::from("a").join("b"));
        assert_eq!(from_wire("").unwrap(), PathBuf::new());
    }

    // The proxy blocks, so these tests run it on a plain thread next to a runtime.
    #[test]
    fn the_proxy_and_the_local_workspace_behave_alike() {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let local = Arc::new(Memory::default());
        let me = DeviceKey::generate().id();
        let transport = Compressed(Loopback::new(me, Compressed(WorkspaceService::new(local.clone()))));
        let remote = RemoteWorkspace::new(transport, PeerAddr::new(DeviceKey::generate().id()), rt.handle().clone());

        remote.write(Path::new("src/main.rs"), b"fn main() {}").unwrap();
        assert_eq!(local.read(Path::new("src/main.rs")).unwrap(), b"fn main() {}");
        assert_eq!(remote.read(Path::new("src/main.rs")).unwrap(), b"fn main() {}");
        assert_eq!(remote.list(Path::new("src")).unwrap(), vec![PathBuf::from("src/main.rs")]);

        let big = vec![7u8; 1_000_000];
        remote.write(Path::new("big.bin"), &big).unwrap();
        assert_eq!(remote.read(Path::new("big.bin")).unwrap(), big);
    }

    #[test]
    fn errors_keep_their_kind_and_escapes_never_reach_the_workspace() {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let local = Arc::new(Memory::default());
        let me = DeviceKey::generate().id();
        let transport = Loopback::new(me, WorkspaceService::new(local.clone()));
        let remote = RemoteWorkspace::new(transport, PeerAddr::new(DeviceKey::generate().id()), rt.handle().clone());
        assert_eq!(remote.read(Path::new("missing")).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(remote.write(Path::new("../outside"), b"x").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert!(local.0.lock().unwrap().is_empty());

        // A hostile peer skips the proxy and sends a raw escaping path.
        let raw = postcard::to_stdvec(&Request::Write("../x".into(), vec![1])).unwrap();
        let answer = rt.block_on(WorkspaceService::new(local.clone()).handle(me, raw)).unwrap();
        assert!(matches!(postcard::from_bytes(&answer).unwrap(), Response::Failed(..)));
        assert!(local.0.lock().unwrap().is_empty());
    }
}
