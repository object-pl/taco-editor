//! One git worktree and one branch `agent/<name>` per agent, so several agents in one
//! repository never share working files (spec 9). The work is done through the `git` command
//! line, which every node already has.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{AgentError, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub name: String,
    pub path: PathBuf,
    pub branch: String,
}

/// Creates, lists and removes the worktrees of one repository under one directory.
#[derive(Clone, Debug)]
pub struct WorktreeManager {
    repo: PathBuf,
    root: PathBuf,
}

pub fn branch_of(name: &str) -> String {
    format!("agent/{name}")
}

/// Letters, digits, `.`, `_` and `-`; not empty, at most 64 characters, no leading `.` or `-`,
/// no `..`, and nothing git would refuse in a branch name.
pub fn validate_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with(['.', '-'])
        && !name.contains("..")
        && !name.ends_with(".lock")
        && !name.ends_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok { Ok(()) } else { Err(AgentError::BadName(name.to_owned())) }
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args).env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = command.output()?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(AgentError::Git { args: args.join(" "), stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned() })
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.trim_end_matches('/').to_owned();
        if cfg!(windows) { s.to_ascii_lowercase() } else { s }
    };
    norm(a) == norm(b)
}

impl WorktreeManager {
    /// `repo` is any directory of the repository, `root` the directory that will hold one
    /// subdirectory per agent. `root` should lie outside the repository's working files.
    pub fn new(repo: impl Into<PathBuf>, root: impl Into<PathBuf>) -> Self {
        Self { repo: repo.into(), root: root.into() }
    }

    pub fn path_of(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// The worktree of agent `name`. It is created from `base` (a branch, tag or commit) when
    /// it does not exist. An existing worktree on `agent/<name>` is reused as it is, with the
    /// agent's earlier work in it; a leftover branch without a worktree is checked out again.
    pub fn create(&self, name: &str, base: &str) -> Result<Worktree> {
        validate_name(name)?;
        let branch = branch_of(name);
        let path = self.path_of(name);
        if let Some(existing) = self.list()?.into_iter().find(|w| w.name == name && same_path(&w.path, &path)) {
            return Ok(existing);
        }
        std::fs::create_dir_all(&self.root)?;
        let path_str = path.to_string_lossy().into_owned();
        let branch_exists =
            git(&self.repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok();
        if branch_exists {
            git(&self.repo, &["worktree", "add", &path_str, &branch])?;
        } else {
            git(&self.repo, &["worktree", "add", "-b", &branch, &path_str, base])?;
        }
        Ok(Worktree { name: name.to_owned(), path: std::path::absolute(&path)?, branch })
    }

    /// The worktrees on an `agent/` branch, whoever made them.
    pub fn list(&self) -> Result<Vec<Worktree>> {
        let text = git(&self.repo, &["worktree", "list", "--porcelain"])?;
        let mut out = Vec::new();
        let mut path: Option<PathBuf> = None;
        for line in text.lines().chain(std::iter::once("")) {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(p));
            } else if let Some(b) = line.strip_prefix("branch refs/heads/agent/")
                && let Some(p) = path.clone()
            {
                out.push(Worktree { name: b.to_owned(), path: p, branch: branch_of(b) });
            }
        }
        Ok(out)
    }

    /// Removes the worktree directory. The branch stays unless `delete_branch` is set, because
    /// it holds the agent's work until someone has reviewed it. Uncommitted changes in the
    /// worktree are discarded, so the caller commits or reviews first.
    pub fn remove(&self, name: &str, delete_branch: bool) -> Result<()> {
        validate_name(name)?;
        let path = self.path_of(name);
        git(&self.repo, &["worktree", "remove", "--force", &path.to_string_lossy()])?;
        if delete_branch {
            git(&self.repo, &["branch", "-D", &branch_of(name)])?;
        }
        Ok(())
    }

    /// Forgets worktrees whose directories are gone.
    pub fn prune(&self) -> Result<()> {
        git(&self.repo, &["worktree", "prune"]).map(|_| ())
    }
}

/// The files that differ from the last commit in a worktree: modified, added, deleted,
/// renamed (the new name) and untracked ones. Paths are relative and use `/`.
pub fn changed_files(worktree: &Path) -> Result<Vec<String>> {
    let text = git(worktree, &["--no-optional-locks", "status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
    let mut entries = text.split('\0').filter(|e| !e.is_empty());
    let mut out = Vec::new();
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let (status, path) = entry.split_at(3);
        // In -z output a rename or copy is followed by the old path as its own entry.
        if status.starts_with(['R', 'C']) || status[1..].starts_with(['R', 'C']) {
            entries.next();
        }
        out.push(path.to_owned());
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked() {
        for good in ["claude", "claude-2", "a.b_c", "X1"] {
            assert!(validate_name(good).is_ok(), "{good}");
        }
        for bad in ["", ".hidden", "-x", "a/b", "a\\b", "a..b", "x.lock", "a b", "a~1", "end.", "é", &"x".repeat(65)] {
            assert!(validate_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn paths_compare_across_separators() {
        assert!(same_path(Path::new("C:/a/b/"), Path::new("C:\\a\\b")));
        assert!(same_path(Path::new("/a/b"), Path::new("/a/b/")));
        assert!(!same_path(Path::new("/a/b"), Path::new("/a/c")));
    }
}
