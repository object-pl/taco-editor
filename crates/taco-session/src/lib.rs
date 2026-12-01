//! The session model, lease, snapshots, the `SessionStore` port and its git adapter (gix).
//!
//! A session is one user's working state in one repository. Exactly one device, the lease
//! holder, edits it at a time. State lives in hidden refs `refs/taco/<group>/...` (spec 6).
//! Patterns: State (lease), Memento (snapshot).
//!
//! The git adapters live in [`git`]: one that speaks smart HTTP itself and needs no git
//! binary (the tablet), and one that shells out to `git` (desktop machines). See
//! `docs/push-spike.md` for why gix is not used for the push.

pub mod clock;
pub mod config;
pub mod coordinator;
pub mod crypto;
pub mod eol;
pub mod git;
pub mod identity;
pub mod lease;
pub mod local;
pub mod policy;
pub mod session_doc;
pub mod snapshot;
pub mod status;

pub use clock::{Clock, ManualClock, SystemClock};
pub use coordinator::{Coordinator, OpenOutcome, RestoredSession, Settings, SnapshotInfo};
pub use crypto::{CryptoError, DeviceId, GroupCrypto};
pub use identity::IdentityCrypto;
pub use policy::{EventsOnly, IdleDebounce, LifecycleEvent, SnapshotPolicy};
pub use session_doc::{UiState, UiTab};
pub use status::{BusyInfo, Changes, Status, StatusEvent};

/// What a session call can fail with.
#[derive(Debug, PartialEq, Eq)]
pub enum SessionError {
    Store(StoreError),
    /// The device does not hold the lease, so it may not write.
    ReadOnly(LeaseState),
    /// The session is not open on this device.
    NotOpen,
    /// `take_over` without a `Busy` answer from `open` before it.
    NotBusy,
    /// The project repository or the working tree could not be read.
    Local(String),
    Crypto(String),
    /// Other people write to the repository, and no private session repository is configured
    /// (spec 6.3). Snapshots are not encrypted, so they must not go there.
    PrivateRepoRequired {
        others: Vec<String>,
    },
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "{e}"),
            Self::ReadOnly(s) => write!(f, "the session is read-only (lease state {s:?})"),
            Self::NotOpen => f.write_str("the session is not open"),
            Self::NotBusy => f.write_str("there is no session held elsewhere to take over"),
            Self::Local(m) => write!(f, "local repository: {m}"),
            Self::Crypto(m) => write!(f, "crypto: {m}"),
            Self::PrivateRepoRequired { others } => {
                write!(
                    f,
                    "{} other writer(s) in the repository: a private session repository is required",
                    others.len()
                )
            }
        }
    }
}

impl std::error::Error for SessionError {}

impl From<StoreError> for SessionError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<CryptoError> for SessionError {
    fn from(e: CryptoError) -> Self {
        Self::Crypto(e.0)
    }
}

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
/// (`None` means the ref must not exist). `new` is the value to set, `None` deletes the ref.
///
/// Values are opaque bytes to the trait. The git adapters use the raw 20 bytes of a SHA-1
/// object id (see [`git::ObjectId`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefUpdate {
    pub name: String,
    pub expected: Option<Vec<u8>>,
    pub new: Option<Vec<u8>>,
}

impl RefUpdate {
    /// Creates a ref that must not exist yet.
    pub fn create(name: impl Into<String>, new: Vec<u8>) -> Self {
        Self { name: name.into(), expected: None, new: Some(new) }
    }

    /// Moves a ref from `expected` to `new`, whatever the relation of the two values is.
    pub fn update(name: impl Into<String>, expected: Vec<u8>, new: Vec<u8>) -> Self {
        Self { name: name.into(), expected: Some(expected), new: Some(new) }
    }

    /// Deletes a ref that holds `expected`.
    pub fn delete(name: impl Into<String>, expected: Vec<u8>) -> Self {
        Self { name: name.into(), expected: Some(expected), new: None }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum StoreError {
    /// A ref did not hold its expected value. Nothing was written.
    Conflict(String),
    /// The server or the transport failed, or the server refused the push for another
    /// reason (`ng`, a protocol error). Nothing is known to be written: the caller may retry.
    Unavailable(String),
    /// The request itself is malformed (ref name, value length, path in a snapshot).
    Invalid(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict(r) => write!(f, "ref {r} changed on the server"),
            Self::Unavailable(m) => write!(f, "session store unavailable: {m}"),
            Self::Invalid(m) => write!(f, "invalid request: {m}"),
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
