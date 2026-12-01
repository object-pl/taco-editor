//! A `Workspace` that a client which cannot block holds in memory (the browser, spec 6.4).
//!
//! The `Workspace` trait is synchronous and a page cannot wait for the network, so the client
//! loads the tree once ([`MirrorWorkspace::load`], one `Snapshot` request) and answers every
//! read and listing from memory. A write lands in memory at once and in an outbox that
//! [`MirrorWorkspace::flush`] sends to the node, so the editor never waits and the node holds the
//! file as soon as the call goes through. Files the snapshot left out (binary, too large) are
//! listed and refuse to be read, with their size in the error.
//!
//! This is the third implementation of `Workspace` next to the disk and [`RemoteWorkspace`]
//! (crate::workspace::RemoteWorkspace): it differs in that it never touches the network from a
//! trait call.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use taco_node::Workspace;

use crate::transport::Transport;
use crate::workspace::{TreeEntry, WorkspaceClient};

/// Largest text file the snapshot carries.
pub const MAX_FILE: u64 = 512 * 1024;
/// Largest total of file contents in one snapshot.
pub const MAX_TOTAL: u64 = 12 * 1024 * 1024;

#[derive(Clone, Debug)]
enum Content {
    Text(Vec<u8>),
    /// Not loaded: binary or over the limits. The size is for the error text.
    Left(u64),
}

#[derive(Default)]
struct State {
    files: BTreeMap<PathBuf, Content>,
    dirs: BTreeSet<PathBuf>,
    /// Paths written here and not yet sent, oldest first, one entry per path.
    outbox: Vec<PathBuf>,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The tree in memory. Clones share the same state.
#[derive(Clone, Default)]
pub struct MirrorWorkspace {
    state: Arc<Mutex<State>>,
}

fn parents(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    path.ancestors().skip(1).filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)
}

impl MirrorWorkspace {
    pub fn new() -> Self {
        Self::default()
    }

    /// A mirror of `entries`, as a node answered a snapshot.
    pub fn from_tree(entries: Vec<TreeEntry>) -> Self {
        let ws = Self::new();
        ws.replace_tree(entries);
        ws
    }

    /// Takes in a snapshot. Files written here and not yet sent keep their text.
    pub fn replace_tree(&self, entries: Vec<TreeEntry>) {
        let mut state = lock(&self.state);
        let unsent: BTreeMap<PathBuf, Content> =
            state.outbox.iter().filter_map(|p| state.files.get(p).map(|c| (p.clone(), c.clone()))).collect();
        state.files.clear();
        state.dirs.clear();
        for entry in entries {
            match entry {
                TreeEntry::Dir(path) => {
                    state.dirs.insert(PathBuf::from(path));
                }
                TreeEntry::File { path, size, data } => {
                    let path = PathBuf::from(path);
                    for p in parents(&path) {
                        state.dirs.insert(p);
                    }
                    state.files.insert(path, data.map_or(Content::Left(size), Content::Text));
                }
            }
        }
        for (path, content) in unsent {
            for p in parents(&path) {
                state.dirs.insert(p);
            }
            state.files.insert(path, content);
        }
    }

    /// Loads the tree from the node.
    pub async fn load<T: Transport>(client: &WorkspaceClient<T>) -> io::Result<Self> {
        Ok(Self::from_tree(client.snapshot(MAX_FILE, MAX_TOTAL).await?))
    }

    /// Reads the tree again from the node (files changed there).
    pub async fn refresh<T: Transport>(&self, client: &WorkspaceClient<T>) -> io::Result<()> {
        self.replace_tree(client.snapshot(MAX_FILE, MAX_TOTAL).await?);
        Ok(())
    }

    /// How many writes wait to be sent.
    pub fn pending(&self) -> usize {
        lock(&self.state).outbox.len()
    }

    /// Sends the waiting writes, oldest first. A write that fails stays queued and ends the
    /// flush with its error, so the next call retries it.
    pub async fn flush<T: Transport>(&self, client: &WorkspaceClient<T>) -> io::Result<usize> {
        let mut sent = 0;
        loop {
            let next = {
                let state = lock(&self.state);
                state.outbox.first().and_then(|p| match state.files.get(p) {
                    Some(Content::Text(bytes)) => Some((p.clone(), bytes.clone())),
                    _ => None,
                })
            };
            let Some((path, bytes)) = next else { return Ok(sent) };
            client.write(&path, &bytes).await?;
            let mut state = lock(&self.state);
            // A write of the same file that came in meanwhile replaced the bytes and queued the
            // path again; the entry goes only when what was sent is still what is held.
            if matches!(state.files.get(&path), Some(Content::Text(now)) if *now == bytes) {
                state.outbox.retain(|p| p != &path);
            }
            sent += 1;
        }
    }
}

fn not_found() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "no such file")
}

impl Workspace for MirrorWorkspace {
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        let state = lock(&self.state);
        if !dir.as_os_str().is_empty() && !state.dirs.contains(dir) {
            return Err(not_found());
        }
        let mut out: Vec<PathBuf> = state
            .dirs
            .iter()
            .map(PathBuf::as_path)
            .chain(state.files.keys().map(PathBuf::as_path))
            .filter(|p| p.parent() == Some(dir))
            .map(Path::to_path_buf)
            .collect();
        out.sort();
        Ok(out)
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        match lock(&self.state).files.get(path) {
            Some(Content::Text(bytes)) => Ok(bytes.clone()),
            Some(Content::Left(size)) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("{} bytes: binary or too large for the browser", size),
            )),
            None => Err(not_found()),
        }
    }

    fn write(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        if path.as_os_str().is_empty()
            || path.components().any(|c| matches!(c, Component::RootDir | Component::Prefix(_) | Component::ParentDir))
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "path must be relative to the workspace root"));
        }
        let mut state = lock(&self.state);
        for p in parents(path) {
            state.dirs.insert(p);
        }
        state.files.insert(path.to_path_buf(), Content::Text(contents.to_vec()));
        state.outbox.retain(|p| p != path);
        state.outbox.push(path.to_path_buf());
        Ok(())
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.as_os_str().is_empty() || lock(&self.state).dirs.contains(path)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use taco_identity::DeviceKey;

    use super::*;
    use crate::peers::PeerAddr;
    use crate::transport::Loopback;
    use crate::workspace::WorkspaceService;

    /// A node's workspace for the tests: files by path.
    #[derive(Default)]
    struct Disk(StdMutex<BTreeMap<PathBuf, Vec<u8>>>);

    impl Workspace for Disk {
        fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
            let files = self.0.lock().unwrap();
            let mut out = BTreeSet::new();
            for p in files.keys() {
                let mut top = None;
                for a in p.ancestors() {
                    if a.parent() == Some(dir) {
                        top = Some(a.to_path_buf());
                    }
                }
                out.extend(top);
            }
            Ok(out.into_iter().collect())
        }
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            self.0.lock().unwrap().get(path).cloned().ok_or_else(not_found)
        }
        fn write(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
            self.0.lock().unwrap().insert(path.to_owned(), contents.to_vec());
            Ok(())
        }
        fn is_dir(&self, path: &Path) -> bool {
            !self.0.lock().unwrap().contains_key(path)
        }
    }

    fn disk() -> Arc<Disk> {
        let disk = Arc::new(Disk::default());
        disk.write(Path::new("Cargo.toml"), b"[package]\nname = \"demo\"\n").unwrap();
        disk.write(Path::new("src/main.rs"), b"fn main() {}\n").unwrap();
        disk.write(Path::new("src/util/mod.rs"), b"pub fn f() {}\n").unwrap();
        disk.write(Path::new("target/debug/x"), b"build output").unwrap();
        disk.write(Path::new(".git/HEAD"), b"ref: refs/heads/main").unwrap();
        disk.write(Path::new("logo.png"), &[0x89, b'P', b'N', b'G', 0, 1, 2]).unwrap();
        disk
    }

    fn client(disk: Arc<Disk>) -> WorkspaceClient<Loopback<WorkspaceService<Disk>>> {
        let service = WorkspaceService::new(disk).named("demo");
        WorkspaceClient::new(
            Loopback::new(DeviceKey::generate().id(), service),
            PeerAddr::new(DeviceKey::generate().id()),
        )
    }

    #[tokio::test]
    async fn the_snapshot_skips_build_output_and_version_control_and_leaves_binaries_unread() {
        let client = client(disk());
        assert_eq!(client.info().await.unwrap(), "demo");
        let mirror = MirrorWorkspace::load(&client).await.unwrap();
        let root = mirror.list(Path::new("")).unwrap();
        let names: Vec<_> = root.iter().map(|p| p.to_str().unwrap().to_owned()).collect();
        assert_eq!(names, ["Cargo.toml", "logo.png", "src"]);
        assert_eq!(mirror.list(Path::new("src")).unwrap(), [PathBuf::from("src/main.rs"), PathBuf::from("src/util")]);
        assert!(mirror.is_dir(Path::new("src/util")));
        assert_eq!(mirror.read(Path::new("src/main.rs")).unwrap(), b"fn main() {}\n");
        assert_eq!(mirror.read(Path::new("logo.png")).unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(mirror.read(Path::new("nope")).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(mirror.list(Path::new("target")).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn a_write_is_visible_at_once_and_reaches_the_node_on_flush() {
        let disk = disk();
        let client = client(disk.clone());
        let mirror = MirrorWorkspace::load(&client).await.unwrap();
        mirror.write(Path::new("src/main.rs"), b"fn main() { 1; }\n").unwrap();
        mirror.write(Path::new("src/new/mod.rs"), b"\n").unwrap();
        assert_eq!(mirror.read(Path::new("src/main.rs")).unwrap(), b"fn main() { 1; }\n");
        assert!(mirror.is_dir(Path::new("src/new")));
        assert_eq!(disk.read(Path::new("src/main.rs")).unwrap(), b"fn main() {}\n");
        assert_eq!(mirror.pending(), 2);
        assert_eq!(mirror.flush(&client).await.unwrap(), 2);
        assert_eq!(mirror.pending(), 0);
        assert_eq!(disk.read(Path::new("src/main.rs")).unwrap(), b"fn main() { 1; }\n");
        assert_eq!(disk.read(Path::new("src/new/mod.rs")).unwrap(), b"\n");
    }

    #[tokio::test]
    async fn a_write_that_cannot_be_sent_stays_queued() {
        struct Refuses;
        impl Transport for Refuses {
            async fn call(&self, _: &PeerAddr, _: Vec<u8>) -> crate::error::Result<Vec<u8>> {
                Err(crate::error::NetError::Io("offline".into()))
            }
        }
        let client = WorkspaceClient::new(Refuses, PeerAddr::new(DeviceKey::generate().id()));
        let mirror = MirrorWorkspace::new();
        mirror.write(Path::new("a.txt"), b"x").unwrap();
        assert!(mirror.flush(&client).await.is_err());
        assert_eq!(mirror.pending(), 1);
        assert_eq!(mirror.read(Path::new("a.txt")).unwrap(), b"x");
    }

    #[tokio::test]
    async fn a_refresh_keeps_what_was_not_sent_and_takes_what_changed_on_the_node() {
        let disk = disk();
        let client = client(disk.clone());
        let mirror = MirrorWorkspace::load(&client).await.unwrap();
        mirror.write(Path::new("local.txt"), b"mine").unwrap();
        disk.write(Path::new("src/main.rs"), b"fn main() { println!(); }\n").unwrap();
        mirror.refresh(&client).await.unwrap();
        assert_eq!(mirror.read(Path::new("src/main.rs")).unwrap(), b"fn main() { println!(); }\n");
        assert_eq!(mirror.read(Path::new("local.txt")).unwrap(), b"mine");
        assert_eq!(mirror.pending(), 1);
    }

    #[test]
    fn paths_that_leave_the_root_are_refused() {
        let mirror = MirrorWorkspace::new();
        assert_eq!(mirror.write(Path::new("../x"), b"").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(mirror.write(Path::new("/x"), b"").unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }
}
