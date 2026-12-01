//! Which remote the session store uses (spec 6.3).
//!
//! When the user is the only writer, the session refs live in the project repository. When
//! others write to it, they live in a private session repository of the user, because a
//! collaborator with write access can delete anybody's refs and snapshots are not encrypted in
//! stage 1. This module holds that choice as configuration; the UI offers to create the private
//! repository, and passes its address in `private`.

use std::path::PathBuf;

#[cfg(not(target_arch = "wasm32"))]
use crate::git::HttpStore;
use crate::git::{Auth, GitCliStore, GitSessionStore};
use crate::local::WriterReport;
use crate::{SessionError, StoreError};

/// Which adapter talks to a remote (decision D2).
#[derive(Clone, Debug)]
pub enum Adapter {
    /// Smart HTTP written by hand. Needs no git binary: the tablet.
    Http,
    /// `git` as a subprocess, with the objects staged in `git_dir`: desktop machines.
    GitCli { git_dir: PathBuf },
}

/// A git remote that can hold session refs.
#[derive(Clone, Debug)]
pub struct RemoteSpec {
    pub url: String,
    pub auth: Auth,
    pub adapter: Adapter,
}

impl RemoteSpec {
    pub fn http(url: impl Into<String>, auth: Auth) -> Self {
        Self { url: url.into(), auth, adapter: Adapter::Http }
    }

    pub fn git_cli(url: impl Into<String>, auth: Auth, git_dir: impl Into<PathBuf>) -> Self {
        Self { url: url.into(), auth, adapter: Adapter::GitCli { git_dir: git_dir.into() } }
    }

    /// Creates the store for this remote.
    pub fn open(&self) -> Result<Box<dyn GitSessionStore + Send>, StoreError> {
        Ok(match &self.adapter {
            #[cfg(not(target_arch = "wasm32"))]
            Adapter::Http => Box::new(HttpStore::new(self.url.clone(), self.auth.clone())),
            #[cfg(target_arch = "wasm32")]
            Adapter::Http => return Err(StoreError::Unavailable("smart HTTP is not built into the browser".into())),
            Adapter::GitCli { git_dir } => Box::new(GitCliStore::new(self.url.clone(), self.auth.clone(), git_dir)?),
        })
    }
}

/// Where the session refs live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    InProject,
    Private,
}

/// The remotes a session may use.
#[derive(Clone, Debug)]
pub struct SessionRemotes {
    pub project: RemoteSpec,
    /// The user's private session repository, if one exists.
    pub private: Option<RemoteSpec>,
    /// Use the private repository even when the user is the only writer.
    pub prefer_private: bool,
}

impl SessionRemotes {
    /// The remote for this repository, given who has written to it. Others writing and no
    /// private repository gives [`SessionError::PrivateRepoRequired`], which is the cue for the
    /// UI to offer creating one.
    pub fn choose(&self, writers: &WriterReport) -> Result<(Placement, &RemoteSpec), SessionError> {
        match (&self.private, writers.has_others() || self.prefer_private) {
            (Some(private), true) => Ok((Placement::Private, private)),
            (None, true) if writers.has_others() => {
                Err(SessionError::PrivateRepoRequired { others: writers.others.keys().cloned().collect() })
            }
            _ => Ok((Placement::InProject, &self.project)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remotes(private: bool, prefer: bool) -> SessionRemotes {
        SessionRemotes {
            project: RemoteSpec::http("https://example.invalid/p.git", Auth::None),
            private: private.then(|| RemoteSpec::http("https://example.invalid/private.git", Auth::None)),
            prefer_private: prefer,
        }
    }

    fn writers(others: &[&str]) -> WriterReport {
        WriterReport { own: 3, others: others.iter().map(|e| (e.to_string(), 1)).collect() }
    }

    #[test]
    fn the_only_writer_uses_the_project_repository() {
        let r = remotes(false, false);
        assert_eq!(r.choose(&writers(&[])).unwrap().0, Placement::InProject);
        let r = remotes(true, false);
        assert_eq!(r.choose(&writers(&[])).unwrap().0, Placement::InProject);
    }

    #[test]
    fn others_writing_move_the_session_to_the_private_repository() {
        let r = remotes(true, false);
        let (p, spec) = r.choose(&writers(&["b@example.invalid"])).unwrap();
        assert_eq!(p, Placement::Private);
        assert!(spec.url.ends_with("private.git"));
    }

    #[test]
    fn others_writing_without_a_private_repository_is_an_error() {
        let r = remotes(false, false);
        let e = r.choose(&writers(&["b@example.invalid", "c@example.invalid"])).unwrap_err();
        assert_eq!(
            e,
            SessionError::PrivateRepoRequired { others: vec!["b@example.invalid".into(), "c@example.invalid".into()] }
        );
    }

    #[test]
    fn the_user_may_prefer_the_private_repository() {
        assert_eq!(remotes(true, true).choose(&writers(&[])).unwrap().0, Placement::Private);
        // Preferring without having one falls back to the project repository.
        assert_eq!(remotes(false, true).choose(&writers(&[])).unwrap().0, Placement::InProject);
    }
}
