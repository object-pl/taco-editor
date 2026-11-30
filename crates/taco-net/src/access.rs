//! The shared view of the group that a node checks before it talks to a device.

use std::sync::{Arc, RwLock};

use taco_identity::{DeviceId, GroupState, IdentityError};

/// A clonable handle on the current [`GroupState`]. The server asks it on every connection
/// and every request, so a revocation takes effect for connections that are already open.
#[derive(Clone)]
pub struct Membership(Arc<RwLock<GroupState>>);

impl Membership {
    pub fn new(state: GroupState) -> Self {
        Self(Arc::new(RwLock::new(state)))
    }

    pub fn admits(&self, device: &DeviceId) -> bool {
        self.0.read().expect("group state lock").admits(device)
    }

    /// A copy of the current state, for saving or for answering a pairing.
    pub fn snapshot(&self) -> GroupState {
        self.0.read().expect("group state lock").clone()
    }

    /// Changes the state in place, for example to add or revoke a device.
    pub fn update<R>(&self, change: impl FnOnce(&mut GroupState) -> R) -> R {
        change(&mut self.0.write().expect("group state lock"))
    }

    /// Takes in a state received from a peer. Nothing changes if it does not verify.
    pub fn merge(&self, other: &GroupState) -> Result<(), IdentityError> {
        self.update(|state| state.merge(other))
    }
}

#[cfg(test)]
mod tests {
    use taco_identity::{DeviceKey, GroupKey};

    use super::*;

    #[test]
    fn revocation_is_seen_through_every_clone() {
        let gk = GroupKey::generate();
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let mut state = GroupState::create(&gk, &a, "a", 1).unwrap();
        state.add_device(&gk, b.id(), "b", 2).unwrap();
        let membership = Membership::new(state);
        let seen_by_server = membership.clone();
        assert!(seen_by_server.admits(&b.id()));
        membership.update(|s| s.revoke(&a, b.id(), 3)).unwrap();
        assert!(!seen_by_server.admits(&b.id()));
    }
}
