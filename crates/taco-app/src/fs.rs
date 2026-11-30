//! The local disk as a [`Workspace`], and the scan that turns any workspace into a file tree
//! and a flat list of files.
//!
//! `LocalWorkspace` is the adapter for a folder on this device; the remote proxy of
//! `taco-net` is the other implementation of the same trait, so everything in this crate
//! reaches files only through the trait.

use std::io;
use std::path::{Component, Path, PathBuf};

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
        std::fs::write(full, contents)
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
    struct Walk<'a> {
        ws: &'a dyn Workspace,
        exclude: &'a [String],
        limit: usize,
        count: usize,
        files: Vec<String>,
        truncated: bool,
    }

    impl Walk<'_> {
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
                let id = node_id(&path);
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

    let mut walk = Walk { ws, exclude, limit, count: 0, files: Vec::new(), truncated: false };
    let nodes = walk.dir(Path::new(""));
    Scan { nodes, files: walk.files, truncated: walk.truncated }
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
        assert_eq!(scan.files, ["src/main.rs", "src/util/mod.rs", "Cargo.toml", "README.md"]);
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
}
