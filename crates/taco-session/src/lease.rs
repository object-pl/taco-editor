//! The lease (spec 6.2): who may write the session, as a document in `refs/taco/<group>/lease`
//! and as a state machine on each device.
//!
//! The document is signed by the device that wrote it. A document whose signature does not
//! verify against the group's device list (unknown, revoked or forged signer) is ignored: the
//! lease counts as free. Writing over it still names the ref's current value as the expected
//! one, so the server decides who wins.
//!
//! Older devices: `v` is the format version; a reader that does not know it ignores the document.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};

use crate::LeaseState;
use crate::crypto::{DeviceId, GroupCrypto};
use crate::git::{ObjectId, Snapshot};
use crate::session_doc::{ObjectMap, file_commit, read_file_commit};

/// What happens to a device's lease (State pattern). See [`LeaseState::on`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseEvent {
    /// The device wrote itself into the lease ref.
    Acquire,
    /// The device wrote the lease as released.
    Release,
    /// A write was refused and the lease ref shows another device.
    Supersede,
    /// The device chose to work on a `fork/` branch without the lease.
    StartFork,
    /// The cut device saved its work on a `fork/` branch.
    ForkSaved,
}

impl LeaseState {
    /// The next state, or `None` when the event does not apply in this state.
    ///
    /// ```text
    /// Released --Acquire--> Held --Release--> Released
    /// Held --Supersede--> Cut --ForkSaved--> Forked
    /// Released --StartFork--> Forked --Acquire--> Held
    /// Forked --Release--> Released
    /// ```
    pub fn on(self, event: LeaseEvent) -> Option<LeaseState> {
        use LeaseEvent::*;
        use LeaseState::*;
        match (self, event) {
            (Released, Acquire) => Some(Held),
            (Held, Release) => Some(Released),
            (Held, Supersede) => Some(Cut),
            (Cut, ForkSaved) => Some(Forked),
            (Released, StartFork) => Some(Forked),
            (Forked, Acquire) => Some(Held),
            (Forked, Release) => Some(Released),
            _ => None,
        }
    }

    /// True when edits are refused.
    pub fn is_read_only(self) -> bool {
        matches!(self, LeaseState::Cut)
    }
}

pub const FORMAT_VERSION: u32 = 1;
const FILE: &str = "lease.json";

/// The lease document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseDoc {
    pub v: u32,
    pub device: String,
    /// Bumped by every acquisition and takeover. A device that holds an older generation is cut.
    pub generation: u64,
    /// Counts the writes of one holder, so every write changes the ref even within one second.
    pub serial: u64,
    /// Unix seconds of this write.
    pub time: i64,
    /// False once the holder released it.
    pub held: bool,
    /// Unix seconds of the holder's last snapshot, for the "wait or take" screen.
    pub last_snapshot: Option<i64>,
    pub signature: String,
}

impl LeaseDoc {
    fn payload(&self) -> Vec<u8> {
        let snap = self.last_snapshot.map(|t| t.to_string()).unwrap_or_else(|| "-".into());
        format!(
            "taco-lease/1\n{}\n{}\n{}\n{}\n{}\n{}",
            self.device, self.generation, self.serial, self.time, self.held, snap
        )
        .into_bytes()
    }

    /// A signed document written by this device.
    pub fn new(
        crypto: &dyn GroupCrypto,
        generation: u64,
        serial: u64,
        time: i64,
        held: bool,
        last_snapshot: Option<i64>,
    ) -> Self {
        let mut doc = Self {
            v: FORMAT_VERSION,
            device: crypto.device().0.clone(),
            generation,
            serial,
            time,
            held,
            last_snapshot,
            signature: String::new(),
        };
        doc.signature = B64.encode(crypto.sign(&doc.payload()));
        doc
    }

    pub fn holder(&self) -> DeviceId {
        DeviceId(self.device.clone())
    }

    /// The commit that stores the document, with its objects.
    pub fn to_commit(&self) -> Snapshot {
        let json = serde_json::to_vec(self).expect("a lease document serialises");
        file_commit(FILE, json, self.time, "taco lease")
    }

    /// Reads and verifies the lease commit `tip`. `None` when the commit is not in `objects`, the
    /// version is unknown, or the signature does not verify.
    pub fn from_commit(crypto: &dyn GroupCrypto, objects: &ObjectMap, tip: ObjectId) -> Option<Self> {
        let doc: Self = serde_json::from_slice(&read_file_commit(objects, tip, FILE)?).ok()?;
        if doc.v != FORMAT_VERSION {
            return None;
        }
        let signature = B64.decode(&doc.signature).ok()?;
        crypto.verify(&doc.holder(), &doc.payload(), &signature).then_some(doc)
    }
}

/// The lease ref as read from the remote: its raw value, which is what a conditional write
/// must name, and the document when it is valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseRead {
    pub value: Option<ObjectId>,
    pub doc: Option<LeaseDoc>,
}

impl LeaseRead {
    /// Nobody can write under this lease: absent, ignored, or released.
    pub fn is_free(&self) -> bool {
        self.doc.as_ref().is_none_or(|d| !d.held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use LeaseEvent::*;
    use LeaseState::*;

    #[test]
    fn transitions() {
        assert_eq!(LeaseState::Released.on(Acquire), Some(Held));
        assert_eq!(Held.on(LeaseEvent::Release), Some(LeaseState::Released));
        assert_eq!(Held.on(Supersede), Some(Cut));
        assert_eq!(Cut.on(ForkSaved), Some(Forked));
        assert_eq!(LeaseState::Released.on(StartFork), Some(Forked));
        assert_eq!(Forked.on(Acquire), Some(Held));
        assert_eq!(Forked.on(LeaseEvent::Release), Some(LeaseState::Released));
    }

    #[test]
    fn everything_else_is_refused() {
        let all_states = [LeaseState::Released, Held, Cut, Forked];
        let all_events = [Acquire, LeaseEvent::Release, Supersede, StartFork, ForkSaved];
        let allowed = [
            (LeaseState::Released, Acquire),
            (Held, LeaseEvent::Release),
            (Held, Supersede),
            (Cut, ForkSaved),
            (Released, StartFork),
            (Forked, Acquire),
            (Forked, LeaseEvent::Release),
        ];
        for s in all_states {
            for e in all_events {
                assert_eq!(s.on(e).is_some(), allowed.contains(&(s, e)), "{s:?} + {e:?}");
            }
        }
        assert!(Cut.is_read_only() && !Held.is_read_only() && !Forked.is_read_only());
    }
}
