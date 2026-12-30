//! The shared view of the group that a node checks before it talks to a device.

use std::sync::{Arc, RwLock};

use taco_identity::{DeviceId, GroupState, IdentityError};
use tokio::sync::watch;

/// A clonable handle on the current [`GroupState`]. The server asks it on every connection
/// and every request, so a removal takes effect for connections that are already open.
/// Every change that alters the state is counted, and [`changes`](Self::changes) follows the
/// count: the server closes the open connections of a device that is no longer admitted, and the
/// node forgets what gossip said about it.
#[derive(Clone)]
pub struct Membership {
    state: Arc<RwLock<GroupState>>,
    changed: Arc<watch::Sender<u64>>,
}

impl Membership {
    pub fn new(state: GroupState) -> Self {
        Self { state: Arc::new(RwLock::new(state)), changed: Arc::new(watch::Sender::new(0)) }
    }

    pub fn admits(&self, device: &DeviceId) -> bool {
        self.state.read().expect("group state lock").admits(device)
    }

    /// A copy of the current state, for saving or for answering a pairing.
    pub fn snapshot(&self) -> GroupState {
        self.state.read().expect("group state lock").clone()
    }

    /// Changes the state in place, for example to add or remove a device. The followers of
    /// [`changes`](Self::changes) are told when the encoded state differs afterwards.
    pub fn update<R>(&self, change: impl FnOnce(&mut GroupState) -> R) -> R {
        let (result, differs) = {
            let mut state = self.state.write().expect("group state lock");
            let before = state.to_bytes().ok();
            let result = change(&mut state);
            (result, state.to_bytes().ok() != before)
        };
        if differs {
            self.changed.send_modify(|n| *n += 1);
        }
        result
    }

    /// Takes in a state received from a peer. Nothing changes if it does not verify.
    pub fn merge(&self, other: &GroupState) -> Result<(), IdentityError> {
        self.update(|state| state.merge(other))
    }

    /// Takes in a state as it came over the network, checking each item it keeps. Returns
    /// whether anything changed.
    pub fn merge_bytes(&self, bytes: &[u8]) -> Result<bool, IdentityError> {
        self.update(|state| state.merge_bytes(bytes))
    }

    /// Follows the changes: the receiver sees a new value after every change of the state.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use taco_identity::{DeviceKey, RecoveryKey};

    use super::*;

    #[test]
    fn removal_is_seen_through_every_clone() {
        let code = RecoveryKey::generate();
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let mut state = GroupState::create(&code, &a, "a", 1).unwrap();
        state.add_device(&a, b.id(), "b", 2).unwrap();
        let membership = Membership::new(state);
        let seen_by_server = membership.clone();
        assert!(seen_by_server.admits(&b.id()));
        membership.update(|s| s.remove_with_code(&code, &[b.id()], 3)).unwrap();
        assert!(!seen_by_server.admits(&b.id()));
    }

    #[test]
    fn a_change_is_announced_and_a_merge_that_brings_nothing_is_not() {
        let code = RecoveryKey::generate();
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let mut state = GroupState::create(&code, &a, "a", 1).unwrap();
        state.add_device(&a, b.id(), "b", 2).unwrap();
        let membership = Membership::new(state.clone());
        let mut changes = membership.changes();
        membership.merge(&state).unwrap();
        assert!(!membership.merge_bytes(&state.to_bytes().unwrap()).unwrap());
        assert!(!changes.has_changed().unwrap(), "the same state again is no change");
        membership.clone().update(|s| s.remove_with_code(&code, &[b.id()], 3)).unwrap();
        assert!(changes.has_changed().unwrap());
        changes.mark_unchanged();
        let _ = membership.update(|s| s.remove_with_code(&RecoveryKey::generate(), &[a.id()], 4));
        assert!(!changes.has_changed().unwrap(), "a refused change is no change");
    }
}
