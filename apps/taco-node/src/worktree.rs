//! Warm worktrees: where a node runs a task on the snapshot it announced.
//!
//! A node keeps one git working directory per project under its group directory. A task brings
//! the id of an immutable snapshot (a commit) and a source to fetch it from. The worktree fetches
//! the commit from the project's session remote, checks it out detached and removes files the
//! previous run left that the snapshot does not have. Ignored files stay, and that is the point:
//! `target/` survives from run to run, so the second task of a project builds incrementally. The
//! node never pushes from a worktree (spec 8), and the remote is only read.
//!
//! One run at a time uses a worktree; a second task of the same project waits for the lock.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};

use taco_exec::Task;
use taco_session::git::{Auth, check_remote_url};

/// A prepared worktree. Holding it keeps other tasks of the project out.
pub struct Prepared {
    pub path: PathBuf,
    /// `target/` existed before this task: the node had built the project before.
    pub warm: bool,
    /// How the snapshot got here, for the log.
    pub note: String,
    _guard: ProjectLock,
}

type ProjectLock = tokio::sync::OwnedMutexGuard<()>;

/// Worktrees of the projects a node has run tasks for.
pub struct WarmWorktrees {
    root: PathBuf,
    /// A remote this node uses for a project instead of the one the announcer named.
    remotes: BTreeMap<String, String>,
    token: Option<String>,
    locks: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Projects whose working tree is a directory served to a browser (`web`), not a warm worktree.
    served: BTreeMap<String, PathBuf>,
}

fn project_dir_name(project: &str) -> String {
    let clean: String =
        project.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if clean.is_empty() || clean.chars().all(|c| c == '_') { "project".into() } else { clean }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl WarmWorktrees {
    pub fn new(root: impl Into<PathBuf>, remotes: BTreeMap<String, String>, token: Option<String>) -> Self {
        Self { root: root.into(), remotes, token, locks: Mutex::new(BTreeMap::new()), served: BTreeMap::new() }
    }

    /// Names a directory as the working tree of `project`: a language server for that project runs
    /// there, in the tree the browser edits.
    pub fn with_served(mut self, project: &str, dir: impl Into<PathBuf>) -> Self {
        self.served.insert(project.to_owned(), dir.into());
        self
    }

    pub fn path_of(&self, project: &str) -> PathBuf {
        match self.served.get(project) {
            Some(dir) => dir.clone(),
            None => self.root.join(project_dir_name(project)),
        }
    }

    /// Whether the project has a `target/` here already.
    pub fn is_warm(&self, project: &str) -> bool {
        self.path_of(project).join("target").is_dir()
    }

    fn git(&self, dir: &Path) -> Command {
        let mut cmd = authenticated_git(self.token.as_deref());
        cmd.arg("-C").arg(dir);
        cmd
    }

    fn run(&self, dir: &Path, args: &[&str], what: &str) -> Result<String, String> {
        let out = self.git(dir).args(args).output().map_err(|e| format!("{what}: cannot run git: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        } else {
            let err = String::from_utf8_lossy(&out.stderr);
            Err(format!("{what}: {}", err.trim().lines().last().unwrap_or("failed")))
        }
    }

    /// Fetches the snapshot of `task`, checks it out and returns the worktree. Blocking.
    pub fn prepare(&self, task: &Task) -> Result<Prepared, String> {
        let project_lock = lock(&self.locks).entry(task.project.clone()).or_default().clone();
        let guard = project_lock.blocking_lock_owned();
        let dir = self.path_of(&task.project);
        let warm = dir.join("target").is_dir();
        let oid = task.snapshot.0.as_str();
        if oid.len() < 7 || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("`{oid}` is not a commit id"));
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if !dir.join(".git").exists() {
            self.run(&dir, &["init", "-q"], "git init")?;
        }

        let have = self.run(&dir, &["cat-file", "-e", &format!("{oid}^{{commit}}")], "cat-file").is_ok();
        let mut note = String::new();
        if have {
            note.push_str("snapshot already here");
        } else {
            let remote = self
                .remotes
                .get(&task.project)
                .cloned()
                .or_else(|| task.source.as_ref().map(|s| s.remote.clone()))
                .ok_or_else(|| {
                    format!("no remote to fetch the snapshot of `{}` from (the task names none)", task.project)
                })?;
            // The URL may come from the announcing device: only an encrypted one, never a helper that runs a program.
            check_remote_url(&remote).map_err(|e| format!("snapshot remote: {e}"))?;
            let wanted = task.source.as_ref().and_then(|s| s.refname.clone()).unwrap_or_else(|| oid.to_owned());
            self.run(&dir, &["fetch", "--no-tags", "--quiet", &remote, &wanted], "git fetch").or_else(|first| {
                // A server that serves no bare object ids: fetch every branch and session ref.
                self.run(
                    &dir,
                    &[
                        "fetch",
                        "--no-tags",
                        "--quiet",
                        &remote,
                        "+refs/heads/*:refs/taco-fetch/heads/*",
                        "+refs/taco/*:refs/taco-fetch/taco/*",
                    ],
                    "git fetch",
                )
                .map_err(|_| first)
            })?;
            self.run(&dir, &["cat-file", "-e", &format!("{oid}^{{commit}}")], "the fetch did not bring the snapshot")?;
            note.push_str("snapshot fetched");
        }
        let full = self.run(&dir, &["rev-parse", &format!("{oid}^{{commit}}")], "rev-parse")?;
        self.run(&dir, &["checkout", "--detach", "--force", "-q", &full], "git checkout")?;
        // Files an earlier run created; ignored files (target/) stay.
        self.run(&dir, &["clean", "-fdq", "-e", "/target"], "git clean")?;
        Ok(Prepared { path: dir, warm, note, _guard: guard })
    }
}

/// A `git` command that authenticates to HTTP remotes with `token`, if there is one.
pub fn authenticated_git(token: Option<&str>) -> Command {
    let mut cmd = Command::new("git");
    taco_exec::quiet(&mut cmd).env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
    if let Some(header) = token.and_then(|t| Auth::basic("taco", t.to_owned()).header()) {
        // Through the environment: arguments show up in process lists.
        cmd.env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "http.extraHeader")
            .env("GIT_CONFIG_VALUE_0", format!("Authorization: {header}"))
            .env("GIT_CONFIG_KEY_1", "credential.helper")
            .env("GIT_CONFIG_VALUE_1", "");
    }
    cmd
}

/// The commit id a ref of `remote` points at now, or `None` if the ref does not exist.
pub fn remote_ref(remote: &str, name: &str, token: Option<&str>) -> Result<Option<String>, String> {
    check_remote_url(remote).map_err(|e| format!("snapshot remote: {e}"))?;
    let out = authenticated_git(token)
        .args(["ls-remote", "--refs", remote, name])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git ls-remote: {}", err.trim().lines().last().unwrap_or("failed")));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text.lines().filter_map(|l| l.split_once('\t')).find(|(_, n)| *n == name).map(|(id, _)| id.to_owned()))
}
