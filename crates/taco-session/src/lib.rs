//! The session model, lease, snapshots, the `SessionStore` port and its git adapter (gix).
//!
//! A session is one user's working state in one repository. Exactly one device, the lease
//! holder, edits it at a time. State lives in hidden refs `refs/taco/<group>/...` (spec 6).
//! Patterns: State (lease), Memento (snapshot).
//!
//! The git adapter is not written yet. Its first test is the atomic push with
//! `--force-with-lease` to a Forgejo server (spec 15, open question 17.1).

use std::fmt;

/// The states of a lease (spec 6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseState {
    /// Nobody holds it.
    Released,
    /// This device holds it.
    Held,
    /// Another device took it over. This device is read-only until it forks.
    Cut,
    /// This device continued on its own `fork/<device>-<date>` branch.
    Forked,
}

/// One conditional update of a ref: it applies only if the ref currently holds `expected`
/// (`None` means the ref must not exist).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefUpdate {
    pub name: String,
    pub expected: Option<Vec<u8>>,
    pub new: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StoreError {
    /// A ref did not hold its expected value. Nothing was written.
    Conflict(String),
    Unavailable(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict(r) => write!(f, "ref {r} changed on the server"),
            Self::Unavailable(m) => write!(f, "session store unavailable: {m}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// Where session refs are kept (spec 6.3). The git adapter is the default. A store compatible
/// with S3 conditional writes is planned, so the trait has two implementations.
pub trait SessionStore {
    /// The value of a ref, or `None` if it does not exist.
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError>;

    /// Applies all updates together or none of them. This is how a snapshot and the lease are
    /// written in one step (spec 6.2).
    fn write(&self, updates: &[RefUpdate]) -> Result<(), StoreError>;

    /// The names of refs starting with `prefix`.
    fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError>;
}
