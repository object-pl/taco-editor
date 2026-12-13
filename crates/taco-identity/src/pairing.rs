//! Joining a group by QR code (spec 11.1).
//!
//! 1. A device in the group starts a [`Pairing`] and shows its [`PairingOffer`] as a QR code.
//! 2. The new device scans it, makes a [`JoinRequest`] signed with its own device key and sends
//!    it to the introducer over a connection addressed to the introducer's device id.
//! 3. The introducer checks token and expiry, signs an `Add` of the device with its own device key
//!    and answers with a [`JoinGrant`]: the updated group state. The grant carries no secret.
//!
//! The QR code carries a one-time token. The code works once and expires.
//!
//! The request can carry a [`MachineHint`] after the token: which physical machine the new key is on.
//! The introducer uses it to tell the person that the device may be one that was in the group
//! before (see [`Pairing::inspect`]); the old entry leaves only with the recovery code. The bytes
//! after the token are ignored by an introducer that does not know them, and a request without
//! them reads as no hint.
//!
//! The grant can carry [`Introduction`]s after the grant itself: where the introducer's node and
//! the other nodes it knows can be reached, so that the new device finds them without a
//! `peers.txt`. They are hints for dialing, never a statement about membership. The bytes after
//! the grant are ignored by a reader that does not know them, and a grant without them reads as
//! no introductions.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};

use crate::error::{IdentityError, Result};
use crate::group::{DeviceEntry, GroupState};
use crate::keys::{DeviceId, DeviceKey, GroupId};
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

/// The introducer's answer: the group state with the new device in it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JoinGrant {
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

    /// The grant and the introductions after it. Bytes after the grant that do not read as
    /// introductions are none: the pairing itself never fails because of them. Entries without a
    /// usable hint are dropped.
    pub fn from_bytes_with(bytes: &[u8]) -> Result<(Self, Vec<Introduction>)> {
        let (grant, rest) =
            postcard::take_from_bytes::<Self>(bytes).map_err(|_| IdentityError::Malformed("join grant"))?;
        let list = postcard::from_bytes::<Vec<Introduction>>(rest).unwrap_or_default();
        let list = list.into_iter().take(MAX_INTRODUCTIONS).filter_map(Introduction::sane).collect();
        Ok((grant, list))
    }

    /// The joining device's side: checks that the group is the one in the code and that this
    /// device is a member.
    pub fn open(&self, device: &DeviceKey, expected: &GroupId) -> Result<GroupState> {
        if &self.state.group() != expected {
            return Err(IdentityError::WrongGroup);
        }
        if !self.state.admits(&device.id()) {
            return Err(IdentityError::NotMember);
        }
        Ok(self.state.clone())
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
    fn check(&self, state: &GroupState, request: &Signed<JoinRequest>, now: u64) -> Result<JoinRequest> {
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
        if !constant_time_eq(&body.token, &self.offer.token) {
            return Err(IdentityError::BadToken);
        }
        Ok(body)
    }

    /// Looks at a request that would be accepted and says who is asking, and whether the group has
    /// a member from the same machine (not the introducer, not the asker). Changes nothing and
    /// leaves the code usable.
    pub fn inspect(&self, state: &GroupState, request: &Signed<JoinRequest>, now: u64) -> Result<JoinCandidate> {
        let body = self.check(state, request, now)?;
        let same_machine =
            body.machine.and_then(|hint| state.same_machine(&hint, &[body.device, self.offer.introducer]));
        Ok(JoinCandidate { device: body.device, name: body.name, machine: body.machine, same_machine })
    }

    /// Checks the request and, if it is good, adds the device to `state` with an `Add` signed by
    /// `introducer` and returns the grant. A request with a wrong token leaves the code usable; a
    /// good one uses it up. The machine hint of the request, if it has one, goes into the `Add`.
    pub fn accept(
        &mut self,
        introducer: &DeviceKey,
        state: &mut GroupState,
        request: &Signed<JoinRequest>,
        now: u64,
    ) -> Result<JoinGrant> {
        self.accept_as(introducer, state, request, false, now)
    }

    /// [`accept`](Self::accept) for a browser, which joins through the pairing of a node: its
    /// `Add` is marked, and the browser adds no devices itself.
    pub fn accept_browser(
        &mut self,
        introducer: &DeviceKey,
        state: &mut GroupState,
        request: &Signed<JoinRequest>,
        now: u64,
    ) -> Result<JoinGrant> {
        self.accept_as(introducer, state, request, true, now)
    }

    fn accept_as(
        &mut self,
        introducer: &DeviceKey,
        state: &mut GroupState,
        request: &Signed<JoinRequest>,
        browser: bool,
        now: u64,
    ) -> Result<JoinGrant> {
        let body = self.check(state, request, now)?;
        if introducer.id() != self.offer.introducer {
            return Err(IdentityError::WrongSigner);
        }
        let mut updated = state.clone();
        updated.add_device_from(introducer, body.device, &body.name, body.machine, browser, now)?;
        *state = updated;
        self.used = true;
        Ok(JoinGrant { state: state.clone() })
    }

    /// Takes a grant whose state the caller made elsewhere (the writer of the group folder signed
    /// the `Add`): checks the request as [`accept`](Self::accept) does and that `state` admits the
    /// device, and uses up the code.
    pub fn grant_from(&mut self, state: &GroupState, request: &Signed<JoinRequest>, now: u64) -> Result<JoinGrant> {
        let body = self.check(state, request, now)?;
        if !state.admits(&body.device) {
            return Err(IdentityError::NotMember);
        }
        self.used = true;
        Ok(JoinGrant { state: state.clone() })
    }

    /// The request after the checks, for a caller that has the `Add` signed elsewhere.
    pub fn checked(&self, state: &GroupState, request: &Signed<JoinRequest>, now: u64) -> Result<JoinRequest> {
        self.check(state, request, now)
    }
}

impl JoinRequest {
    /// Not for display: whether two requests carry the same token (tests).
    #[cfg(test)]
    fn token(&self) -> &[u8; 32] {
        &self.token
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
    use crate::recovery::RecoveryKey;

    fn introducer() -> (DeviceKey, GroupState, Pairing) {
        let device = DeviceKey::generate();
        let state = GroupState::create(&RecoveryKey::generate(), &device, "desktop", 1000).unwrap();
        let pairing = Pairing::start(
            state.group(),
            device.id(),
            vec!["relay=https://relay.example".into(), "addr=192.0.2.1:4000".into()],
            1000,
            120,
        );
        (device, state, pairing)
    }

    #[test]
    fn offer_encodes_and_decodes() {
        let (device, _, pairing) = introducer();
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
        let (_, _, pairing) = introducer();
        let qr = pairing.offer().to_qr().unwrap();
        assert!(qr.width() >= 21 && qr.width() <= 177);
    }

    #[test]
    fn debug_hides_the_token() {
        let (_, _, pairing) = introducer();
        assert!(!format!("{:?}", pairing.offer()).contains("token"));
    }

    #[test]
    fn full_pairing_gives_the_new_device_the_group_and_no_secret() {
        let (device, mut state, mut pairing) = introducer();
        let joiner = DeviceKey::generate();
        let offer = PairingOffer::decode(&pairing.offer().encode()).unwrap();
        let request = offer.join_request(&joiner, "tablet").unwrap();
        let grant = pairing.accept(&device, &mut state, &request, 1010).unwrap();
        assert!(state.admits(&joiner.id()));
        assert_eq!(state.member(&joiner.id()).unwrap().added_by, vec![device.id()]);
        let bytes = grant.to_bytes().unwrap();
        let grant = JoinGrant::from_bytes(&bytes).unwrap();
        let theirs = grant.open(&joiner, &offer.group).unwrap();
        assert!(theirs.admits(&joiner.id()));
        // The grant is the group state and nothing else.
        assert_eq!(bytes, state.to_bytes().unwrap());
    }

    fn grant_for(joiner: &DeviceKey) -> (DeviceKey, GroupState, JoinGrant) {
        let (device, mut state, mut pairing) = introducer();
        let request = pairing.offer().join_request(joiner, "tablet").unwrap();
        let grant = pairing.accept(&device, &mut state, &request, 1010).unwrap();
        (device, state, grant)
    }

    #[test]
    fn a_grant_carries_introductions_and_a_plain_reader_ignores_them() {
        let joiner = DeviceKey::generate();
        let (device, state, grant) = grant_for(&joiner);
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
        assert!(back.open(&joiner, &state.group()).is_ok());
        assert!(JoinGrant::from_bytes(&bytes).unwrap().open(&joiner, &state.group()).is_ok());
    }

    #[test]
    fn a_grant_without_introductions_or_with_garbage_after_it_reads_as_none() {
        let joiner = DeviceKey::generate();
        let (_, state, grant) = grant_for(&joiner);
        let plain = grant.to_bytes().unwrap();
        assert!(JoinGrant::from_bytes_with(&plain).unwrap().1.is_empty());
        let mut garbled = plain.clone();
        garbled.extend([0xff; 9]);
        let (g, none) = JoinGrant::from_bytes_with(&garbled).unwrap();
        assert!(none.is_empty() && g.open(&joiner, &state.group()).is_ok());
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
        let (device, mut state, mut pairing) = introducer();
        let offer = pairing.offer().clone();
        let first = offer.join_request(&DeviceKey::generate(), "a").unwrap();
        pairing.accept(&device, &mut state, &first, 1001).unwrap();
        let second = offer.join_request(&DeviceKey::generate(), "b").unwrap();
        assert!(matches!(pairing.accept(&device, &mut state, &second, 1002), Err(IdentityError::AlreadyUsed)));
    }

    #[test]
    fn an_expired_code_is_refused() {
        let (device, mut state, mut pairing) = introducer();
        let request = pairing.offer().join_request(&DeviceKey::generate(), "late").unwrap();
        assert!(matches!(pairing.accept(&device, &mut state, &request, 1121), Err(IdentityError::Expired)));
    }

    #[test]
    fn a_wrong_token_is_refused_and_the_code_stays_usable() {
        let (device, mut state, mut pairing) = introducer();
        let (_, _, other) = introducer();
        let joiner = DeviceKey::generate();
        let bad = other.offer().join_request(&joiner, "x").unwrap();
        assert!(pairing.accept(&device, &mut state, &bad, 1001).is_err());
        let good = pairing.offer().join_request(&joiner, "x").unwrap();
        assert_ne!(bad.verify().unwrap().token(), good.verify().unwrap().token());
        assert!(pairing.accept(&device, &mut state, &good, 1002).is_ok());
    }

    #[test]
    fn a_request_signed_by_another_key_is_refused() {
        let (device, mut state, mut pairing) = introducer();
        let joiner = DeviceKey::generate();
        let impostor = DeviceKey::generate();
        let genuine = pairing.offer().join_request(&joiner, "x").unwrap();
        let body = genuine.verify().unwrap();
        let forged = Signed::sign(&impostor, &body).unwrap();
        assert!(matches!(pairing.accept(&device, &mut state, &forged, 1001), Err(IdentityError::WrongSigner)));
    }

    #[test]
    fn a_grant_for_another_device_does_not_open() {
        let (device, mut state, mut pairing) = introducer();
        let joiner = DeviceKey::generate();
        let request = pairing.offer().join_request(&joiner, "x").unwrap();
        let grant = pairing.accept(&device, &mut state, &request, 1001).unwrap();
        assert!(grant.open(&DeviceKey::generate(), &state.group()).is_err());
    }

    #[test]
    fn only_the_device_that_shows_the_code_signs_the_add() {
        let (_, mut state, mut pairing) = introducer();
        let request = pairing.offer().join_request(&DeviceKey::generate(), "x").unwrap();
        assert!(matches!(
            pairing.accept(&DeviceKey::generate(), &mut state, &request, 1001),
            Err(IdentityError::WrongSigner)
        ));
    }

    #[test]
    fn a_browser_is_marked_and_adds_nobody() {
        let (device, mut state, mut pairing) = introducer();
        let browser = DeviceKey::generate();
        let request = pairing.offer().join_request(&browser, "browser").unwrap();
        pairing.accept_browser(&device, &mut state, &request, 1001).unwrap();
        assert!(state.member(&browser.id()).unwrap().browser);
        assert!(state.add_device(&browser, DeviceKey::generate().id(), "x", 1002).is_err());
    }

    // ---- the same machine again ----

    fn hint(state: &GroupState, raw: &str) -> MachineHint {
        MachineHint::derive(&state.group(), raw).unwrap()
    }

    /// A group of the introducer and one tablet that was added from the machine `fake-tablet`.
    fn group_with_a_tablet() -> (DeviceKey, DeviceKey, GroupState, Pairing) {
        let (device, mut state, mut pairing) = introducer();
        let tablet = DeviceKey::generate();
        let h = hint(&state, "fake-tablet");
        let request = pairing.offer().join_request_from(&tablet, "Fake Tab S9", Some(h)).unwrap();
        pairing.accept(&device, &mut state, &request, 1005).unwrap();
        let pairing = Pairing::start(state.group(), device.id(), vec!["addr=192.0.2.1:4000".into()], 1100, 120);
        (device, tablet, state, pairing)
    }

    #[test]
    fn a_request_of_an_earlier_version_reads_as_no_hint() {
        let (device, mut state, _) = introducer();
        let joiner = DeviceKey::generate();
        #[derive(Serialize)]
        struct Earlier {
            group: GroupId,
            device: DeviceId,
            name: String,
            token: [u8; 32],
        }
        let mut pairing = Pairing::start(state.group(), device.id(), vec![], 1000, 120);
        let token = *pairing.offer().token_bytes();
        let body = Earlier { group: state.group(), device: joiner.id(), name: "old".into(), token };
        let bytes = postcard::to_stdvec(&body).unwrap();
        #[derive(Serialize)]
        struct Envelope {
            body: Vec<u8>,
            signer: [u8; 32],
            signature: Vec<u8>,
        }
        let signature = crate::signed::sign_raw(&joiner, JoinRequest::CONTEXT, &bytes);
        let signed =
            postcard::to_stdvec(&Envelope { body: bytes, signer: *joiner.id().as_bytes(), signature }).unwrap();
        let request = Signed::<JoinRequest>::from_bytes(&signed).unwrap();
        assert_eq!(request.verify().unwrap().machine, None);
        pairing.accept(&device, &mut state, &request, 1010).unwrap();
        assert!(state.admits(&joiner.id()));
        assert_eq!(state.machine_of(&joiner.id()), None);
    }

    #[test]
    fn accepting_records_the_machine_with_the_new_entry() {
        let (_, tablet, state, _) = group_with_a_tablet();
        assert_eq!(state.machine_of(&tablet.id()), Some(hint(&state, "fake-tablet")));
    }

    #[test]
    fn the_same_machine_again_is_named_and_added_as_a_new_device() {
        let (device, tablet, mut state, mut pairing) = group_with_a_tablet();
        let again = DeviceKey::generate();
        let request = pairing.offer().join_request_from(&again, "tablet", Some(hint(&state, "fake-tablet"))).unwrap();
        let before = state.to_bytes().unwrap();
        let found = pairing.inspect(&state, &request, 1110).unwrap();
        assert_eq!(found.same_machine.map(|d| d.id), Some(tablet.id()));
        assert_eq!(state.to_bytes().unwrap(), before, "inspect changes nothing");
        // The old entry stays: only the recovery code removes it.
        pairing.accept(&device, &mut state, &request, 1111).unwrap();
        assert!(state.admits(&again.id()) && state.admits(&tablet.id()));
    }

    #[test]
    fn inspect_finds_nothing_without_a_hint_or_for_another_machine_or_the_introducer() {
        let (device, _, mut state, pairing) = group_with_a_tablet();
        let joiner = DeviceKey::generate();
        let none = pairing.offer().join_request(&joiner, "new").unwrap();
        assert_eq!(pairing.inspect(&state, &none, 1110).unwrap().same_machine, None);
        let other = pairing.offer().join_request_from(&joiner, "new", Some(hint(&state, "fake-other"))).unwrap();
        assert_eq!(pairing.inspect(&state, &other, 1110).unwrap().same_machine, None);
        let mine = hint(&state, "fake-introducer");
        state.describe_self(&device, "desktop", Some(mine), 1050).unwrap();
        let same = pairing.offer().join_request_from(&joiner, "new", Some(mine)).unwrap();
        assert_eq!(pairing.inspect(&state, &same, 1110).unwrap().same_machine, None);
        let late = pairing.offer().join_request(&joiner, "late").unwrap();
        assert!(matches!(pairing.inspect(&state, &late, 1221), Err(IdentityError::Expired)));
    }
}
