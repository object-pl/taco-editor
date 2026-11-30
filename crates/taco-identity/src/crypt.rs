//! Encryption to the devices of a group in the age format (spec 11.2).
//!
//! A device key is an ed25519 key. For age it is mapped to the matching x25519 key, so the
//! device needs no second key pair and a `DeviceId` alone is enough to encrypt to it.

use std::io::{Read, Write};

use age::{Decryptor, Encryptor};
use bech32::{Bech32, Hrp};
use ed25519_dalek::VerifyingKey;

use crate::error::{IdentityError, Result};
use crate::keys::{DeviceId, DeviceKey};

fn x25519_recipient(id: &DeviceId) -> Result<age::x25519::Recipient> {
    let point = VerifyingKey::from_bytes(id.as_bytes())
        .map_err(|_| IdentityError::Malformed("not an ed25519 public key"))?
        .to_montgomery();
    let text = bech32::encode::<Bech32>(Hrp::parse_unchecked("age"), point.as_bytes())
        .map_err(|e| IdentityError::Encrypt(e.to_string()))?;
    text.parse().map_err(|_| IdentityError::Encrypt("bad recipient".into()))
}

fn x25519_identity(key: &DeviceKey) -> Result<age::x25519::Identity> {
    let scalar = key.signing_key().to_scalar_bytes();
    let text = bech32::encode::<Bech32>(Hrp::parse_unchecked("age-secret-key-"), &scalar)
        .map_err(|e| IdentityError::Decrypt(e.to_string()))?
        .to_uppercase();
    text.parse().map_err(|_| IdentityError::Decrypt("bad identity".into()))
}

/// Encrypts `plaintext` so that every device in `devices` can decrypt it and nobody else.
pub fn encrypt_to_devices(devices: &[DeviceId], plaintext: &[u8]) -> Result<Vec<u8>> {
    if devices.is_empty() {
        return Err(IdentityError::NoRecipients);
    }
    let recipients: Vec<age::x25519::Recipient> = devices.iter().map(x25519_recipient).collect::<Result<_>>()?;
    let encryptor = Encryptor::with_recipients(recipients.iter().map(|r| r as &dyn age::Recipient))
        .map_err(|e| IdentityError::Encrypt(e.to_string()))?;
    let mut out = Vec::new();
    let mut writer = encryptor.wrap_output(&mut out).map_err(|e| IdentityError::Encrypt(e.to_string()))?;
    writer.write_all(plaintext).map_err(|e| IdentityError::Encrypt(e.to_string()))?;
    writer.finish().map_err(|e| IdentityError::Encrypt(e.to_string()))?;
    Ok(out)
}

/// Decrypts what [`encrypt_to_devices`] produced, if `key`'s device was a recipient.
pub fn decrypt_with_device(key: &DeviceKey, ciphertext: &[u8]) -> Result<Vec<u8>> {
    let identity = x25519_identity(key)?;
    let decryptor = Decryptor::new_buffered(ciphertext).map_err(|e| IdentityError::Decrypt(e.to_string()))?;
    let mut reader = decryptor
        .decrypt(std::iter::once(&identity as &dyn age::Identity))
        .map_err(|e| IdentityError::Decrypt(e.to_string()))?;
    let mut out = Vec::new();
    reader.read_to_end(&mut out).map_err(|e| IdentityError::Decrypt(e.to_string()))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_keys_agree() {
        // The x25519 public key derived from the secret must equal the one derived from the id.
        let key = DeviceKey::generate();
        let identity = x25519_identity(&key).unwrap();
        let recipient = x25519_recipient(&key.id()).unwrap();
        assert_eq!(identity.to_public().to_string(), recipient.to_string());
    }

    #[test]
    fn round_trip_to_every_recipient() {
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let secret = b"session state".repeat(100);
        let ct = encrypt_to_devices(&[a.id(), b.id()], &secret).unwrap();
        assert!(ct.starts_with(b"age-encryption.org/v1"));
        assert_eq!(decrypt_with_device(&a, &ct).unwrap(), secret);
        assert_eq!(decrypt_with_device(&b, &ct).unwrap(), secret);
    }

    #[test]
    fn a_device_outside_the_list_cannot_decrypt() {
        let a = DeviceKey::generate();
        let outsider = DeviceKey::generate();
        let ct = encrypt_to_devices(&[a.id()], b"x").unwrap();
        assert!(decrypt_with_device(&outsider, &ct).is_err());
    }

    #[test]
    fn tampered_ciphertext_is_refused() {
        let a = DeviceKey::generate();
        let mut ct = encrypt_to_devices(&[a.id()], b"hello world").unwrap();
        let last = ct.len() - 1;
        ct[last] ^= 1;
        assert!(decrypt_with_device(&a, &ct).is_err());
    }

    #[test]
    fn empty_recipient_list_is_refused() {
        assert!(matches!(encrypt_to_devices(&[], b"x"), Err(IdentityError::NoRecipients)));
    }
}
