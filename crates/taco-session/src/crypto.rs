//! The interface the session code needs from device identity (spec 11).
//!
//! [`crate::IdentityCrypto`] implements it with `taco-identity` (the device key, the signed device
//! list, age). The tests also use a fake with the same contract, which stays as the second
//! implementation: it is fast and has readable device names.

use std::fmt;

/// The id of a device in a group: the public key of the device, as text.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceId(pub String);

impl DeviceId {
    /// The first characters of the id that are safe in a branch name, for `fork/<device>-<date>`.
    pub fn short(&self) -> String {
        let cleaned: String =
            self.0.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' }).take(12).collect();
        if cleaned.is_empty() { "device".to_string() } else { cleaned }
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct CryptoError(pub String);

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CryptoError {}

/// What one device of a group can do with the group's keys.
pub trait GroupCrypto: Send + Sync {
    /// The group's public key as text (hex with `IdentityCrypto`). It is the `<group>` in `refs/taco/<group>/...`.
    fn group(&self) -> &str;

    /// This device.
    fn device(&self) -> &DeviceId;

    /// Signs `bytes` with this device's key.
    fn sign(&self, bytes: &[u8]) -> Vec<u8>;

    /// True when `signature` is a valid signature of `bytes` by `signer` and `signer` is in the
    /// group's current device list and not revoked. A document that fails this is ignored
    /// (spec 11.2).
    fn verify(&self, signer: &DeviceId, bytes: &[u8], signature: &[u8]) -> bool;

    /// Encrypts to the keys of all devices of the group.
    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError>;

    /// Decrypts something encrypted to the group, with this device's key.
    fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_ids_are_branch_safe() {
        assert_eq!(DeviceId("abc/def ghi".into()).short(), "abc-def-ghi");
        assert_eq!(DeviceId("0123456789abcdef0123".into()).short().len(), 12);
        assert_eq!(DeviceId(String::new()).short(), "device");
    }
}
