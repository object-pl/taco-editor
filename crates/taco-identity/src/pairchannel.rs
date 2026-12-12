//! The sealed frames of pairing over a plain TCP connection (`taco-app`'s LAN pairing).
//!
//! The code of a pairing offer carries a 256-bit random token that only the two devices hold:
//! the introducer shows it, the joining device reads it from the QR code or types it. Both
//! sides derive the keys of the connection from it, so the TCP stream is encrypted and
//! authenticated without a certificate: XChaCha20-Poly1305 with a fresh random 24-byte nonce
//! per frame. A listener that was not shown the code, or a client that was not given it, cannot
//! produce a frame the other side accepts, and a bystander on the network sees nothing but
//! random bytes (and the length of the frames).
//!
//! * The request key depends on the token, the group and the introducer's device id.
//! * The answer key also depends on the nonce of the request it answers, so an answer recorded
//!   from one pairing cannot be played back against another request.
//! * The two directions use different labels, so a request cannot be returned as an answer.
//!
//! The token is the pre-shared key and is high-entropy, so no PAKE is needed: nothing can be
//! guessed offline. There is no forward secrecy: someone who recorded the traffic and later
//! photographs the code can read the exchange. What the exchange carries is the signed group
//! state and the group key, which is encrypted to the joining device's own key inside (age), so
//! the group key stays safe in that case.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use rand::RngCore;
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};

use crate::error::{IdentityError, Result};
use crate::pairing::PairingOffer;

const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const REQUEST: &str = "taco/pair-channel/1/request";
const ANSWER: &str = "taco/pair-channel/1/answer";

impl PairingOffer {
    fn channel_key(&self, label: &str, request_nonce: &[u8]) -> Key {
        let mut h = Sha256::new();
        h.update(label.as_bytes());
        h.update([0]);
        h.update(self.token_bytes());
        h.update(self.group.as_bytes());
        h.update(self.introducer.as_bytes());
        h.update(request_nonce);
        Key::clone_from_slice(&h.finalize())
    }

    fn seal(&self, label: &str, request_nonce: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        let mut nonce = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce);
        let cipher = XChaCha20Poly1305::new(&self.channel_key(label, request_nonce));
        let sealed = cipher
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: plaintext, aad: label.as_bytes() })
            .map_err(|_| IdentityError::Encrypt("pairing channel".into()))?;
        Ok([&nonce[..], &sealed].concat())
    }

    fn open(&self, label: &str, request_nonce: &[u8], frame: &[u8]) -> Result<Vec<u8>> {
        if frame.len() < NONCE_LEN + TAG_LEN {
            return Err(IdentityError::Malformed("pairing frame"));
        }
        let (nonce, sealed) = frame.split_at(NONCE_LEN);
        XChaCha20Poly1305::new(&self.channel_key(label, request_nonce))
            .decrypt(XNonce::from_slice(nonce), Payload { msg: sealed, aad: label.as_bytes() })
            .map_err(|_| IdentityError::Decrypt("pairing channel".into()))
    }

    /// The joining device's first frame: `plaintext` sealed with the key of the code.
    pub fn seal_request(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        self.seal(REQUEST, &[], plaintext)
    }

    /// The introducer's side: the plaintext of a request frame, or an error when the frame was
    /// not sealed with this code's key (anyone who was not given the code).
    pub fn open_request(&self, frame: &[u8]) -> Result<Vec<u8>> {
        self.open(REQUEST, &[], frame)
    }

    /// The introducer's answer to `request_frame`, sealed so that only that request's sender
    /// accepts it.
    pub fn seal_answer(&self, request_frame: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        self.seal(ANSWER, request_frame.get(..NONCE_LEN).unwrap_or_default(), plaintext)
    }

    /// The joining device's side: the plaintext of the answer to the request it sent as
    /// `request_frame`.
    pub fn open_answer(&self, request_frame: &[u8], frame: &[u8]) -> Result<Vec<u8>> {
        self.open(ANSWER, request_frame.get(..NONCE_LEN).unwrap_or_default(), frame)
    }
}

#[cfg(test)]
mod tests {
    use crate::keys::DeviceKey;
    use crate::pairing::Pairing;
    use crate::recovery::RecoveryKey;

    fn offer() -> crate::pairing::PairingOffer {
        let gk = RecoveryKey::generate();
        let dev = DeviceKey::generate();
        Pairing::start(gk.id(), dev.id(), vec!["lan=192.0.2.1:4000".into()], 1000, 300).offer().clone()
    }

    #[test]
    fn a_request_and_its_answer_round_trip() {
        let o = offer();
        let req = o.seal_request(b"request body").unwrap();
        assert_eq!(o.open_request(&req).unwrap(), b"request body");
        let ans = o.seal_answer(&req, b"answer body").unwrap();
        assert_eq!(o.open_answer(&req, &ans).unwrap(), b"answer body");
    }

    #[test]
    fn the_frame_does_not_contain_the_plaintext() {
        let o = offer();
        let secret = b"MARKER-tablet-of-the-owner-MARKER";
        let req = o.seal_request(secret).unwrap();
        assert!(!req.windows(secret.len()).any(|w| w == secret));
        let ans = o.seal_answer(&req, secret).unwrap();
        assert!(!ans.windows(secret.len()).any(|w| w == secret));
    }

    #[test]
    fn another_code_cannot_open_or_forge_a_frame() {
        let (a, b) = (offer(), offer());
        let req = a.seal_request(b"x").unwrap();
        assert!(b.open_request(&req).is_err());
        assert!(a.open_request(&b.seal_request(b"x").unwrap()).is_err());
        assert!(a.open_request(b"short").is_err());
        assert!(a.open_request(&[]).is_err());
    }

    #[test]
    fn a_changed_byte_is_refused() {
        let o = offer();
        let mut req = o.seal_request(b"payload").unwrap();
        let last = req.len() - 1;
        req[last] ^= 1;
        assert!(o.open_request(&req).is_err());
    }

    #[test]
    fn directions_and_requests_are_kept_apart() {
        let o = offer();
        let req = o.seal_request(b"x").unwrap();
        // A request returned as an answer, and an answer to another request, are refused.
        assert!(o.open_answer(&req, &req).is_err());
        let other = o.seal_request(b"y").unwrap();
        let ans = o.seal_answer(&req, b"z").unwrap();
        assert!(o.open_answer(&other, &ans).is_err());
        assert!(o.open_request(&ans).is_err());
    }

    #[test]
    fn two_seals_of_the_same_text_differ() {
        let o = offer();
        assert_ne!(o.seal_request(b"same").unwrap(), o.seal_request(b"same").unwrap());
    }
}
