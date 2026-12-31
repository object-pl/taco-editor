//! The local disk as a [`Workspace`], and the scan that turns any workspace into a file tree
//! and a flat list of files.
//!
//! `LocalWorkspace` is the adapter for a folder on this device; the remote proxy of
//! `taco-net` is the other implementation of the same trait, so everything in this crate
//! reaches files only through the trait.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use taco_node::Workspace;
use taco_ui::widgets::TreeNode;

/// A folder on the local disk. Paths are relative to the folder; absolute paths and `..` are
/// refused, so a path from the UI cannot leave the workspace.
#[derive(Clone, Debug)]
pub struct LocalWorkspace {
    root: PathBuf,
}

impl LocalWorkspace {
    pub fn open(root: impl Into<PathBuf>) -> io::Result<LocalWorkspace> {
        let root = root.into();
        if !root.is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("{} is not a folder", root.display())));
        }
        Ok(LocalWorkspace { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The name shown for the workspace: the last component of its folder.
    pub fn name(&self) -> String {
        let canonical = self.root.canonicalize().unwrap_or_else(|_| self.root.clone());
        canonical.file_name().map_or_else(|| "workspace".to_owned(), |n| n.to_string_lossy().into_owned())
    }

    fn resolve(&self, rel: &Path) -> io::Result<PathBuf> {
        for c in rel.components() {
            match c {
                Component::Normal(_) | Component::CurDir => {}
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("{} is outside the workspace", rel.display()),
                    ));
                }
            }
        }
        Ok(self.root.join(rel))
    }
}

impl Workspace for LocalWorkspace {
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(self.resolve(dir)?)? {
            let entry = entry?;
            out.push(dir.join(entry.file_name()));
        }
        out.sort();
        Ok(out)
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(self.resolve(path)?)
    }

    fn write(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        let full = self.resolve(path)?;
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent)?;
        }
        taco_fs::save(&full, contents)
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.resolve(path).is_ok_and(|p| p.is_dir())
    }
}

/// The id of a node: the path with `/` as separator, whatever the platform.
pub fn node_id(path: &Path) -> String {
    path.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// Whether `name` is excluded by one pattern of the `exclude` setting: an exact name, `*suffix`
/// or `prefix*`.
pub fn excluded(name: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| match (p.strip_prefix('*'), p.strip_suffix('*')) {
        (Some(suffix), _) => name.ends_with(suffix),
        (_, Some(prefix)) => name.starts_with(prefix),
        _ => name == p,
    })
}

/// The result of walking a workspace.
#[derive(Debug, Default)]
pub struct Scan {
    pub nodes: Vec<TreeNode>,
    /// Every file, as node ids, in tree order.
    pub files: Vec<String>,
    /// The walk stopped at the entry limit.
    pub truncated: bool,
}

/// Walks the workspace from its root, skipping excluded names, folders first and each group
/// sorted by name without regard to case. Stops after `limit` entries.
pub fn scan(ws: &dyn Workspace, exclude: &[String], limit: usize) -> Scan {
    scan_prefixed(ws, exclude, limit, None)
}

fn scan_prefixed(ws: &dyn Workspace, exclude: &[String], limit: usize, prefix: Option<&str>) -> Scan {
    struct Walk<'a> {
        ws: &'a dyn Workspace,
        exclude: &'a [String],
        prefix: Option<&'a str>,
        limit: usize,
        count: usize,
        files: Vec<String>,
        truncated: bool,
    }

    impl Walk<'_> {
        fn full_id(&self, path: &Path) -> String {
            let rel = node_id(path);
            match self.prefix {
                Some(p) if !rel.is_empty() => format!("{p}/{rel}"),
                Some(p) => p.to_owned(),
                None => rel,
            }
        }

        fn dir(&mut self, dir: &Path) -> Vec<TreeNode> {
            let Ok(entries) = self.ws.list(dir) else { return Vec::new() };
            let mut named: Vec<(String, PathBuf, bool)> = entries
                .into_iter()
                .filter_map(|p| {
                    let name = p.file_name()?.to_string_lossy().into_owned();
                    (!excluded(&name, self.exclude)).then(|| {
                        let is_dir = self.ws.is_dir(&p);
                        (name, p, is_dir)
                    })
                })
                .collect();
            named.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
            let mut nodes = Vec::new();
            for (name, path, is_dir) in named {
                if self.count >= self.limit {
                    self.truncated = true;
                    break;
                }
                self.count += 1;
                let id = self.full_id(&path);
                if is_dir {
                    let children = self.dir(&path);
                    nodes.push(TreeNode::folder(&id, &name, children));
                } else {
                    self.files.push(id.clone());
                    nodes.push(TreeNode::file(&id, &name));
                }
            }
            nodes
        }
    }

    let mut walk = Walk { ws, exclude, prefix, limit, count: 0, files: Vec::new(), truncated: false };
    let nodes = walk.dir(Path::new(""));
    Scan { nodes, files: walk.files, truncated: walk.truncated }
}

/// One root folder of a workspace (local or remote).
#[derive(Clone)]
pub struct WorkspaceFolder {
    /// Unique key within the workspace (no `/`; disambiguated when two roots share a basename,
    /// e.g. `"app"` and `"app (2)"`). Used as the path prefix when the workspace has 2+ folders.
    pub key: String,
    /// Display name shown on the root node in the Explorer tree.
    pub label: String,
    /// Original base name of the folder, kept so keys can be recomputed cleanly after removals.
    pub base_name: String,
    pub ws: Rc<dyn Workspace>,
    /// Local path on disk, when this root is local.
    pub root: Option<PathBuf>,
}

impl WorkspaceFolder {
    pub fn local(root: impl Into<PathBuf>) -> io::Result<WorkspaceFolder> {
        let ws = LocalWorkspace::open(root.into())?;
        let name = ws.name();
        let path = ws.root().to_owned();
        Ok(WorkspaceFolder {
            key: name.clone(),
            label: name.clone(),
            base_name: name,
            ws: Rc::new(ws),
            root: Some(path),
        })
    }

    pub fn from_parts(name: String, ws: Rc<dyn Workspace>, root: Option<PathBuf>) -> WorkspaceFolder {
        WorkspaceFolder { key: name.clone(), label: name.clone(), base_name: name, ws, root }
    }
}

/// Ensures every folder in `folders` has a unique, slash-free `key` and matching `label`.
pub fn assign_unique_keys(folders: &mut [WorkspaceFolder]) {
    let mut used: Vec<String> = Vec::with_capacity(folders.len());
    for folder in folders.iter_mut() {
        let base = folder.base_name.replace(['/', '\\'], "_");
        let base = if base.is_empty() { "folder".to_owned() } else { base };
        let mut candidate = base.clone();
        let mut n = 2usize;
        while used.contains(&candidate) {
            candidate = format!("{base} ({n})");
            n += 1;
        }
        used.push(candidate.clone());
        folder.key = candidate.clone();
        folder.label = candidate;
    }
}

/// Multiple [`Workspace`] roots presented as one [`Workspace`], with paths prefixed by each
/// folder's unique key (`"<key>/<relative>"`).
#[derive(Clone)]
pub struct MultiWorkspace {
    folders: Vec<WorkspaceFolder>,
}

impl MultiWorkspace {
    pub fn new(folders: Vec<WorkspaceFolder>) -> MultiWorkspace {
        MultiWorkspace { folders }
    }

    fn split<'a>(&'a self, path: &'a Path) -> io::Result<Option<(&'a WorkspaceFolder, PathBuf)>> {
        let mut comps = path.components();
        let first = loop {
            match comps.next() {
                Some(Component::CurDir) => continue,
                Some(Component::Normal(name)) => break name.to_string_lossy(),
                Some(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("{} is outside the workspace", path.display()),
                    ));
                }
                None => return Ok(None),
            }
        };
        let folder =
            self.folders.iter().find(|f| f.key == first.as_ref()).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("unknown workspace folder {}", first))
            })?;
        let rest: PathBuf = comps.collect();
        Ok(Some((folder, rest)))
    }
}

impl Workspace for MultiWorkspace {
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        match self.split(dir)? {
            None => Ok(self.folders.iter().map(|f| PathBuf::from(&f.key)).collect()),
            Some((folder, rest)) => {
                let entries = folder.ws.list(&rest)?;
                Ok(entries.into_iter().map(|p| Path::new(&folder.key).join(p)).collect())
            }
        }
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let Some((folder, rest)) = self.split(path)? else {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, "workspace root is a directory"));
        };
        folder.ws.read(&rest)
    }

    fn write(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        let Some((folder, rest)) = self.split(path)? else {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, "workspace root is a directory"));
        };
        folder.ws.write(&rest, contents)
    }

    fn is_dir(&self, path: &Path) -> bool {
        match self.split(path) {
            Ok(None) => true,
            Ok(Some((folder, rest))) => rest.as_os_str().is_empty() || folder.ws.is_dir(&rest),
            Err(_) => false,
        }
    }
}

/// Returns a [`Workspace`] covering `folders`: the single folder directly when there is one, or a
/// [`MultiWorkspace`] when there are two or more.
pub fn workspace_for_folders(folders: &[WorkspaceFolder]) -> Rc<dyn Workspace> {
    if folders.len() == 1 { folders[0].ws.clone() } else { Rc::new(MultiWorkspace::new(folders.to_vec())) }
}

/// Walks all folders of a workspace. For a single-folder workspace the tree and file ids are
/// identical to [`scan`]; for two or more folders each folder becomes a root `TreeNode::folder`
/// in the order it was added, and its entries carry the `<key>/` prefix.
pub fn scan_folders(folders: &[WorkspaceFolder], exclude: &[String], limit: usize) -> Scan {
    match folders {
        [] => Scan::default(),
        [single] => scan(&*single.ws, exclude, limit),
        many => {
            let mut nodes = Vec::with_capacity(many.len());
            let mut files = Vec::new();
            let mut used = 0usize;
            let mut truncated = false;
            for folder in many {
                let remaining = limit.saturating_sub(used);
                let part = scan_prefixed(&*folder.ws, exclude, remaining, Some(&folder.key));
                used += part.files.len() + count_folders(&part.nodes);
                truncated |= part.truncated;
                files.extend(part.files);
                nodes.push(TreeNode::folder(&folder.key, &folder.label, part.nodes));
            }
            Scan { nodes, files, truncated }
        }
    }
}

fn count_folders(nodes: &[TreeNode]) -> usize {
    nodes.iter().map(|n| usize::from(n.folder) + count_folders(&n.children)).sum()
}

/// Resolves a workspace node/buffer id into `(folder_index, relative_path_inside_that_folder)`.
/// For a single-folder workspace, returns `Some((0, id))` directly.
pub fn resolve_in_folders(folders: &[WorkspaceFolder], id: &str) -> Option<(usize, String)> {
    if folders.is_empty() {
        return None;
    }
    if folders.len() == 1 {
        return Some((0, id.to_owned()));
    }
    let (head, rest) = id.split_once('/').map_or((id, ""), |(h, r)| (h, r));
    let idx = folders.iter().position(|f| f.key == head)?;
    Some((idx, rest.to_owned()))
}

/// Resolves a workspace node/buffer id to its path on the local disk, rejecting `..` or absolute
/// path components.
pub fn local_path_in_folders(folders: &[WorkspaceFolder], id: &str) -> Option<PathBuf> {
    let (idx, rel) = resolve_in_folders(folders, id)?;
    let root = folders.get(idx)?.root.as_deref()?;
    let rel_path = Path::new(&rel);
    for c in rel_path.components() {
        match c {
            Component::Normal(_) | Component::CurDir => {}
            _ => return None,
        }
    }
    Some(if rel.is_empty() { root.to_owned() } else { root.join(rel_path) })
}

/// Display name of a workspace from its folders: the folder's own name when single-folder,
/// `"a, b"` for two, or `"a (+N)"` for more.
pub fn workspace_title(folders: &[WorkspaceFolder]) -> String {
    match folders {
        [] => String::new(),
        [a] => a.label.clone(),
        [a, b] => format!("{}, {}", a.label, b.label),
        [a, rest @ ..] => format!("{} (+{})", a.label, rest.len()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A unique empty folder under the system temp directory, removed on drop.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> TempDir {
            let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("taco-app-{tag}-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub fn sample_project(tag: &str) -> TempDir {
        let dir = TempDir::new(tag);
        let w = |p: &str, c: &str| {
            let full = dir.0.join(p);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, c).unwrap();
        };
        w("Cargo.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n");
        w("README.md", "# Demo\n\nA small project.\n");
        w("src/main.rs", "fn main() {\n    println!(\"hello\");\n}\n");
        w("src/util/mod.rs", "pub fn answer() -> u32 {\n    42\n}\n");
        w("target/debug/junk.txt", "build output");
        w(".git/config", "[core]");
        dir
    }

    #[test]
    fn local_workspace_lists_reads_and_writes_inside_its_root_only() {
        let dir = sample_project("fs");
        let ws = LocalWorkspace::open(&dir.0).unwrap();
        let names: Vec<String> = ws.list(Path::new("src")).unwrap().iter().map(|p| node_id(p)).collect();
        assert_eq!(names, ["src/main.rs", "src/util"]);
        assert!(ws.is_dir(Path::new("src")));
        assert!(!ws.is_dir(Path::new("src/main.rs")));
        assert_eq!(ws.read(Path::new("README.md")).unwrap(), b"# Demo\n\nA small project.\n");
        ws.write(Path::new("new/dir/file.txt"), b"x").unwrap();
        assert_eq!(std::fs::read(dir.0.join("new/dir/file.txt")).unwrap(), b"x");
        assert!(ws.read(Path::new("../outside")).is_err());
        assert!(ws.write(Path::new("/etc/passwd"), b"x").is_err());
    }

    #[test]
    fn scan_sorts_folders_first_and_skips_excluded_names() {
        let dir = sample_project("scan");
        let ws = LocalWorkspace::open(&dir.0).unwrap();
        let exclude = vec!["target".to_owned(), ".git".to_owned()];
        let scan = scan(&ws, &exclude, 1000);
        let top: Vec<&str> = scan.nodes.iter().map(|n| n.label.as_str()).collect();
        assert_eq!(top, ["src", "Cargo.toml", "README.md"]);
        assert_eq!(scan.files, ["src/util/mod.rs", "src/main.rs", "Cargo.toml", "README.md"]);
        assert!(!scan.truncated);
    }

    #[test]
    fn scan_stops_at_the_limit() {
        let dir = sample_project("limit");
        let ws = LocalWorkspace::open(&dir.0).unwrap();
        let scan = scan(&ws, &[], 3);
        assert!(scan.truncated);
    }

    #[test]
    fn exclusion_patterns_are_names_prefixes_and_suffixes() {
        let p = vec!["target".to_owned(), "*.lock".to_owned(), "tmp*".to_owned()];
        assert!(excluded("target", &p));
        assert!(excluded("Cargo.lock", &p));
        assert!(excluded("tmp-1", &p));
        assert!(!excluded("src", &p));
    }

    #[test]
    fn multi_folder_scan_puts_each_folder_as_a_root_and_disambiguates_same_names() {
        let base = TempDir::new("multi");
        let a = base.0.join("one/app");
        let b = base.0.join("two/app");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("a.txt"), "from a").unwrap();
        std::fs::write(b.join("b.txt"), "from b").unwrap();
        let mut folders = vec![WorkspaceFolder::local(&a).unwrap(), WorkspaceFolder::local(&b).unwrap()];
        assign_unique_keys(&mut folders);
        assert_eq!(folders[0].key, "app");
        assert_eq!(folders[1].key, "app (2)");
        let scan = scan_folders(&folders, &[], 1000);
        assert_eq!(scan.nodes.len(), 2);
        assert_eq!(scan.nodes[0].id, "app");
        assert_eq!(scan.nodes[1].id, "app (2)");
        assert_eq!(scan.files, ["app/a.txt", "app (2)/b.txt"]);
        let ws = workspace_for_folders(&folders);
        assert_eq!(ws.read(Path::new("app/a.txt")).unwrap(), b"from a");
        assert_eq!(ws.read(Path::new("app (2)/b.txt")).unwrap(), b"from b");
        assert_eq!(local_path_in_folders(&folders, "app (2)/b.txt"), Some(b.join("b.txt")));
        assert_eq!(local_path_in_folders(&folders, "app/../escape"), None);
    }

    #[cfg(unix)]
    #[test]
    fn local_workspace_write_keeps_permissions_and_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = TempDir::new("atomic");
        let target = dir.0.join("tool.sh");
        std::fs::write(&target, "old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink("tool.sh", dir.0.join("link.sh")).unwrap();

        let ws = LocalWorkspace::open(&dir.0).unwrap();
        ws.write(Path::new("link.sh"), b"#!/bin/sh\nexit 0\n").unwrap();
        assert!(std::fs::symlink_metadata(dir.0.join("link.sh")).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&target).unwrap(), b"#!/bin/sh\nexit 0\n");
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o755);
    }
}
