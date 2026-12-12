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
//! The request can carry a [`MachineHint`] after the token: which physical machine the new key is on.
//! The introducer uses it to ask whether the device is one that was in the group before (see
//! [`Pairing::inspect`]). The bytes after the token are ignored by an introducer that does not know
//! them, and a request without them reads as no hint.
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
use crate::group::{DeviceEntry, GroupState};
use crate::keys::{DeviceId, DeviceKey, GroupId, GroupKey};
use crate::machine::MachineHint;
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
        self.join_request_from(device, name, None)
    }

    /// [`join_request`](Self::join_request) that also says which machine the key is on.
    pub fn join_request_from(
        &self,
        device: &DeviceKey,
        name: &str,
        machine: Option<MachineHint>,
    ) -> Result<Signed<JoinRequest>> {
        Signed::sign(
            device,
            &JoinRequest { group: self.group, device: device.id(), name: name.to_owned(), token: self.token, machine },
        )
    }
}

/// The request of a new device, signed with the new device's key.
#[derive(Clone, Serialize)]
pub struct JoinRequest {
    pub group: GroupId,
    pub device: DeviceId,
    pub name: String,
    token: [u8; 32],
    /// Last in the encoding: a request of an earlier version ends after the token.
    pub machine: Option<MachineHint>,
}

impl<'de> Deserialize<'de> for JoinRequest {
    /// Reads the fields in order; a request that ends after the token has no hint.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Fields;
        impl<'de> serde::de::Visitor<'de> for Fields {
            type Value = JoinRequest;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a join request")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<JoinRequest, A::Error> {
                use serde::de::Error;
                let group = seq.next_element()?.ok_or_else(|| Error::invalid_length(0, &self))?;
                let device = seq.next_element()?.ok_or_else(|| Error::invalid_length(1, &self))?;
                let name = seq.next_element()?.ok_or_else(|| Error::invalid_length(2, &self))?;
                let token = seq.next_element()?.ok_or_else(|| Error::invalid_length(3, &self))?;
                // Bytes that end here are an error for the format and "no hint" for this reader.
                let machine = seq.next_element::<Option<MachineHint>>().unwrap_or(None).flatten();
                Ok(JoinRequest { group, device, name, token, machine })
            }
        }
        deserializer.deserialize_tuple(5, Fields)
    }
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
        if &self.state.group() != expected {
            return Err(IdentityError::WrongGroup);
        }
        // The key of the current epoch: the group id for a group whose key never changed.
        if !self.state.is_current_key(&group_key) {
            return Err(IdentityError::NotCurrentKey);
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

    /// The checks every request goes through, in the order a stranger meets them. Changes nothing.
    fn check(
        &self,
        group_key: &GroupKey,
        state: &GroupState,
        request: &Signed<JoinRequest>,
        now: u64,
    ) -> Result<JoinRequest> {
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
        if body.group != self.offer.group || state.group() != self.offer.group {
            return Err(IdentityError::WrongGroup);
        }
        if !state.is_current_key(group_key) {
            return Err(IdentityError::NotCurrentKey);
        }
        if !constant_time_eq(&body.token, &self.offer.token) {
            return Err(IdentityError::BadToken);
        }
        Ok(body)
    }

    /// Looks at a request that would be accepted and says who is asking, and whether the group has
    /// a member from the same machine (not the introducer, not the asker). Changes nothing and
    /// leaves the code usable: this is for the question "is that device one that was here before",
    /// asked before [`accept`](Self::accept) or [`accept_replacing`](Self::accept_replacing).
    pub fn inspect(
        &self,
        group_key: &GroupKey,
        state: &GroupState,
        request: &Signed<JoinRequest>,
        now: u64,
    ) -> Result<JoinCandidate> {
        let body = self.check(group_key, state, request, now)?;
        let same_machine =
            body.machine.and_then(|hint| state.same_machine(&hint, &[body.device, self.offer.introducer]));
        Ok(JoinCandidate { device: body.device, name: body.name, machine: body.machine, same_machine })
    }

    /// Checks the request and, if it is good, adds the device to `state` and returns the grant.
    /// A request with a wrong token leaves the code usable; a good one uses it up. The machine hint
    /// of the request, if it has one, is recorded with the new entry.
    pub fn accept(
        &mut self,
        group_key: &GroupKey,
        state: &mut GroupState,
        request: &Signed<JoinRequest>,
        now: u64,
    ) -> Result<JoinGrant> {
        let body = self.check(group_key, state, request, now)?;
        let mut updated = state.clone();
        updated.add_device_from(group_key, body.device, &body.name, body.machine, now)?;
        self.grant(group_key, state, updated, body.device)
    }

    /// Like [`accept`](Self::accept), for a device that is the one `old` was: `introducer` revokes
    /// `old`, the new device takes the name `old` had, and the group key is replaced in the same
    /// step, so the grant carries the new key. `old` must have been added from the machine the
    /// request names, so a wrong answer to the question cannot revoke an unrelated device.
    pub fn accept_replacing(
        &mut self,
        group_key: &GroupKey,
        introducer: &DeviceKey,
        state: &mut GroupState,
        request: &Signed<JoinRequest>,
        old: DeviceId,
        now: u64,
    ) -> Result<JoinGrant> {
        let body = self.check(group_key, state, request, now)?;
        if introducer.id() != self.offer.introducer {
            return Err(IdentityError::WrongSigner);
        }
        let hint = body.machine.ok_or(IdentityError::Malformed("the request names no machine"))?;
        if state.machine_of(&old) != Some(hint) {
            return Err(IdentityError::Malformed("not the machine of that device"));
        }
        let mut updated = state.clone();
        let new_key = updated.replace_device(group_key, introducer, old, body.device, hint, now)?;
        self.grant(&new_key, state, updated, body.device)
    }

    fn grant(
        &mut self,
        group_key: &GroupKey,
        state: &mut GroupState,
        updated: GroupState,
        device: DeviceId,
    ) -> Result<JoinGrant> {
        let sealed = encrypt_to_devices(&[device], &group_key.secret_bytes())?;
        *state = updated;
        self.used = true;
        Ok(JoinGrant { sealed_group_key: sealed, state: state.clone() })
    }
}

/// Who asks to join, as far as the introducer can tell before it answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinCandidate {
    pub device: DeviceId,
    pub name: String,
    /// The machine hint the request carried; none from a device of an earlier version.
    pub machine: Option<MachineHint>,
    /// The member that was added from the same machine, if there is one.
    pub same_machine: Option<DeviceEntry>,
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
    fn after_a_rotation_the_new_key_pairs_and_the_old_one_does_not() {
        let (group_key, device, mut state, mut pairing) = introducer();
        let tablet = DeviceKey::generate();
        state.add_device(&group_key, tablet.id(), "tablet", 1001).unwrap();
        let new_key = state.remove_device(&device, &group_key, tablet.id(), 1002).unwrap();
        let joiner = DeviceKey::generate();
        let request = pairing.offer().join_request(&joiner, "tablet").unwrap();
        // The old key enrolls nobody, and the refusal leaves the code usable.
        assert!(matches!(pairing.accept(&group_key, &mut state, &request, 1010), Err(IdentityError::NotCurrentKey)));
        let grant = pairing.accept(&new_key, &mut state, &request, 1010).unwrap();
        let grant = JoinGrant::from_bytes(&grant.to_bytes().unwrap()).unwrap();
        let (key, theirs) = grant.open(&joiner, &group_key.id()).unwrap();
        assert_eq!(key.public(), new_key.public(), "the grant carries the key of the current epoch");
        assert!(theirs.admits(&joiner.id()) && !theirs.admits(&tablet.id()));
        assert_eq!(theirs.key_epoch(), 1);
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

    // ---- the same machine again ----

    fn hint(group_key: &GroupKey, raw: &str) -> MachineHint {
        MachineHint::derive(&group_key.id(), raw).unwrap()
    }

    /// A group of the introducer and one tablet that was added from the machine `fake-tablet`.
    fn group_with_a_tablet() -> (GroupKey, DeviceKey, DeviceKey, GroupState, Pairing) {
        let (group_key, device, mut state, mut pairing) = introducer();
        let tablet = DeviceKey::generate();
        let request =
            pairing.offer().join_request_from(&tablet, "Fake Tab S9", Some(hint(&group_key, "fake-tablet"))).unwrap();
        pairing.accept(&group_key, &mut state, &request, 1005).unwrap();
        // A second code for the next device.
        let pairing = Pairing::start(group_key.id(), device.id(), vec!["addr=192.0.2.1:4000".into()], 1100, 120);
        (group_key, device, tablet, state, pairing)
    }

    #[test]
    fn a_request_carries_the_hint_and_an_earlier_introducer_ignores_it() {
        let (group_key, _, _, pairing) = introducer();
        let joiner = DeviceKey::generate();
        let h = hint(&group_key, "fake-tablet");
        let request = pairing.offer().join_request_from(&joiner, "tablet", Some(h)).unwrap();
        let back = Signed::<JoinRequest>::from_bytes(&request.to_bytes().unwrap()).unwrap().verify().unwrap();
        assert_eq!(back.machine, Some(h));

        // The request as it was before the hint: the same fields, no machine.
        #[derive(Deserialize)]
        struct Earlier {
            group: GroupId,
            device: DeviceId,
            name: String,
            _token: [u8; 32],
        }
        let body = postcard::to_stdvec(&back).unwrap();
        let earlier: Earlier = postcard::from_bytes(&body).unwrap();
        assert_eq!((earlier.group, earlier.device, earlier.name.as_str()), (back.group, joiner.id(), "tablet"));
    }

    #[test]
    fn a_request_of_an_earlier_version_reads_as_no_hint() {
        let (group_key, _, mut state, _) = introducer();
        let joiner = DeviceKey::generate();
        // Built as the earlier version did: the body ends after the token.
        #[derive(Serialize)]
        struct Earlier {
            group: GroupId,
            device: DeviceId,
            name: String,
            token: [u8; 32],
        }
        let mut pairing = Pairing::start(group_key.id(), DeviceKey::generate().id(), vec![], 1000, 120);
        let token = *pairing.offer().token_bytes();
        let body = Earlier { group: group_key.id(), device: joiner.id(), name: "old".into(), token };
        let signed = SignedEarlier::sign(&joiner, &body);
        let request = Signed::<JoinRequest>::from_bytes(&signed).unwrap();
        assert_eq!(request.verify().unwrap().machine, None);
        pairing.accept(&group_key, &mut state, &request, 1010).unwrap();
        assert!(state.admits(&joiner.id()));
        assert_eq!(state.machine_of(&joiner.id()), None);
    }

    /// Signs a body under the context of the join request, the way the earlier version did.
    struct SignedEarlier;
    impl SignedEarlier {
        fn sign(key: &DeviceKey, body: &impl Serialize) -> Vec<u8> {
            #[derive(Serialize)]
            struct Envelope {
                body: Vec<u8>,
                signer: [u8; 32],
                signature: Vec<u8>,
            }
            let bytes = postcard::to_stdvec(body).unwrap();
            let signature = crate::signed::sign_raw(key, JoinRequest::CONTEXT, &bytes);
            postcard::to_stdvec(&Envelope { body: bytes, signer: *key.id().as_bytes(), signature }).unwrap()
        }
    }

    #[test]
    fn accepting_records_the_machine_with_the_new_entry() {
        let (group_key, _, tablet, state, _) = group_with_a_tablet();
        assert_eq!(state.machine_of(&tablet.id()), Some(hint(&group_key, "fake-tablet")));
    }

    #[test]
    fn inspect_finds_the_earlier_entry_of_the_same_machine_and_changes_nothing() {
        let (group_key, _, tablet, state, pairing) = group_with_a_tablet();
        let again = DeviceKey::generate();
        let request =
            pairing.offer().join_request_from(&again, "tablet", Some(hint(&group_key, "fake-tablet"))).unwrap();
        let before = state.to_bytes().unwrap();
        let found = pairing.inspect(&group_key, &state, &request, 1110).unwrap();
        assert_eq!(found.device, again.id());
        let old = found.same_machine.expect("the tablet is the same machine");
        assert_eq!((old.id, old.name.as_str()), (tablet.id(), "Fake Tab S9"));
        assert_eq!(state.to_bytes().unwrap(), before);
        // The code is still usable afterwards.
        let mut pairing = pairing;
        let mut state = state;
        assert!(pairing.accept(&group_key, &mut state, &request, 1111).is_ok());
    }

    #[test]
    fn inspect_finds_nothing_without_a_hint_or_for_another_machine_or_the_introducer() {
        let (group_key, device, _, mut state, pairing) = group_with_a_tablet();
        let joiner = DeviceKey::generate();
        let none = pairing.offer().join_request(&joiner, "new").unwrap();
        assert_eq!(pairing.inspect(&group_key, &state, &none, 1110).unwrap().same_machine, None);
        let other = pairing.offer().join_request_from(&joiner, "new", Some(hint(&group_key, "fake-other"))).unwrap();
        assert_eq!(pairing.inspect(&group_key, &state, &other, 1110).unwrap().same_machine, None);
        // The introducer's own entry counts for nothing, even with a matching record.
        let mine = hint(&group_key, "fake-introducer");
        state.record_machine(&group_key, device.id(), mine, 1050).unwrap();
        let same = pairing.offer().join_request_from(&joiner, "new", Some(mine)).unwrap();
        assert_eq!(pairing.inspect(&group_key, &state, &same, 1110).unwrap().same_machine, None);
        // A request that would be refused is refused here too.
        let late = pairing.offer().join_request(&joiner, "late").unwrap();
        assert!(matches!(pairing.inspect(&group_key, &state, &late, 1221), Err(IdentityError::Expired)));
    }

    #[test]
    fn accepting_with_a_replacement_revokes_the_old_key_and_keeps_the_name() {
        let (group_key, device, tablet, mut state, mut pairing) = group_with_a_tablet();
        let h = hint(&group_key, "fake-tablet");
        let again = DeviceKey::generate();
        let request = pairing.offer().join_request_from(&again, "Tablet (reinstalled)", Some(h)).unwrap();
        let grant = pairing.accept_replacing(&group_key, &device, &mut state, &request, tablet.id(), 1110).unwrap();
        assert!(state.is_revoked(&tablet.id()) && !state.admits(&tablet.id()));
        assert_eq!(state.name_of(&again.id()).as_deref(), Some("Fake Tab S9"));
        assert_eq!(state.members().unwrap().len(), 2);
        let (key, theirs) = grant.open(&again, &group_key.id()).unwrap();
        assert!(theirs.admits(&again.id()) && !theirs.admits(&tablet.id()));
        // The replacement replaced the group key too, and the grant carries the new one.
        assert_eq!(state.key_epoch(), 1);
        assert!(state.is_current_key(&key) && !state.is_current_key(&group_key));
        assert!(state.group_key(&tablet, Some(&group_key)).is_none());
        // The code is used up.
        let third = pairing.offer().join_request(&DeviceKey::generate(), "x").unwrap();
        assert!(matches!(pairing.accept(&group_key, &mut state, &third, 1111), Err(IdentityError::AlreadyUsed)));
    }

    #[test]
    fn a_replacement_needs_the_machine_to_match_and_never_takes_the_introducer() {
        let (group_key, device, tablet, mut state, mut pairing) = group_with_a_tablet();
        let again = DeviceKey::generate();
        let before = state.to_bytes().unwrap();
        // The request says another machine than the one recorded for the old entry.
        let wrong = pairing.offer().join_request_from(&again, "x", Some(hint(&group_key, "fake-other"))).unwrap();
        assert!(pairing.accept_replacing(&group_key, &device, &mut state, &wrong, tablet.id(), 1110).is_err());
        // No hint at all.
        let plain = pairing.offer().join_request(&again, "x").unwrap();
        assert!(pairing.accept_replacing(&group_key, &device, &mut state, &plain, tablet.id(), 1110).is_err());
        // The introducer is never the one that is replaced, even when it was recorded on that machine.
        let mine = hint(&group_key, "fake-introducer");
        state.record_machine(&group_key, device.id(), mine, 1050).unwrap();
        let same = pairing.offer().join_request_from(&again, "x", Some(mine)).unwrap();
        assert!(pairing.accept_replacing(&group_key, &device, &mut state, &same, device.id(), 1110).is_err());
        assert!(state.admits(&device.id()) && state.admits(&tablet.id()));
        assert_ne!(state.to_bytes().unwrap(), before, "only the record of the introducer was added");
        // Another device's key is not the introducer.
        let right = pairing.offer().join_request_from(&again, "x", Some(hint(&group_key, "fake-tablet"))).unwrap();
        assert!(pairing.accept_replacing(&group_key, &tablet, &mut state, &right, tablet.id(), 1110).is_err());
        // And the code still works after all those refusals.
        assert!(pairing.accept(&group_key, &mut state, &right, 1111).is_ok());
    }
}
