//! Joining a group by QR code (spec 11.1).
//!
//! 1. A device in the group starts a [`Pairing`] and shows its [`PairingOffer`] as a QR code.
//! 2. The new device scans it, makes a [`JoinRequest`] signed with its own device key and sends
//!    it to the introducer over a connection addressed to the introducer's device id.
//! 3. The introducer checks token and expiry, adds the device to the list and answers with a
//!    [`JoinGrant`]: the updated state and the group key encrypted to the new device.
//!
//! The QR code carries a one-time token, never the group key. The code works once and expires.
//!
//! The grant can carry [`Introduction`]s after the grant itself: where the introducer's node and
//! the other nodes it knows can be reached, so that the new device finds them without a
//! `peers.txt`. They are hints for dialing, never a statement about membership. The bytes after
//! the grant are ignored by a reader that does not know them, and a grant without them reads as
//! no introductions, so old and new devices pair with each other.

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

/// Most introductions a grant carries; a longer list is cut.
pub const MAX_INTRODUCTIONS: usize = 64;
const MAX_HINTS: usize = 8;
const MAX_HINT_LEN: usize = 256;

/// Where a device of the group can be reached, as the introducer knows it: the device id and
/// the address lines of `PeerAddr::to_hints` (`relay=URL`, `addr=IP:PORT`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Introduction {
    pub device: DeviceId,
    pub hints: Vec<String>,
}

impl Introduction {
    /// The line form of `peers.txt`: the device id as hex, then the hints, separated by spaces.
    pub fn to_line(&self) -> String {
        let mut line = self.device.to_hex();
        for hint in &self.hints {
            line.push(' ');
            line.push_str(hint);
        }
        line
    }

    /// Reads [`to_line`](Self::to_line). A line that is empty, a comment or not a device id is `None`.
    pub fn from_line(line: &str) -> Option<Self> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let mut parts = line.split_whitespace();
        let device: DeviceId = parts.next()?.parse().ok()?;
        Some(Self { device, hints: parts.map(str::to_owned).collect() })
    }

    fn sane(mut self) -> Option<Self> {
        self.hints.retain(|h| h.len() <= MAX_HINT_LEN && !h.contains(char::is_whitespace));
        self.hints.truncate(MAX_HINTS);
        (!self.hints.is_empty()).then_some(self)
    }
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

    /// The grant followed by `introductions` (at most [`MAX_INTRODUCTIONS`]).
    pub fn to_bytes_with(&self, introductions: &[Introduction]) -> Result<Vec<u8>> {
        let mut bytes = self.to_bytes()?;
        let list: Vec<Introduction> = introductions.iter().take(MAX_INTRODUCTIONS).cloned().collect();
        bytes.extend(postcard::to_stdvec(&list).map_err(|e| IdentityError::Encoding(e.to_string()))?);
        Ok(bytes)
    }

    /// The grant and the introductions after it. A grant from an older introducer has none, and
    /// bytes after the grant that do not read as introductions are none as well: the pairing
    /// itself never fails because of them. Entries without a usable hint are dropped.
    pub fn from_bytes_with(bytes: &[u8]) -> Result<(Self, Vec<Introduction>)> {
        let (grant, rest) =
            postcard::take_from_bytes::<Self>(bytes).map_err(|_| IdentityError::Malformed("join grant"))?;
        let list = postcard::from_bytes::<Vec<Introduction>>(rest).unwrap_or_default();
        let list = list.into_iter().take(MAX_INTRODUCTIONS).filter_map(Introduction::sane).collect();
        Ok((grant, list))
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

    fn grant_for(joiner: &DeviceKey) -> (GroupKey, DeviceKey, JoinGrant) {
        let (group_key, device, mut state, mut pairing) = introducer();
        let request = pairing.offer().join_request(joiner, "tablet").unwrap();
        let grant = pairing.accept(&group_key, &mut state, &request, 1010).unwrap();
        (group_key, device, grant)
    }

    #[test]
    fn a_grant_carries_introductions_and_an_old_reader_ignores_them() {
        let joiner = DeviceKey::generate();
        let (group_key, device, grant) = grant_for(&joiner);
        let third = DeviceKey::generate();
        let intros = vec![
            Introduction {
                device: device.id(),
                hints: vec!["relay=https://relay.example".into(), "addr=192.0.2.1:4000".into()],
            },
            Introduction { device: third.id(), hints: vec!["addr=192.0.2.9:4001".into()] },
        ];
        let bytes = grant.to_bytes_with(&intros).unwrap();
        let (back, got) = JoinGrant::from_bytes_with(&bytes).unwrap();
        assert_eq!(got, intros);
        assert!(back.open(&joiner, &group_key.id()).is_ok());
        // A reader of the earlier format takes the grant and does not see the rest.
        assert!(JoinGrant::from_bytes(&bytes).unwrap().open(&joiner, &group_key.id()).is_ok());
    }

    #[test]
    fn a_grant_without_introductions_or_with_garbage_after_it_reads_as_none() {
        let joiner = DeviceKey::generate();
        let (group_key, _, grant) = grant_for(&joiner);
        let plain = grant.to_bytes().unwrap();
        assert!(JoinGrant::from_bytes_with(&plain).unwrap().1.is_empty());
        let mut garbled = plain.clone();
        garbled.extend([0xff; 9]);
        let (g, none) = JoinGrant::from_bytes_with(&garbled).unwrap();
        assert!(none.is_empty() && g.open(&joiner, &group_key.id()).is_ok());
    }

    #[test]
    fn introductions_are_limited_and_cleaned() {
        let joiner = DeviceKey::generate();
        let (_, _, grant) = grant_for(&joiner);
        let mut intros: Vec<Introduction> = (0..100)
            .map(|i| Introduction {
                device: DeviceKey::generate().id(),
                hints: vec![format!("addr=192.0.2.1:{}", 4000 + i)],
            })
            .collect();
        intros.push(Introduction { device: DeviceKey::generate().id(), hints: vec![] });
        let (_, got) = JoinGrant::from_bytes_with(&grant.to_bytes_with(&intros).unwrap()).unwrap();
        assert_eq!(got.len(), MAX_INTRODUCTIONS);
        let spaced = Introduction { device: DeviceKey::generate().id(), hints: vec!["addr=1.2.3.4:5 relay=x".into()] };
        let (_, got) = JoinGrant::from_bytes_with(&grant.to_bytes_with(&[spaced]).unwrap()).unwrap();
        assert!(got.is_empty());
    }

    #[test]
    fn introduction_lines_round_trip() {
        let i = Introduction {
            device: DeviceKey::generate().id(),
            hints: vec!["relay=https://r.example".into(), "addr=192.0.2.1:1".into()],
        };
        assert_eq!(Introduction::from_line(&i.to_line()), Some(i));
        assert_eq!(Introduction::from_line("# comment"), None);
        assert_eq!(Introduction::from_line("nothex addr=1.2.3.4:5"), None);
        assert_eq!(Introduction::from_line(""), None);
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
