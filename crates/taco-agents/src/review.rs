//! Reviewing what an agent did: its branch against the point it started from, file by file, and
//! taking the work into the user's branch (spec 9). All of it is the `git` command line on the
//! node, in the agent's worktree and in the repository the worktree belongs to.
//!
//! The base is the merge base of the agent's branch and the branch checked out in the
//! repository, so a worktree that was reused after the user's branch moved on still shows only
//! the agent's own work. The review includes what the agent has not committed: the worktree is
//! staged first (`git add -A`, which only touches the agent's own index), and the sides of a
//! file are the base commit and the staged version.
//!
//! Accepting is a merge with a merge commit into the checked-out branch of the repository, after
//! the agent's work is committed on its branch. It refuses when the repository has uncommitted
//! changes to tracked files and aborts the merge when it conflicts, so a failed accept changes
//! nothing. Rejecting is doing nothing: the branch keeps the work.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{AgentError, Result};
use crate::worktree::git;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFile {
    pub path: String,
    pub kind: ChangeKind,
}

/// The files of a review and what they are compared with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSummary {
    /// The branch the agent's work would be merged into.
    pub into: String,
    /// The merge base, abbreviated.
    pub base: String,
    pub branch: String,
    pub files: Vec<ReviewFile>,
}

/// The two sides of one file. `None` is a file that does not exist on that side.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sides {
    pub old: Option<String>,
    pub new: Option<String>,
}

/// What an accepted review came to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accepted {
    pub into: String,
    /// The merge commit (abbreviated), or the branch's tip when it was merged as a fast-forward.
    pub commit: String,
    pub files: usize,
}

pub(crate) fn identity_args(dir: &Path) -> Vec<String> {
    let has = |key: &str| git(dir, &["config", "--get", key]).is_ok_and(|v| !v.trim().is_empty());
    let mut out = Vec::new();
    if !has("user.name") {
        out.extend(["-c".to_owned(), "user.name=Taco".to_owned()]);
    }
    if !has("user.email") {
        out.extend(["-c".to_owned(), "user.email=taco@localhost".to_owned()]);
    }
    out.extend(["-c".to_owned(), "commit.gpgsign=false".to_owned()]);
    out
}

pub(crate) fn git_as(dir: &Path, identity: &[String], args: &[&str]) -> Result<String> {
    let mut all: Vec<&str> = identity.iter().map(String::as_str).collect();
    all.extend_from_slice(args);
    git(dir, &all)
}

/// The branch checked out in `repo`; an error when HEAD is detached.
pub fn current_branch(repo: &Path) -> Result<String> {
    let name = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim().to_owned();
    if name == "HEAD" || name.is_empty() {
        return Err(AgentError::Protocol("the repository has no branch checked out (detached HEAD)".into()));
    }
    Ok(name)
}

fn merge_base(repo: &Path, branch: &str) -> Result<(String, String)> {
    let into = current_branch(repo)?;
    let base = git(repo, &["merge-base", &into, branch])?.trim().to_owned();
    Ok((into, base))
}

/// The files the agent's work changes against the base, with the worktree staged first.
pub fn summary(repo: &Path, worktree: &Path, branch: &str) -> Result<ReviewSummary> {
    git(worktree, &["add", "-A"])?;
    let (into, base) = merge_base(repo, branch)?;
    let out = git(worktree, &["diff", "--cached", "--name-status", "-z", "--no-renames", &base])?;
    let mut parts = out.split('\0').filter(|p| !p.is_empty());
    let mut files = Vec::new();
    while let (Some(status), Some(path)) = (parts.next(), parts.next()) {
        let kind = match status.chars().next() {
            Some('A') => ChangeKind::Added,
            Some('D') => ChangeKind::Deleted,
            _ => ChangeKind::Modified,
        };
        files.push(ReviewFile { path: path.to_owned(), kind });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(ReviewSummary { into, base: base.chars().take(8).collect(), branch: branch.to_owned(), files })
}

fn show(dir: &Path, spec: &str) -> Option<String> {
    git(dir, &["show", spec]).ok()
}

/// The base and the agent's version of one file.
pub fn sides(repo: &Path, worktree: &Path, branch: &str, path: &str) -> Result<Sides> {
    if path.starts_with('/') || path.split('/').any(|p| p == "..") {
        return Err(AgentError::Protocol(format!("`{path}` is not a path inside the repository")));
    }
    git(worktree, &["add", "-A"])?;
    let (_, base) = merge_base(repo, branch)?;
    Ok(Sides { old: show(worktree, &format!("{base}:{path}")), new: show(worktree, &format!(":{path}")) })
}

/// Commits the agent's work on its branch (when there is any) and merges the branch into the
/// branch checked out in `repo`.
pub fn accept(repo: &Path, worktree: &Path, branch: &str, message: &str) -> Result<Accepted> {
    let identity = identity_args(repo);
    let before = summary(repo, worktree, branch)?;
    if before.files.is_empty() {
        return Err(AgentError::Protocol(format!("{branch} has no changes against {}", before.into)));
    }
    let dirty = git(repo, &["status", "--porcelain", "--untracked-files=no"])?;
    if !dirty.trim().is_empty() {
        return Err(AgentError::Protocol(format!(
            "{} has uncommitted changes to tracked files; commit or stash them before accepting",
            before.into
        )));
    }
    let staged = git(worktree, &["diff", "--cached", "--quiet", "HEAD"]).is_err();
    if staged {
        git_as(worktree, &identity, &["commit", "-q", "-m", message])?;
    }
    let merge_message = format!("Merge {branch} into {}", before.into);
    if let Err(e) = git_as(repo, &identity, &["merge", "--no-ff", "-q", "-m", &merge_message, branch]) {
        let _ = git(repo, &["merge", "--abort"]);
        return Err(match e {
            AgentError::Git { stderr, .. } => {
                AgentError::Protocol(format!("merging {branch} into {} failed and was undone: {stderr}", before.into))
            }
            other => other,
        });
    }
    let commit = git(repo, &["rev-parse", "--short=8", "HEAD"])?.trim().to_owned();
    Ok(Accepted { into: before.into, commit, files: before.files.len() })
}
