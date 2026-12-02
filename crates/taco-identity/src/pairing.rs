//! Joining a group by QR code (spec 11.1).
//!
//! 1. A device in the group starts a [`Pairing`] and shows its [`PairingOffer`] as a QR code.
//! 2. The new device scans it, makes a [`JoinRequest`] signed with its own device key and sends
//!    it to the introducer over a connection addressed to the introducer's device id.
//! 3. The introducer checks token and expiry, adds the device to the list and answers with a
//!    [`JoinGrant`]: the updated state and the group key encrypted to the new device.
//!
//! The QR code carries a one-time token, never the group key. The code works once and expires.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};

use crate::crypt::{decrypt_with_device, encrypt_to_devices};
use crate::error::{IdentityError, Result};
use crate::group::GroupState;
use crate::keys::{DeviceId, DeviceKey, GroupId, GroupKey};
use crate::qr::QrMatrix;
use crate::signed::{Document, Signed};

const PREFIX: &str = "taco-pair:1:";

/// What the QR code carries.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingOffer {
    pub group: GroupId,
    /// The device that shows the code. The new device dials exactly this id.
    pub introducer: DeviceId,
    /// Where to reach the introducer, as text the transport understands (relay URL, addresses).
    pub hints: Vec<String>,
    token: [u8; 32],
    pub expires_at: u64,
}

impl std::fmt::Debug for PairingOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingOffer")
            .field("group", &self.group)
            .field("introducer", &self.introducer)
            .field("hints", &self.hints)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl PairingOffer {
    /// The text form: `taco-pair:1:` and URL-safe base64. This is what goes into the QR code.
    pub fn encode(&self) -> String {
        let bytes = postcard::to_stdvec(self).expect("an offer always encodes");
        format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn decode(text: &str) -> Result<Self> {
        let body = text.trim().strip_prefix(PREFIX).ok_or(IdentityError::Malformed("not a pairing code"))?;
        let bytes = URL_SAFE_NO_PAD.decode(body).map_err(|_| IdentityError::Malformed("base64"))?;
        postcard::from_bytes(&bytes).map_err(|_| IdentityError::Malformed("pairing code"))
    }

    /// The pre-shared key of the pairing channel (`pairchannel`). Not for display.
    pub(crate) fn token_bytes(&self) -> &[u8; 32] {
        &self.token
    }

    pub fn to_qr(&self) -> Result<QrMatrix> {
        QrMatrix::encode(self.encode().as_bytes())
    }

    /// The joining device's side: a request signed with its key and proving it saw the code.
    pub fn join_request(&self, device: &DeviceKey, name: &str) -> Result<Signed<JoinRequest>> {
        Signed::sign(
            device,
            &JoinRequest { group: self.group, device: device.id(), name: name.to_owned(), token: self.token },
        )
    }
}

/// The request of a new device, signed with the new device's key.
#[derive(Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    pub group: GroupId,
    pub device: DeviceId,
    pub name: String,
    token: [u8; 32],
}

impl std::fmt::Debug for JoinRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinRequest").field("device", &self.device).field("name", &self.name).finish_non_exhaustive()
    }
}

impl Document for JoinRequest {
    const CONTEXT: &'static str = "taco/join-request/1";
}

/// The introducer's answer: the group state and the group key sealed to the new device.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JoinGrant {
    sealed_group_key: Vec<u8>,
    pub state: GroupState,
}

impl JoinGrant {
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        postcard::to_stdvec(self).map_err(|e| IdentityError::Encoding(e.to_string()))
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        postcard::from_bytes(bytes).map_err(|_| IdentityError::Malformed("join grant"))
    }

    /// The joining device's side: decrypts the group key and checks that the group is the one
    /// in the code and that this device is on the list.
    pub fn open(&self, device: &DeviceKey, expected: &GroupId) -> Result<(GroupKey, GroupState)> {
        let secret = decrypt_with_device(device, &self.sealed_group_key)?;
        let secret: [u8; 32] = secret.try_into().map_err(|_| IdentityError::Malformed("group key length"))?;
        let group_key = GroupKey::from_secret_bytes(secret);
        if &group_key.id() != expected || &self.state.group() != expected {
            return Err(IdentityError::WrongGroup);
        }
        self.state.list()?;
        if !self.state.admits(&device.id()) {
            return Err(IdentityError::NotMember);
        }
        Ok((group_key, self.state.clone()))
    }
}

/// The introducer's side of one pairing: a code that works once.
pub struct Pairing {
    offer: PairingOffer,
    used: bool,
}

impl Pairing {
    pub fn start(group: GroupId, introducer: DeviceId, hints: Vec<String>, now: u64, ttl_secs: u64) -> Self {
        let mut token = [0u8; 32];
        OsRng.fill_bytes(&mut token);
        Self { offer: PairingOffer { group, introducer, hints, token, expires_at: now + ttl_secs }, used: false }
    }

    pub fn offer(&self) -> &PairingOffer {
        &self.offer
    }

    /// Checks the request and, if it is good, adds the device to `state` and returns the grant.
    /// A request with a wrong token leaves the code usable; a good one uses it up.
    pub fn accept(
        &mut self,
        group_key: &GroupKey,
        state: &mut GroupState,
        request: &Signed<JoinRequest>,
        now: u64,
    ) -> Result<JoinGrant> {
        if self.used {
            return Err(IdentityError::AlreadyUsed);
        }
        if now > self.offer.expires_at {
            return Err(IdentityError::Expired);
        }
        let body = request.verify()?;
        if request.signer() != body.device.as_bytes() {
            return Err(IdentityError::WrongSigner);
        }
        if body.group != self.offer.group || group_key.id() != self.offer.group {
            return Err(IdentityError::WrongGroup);
        }
        if !constant_time_eq(&body.token, &self.offer.token) {
            return Err(IdentityError::BadToken);
        }
        let mut updated = state.clone();
        updated.add_device(group_key, body.device, &body.name, now)?;
        let sealed = encrypt_to_devices(&[body.device], &group_key.secret_bytes())?;
        *state = updated;
        self.used = true;
        Ok(JoinGrant { sealed_group_key: sealed, state: state.clone() })
    }
}

fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn introducer() -> (GroupKey, DeviceKey, GroupState, Pairing) {
        let group_key = GroupKey::generate();
        let device = DeviceKey::generate();
        let state = GroupState::create(&group_key, &device, "desktop", 1000).unwrap();
        let pairing = Pairing::start(
            group_key.id(),
            device.id(),
            vec!["relay=https://relay.example".into(), "addr=192.0.2.1:4000".into()],
            1000,
            120,
        );
        (group_key, device, state, pairing)
    }

    #[test]
    fn offer_encodes_and_decodes() {
        let (_, device, _, pairing) = introducer();
        let text = pairing.offer().encode();
        assert!(text.starts_with("taco-pair:1:"));
        let back = PairingOffer::decode(&text).unwrap();
        assert_eq!(back, *pairing.offer());
        assert_eq!(back.introducer, device.id());
        assert_eq!(back.hints.len(), 2);
        assert!(PairingOffer::decode("taco-pair:1:@@@").is_err());
        assert!(PairingOffer::decode("hello").is_err());
    }

    #[test]
    fn offer_fits_in_a_qr_code() {
        let (_, _, _, pairing) = introducer();
        let qr = pairing.offer().to_qr().unwrap();
        assert!(qr.width() >= 21 && qr.width() <= 177);
    }

    #[test]
    fn debug_hides_the_token() {
        let (_, _, _, pairing) = introducer();
        assert!(!format!("{:?}", pairing.offer()).contains("token"));
    }

    #[test]
    fn full_pairing_gives_the_new_device_the_group() {
        let (group_key, _, mut state, mut pairing) = introducer();
        let joiner = DeviceKey::generate();
        let offer = PairingOffer::decode(&pairing.offer().encode()).unwrap();
        let request = offer.join_request(&joiner, "tablet").unwrap();
        let grant = pairing.accept(&group_key, &mut state, &request, 1010).unwrap();

        // Both sides now admit the new device.
        assert!(state.admits(&joiner.id()));
        let grant = JoinGrant::from_bytes(&grant.to_bytes().unwrap()).unwrap();
        let (their_key, their_state) = grant.open(&joiner, &offer.group).unwrap();
        assert_eq!(their_key.id(), group_key.id());
        assert!(their_state.admits(&joiner.id()));
    }

    #[test]
    fn a_code_works_once() {
        let (group_key, _, mut state, mut pairing) = introducer();
        let offer = pairing.offer().clone();
        let first = offer.join_request(&DeviceKey::generate(), "a").unwrap();
        pairing.accept(&group_key, &mut state, &first, 1001).unwrap();
        let second = offer.join_request(&DeviceKey::generate(), "b").unwrap();
        assert!(matches!(pairing.accept(&group_key, &mut state, &second, 1002), Err(IdentityError::AlreadyUsed)));
    }

    #[test]
    fn an_expired_code_is_refused() {
        let (group_key, _, mut state, mut pairing) = introducer();
        let request = pairing.offer().join_request(&DeviceKey::generate(), "late").unwrap();
        assert!(matches!(pairing.accept(&group_key, &mut state, &request, 1121), Err(IdentityError::Expired)));
    }

    #[test]
    fn a_wrong_token_is_refused_and_the_code_stays_usable() {
        let (group_key, _, mut state, mut pairing) = introducer();
        let (_, _, _, other) = introducer();
        let joiner = DeviceKey::generate();
        // A request built from some other code carries another token (and another group).
        let bad = other.offer().join_request(&joiner, "x").unwrap();
        assert!(pairing.accept(&group_key, &mut state, &bad, 1001).is_err());
        let good = pairing.offer().join_request(&joiner, "x").unwrap();
        assert!(pairing.accept(&group_key, &mut state, &good, 1002).is_ok());
    }

    #[test]
    fn a_request_signed_by_another_key_is_refused() {
        let (group_key, _, mut state, mut pairing) = introducer();
        let joiner = DeviceKey::generate();
        let impostor = DeviceKey::generate();
        // The impostor re-signs the joiner's request body with its own key.
        let genuine = pairing.offer().join_request(&joiner, "x").unwrap();
        let body = genuine.verify().unwrap();
        let forged = Signed::sign(&impostor, &body).unwrap();
        assert!(matches!(pairing.accept(&group_key, &mut state, &forged, 1001), Err(IdentityError::WrongSigner)));
    }

    #[test]
    fn a_grant_for_another_device_does_not_open() {
        let (group_key, _, mut state, mut pairing) = introducer();
        let joiner = DeviceKey::generate();
        let request = pairing.offer().join_request(&joiner, "x").unwrap();
        let grant = pairing.accept(&group_key, &mut state, &request, 1001).unwrap();
        let eavesdropper = DeviceKey::generate();
        assert!(grant.open(&eavesdropper, &group_key.id()).is_err());
    }
}
