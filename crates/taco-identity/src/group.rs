//! The device list, revocations and the checks a node makes before it accepts a device.
//!
//! The device list is signed with the group key. A revocation is signed with the key of a
//! device that is in the list and not revoked itself, so the entry says who revoked whom.
//! A revoked device stays revoked: adding the same key again is refused.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::error::{IdentityError, Result};
use crate::keys::{DeviceId, DeviceKey, GroupId, GroupKey};
use crate::signed::{Document, Signed};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceEntry {
    pub id: DeviceId,
    pub name: String,
    pub added_at: u64,
}

/// The members of a group. A higher `version` replaces a lower one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceList {
    pub group: GroupId,
    pub version: u64,
    pub devices: Vec<DeviceEntry>,
}

impl Document for DeviceList {
    const CONTEXT: &'static str = "taco/device-list/1";
}

/// The statement that a device no longer belongs to the group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revocation {
    pub group: GroupId,
    pub device: DeviceId,
    pub at: u64,
}

impl Document for Revocation {
    const CONTEXT: &'static str = "taco/revocation/1";
}

/// A device's own statement of what it is called. Only the device itself signs it, so a device
/// can rename itself and nobody else. It does not touch membership: that stays with the signed
/// device list and the revocations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameRecord {
    pub group: GroupId,
    pub device: DeviceId,
    pub name: String,
    pub at: u64,
}

impl Document for NameRecord {
    const CONTEXT: &'static str = "taco/device-name/1";
}

/// The longest device name, in characters.
pub const MAX_NAME_CHARS: usize = 64;

/// A name as the group keeps it: no control characters, trimmed, at most [`MAX_NAME_CHARS`].
/// Empty if nothing is left.
pub fn clean_name(name: &str) -> String {
    let no_control: String = name.chars().filter(|c| !c.is_control()).collect();
    let cut: String = no_control.trim().chars().take(MAX_NAME_CHARS).collect();
    cut.trim().to_owned()
}

/// A message one device signs for another. The signer is the sender.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub sent_at: u64,
    pub body: Vec<u8>,
}

impl Document for Message {
    const CONTEXT: &'static str = "taco/message/1";
}

/// The device list and the revocations of one group, checked on every load and merge.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GroupState {
    group: GroupId,
    list: Signed<DeviceList>,
    revocations: Vec<Signed<Revocation>>,
    /// Name records, at most one per device (the newest), sorted by device. Last in the encoding:
    /// a node of an earlier version reads the bytes without them and ignores the rest.
    names: Vec<Signed<NameRecord>>,
}

/// The encoding before name records existed.
#[derive(Deserialize)]
struct LegacyState {
    group: GroupId,
    list: Signed<DeviceList>,
    revocations: Vec<Signed<Revocation>>,
}

impl GroupState {
    /// Starts a group with its first device.
    pub fn create(group_key: &GroupKey, first: &DeviceKey, name: &str, now: u64) -> Result<Self> {
        let group = group_key.id();
        let list = DeviceList {
            group,
            version: 1,
            devices: vec![DeviceEntry { id: first.id(), name: name.to_owned(), added_at: now }],
        };
        Ok(Self { group, list: Signed::sign(group_key, &list)?, revocations: Vec::new(), names: Vec::new() })
    }

    pub fn group(&self) -> GroupId {
        self.group
    }

    /// The verified device list.
    pub fn list(&self) -> Result<DeviceList> {
        let list = self.list.verify_from(self.group.as_bytes())?;
        if list.group != self.group {
            return Err(IdentityError::WrongGroup);
        }
        Ok(list)
    }

    /// The revocations that count: signed by a member who was not revoked at that point.
    fn effective_revocations(&self, list: &DeviceList) -> Vec<Revocation> {
        let mut candidates: Vec<(Revocation, [u8; 32])> = self
            .revocations
            .iter()
            .filter_map(|signed| Some((signed.verify().ok()?, *signed.signer())))
            .filter(|(rev, _)| rev.group == self.group)
            .collect();
        candidates.sort_by_key(|(rev, _)| rev.at);
        let mut accepted: Vec<Revocation> = Vec::new();
        for (rev, signer) in candidates {
            let is_member = list.devices.iter().any(|d| d.id.as_bytes() == &signer);
            let signer_revoked = accepted.iter().any(|a| a.device.as_bytes() == &signer);
            if is_member && !signer_revoked {
                accepted.push(rev);
            }
        }
        accepted
    }

    pub fn is_revoked(&self, id: &DeviceId) -> bool {
        match self.list() {
            Ok(list) => self.effective_revocations(&list).iter().any(|r| &r.device == id),
            Err(_) => true,
        }
    }

    /// Whether a node accepts a connection or a signed entry from this device.
    pub fn admits(&self, id: &DeviceId) -> bool {
        match self.list() {
            Ok(list) => {
                list.devices.iter().any(|d| &d.id == id)
                    && !self.effective_revocations(&list).iter().any(|r| &r.device == id)
            }
            Err(_) => false,
        }
    }

    /// The devices a node accepts, in list order.
    pub fn members(&self) -> Result<Vec<DeviceEntry>> {
        let list = self.list()?;
        let revoked: HashSet<DeviceId> = self.effective_revocations(&list).into_iter().map(|r| r.device).collect();
        Ok(list
            .devices
            .into_iter()
            .filter(|d| !revoked.contains(&d.id))
            .map(|mut d| {
                if let Some(name) = self.own_name(&d.id) {
                    d.name = name;
                }
                d
            })
            .collect())
    }

    /// The name a device gave itself, if it did and the record is valid.
    fn own_name(&self, id: &DeviceId) -> Option<String> {
        let record = self.names.iter().find(|s| s.signer() == id.as_bytes())?.verify().ok()?;
        (record.group == self.group && &record.device == id).then_some(record.name)
    }

    /// The name of a member as the group shows it: its own record, else the list's entry.
    pub fn name_of(&self, id: &DeviceId) -> Option<String> {
        self.members().ok()?.into_iter().find(|d| &d.id == id).map(|d| d.name)
    }

    /// Records the new name of this device, signed by its key. Only an admitted device may do it,
    /// and only for itself. Returns false when the name is the one already shown.
    pub fn rename_self(&mut self, key: &DeviceKey, name: &str, now: u64) -> Result<bool> {
        let name = clean_name(name);
        if name.is_empty() {
            return Err(IdentityError::Malformed("device name"));
        }
        let me = key.id();
        if !self.admits(&me) {
            return Err(IdentityError::NotMember);
        }
        if self.name_of(&me).as_deref() == Some(name.as_str()) {
            return Ok(false);
        }
        let held = self.names.iter().find(|s| s.signer() == me.as_bytes()).and_then(|s| s.verify().ok());
        let at = now.max(held.map_or(0, |r| r.at + 1));
        let record = NameRecord { group: self.group, device: me, name, at };
        self.put_name(Signed::sign(key, &record)?);
        Ok(true)
    }

    fn put_name(&mut self, signed: Signed<NameRecord>) {
        self.names.retain(|s| s.signer() != signed.signer());
        self.names.push(signed);
        self.names.sort_by_key(|s| *s.signer());
    }

    /// Adds a device and signs the new list with the group key.
    pub fn add_device(&mut self, group_key: &GroupKey, id: DeviceId, name: &str, now: u64) -> Result<()> {
        if group_key.id() != self.group {
            return Err(IdentityError::WrongGroup);
        }
        let mut list = self.list()?;
        if self.is_revoked(&id) {
            return Err(IdentityError::Revoked);
        }
        if list.devices.iter().any(|d| d.id == id) {
            return Err(IdentityError::AlreadyMember);
        }
        list.devices.push(DeviceEntry { id, name: name.to_owned(), added_at: now });
        list.version += 1;
        self.list = Signed::sign(group_key, &list)?;
        Ok(())
    }

    /// Revokes `target`. `by` must be an admitted device; it may revoke itself.
    pub fn revoke(&mut self, by: &DeviceKey, target: DeviceId, now: u64) -> Result<()> {
        if !self.admits(&by.id()) {
            return Err(IdentityError::NotMember);
        }
        let list = self.list()?;
        if !list.devices.iter().any(|d| d.id == target) {
            return Err(IdentityError::NotMember);
        }
        let revocation = Revocation { group: self.group, device: target, at: now };
        self.revocations.push(Signed::sign(by, &revocation)?);
        Ok(())
    }

    /// Takes in what another copy of the state knows: the higher list version and every
    /// revocation. Returns an error and changes nothing if `other` does not verify.
    pub fn merge(&mut self, other: &GroupState) -> Result<()> {
        if other.group != self.group {
            return Err(IdentityError::WrongGroup);
        }
        let their_list = other.list()?;
        let mine = self.list()?;
        let mut merged = self.clone();
        if their_list.version > mine.version {
            merged.list = other.list.clone();
        }
        for signed in &other.revocations {
            // Only entries that verify and name this group are kept.
            let rev = signed.verify()?;
            if rev.group != self.group {
                return Err(IdentityError::WrongGroup);
            }
            let known = merged
                .revocations
                .iter()
                .any(|r| r.signer() == signed.signer() && r.verify().map(|x| x == rev).unwrap_or(false));
            if !known {
                merged.revocations.push(signed.clone());
            }
        }
        // Name records: one counts when its signer is the device it names, that device is in the
        // merged list, the name is clean, and it is newer than the one held. Others are skipped.
        let merged_list = merged.list()?;
        for signed in &other.names {
            let record = signed.verify()?;
            if record.group != self.group {
                return Err(IdentityError::WrongGroup);
            }
            let valid = record.device.as_bytes() == signed.signer()
                && merged_list.devices.iter().any(|d| d.id == record.device)
                && !record.name.is_empty()
                && clean_name(&record.name) == record.name;
            let newer = merged
                .names
                .iter()
                .find(|s| s.signer() == signed.signer())
                .and_then(|s| s.verify().ok())
                .is_none_or(|held| record.at > held.at);
            if valid && newer {
                merged.put_name(signed.clone());
            }
        }
        *self = merged;
        Ok(())
    }

    /// Verifies a signed message and that its sender is admitted.
    pub fn open_message(&self, signed: &Signed<Message>) -> Result<(DeviceId, Message)> {
        let message = signed.verify()?;
        let sender = DeviceId::from_bytes(*signed.signer())?;
        if !self.admits(&sender) {
            return Err(if self.is_revoked(&sender) { IdentityError::Revoked } else { IdentityError::NotMember });
        }
        Ok((sender, message))
    }

    /// Verifies any document signed by an admitted device.
    pub fn open_from_member<T: Document>(&self, signed: &Signed<T>) -> Result<(DeviceId, T)> {
        let document = signed.verify()?;
        let sender = DeviceId::from_bytes(*signed.signer())?;
        if !self.admits(&sender) {
            return Err(IdentityError::NotMember);
        }
        Ok((sender, document))
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        postcard::to_stdvec(self).map_err(|e| IdentityError::Encoding(e.to_string()))
    }

    /// Decodes and verifies. A state whose list or revocations do not verify is refused.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let state: Self = match postcard::from_bytes(bytes) {
            Ok(state) => state,
            Err(_) => {
                let old: LegacyState =
                    postcard::from_bytes(bytes).map_err(|_| IdentityError::Malformed("group state"))?;
                Self { group: old.group, list: old.list, revocations: old.revocations, names: Vec::new() }
            }
        };
        state.list()?;
        for signed in &state.names {
            let record = signed.verify()?;
            if record.group != state.group {
                return Err(IdentityError::WrongGroup);
            }
        }
        for signed in &state.revocations {
            let rev = signed.verify()?;
            if rev.group != state.group {
                return Err(IdentityError::WrongGroup);
            }
        }
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Setup {
        group_key: GroupKey,
        a: DeviceKey,
        b: DeviceKey,
        state: GroupState,
    }

    fn setup() -> Setup {
        let group_key = GroupKey::generate();
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let mut state = GroupState::create(&group_key, &a, "desktop", 100).unwrap();
        state.add_device(&group_key, b.id(), "tablet", 200).unwrap();
        Setup { group_key, a, b, state }
    }

    #[test]
    fn members_are_admitted_and_strangers_are_not() {
        let s = setup();
        assert!(s.state.admits(&s.a.id()));
        assert!(s.state.admits(&s.b.id()));
        assert!(!s.state.admits(&DeviceKey::generate().id()));
        assert_eq!(s.state.list().unwrap().version, 2);
    }

    #[test]
    fn revocation_removes_admission() {
        let mut s = setup();
        s.state.revoke(&s.a, s.b.id(), 300).unwrap();
        assert!(!s.state.admits(&s.b.id()));
        assert!(s.state.is_revoked(&s.b.id()));
        assert!(s.state.admits(&s.a.id()));
        assert_eq!(s.state.members().unwrap().len(), 1);
    }

    #[test]
    fn revoked_device_cannot_come_back() {
        let mut s = setup();
        s.state.revoke(&s.a, s.b.id(), 300).unwrap();
        let err = s.state.add_device(&s.group_key, s.b.id(), "tablet", 400).unwrap_err();
        assert!(matches!(err, IdentityError::AlreadyMember | IdentityError::Revoked));
    }

    #[test]
    fn revoked_device_cannot_revoke_others() {
        let mut s = setup();
        s.state.revoke(&s.a, s.b.id(), 300).unwrap();
        assert!(matches!(s.state.revoke(&s.b, s.a.id(), 400), Err(IdentityError::NotMember)));
    }

    #[test]
    fn revocation_signed_by_a_stranger_is_ignored() {
        let mut s = setup();
        let stranger = DeviceKey::generate();
        let forged = Revocation { group: s.state.group(), device: s.a.id(), at: 500 };
        s.state.revocations.push(Signed::sign(&stranger, &forged).unwrap());
        assert!(s.state.admits(&s.a.id()));
    }

    #[test]
    fn merge_takes_newer_list_and_all_revocations() {
        let s = setup();
        let c = DeviceKey::generate();
        let mut left = s.state.clone();
        let mut right = s.state.clone();
        right.add_device(&s.group_key, c.id(), "laptop", 300).unwrap();
        left.revoke(&s.a, s.b.id(), 310).unwrap();
        left.merge(&right).unwrap();
        assert!(left.admits(&c.id()));
        assert!(!left.admits(&s.b.id()));
        // Merging twice changes nothing.
        let before = left.to_bytes().unwrap();
        left.merge(&right).unwrap();
        assert_eq!(left.to_bytes().unwrap(), before);
    }

    #[test]
    fn merge_refuses_another_group() {
        let s = setup();
        let other = GroupState::create(&GroupKey::generate(), &s.a, "x", 1).unwrap();
        let mut mine = s.state.clone();
        assert!(matches!(mine.merge(&other), Err(IdentityError::WrongGroup)));
    }

    #[test]
    fn serialization_round_trip_and_tamper_check() {
        let s = setup();
        let bytes = s.state.to_bytes().unwrap();
        let again = GroupState::from_bytes(&bytes).unwrap();
        assert!(again.admits(&s.b.id()));
        let mut broken = bytes.clone();
        let n = broken.len() / 2;
        broken[n] ^= 0xff;
        assert!(GroupState::from_bytes(&broken).is_err());
    }

    #[test]
    fn messages_from_members_open_and_others_do_not() {
        let mut s = setup();
        let msg = Message { sent_at: 1, body: b"hi".to_vec() };
        let signed = Signed::sign(&s.b, &msg).unwrap();
        let (from, got) = s.state.open_message(&signed).unwrap();
        assert_eq!(from, s.b.id());
        assert_eq!(got, msg);

        let stranger = Signed::sign(&DeviceKey::generate(), &msg).unwrap();
        assert!(matches!(s.state.open_message(&stranger), Err(IdentityError::NotMember)));

        s.state.revoke(&s.a, s.b.id(), 500).unwrap();
        assert!(matches!(s.state.open_message(&signed), Err(IdentityError::Revoked)));
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    fn trio() -> (GroupKey, DeviceKey, DeviceKey, GroupState) {
        let gk = GroupKey::generate();
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let mut state = GroupState::create(&gk, &a, "desk-a", 100).unwrap();
        state.add_device(&gk, b.id(), "tablet", 200).unwrap();
        (gk, a, b, state)
    }

    #[test]
    fn a_device_renames_itself_and_the_name_travels_with_a_merge() {
        let (_gk, a, b, mut at_b) = trio();
        let mut at_a = at_b.clone();
        assert!(at_b.rename_self(&b, "  Fake Tab S9 ", 300).unwrap());
        assert!(!at_b.rename_self(&b, "Fake Tab S9", 301).unwrap(), "same name, nothing to announce");
        assert_eq!(at_a.name_of(&b.id()).as_deref(), Some("tablet"));
        at_a.merge(&at_b).unwrap();
        assert_eq!(at_a.name_of(&b.id()).as_deref(), Some("Fake Tab S9"));
        assert_eq!(at_a.name_of(&a.id()).as_deref(), Some("desk-a"));
        assert_eq!(at_a.list().unwrap().version, 2, "the signed list is untouched");
    }

    #[test]
    fn the_newest_record_wins_in_any_order() {
        let (_gk, _a, b, base) = trio();
        let mut one = base.clone();
        one.rename_self(&b, "first", 300).unwrap();
        let mut two = one.clone();
        two.rename_self(&b, "second", 250).unwrap();
        let mut x = base.clone();
        x.merge(&two).unwrap();
        x.merge(&one).unwrap();
        let mut y = base.clone();
        y.merge(&one).unwrap();
        y.merge(&two).unwrap();
        assert_eq!(x.name_of(&b.id()).as_deref(), Some("second"));
        assert_eq!(x.to_bytes().unwrap(), y.to_bytes().unwrap());
    }

    #[test]
    fn a_device_cannot_rename_another() {
        let (_gk, a, b, base) = trio();
        let forged = NameRecord { group: base.group(), device: a.id(), name: "mine now".into(), at: 999 };
        let mut theirs = base.clone();
        theirs.put_name(Signed::sign(&b, &forged).unwrap());
        let mut at_a = base.clone();
        at_a.merge(&theirs).unwrap();
        assert_eq!(at_a.name_of(&a.id()).as_deref(), Some("desk-a"));
        assert_eq!(at_a.name_of(&b.id()).as_deref(), Some("tablet"));
    }

    #[test]
    fn a_stranger_and_a_revoked_name_do_not_count() {
        let (_gk, _a, _b, base) = trio();
        let stranger = DeviceKey::generate();
        let record = NameRecord { group: base.group(), device: stranger.id(), name: "x".into(), at: 5 };
        let mut theirs = base.clone();
        theirs.put_name(Signed::sign(&stranger, &record).unwrap());
        let mut mine = base.clone();
        mine.merge(&theirs).unwrap();
        assert!(mine.name_of(&stranger.id()).is_none());
        let mut s2 = base.clone();
        assert!(matches!(s2.rename_self(&stranger, "x", 1), Err(IdentityError::NotMember)));
    }

    #[test]
    fn names_are_cleaned_and_bounded() {
        assert_eq!(clean_name("  a\u{7}b  "), "ab");
        assert_eq!(clean_name(&"x".repeat(200)).chars().count(), MAX_NAME_CHARS);
        let (_gk, _a, b, mut s) = trio();
        assert!(s.rename_self(&b, "   ", 1).is_err());
    }

    #[test]
    fn a_state_without_names_still_loads_and_names_survive_the_encoding() {
        let (_gk, _a, b, mut s) = trio();
        let legacy = {
            #[derive(Serialize)]
            struct Old<'a> {
                group: GroupId,
                list: &'a Signed<DeviceList>,
                revocations: &'a Vec<Signed<Revocation>>,
            }
            postcard::to_stdvec(&Old { group: s.group, list: &s.list, revocations: &s.revocations }).unwrap()
        };
        let loaded = GroupState::from_bytes(&legacy).unwrap();
        assert_eq!(loaded.members().unwrap().len(), 2);
        s.rename_self(&b, "kept", 5).unwrap();
        let again = GroupState::from_bytes(&s.to_bytes().unwrap()).unwrap();
        assert_eq!(again.name_of(&b.id()).as_deref(), Some("kept"));
    }
}
