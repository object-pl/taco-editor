//! A hint about which physical machine a device key lives on.
//!
//! A device that reinstalls Taco, or whose data was cleared, gets a new device key and joins its
//! group again as a stranger. The old entry stays in the list as a device that is never online. To
//! let the introducer notice this, the joining device sends a [`MachineHint`]: a hash of an
//! identifier the platform keeps across reinstalls (the Android ID, the Windows `MachineGuid`,
//! `/etc/machine-id`) together with the group id. The raw identifier never leaves the device, and
//! because the group id is part of the hash, the same machine has a different hint in every group.
//!
//! The hint is a hint. It proves nothing and authorizes nothing: it only makes the introducer ask
//! whether an earlier entry is the same device. The introducer decides, and the decision is an
//! ordinary revocation by an admitted device.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::keys::GroupId;

const CONTEXT: &[u8] = b"taco/machine-hint/1";

/// The keyed hash of a machine identifier in one group.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MachineHint([u8; 32]);

impl MachineHint {
    /// The hint of `raw` in `group`. `raw` is trimmed and lower-cased first, so the same identifier
    /// written with another case gives the same hint. `None` when nothing is left of it.
    pub fn derive(group: &GroupId, raw: &str) -> Option<Self> {
        let raw = raw.trim().to_lowercase();
        if raw.is_empty() {
            return None;
        }
        let mut hash = Sha256::new();
        hash.update(CONTEXT);
        hash.update(group.as_bytes());
        hash.update((raw.len() as u64).to_be_bytes());
        hash.update(raw.as_bytes());
        Some(Self(hash.finalize().into()))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl std::fmt::Debug for MachineHint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MachineHint({:02x}{:02x}..)", self.0[0], self.0[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::RecoveryKey as GroupKey;

    #[test]
    fn a_hint_is_stable_and_differs_per_group() {
        let (a, b) = (GroupKey::generate().id(), GroupKey::generate().id());
        let raw = "fake-machine-0001";
        assert_eq!(MachineHint::derive(&a, raw), MachineHint::derive(&a, raw));
        assert_ne!(MachineHint::derive(&a, raw), MachineHint::derive(&b, raw));
        assert_ne!(MachineHint::derive(&a, raw), MachineHint::derive(&a, "fake-machine-0002"));
    }

    #[test]
    fn case_and_surrounding_space_do_not_matter_and_nothing_gives_no_hint() {
        let a = GroupKey::generate().id();
        assert_eq!(MachineHint::derive(&a, " FAKE-ID\n"), MachineHint::derive(&a, "fake-id"));
        assert_eq!(MachineHint::derive(&a, "  \n"), None);
    }

    #[test]
    fn the_hint_does_not_contain_the_raw_value() {
        let a = GroupKey::generate().id();
        let raw = "fake-machine-0001";
        let hint = MachineHint::derive(&a, raw).unwrap();
        assert!(!hint.as_bytes().windows(raw.len()).any(|w| w == raw.as_bytes()));
        assert!(!format!("{hint:?}").contains(raw));
    }
}
