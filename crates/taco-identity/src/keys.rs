//! Device keys, the group key and their public identifiers.

use std::fmt;
use std::str::FromStr;

use ed25519_dalek::{SigningKey, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};

use crate::error::{IdentityError, Result};
use crate::signed::Signer;

macro_rules! public_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub struct $name([u8; 32]);

        impl $name {
            pub fn from_bytes(bytes: [u8; 32]) -> Result<Self> {
                VerifyingKey::from_bytes(&bytes)
                    .map_err(|_| IdentityError::Malformed("not an ed25519 public key"))?;
                Ok(Self(bytes))
            }

            pub fn as_bytes(&self) -> &[u8; 32] {
                &self.0
            }

            /// Lower-case hex, 64 characters.
            pub fn to_hex(&self) -> String {
                self.0.iter().map(|b| format!("{b:02x}")).collect()
            }

            /// The first eight hex characters, for logs.
            pub fn short(&self) -> String {
                self.to_hex()[..8].to_owned()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.to_hex())
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self.short())
            }
        }

        impl FromStr for $name {
            type Err = IdentityError;

            fn from_str(s: &str) -> Result<Self> {
                if s.len() != 64 || !s.is_ascii() {
                    return Err(IdentityError::Malformed("expected 64 hex characters"));
                }
                let mut bytes = [0u8; 32];
                for (i, byte) in bytes.iter_mut().enumerate() {
                    *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16)
                        .map_err(|_| IdentityError::Malformed("not hex"))?;
                }
                Self::from_bytes(bytes)
            }
        }
    };
}

public_id!(
    /// The public key of a device. The same 32 bytes are the device's iroh endpoint id.
    DeviceId
);
public_id!(
    /// The public key of a group. It identifies the group and verifies the device list.
    GroupId
);

/// The secret key of one device. It signs the device's messages and is the iroh secret key.
/// `Debug` prints nothing of it.
pub struct DeviceKey(SigningKey);

impl DeviceKey {
    pub fn generate() -> Self {
        Self(SigningKey::generate(&mut OsRng))
    }

    /// Restores a key the platform keystore kept. The caller owns the bytes.
    pub fn from_secret_bytes(bytes: [u8; 32]) -> Self {
        Self(SigningKey::from_bytes(&bytes))
    }

    /// The 32 secret bytes, for the platform keystore and for iroh's `SecretKey::from_bytes`.
    pub fn secret_bytes(&self) -> [u8; 32] {
        self.0.to_bytes()
    }

    pub fn id(&self) -> DeviceId {
        DeviceId(self.0.verifying_key().to_bytes())
    }

    pub(crate) fn signing_key(&self) -> &SigningKey {
        &self.0
    }
}

impl fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceKey({})", self.id().short())
    }
}

/// The secret key of a group. Every device in the group holds it, so any device can add
/// devices. `Debug` prints nothing of it.
///
/// The first group key names the group: its [`id`](Self::id) is the [`GroupId`]. A rotation
/// (`GroupState::remove_device`) replaces the key and keeps the id, so the key of a later epoch
/// is compared by [`public`](Self::public), not by `id`.
pub struct GroupKey(SigningKey);

impl GroupKey {
    pub fn generate() -> Self {
        Self(SigningKey::generate(&mut OsRng))
    }

    pub fn from_secret_bytes(bytes: [u8; 32]) -> Self {
        Self(SigningKey::from_bytes(&bytes))
    }

    pub fn secret_bytes(&self) -> [u8; 32] {
        self.0.to_bytes()
    }

    /// The id of the group this key starts. Equal to [`public`](Self::public); for a key that came
    /// from a rotation it is not the id of its group.
    pub fn id(&self) -> GroupId {
        GroupId(self.0.verifying_key().to_bytes())
    }

    /// The public half, which verifies what this key signs.
    pub fn public(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }
}

impl fmt::Debug for GroupKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GroupKey({})", self.id().short())
    }
}

impl Signer for DeviceKey {
    fn public_bytes(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    fn sign_bytes(&self, message: &[u8]) -> [u8; 64] {
        use ed25519_dalek::Signer as _;
        self.0.sign(message).to_bytes()
    }
}

impl Signer for GroupKey {
    fn public_bytes(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    fn sign_bytes(&self, message: &[u8]) -> [u8; 64] {
        use ed25519_dalek::Signer as _;
        self.0.sign(message).to_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_round_trips_through_hex() {
        let id = DeviceKey::generate().id();
        assert_eq!(id.to_hex().parse::<DeviceId>().unwrap(), id);
        assert!("zz".parse::<DeviceId>().is_err());
    }

    #[test]
    fn secret_bytes_restore_the_same_key() {
        let key = DeviceKey::generate();
        let again = DeviceKey::from_secret_bytes(key.secret_bytes());
        assert_eq!(key.id(), again.id());
    }

    #[test]
    fn debug_does_not_print_the_secret() {
        let key = DeviceKey::generate();
        let secret_hex: String = key.secret_bytes().iter().map(|b| format!("{b:02x}")).collect();
        assert!(!format!("{key:?}").contains(&secret_hex));
    }
}
