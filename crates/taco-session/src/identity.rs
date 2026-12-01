//! [`GroupCrypto`] on top of `taco-identity`: the device key signs, the signed device list
//! decides who counts, age encrypts to the devices of the group (spec 11).

use std::sync::{Arc, RwLock};

use taco_identity::crypt::{decrypt_with_device, encrypt_to_devices};
use taco_identity::{DeviceId as KeyId, DeviceKey, GroupState, sign_raw, verify_raw};

use crate::crypto::{CryptoError, DeviceId, GroupCrypto};

/// The context under which session documents are signed. A signature made for a lease or a
/// snapshot never verifies as a device-list entry or a peer record.
const CONTEXT: &str = "taco/session/1";

/// The group as one device sees it. The group state is shared (`Arc<RwLock<..>>`), so a device
/// added or revoked while the process runs is seen by the next sign, verify and encrypt.
pub struct IdentityCrypto {
    key: DeviceKey,
    device: DeviceId,
    group: String,
    state: Arc<RwLock<GroupState>>,
}

impl IdentityCrypto {
    pub fn new(key: DeviceKey, state: Arc<RwLock<GroupState>>) -> Self {
        let group = state.read().unwrap_or_else(|e| e.into_inner()).group().to_hex();
        let device = DeviceId(key.id().to_hex());
        Self { key, device, group, state }
    }

    fn state(&self) -> std::sync::RwLockReadGuard<'_, GroupState> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }
}

impl GroupCrypto for IdentityCrypto {
    fn group(&self) -> &str {
        &self.group
    }

    fn device(&self) -> &DeviceId {
        &self.device
    }

    fn sign(&self, bytes: &[u8]) -> Vec<u8> {
        sign_raw(&self.key, CONTEXT, bytes)
    }

    fn verify(&self, signer: &DeviceId, bytes: &[u8], signature: &[u8]) -> bool {
        let Ok(id) = signer.0.parse::<KeyId>() else { return false };
        self.state().admits(&id) && verify_raw(id.as_bytes(), CONTEXT, bytes, signature).is_ok()
    }

    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let members = self.state().members().map_err(|e| CryptoError(e.to_string()))?;
        let ids: Vec<KeyId> = members.into_iter().map(|m| m.id).collect();
        encrypt_to_devices(&ids, plaintext).map_err(|e| CryptoError(e.to_string()))
    }

    fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        decrypt_with_device(&self.key, ciphertext).map_err(|e| CryptoError(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use taco_identity::GroupKey;

    use super::*;

    fn pair() -> (IdentityCrypto, IdentityCrypto, Arc<RwLock<GroupState>>, DeviceKey) {
        let gk = GroupKey::generate();
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let mut state = GroupState::create(&gk, &a, "a", 1).unwrap();
        state.add_device(&gk, b.id(), "b", 2).unwrap();
        let shared = Arc::new(RwLock::new(state));
        let a_copy = DeviceKey::from_secret_bytes(a.secret_bytes());
        (
            IdentityCrypto::new(a, shared.clone()),
            IdentityCrypto::new(DeviceKey::from_secret_bytes(b.secret_bytes()), shared.clone()),
            shared,
            a_copy,
        )
    }

    #[test]
    fn signatures_verify_for_members_only() {
        let (a, b, shared, a_key) = pair();
        let sig = a.sign(b"lease");
        assert!(b.verify(a.device(), b"lease", &sig));
        assert!(!b.verify(a.device(), b"other", &sig));
        assert!(!b.verify(b.device(), b"lease", &sig), "a signature is tied to its signer");
        assert!(!b.verify(&DeviceId("not hex".into()), b"lease", &sig));
        // Once a is revoked, its older signatures stop counting at once.
        shared.write().unwrap().revoke(&a_key, a.device().0.parse().unwrap(), 6).unwrap();
        assert!(!b.verify(a.device(), b"lease", &sig));
    }

    #[test]
    fn encryption_goes_to_current_members() {
        let (a, b, shared, a_key) = pair();
        let ct = a.encrypt(b"session state").unwrap();
        assert!(ct.starts_with(b"age-encryption.org/v1"));
        assert_eq!(b.decrypt(&ct).unwrap(), b"session state");
        // After b is revoked, new documents are not encrypted to it.
        shared.write().unwrap().revoke(&a_key, b.device().0.parse().unwrap(), 5).unwrap();
        let later = a.encrypt(b"later").unwrap();
        assert!(b.decrypt(&later).is_err());
        assert_eq!(a.decrypt(&later).unwrap(), b"later");
    }

    #[test]
    fn the_group_name_is_the_group_key() {
        let (a, b, shared, _) = pair();
        assert_eq!(a.group(), shared.read().unwrap().group().to_hex());
        assert_eq!(a.group(), b.group());
    }
}
