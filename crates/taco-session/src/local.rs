//! The project's own repository on this device: `HEAD`, objects (read with gix), the working
//! tree (walked with the rules of `.gitignore`), and who else has written to the repository.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::SessionError;
use crate::eol::Eol;
#[cfg(unix)]
use crate::git::MODE_EXEC;
use crate::git::{Kind, MODE_FILE, Object, ObjectId, parse_commit, parse_tree};

fn local(e: impl std::fmt::Display) -> SessionError {
    SessionError::Local(e.to_string())
}

/// Reading the repository. gix does it everywhere except in the browser, which has no
/// repository on its disk: there every call fails or finds nothing.
#[cfg(not(target_arch = "wasm32"))]
mod backend {
    use super::{Head, Kind, Object, ObjectId, SessionError, local};
    use std::path::Path;

    pub struct Repo(gix::ThreadSafeRepository);

    impl Repo {
        /// The repository of `workdir` and its `core.autocrlf`.
        pub fn open(workdir: &Path) -> Result<(Repo, Option<String>), SessionError> {
            let safe = gix::ThreadSafeRepository::open(workdir).map_err(local)?;
            let value = safe.to_thread_local().config_snapshot().string("core.autocrlf").map(|v| v.to_string());
            Ok((Repo(safe), value))
        }

        pub fn head(&self) -> Result<Head, SessionError> {
            let repo = self.0.to_thread_local();
            let branch = repo.head_name().map_err(local)?.map(|n| n.shorten().to_string());
            let commit = repo.head_id().ok().and_then(|id| ObjectId::from_bytes(id.as_bytes()));
            Ok(Head { branch, commit })
        }

        pub fn read(&self, id: ObjectId) -> Option<Object> {
            let oid = gix::ObjectId::from_hex(id.to_hex().as_bytes()).ok()?;
            let repo = self.0.to_thread_local();
            let obj = repo.try_find_object(oid).ok()??;
            let kind = match obj.kind {
                gix::object::Kind::Commit => Kind::Commit,
                gix::object::Kind::Tree => Kind::Tree,
                gix::object::Kind::Blob => Kind::Blob,
                gix::object::Kind::Tag => return None,
            };
            Some(Object::new(kind, obj.data.clone()))
        }

        pub fn user_email(&self) -> Option<String> {
            self.0.to_thread_local().config_snapshot().string("user.email").map(|v| v.to_string())
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod backend {
    use super::{Head, Object, ObjectId, SessionError};
    use std::path::Path;

    pub struct Repo;

    impl Repo {
        pub fn open(_: &Path) -> Result<(Repo, Option<String>), SessionError> {
            Err(SessionError::Local("a repository on disk is not available in the browser".into()))
        }

        pub fn head(&self) -> Result<Head, SessionError> {
            Err(SessionError::Local("a repository on disk is not available in the browser".into()))
        }

        pub fn read(&self, _: ObjectId) -> Option<Object> {
            None
        }

        pub fn user_email(&self) -> Option<String> {
            None
        }
    }
}

/// Where `HEAD` points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    /// The short branch name, `None` for a detached `HEAD`.
    pub branch: Option<String>,
    /// `None` in a repository without commits.
    pub commit: Option<ObjectId>,
}

/// A tree flattened to paths, with the ids of every tree and blob in it.
#[derive(Clone, Debug, Default)]
pub struct Flat {
    pub files: BTreeMap<String, (u32, ObjectId)>,
    pub trees: HashSet<ObjectId>,
    pub blobs: HashSet<ObjectId>,
}

/// What the stat of a file gave last time, so an unchanged file is not read and hashed again.
#[derive(Default)]
pub struct ScanCache {
    entries: HashMap<String, CacheEntry>,
}

struct CacheEntry {
    len: u64,
    mtime: SystemTime,
    id: ObjectId,
    /// False when the file was modified so recently that another change within the same
    /// timestamp could go unnoticed.
    trusted: bool,
}

/// The working tree as a snapshot sees it.
#[derive(Debug, Default)]
pub struct Scan {
    /// Every file that goes into the snapshot tree: path to mode and blob id.
    pub entries: BTreeMap<String, (u32, ObjectId)>,
    /// Blobs the remote does not have yet.
    pub blobs: Vec<Object>,
    /// Files left out because they are larger than the limit.
    pub skipped: Vec<String>,
}

pub struct LocalRepo {
    // Thread safe, so a coordinator can move between threads; each call makes its own handle.
    safe: backend::Repo,
    workdir: PathBuf,
    eol: Eol,
}

impl LocalRepo {
    /// Opens the repository whose working tree is `workdir`.
    pub fn open(workdir: impl AsRef<Path>) -> Result<Self, SessionError> {
        let workdir = workdir.as_ref().to_path_buf();
        let (safe, autocrlf) = backend::Repo::open(&workdir)?;
        let eol = Eol::from_autocrlf(autocrlf.as_deref());
        Ok(Self { safe, workdir, eol })
    }

    /// Blob bytes as they go to disk in this repository (`core.autocrlf`).
    pub fn to_worktree(&self, blob: Vec<u8>) -> Vec<u8> {
        self.eol.to_worktree(blob)
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    pub fn head(&self) -> Result<Head, SessionError> {
        self.safe.head()
    }

    /// An object of the local repository.
    pub fn read(&self, id: ObjectId) -> Option<Object> {
        self.safe.read(id)
    }

    /// The tree of a commit.
    pub fn tree_of(&self, commit: ObjectId) -> Result<ObjectId, SessionError> {
        let obj = self.read(commit).ok_or_else(|| local(format!("commit {commit} is not in the repository")))?;
        Ok(parse_commit(&obj.data).map_err(local)?.tree)
    }

    /// The email address configured for commits, if any.
    pub fn user_email(&self) -> Option<String> {
        self.safe.user_email()
    }

    pub fn flatten(&self, tree: ObjectId) -> Result<Flat, SessionError> {
        let mut flat = Flat::default();
        self.flatten_into(tree, "", &mut flat)?;
        Ok(flat)
    }

    fn flatten_into(&self, tree: ObjectId, prefix: &str, flat: &mut Flat) -> Result<(), SessionError> {
        flat.trees.insert(tree);
        let obj = self.read(tree).ok_or_else(|| local(format!("tree {tree} is not in the repository")))?;
        for e in parse_tree(&obj.data).map_err(local)? {
            let path = if prefix.is_empty() { e.name.clone() } else { format!("{prefix}/{}", e.name) };
            if e.is_dir() {
                self.flatten_into(e.id, &path, flat)?;
            } else {
                if e.mode != 0o160000 {
                    flat.blobs.insert(e.id);
                }
                flat.files.insert(path, (e.mode, e.id));
            }
        }
        Ok(())
    }

    /// Reads the working tree. `overlay` holds unsaved buffers, which win over the disk.
    /// Blobs that are in `known` or already in `head` are not returned, because the remote has them.
    pub fn scan(
        &self,
        head: &Flat,
        cache: &mut ScanCache,
        overlay: &BTreeMap<String, Vec<u8>>,
        known: &HashSet<ObjectId>,
        max_file_size: u64,
    ) -> Result<Scan, SessionError> {
        let mut scan = Scan::default();
        let mut seen: HashSet<String> = HashSet::new();
        let walker = ignore::WalkBuilder::new(&self.workdir)
            .hidden(false)
            .parents(false)
            .ignore(false)
            .git_ignore(true)
            .git_exclude(true)
            .git_global(true)
            .require_git(false)
            .follow_links(false)
            // A temporary file of a save that is running or was cut off may hold the text of an
            // ignored file (`.env`), and no ignore rule knows its name.
            .filter_entry(|e| e.file_name() != ".git" && !e.file_name().to_str().is_some_and(taco_fs::is_temporary))
            .build();
        for entry in walker.flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let Some(rel) = entry.path().strip_prefix(&self.workdir).ok().and_then(|p| p.to_str()) else { continue };
            let rel = rel.replace('\\', "/");
            if overlay.contains_key(&rel) {
                continue;
            }
            self.consider(&rel, head, cache, known, max_file_size, &mut scan);
            seen.insert(rel);
        }
        // Tracked files that the walk did not yield: ignored but tracked, symlinks, submodules,
        // deleted files.
        for (path, (mode, id)) in &head.files {
            if seen.contains(path) || overlay.contains_key(path) {
                continue;
            }
            if *mode == 0o120000 || *mode == 0o160000 {
                scan.entries.insert(path.clone(), (*mode, *id));
            } else if self.workdir.join(path).symlink_metadata().is_ok_and(|m| m.is_file()) {
                self.consider(path, head, cache, known, max_file_size, &mut scan);
            }
        }
        for (path, data) in overlay {
            if !head.files.contains_key(path) && self.is_ignored(path, &seen) {
                continue;
            }
            let obj = Object::new(Kind::Blob, data.clone());
            let mode = head.files.get(path).map(|(m, _)| *m).unwrap_or(MODE_FILE);
            self.keep(&mut scan, path, mode, obj, head, known);
        }
        Ok(scan)
    }

    /// True when `.gitignore` keeps an untracked path out of the snapshot. A file on disk is
    /// ignored if the walk did not yield it. A path that is not on disk (a new unsaved buffer) is
    /// matched against the `.gitignore` files on its way down from the root and `info/exclude`.
    fn is_ignored(&self, rel: &str, seen: &HashSet<String>) -> bool {
        let full = self.workdir.join(rel);
        if full.symlink_metadata().is_ok() {
            return !seen.contains(rel);
        }
        let mut ignored = false;
        let mut dir = self.workdir.clone();
        // (file, directory its patterns are relative to)
        let mut sources = vec![
            (self.workdir.join(".git").join("info").join("exclude"), self.workdir.clone()),
            (self.workdir.join(".gitignore"), self.workdir.clone()),
        ];
        let parts: Vec<&str> = rel.split('/').collect();
        for part in &parts[..parts.len() - 1] {
            dir.push(part);
            sources.push((dir.join(".gitignore"), dir.clone()));
        }
        for (file, root) in sources {
            let mut builder = ignore::gitignore::GitignoreBuilder::new(root);
            if builder.add(&file).is_some() {
                continue;
            }
            let Ok(gi) = builder.build() else { continue };
            match gi.matched_path_or_any_parents(&full, false) {
                ignore::Match::Ignore(_) => ignored = true,
                ignore::Match::Whitelist(_) => ignored = false,
                ignore::Match::None => {}
            }
        }
        ignored
    }

    fn keep(&self, scan: &mut Scan, path: &str, mode: u32, obj: Object, head: &Flat, known: &HashSet<ObjectId>) {
        let id = obj.id();
        scan.entries.insert(path.to_string(), (mode, id));
        if !head.blobs.contains(&id) && !known.contains(&id) {
            scan.blobs.push(obj);
        }
    }

    fn consider(
        &self,
        rel: &str,
        head: &Flat,
        cache: &mut ScanCache,
        known: &HashSet<ObjectId>,
        max_file_size: u64,
        scan: &mut Scan,
    ) {
        let full = self.workdir.join(rel);
        let Ok(meta) = std::fs::metadata(&full) else { return };
        let tracked = head.files.get(rel);
        if meta.len() > max_file_size {
            // An oversized file keeps its state from HEAD, if it has one.
            scan.skipped.push(rel.to_string());
            if let Some((m, id)) = tracked {
                scan.entries.insert(rel.to_string(), (*m, *id));
            }
            return;
        }
        let mode = match tracked {
            Some((m, _)) => *m,
            None => exec_mode(&meta),
        };
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let cached =
            cache.entries.get(rel).filter(|c| c.trusted && c.len == meta.len() && c.mtime == mtime).map(|c| c.id);
        let id = match cached {
            Some(id) => id,
            None => {
                let Ok(data) = std::fs::read(&full).map(|d| self.eol.to_git(d)) else { return };
                let obj = Object::new(Kind::Blob, data);
                let id = obj.id();
                let trusted = SystemTime::now().duration_since(mtime).is_ok_and(|d| d > Duration::from_secs(2));
                cache.entries.insert(rel.to_string(), CacheEntry { len: meta.len(), mtime, id, trusted });
                self.keep(scan, rel, mode, obj, head, known);
                return;
            }
        };
        if head.blobs.contains(&id) || known.contains(&id) {
            scan.entries.insert(rel.to_string(), (mode, id));
        } else if let Ok(data) = std::fs::read(&full).map(|d| self.eol.to_git(d)) {
            // A change that the remote has not seen: its content is needed.
            self.keep(scan, rel, mode, Object::new(Kind::Blob, data), head, known);
        }
    }

    /// The blob id of a file on disk, `None` when it does not exist.
    pub fn disk_id(&self, rel: &str) -> Option<ObjectId> {
        let data = self.eol.to_git(std::fs::read(self.workdir.join(rel)).ok()?);
        Some(Object::new(Kind::Blob, data).id())
    }

    /// Who wrote the last `max_commits` commits reachable from `HEAD`, by author address.
    /// `own_emails` and the address from the git configuration count as this user.
    pub fn detect_writers(&self, own_emails: &[String], max_commits: usize) -> Result<WriterReport, SessionError> {
        let mut own: HashSet<String> = own_emails.iter().map(|e| e.to_lowercase()).collect();
        if let Some(e) = self.user_email() {
            own.insert(e.to_lowercase());
        }
        let mut report = WriterReport::default();
        let Some(start) = self.head()?.commit else { return Ok(report) };
        let mut queue = VecDeque::from([start]);
        let mut visited = HashSet::from([start]);
        let mut walked = 0;
        while let Some(id) = queue.pop_front() {
            if walked >= max_commits {
                break;
            }
            let Some(obj) = self.read(id) else { continue };
            let info = parse_commit(&obj.data).map_err(local)?;
            walked += 1;
            let email = info
                .author
                .split_once('<')
                .and_then(|(_, rest)| rest.split_once('>'))
                .map(|(mail, _)| mail.trim().to_lowercase())
                .unwrap_or_default();
            if own.contains(&email) {
                report.own += 1;
            } else {
                *report.others.entry(email).or_insert(0) += 1;
            }
            for p in info.parents {
                if visited.insert(p) {
                    queue.push_back(p);
                }
            }
        }
        Ok(report)
    }
}

/// The authors found in the recent history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriterReport {
    /// Commits by this user.
    pub own: usize,
    /// Commits by anyone else, by address.
    pub others: BTreeMap<String, usize>,
}

impl WriterReport {
    /// True when someone else has written to the repository (spec 6.3).
    pub fn has_others(&self) -> bool {
        !self.others.is_empty()
    }
}

#[cfg(unix)]
fn exec_mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 != 0 { MODE_EXEC } else { MODE_FILE }
}

#[cfg(not(unix))]
fn exec_mode(_meta: &std::fs::Metadata) -> u32 {
    MODE_FILE
}
