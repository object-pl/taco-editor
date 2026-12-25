//! Signed documents. The signature covers a context string and the encoded body, so a signature
//! made for one kind of document never verifies as another kind.

use std::marker::PhantomData;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::{IdentityError, Result};

/// A key that can sign. Implemented by [`DeviceKey`](crate::DeviceKey) and
/// [`RecoveryKey`](crate::RecoveryKey).
pub trait Signer {
    fn public_bytes(&self) -> [u8; 32];
    fn sign_bytes(&self, message: &[u8]) -> [u8; 64];
}

/// A type that is stored or sent signed. `CONTEXT` names the kind and its version.
pub trait Document: Serialize + DeserializeOwned {
    const CONTEXT: &'static str;
}

/// A document of type `T` with the signer's public key and signature.
#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
pub struct Signed<T> {
    body: Vec<u8>,
    signer: [u8; 32],
    signature: Vec<u8>,
    #[serde(skip)]
    kind: PhantomData<fn() -> T>,
}

impl<T> Clone for Signed<T> {
    fn clone(&self) -> Self {
        Self { body: self.body.clone(), signer: self.signer, signature: self.signature.clone(), kind: PhantomData }
    }
}

impl<T> std::fmt::Debug for Signed<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Signed({} bytes, signer {:02x}{:02x}..)", self.body.len(), self.signer[0], self.signer[1])
    }
}

fn signing_input(context: &str, body: &[u8]) -> Vec<u8> {
    let mut input = Vec::with_capacity(context.len() + body.len() + 1);
    input.push(context.len() as u8);
    input.extend_from_slice(context.as_bytes());
    input.extend_from_slice(body);
    input
}

/// Signs raw bytes under a context string, for callers that keep their own envelope (the
/// session documents). The signature is domain separated like [`Signed`]: it never verifies
/// under another context.
pub fn sign_raw(signer: &impl Signer, context: &str, bytes: &[u8]) -> Vec<u8> {
    signer.sign_bytes(&signing_input(context, bytes)).to_vec()
}

/// Checks a signature made by [`sign_raw`]. The caller still decides whether `signer` is
/// allowed to sign.
pub fn verify_raw(signer: &[u8; 32], context: &str, bytes: &[u8], signature: &[u8]) -> Result<()> {
    let key = VerifyingKey::from_bytes(signer).map_err(|_| IdentityError::BadSignature)?;
    let signature = Signature::from_slice(signature).map_err(|_| IdentityError::BadSignature)?;
    key.verify_strict(&signing_input(context, bytes), &signature).map_err(|_| IdentityError::BadSignature)
}

/// Counts what a test makes [`Signed`] do on its own thread. A test of the cost of a computation compares
/// counts, which do not depend on the machine or on what else runs on it.
#[cfg(test)]
pub(crate) mod work {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Work {
        /// Signatures checked.
        pub(crate) signatures: usize,
        /// Bodies decoded without a check, and hashes made.
        pub(crate) reads: usize,
    }

    thread_local! {
        static DONE: Cell<Work> = const { Cell::new(Work { signatures: 0, reads: 0 }) };
    }

    pub(super) fn signature() {
        DONE.with(|d| d.set(Work { signatures: d.get().signatures + 1, ..d.get() }));
    }

    pub(super) fn read() {
        DONE.with(|d| d.set(Work { reads: d.get().reads + 1, ..d.get() }));
    }

    /// What `f` answers and what it made [`Signed`](super::Signed) do.
    pub(crate) fn of<R>(f: impl FnOnce() -> R) -> (R, Work) {
        DONE.with(|d| d.set(Work::default()));
        let answer = f();
        (answer, DONE.with(Cell::get))
    }
}

impl<T: Document> Signed<T> {
    pub fn sign(signer: &impl Signer, document: &T) -> Result<Self> {
        let body = postcard::to_stdvec(document).map_err(|e| IdentityError::Encoding(e.to_string()))?;
        let signature = signer.sign_bytes(&signing_input(T::CONTEXT, &body)).to_vec();
        Ok(Self { body, signer: signer.public_bytes(), signature, kind: PhantomData })
    }

    /// The public key that signed, not yet checked.
    pub fn signer(&self) -> &[u8; 32] {
        &self.signer
    }

    /// Checks the signature against the signer named in the document and returns the body.
    /// The caller still has to decide whether that signer is allowed to sign this document.
    pub fn verify(&self) -> Result<T> {
        #[cfg(test)]
        work::signature();
        let key = VerifyingKey::from_bytes(&self.signer).map_err(|_| IdentityError::BadSignature)?;
        let signature = Signature::from_slice(&self.signature).map_err(|_| IdentityError::BadSignature)?;
        key.verify_strict(&signing_input(T::CONTEXT, &self.body), &signature)
            .map_err(|_| IdentityError::BadSignature)?;
        postcard::from_bytes(&self.body).map_err(|_| IdentityError::Malformed("document body"))
    }

    /// Like [`verify`](Self::verify), and the signer must be exactly `expected`.
    /// The body without checking the signature: for the checks that decide whether a document is
    /// worth verifying at all (its epoch, its group, who signed it). Never for anything else.
    pub(crate) fn peek(&self) -> Result<T> {
        #[cfg(test)]
        work::read();
        postcard::from_bytes(&self.body).map_err(|_| IdentityError::Malformed("document body"))
    }

    /// SHA-256 of the encoded document: its identity in a set, and the order of the budget.
    pub fn hash(&self) -> [u8; 32] {
        use sha2::Digest;
        #[cfg(test)]
        work::read();
        let mut h = sha2::Sha256::new();
        h.update(T::CONTEXT.as_bytes());
        h.update((self.body.len() as u64).to_be_bytes());
        h.update(&self.body);
        h.update(self.signer);
        h.update(&self.signature);
        h.finalize().into()
    }

    pub fn verify_from(&self, expected: &[u8; 32]) -> Result<T> {
        if &self.signer != expected {
            return Err(IdentityError::WrongSigner);
        }
        self.verify()
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        postcard::to_stdvec(self).map_err(|e| IdentityError::Encoding(e.to_string()))
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        postcard::from_bytes(bytes).map_err(|_| IdentityError::Malformed("signed document"))
    }

    /// Unpadded URL-safe base64 of [`to_bytes`](Self::to_bytes), for text channels.
    pub fn to_text(&self) -> Result<String> {
        Ok(URL_SAFE_NO_PAD.encode(self.to_bytes()?))
    }

    pub fn from_text(text: &str) -> Result<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(text.trim()).map_err(|_| IdentityError::Malformed("base64"))?;
        Self::from_bytes(&bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::DeviceKey;

    #[derive(Serialize, Deserialize, PartialEq, Debug)]
    struct Note(String);
    impl Document for Note {
        const CONTEXT: &'static str = "test/note/1";
    }

    #[derive(Serialize, Deserialize, PartialEq, Debug)]
    struct Other(String);
    impl Document for Other {
        const CONTEXT: &'static str = "test/other/1";
    }

    #[test]
    fn raw_signatures_are_bound_to_their_context() {
        let key = DeviceKey::generate();
        let sig = sign_raw(&key, "taco/test/1", b"bytes");
        assert!(verify_raw(key.id().as_bytes(), "taco/test/1", b"bytes", &sig).is_ok());
        assert!(verify_raw(key.id().as_bytes(), "taco/test/2", b"bytes", &sig).is_err());
        assert!(verify_raw(key.id().as_bytes(), "taco/test/1", b"other", &sig).is_err());
        assert!(verify_raw(key.id().as_bytes(), "taco/test/1", b"bytes", &sig[..10]).is_err());
    }

    #[test]
    fn sign_and_verify() {
        let key = DeviceKey::generate();
        let signed = Signed::sign(&key, &Note("hello".into())).unwrap();
        assert_eq!(signed.verify().unwrap(), Note("hello".into()));
        assert_eq!(signed.verify_from(key.id().as_bytes()).unwrap(), Note("hello".into()));
    }

    #[test]
    fn wrong_signer_is_refused() {
        let key = DeviceKey::generate();
        let other = DeviceKey::generate();
        let signed = Signed::sign(&key, &Note("x".into())).unwrap();
        assert!(matches!(signed.verify_from(other.id().as_bytes()), Err(IdentityError::WrongSigner)));
    }

    #[test]
    fn tampered_body_fails() {
        let key = DeviceKey::generate();
        let mut signed = Signed::sign(&key, &Note("hello".into())).unwrap();
        let last = signed.body.len() - 1;
        signed.body[last] ^= 1;
        assert!(matches!(signed.verify(), Err(IdentityError::BadSignature)));
    }

    #[test]
    fn signature_does_not_carry_over_to_another_context() {
        let key = DeviceKey::generate();
        let signed = Signed::sign(&key, &Note("hello".into())).unwrap();
        let bytes = signed.to_bytes().unwrap();
        let as_other = Signed::<Other>::from_bytes(&bytes).unwrap();
        assert!(matches!(as_other.verify(), Err(IdentityError::BadSignature)));
    }

    #[test]
    fn text_round_trip() {
        let key = DeviceKey::generate();
        let signed = Signed::sign(&key, &Note("hello".into())).unwrap();
        let again = Signed::<Note>::from_text(&signed.to_text().unwrap()).unwrap();
        assert_eq!(again.verify().unwrap(), Note("hello".into()));
        assert!(Signed::<Note>::from_text("!!!").is_err());
    }
}
