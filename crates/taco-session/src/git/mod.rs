//! Git adapters of the session store (decision D2).
//!
//! * [`HttpStore`] speaks smart HTTP itself: it builds the pack, sends one receive-pack
//!   request with `atomic` and an expected old value per ref, and judges the answer as a whole.
//!   It needs no git binary, so it is the one the Android tablet uses.
//! * [`GitCliStore`] shells out to `git push --atomic --force-with-lease=...` for desktop
//!   machines.
//!
//! Both keep the same contract: `write` changes every ref or none, and any `ng` line, protocol
//! error or non-zero exit is a failed write.

mod cli;
#[cfg(not(target_arch = "wasm32"))]
mod http;
mod object;
mod pack;
pub mod protocol;
mod remote_url;
mod unpack;

use std::fmt;

use base64::Engine;

use crate::{RefUpdate, SessionStore, StoreError};

pub use cli::GitCliStore;
#[cfg(not(target_arch = "wasm32"))]
pub use http::HttpStore;
pub use object::{
    CommitInfo, Kind, MODE_DIR, MODE_EXEC, MODE_FILE, Object, ObjectId, Snapshot, TreeEntry, build_commit,
    build_snapshot, build_tree, parse_commit, parse_tree,
};
pub use pack::build_pack;
pub use remote_url::check_remote_url;
pub use unpack::{apply_delta, parse_pack};

/// A session store backed by a git remote. Objects are staged first, then a `write` of refs
/// that point at them sends them along. Staged objects stay staged after a failed write, so
/// the caller can retry (the offline queue of phase 6) and drop them with [`clear_staged`].
///
/// [`clear_staged`]: GitSessionStore::clear_staged
pub trait GitSessionStore: SessionStore {
    /// Adds objects to send with the next `write`.
    fn stage(&self, objects: &[Object]) -> Result<(), StoreError>;

    /// Forgets staged objects.
    fn clear_staged(&self);

    /// Downloads what the named refs point at now, with every object they reach except those
    /// reachable from `have`. A ref that does not exist is an error. The tips come back with the
    /// objects, so the caller sees the values the objects belong to.
    fn fetch(&self, refs: &[String], have: &[ObjectId]) -> Result<Fetched, StoreError>;
}

/// The answer to [`GitSessionStore::fetch`].
#[derive(Debug, Default)]
pub struct Fetched {
    pub tips: Vec<(String, ObjectId)>,
    pub objects: Vec<Object>,
}

impl Fetched {
    pub fn tip(&self, name: &str) -> Option<ObjectId> {
        self.tips.iter().find(|(n, _)| n == name).map(|(_, id)| *id)
    }
}

/// Credentials for an HTTPS remote.
#[derive(Clone, Default)]
pub enum Auth {
    #[default]
    None,
    /// HTTP Basic. A GitHub token goes in `password` with any `user`.
    Basic { user: String, password: String },
}

impl Auth {
    pub fn basic(user: impl Into<String>, password: impl Into<String>) -> Self {
        Auth::Basic { user: user.into(), password: password.into() }
    }

    /// The value of the `Authorization` header, if there are credentials.
    pub fn header(&self) -> Option<String> {
        match self {
            Auth::None => None,
            Auth::Basic { user, password } => {
                let raw = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
                Some(format!("Basic {raw}"))
            }
        }
    }
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Auth::None => f.write_str("Auth::None"),
            Auth::Basic { user, .. } => write!(f, "Auth::Basic {{ user: {user:?}, password: [REDACTED_SECRET] }}"),
        }
    }
}

/// Checks the request and turns it into protocol commands.
pub(crate) fn commands_for(updates: &[RefUpdate]) -> Result<Vec<protocol::Command>, StoreError> {
    if updates.is_empty() {
        return Err(StoreError::Invalid("no updates".into()));
    }
    let mut commands: Vec<protocol::Command> = Vec::new();
    for u in updates {
        check_ref_name(&u.name)?;
        if commands.iter().any(|c| c.name == u.name) {
            return Err(StoreError::Invalid(format!("ref {} appears twice", u.name)));
        }
        let id = |bytes: &Option<Vec<u8>>| match bytes {
            None => Ok(ObjectId::ZERO),
            Some(b) => ObjectId::from_bytes(b)
                .filter(|id| !id.is_zero())
                .ok_or_else(|| StoreError::Invalid(format!("value of {} is not a 20-byte object id", u.name))),
        };
        let (old, new) = (id(&u.expected)?, id(&u.new)?);
        if old.is_zero() && new.is_zero() {
            return Err(StoreError::Invalid(format!("{} is neither created nor deleted", u.name)));
        }
        commands.push(protocol::Command { name: u.name.clone(), old, new });
    }
    Ok(commands)
}

/// The rules of `git check-ref-format` that matter for hidden refs, stricter where cheap.
pub(crate) fn check_ref_name(name: &str) -> Result<(), StoreError> {
    let bad = !name.starts_with("refs/")
        || name.ends_with('/')
        || name.ends_with('.')
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name.split('/').any(|c| c.is_empty() || c.starts_with('.') || c.ends_with(".lock"))
        || name.bytes().any(|b| b <= 0x20 || b == 0x7f || b"~^:?*[\\".contains(&b));
    if bad { Err(StoreError::Invalid(format!("ref name {name:?}"))) } else { Ok(()) }
}

/// After a failed push: the first ref whose current value is not the expected one, if any.
/// That makes the failure a `Conflict`; otherwise the server refused for another reason.
pub(crate) fn find_conflict(updates: &[RefUpdate], current: impl Fn(&str) -> Option<ObjectId>) -> Option<String> {
    updates.iter().find_map(|u| {
        let now = current(&u.name);
        let expected = u.expected.as_deref().and_then(ObjectId::from_bytes);
        (now != expected).then(|| u.name.clone())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_names() {
        for ok in ["refs/taco/g/lease", "refs/taco/g/wip/main", "refs/taco/g/fork/dev-2026-11-30"] {
            assert!(check_ref_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "taco/g",
            "refs/taco/g/",
            "refs/taco//g",
            "refs/taco/../g",
            "refs/taco/g x",
            "refs/taco/g.lock",
            "refs/taco/.g",
            "refs/taco/g~1",
            "refs/taco/g*",
            "refs/taco/g\\x",
            "refs/taco/g@{1}",
        ] {
            assert!(check_ref_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn commands_are_checked() {
        let id = vec![1u8; 20];
        assert!(commands_for(&[]).is_err());
        assert!(commands_for(&[RefUpdate::create("refs/taco/a", vec![1; 5])]).is_err());
        assert!(
            commands_for(&[RefUpdate::create("refs/taco/a", id.clone()), RefUpdate::create("refs/taco/a", id.clone())])
                .is_err()
        );
        let c = commands_for(&[RefUpdate::delete("refs/taco/a", id.clone())]).unwrap();
        assert!(c[0].new.is_zero() && !c[0].old.is_zero());
    }

    #[test]
    fn auth_debug_hides_the_password() {
        let shown = format!("{:?}", Auth::basic("u", "hunter2"));
        assert!(!shown.contains("hunter2"));
    }
}
