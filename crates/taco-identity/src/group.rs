//! The device list, revocations and the checks a node makes before it accepts a device.
//!
//! The device list is signed with the group key. A revocation is signed with the key of a
//! device that is in the list and not revoked itself, so the entry says who revoked whom.
//! A revoked device stays revoked: adding the same key again is refused.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::error::{IdentityError, Result};
use crate::keys::{DeviceId, DeviceKey, GroupId, GroupKey};
use crate::machine::MachineHint;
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

/// Which machine a device was added from, as the introducer saw it ([`MachineHint`]). Signed with
/// the group key, so only a device that holds the group key can write one. It is a hint for the
/// question "is this the device that was here before": it says nothing about membership.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineRecord {
    pub group: GroupId,
    pub device: DeviceId,
    pub hint: MachineHint,
    pub at: u64,
}

impl Document for MachineRecord {
    const CONTEXT: &'static str = "taco/machine-record/1";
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
    /// Machine records, at most one per device (the newest), sorted by device. After the names for
    /// the same reason: an earlier node ignores them (and drops them when it saves the state).
    machines: Vec<Signed<MachineRecord>>,
}

/// The encoding before machine records existed.
#[derive(Deserialize)]
struct NamedState {
    group: GroupId,
    list: Signed<DeviceList>,
    revocations: Vec<Signed<Revocation>>,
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
        Ok(Self {
            group,
            list: Signed::sign(group_key, &list)?,
            revocations: Vec::new(),
            names: Vec::new(),
            machines: Vec::new(),
        })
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

    /// The machine hint recorded for a device, if there is a valid record.
    pub fn machine_of(&self, id: &DeviceId) -> Option<MachineHint> {
        let signed = self
            .machines
            .iter()
            .find(|s| s.verify_from(self.group.as_bytes()).is_ok_and(|r| &r.device == id && r.group == self.group))?;
        signed.verify().ok().map(|r| r.hint)
    }

    /// The member, other than those in `except`, that was added from the machine `hint` names. When
    /// several were, the one added last. This is the question the introducer asks a device that
    /// joins: "is that you again?".
    pub fn same_machine(&self, hint: &MachineHint, except: &[DeviceId]) -> Option<DeviceEntry> {
        self.members()
            .ok()?
            .into_iter()
            .filter(|d| !except.contains(&d.id) && self.machine_of(&d.id).as_ref() == Some(hint))
            .max_by_key(|d| d.added_at)
    }

    /// Records, with the group key, the machine a member is on. A newer record replaces an older one.
    pub fn record_machine(&mut self, group_key: &GroupKey, id: DeviceId, hint: MachineHint, now: u64) -> Result<()> {
        if group_key.id() != self.group {
            return Err(IdentityError::WrongGroup);
        }
        if !self.list()?.devices.iter().any(|d| d.id == id) {
            return Err(IdentityError::NotMember);
        }
        let held = self.machines.iter().filter_map(|s| s.verify().ok()).find(|r| r.device == id);
        let at = now.max(held.map_or(0, |r| r.at + 1));
        let record = MachineRecord { group: self.group, device: id, hint, at };
        self.put_machine(Signed::sign(group_key, &record)?);
        Ok(())
    }

    fn put_machine(&mut self, signed: Signed<MachineRecord>) {
        let device = signed.verify().ok().map(|r| r.device);
        self.machines.retain(|s| s.verify().ok().map(|r| r.device) != device);
        self.machines.push(signed);
        self.machines.sort_by_key(|s| s.verify().map(|r| *r.device.as_bytes()).unwrap_or([0; 32]));
    }

    /// Adds a device that joined from the machine `hint` names (when it sent one).
    pub fn add_device_from(
        &mut self,
        group_key: &GroupKey,
        id: DeviceId,
        name: &str,
        hint: Option<MachineHint>,
        now: u64,
    ) -> Result<()> {
        let mut next = self.clone();
        next.add_device(group_key, id, name, now)?;
        if let Some(hint) = hint {
            next.record_machine(group_key, id, hint, now)?;
        }
        *self = next;
        Ok(())
    }

    /// A device that joins again from the machine of `old`: `old` is revoked by `by` and the new
    /// device is added under the name `old` had, from the same machine. `by` is the introducer, a
    /// device that is admitted and not `old` itself. Nothing changes when any step fails.
    pub fn replace_device(
        &mut self,
        group_key: &GroupKey,
        by: &DeviceKey,
        old: DeviceId,
        new: DeviceId,
        hint: MachineHint,
        now: u64,
    ) -> Result<()> {
        if old == by.id() || old == new {
            return Err(IdentityError::Malformed("a device cannot replace itself"));
        }
        let name = self.name_of(&old).ok_or(IdentityError::NotMember)?;
        let mut next = self.clone();
        next.revoke(by, old, now)?;
        next.add_device_from(group_key, new, &name, Some(hint), now)?;
        *self = next;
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

    /// Removes another member from the group: `by`, an admitted device, signs the revocation of
    /// `target`. A device does not remove itself this way (it leaves the group), and a device
    /// that is removed already is not removed twice. The key of `target` stays out for good: the
    /// machine returns only with a new key, by pairing again.
    pub fn remove_device(&mut self, by: &DeviceKey, target: DeviceId, now: u64) -> Result<()> {
        if target == by.id() {
            return Err(IdentityError::Malformed("this device leaves the group instead of removing itself"));
        }
        if self.is_revoked(&target) {
            return Err(IdentityError::Revoked);
        }
        self.revoke(by, target, now)
    }

    /// The member a person means by `query`: its whole id, the first characters of the id (at least
    /// four, as the panel and `taco-node group list` show eight), or its name, compared without
    /// regard to case. A query that fits several members is refused with their names and ids,
    /// so that nothing is removed by a guess.
    pub fn find_member(&self, query: &str) -> std::result::Result<DeviceEntry, String> {
        let query = query.trim();
        if query.is_empty() {
            return Err("name a device by its name or its id".to_owned());
        }
        let members = self.members().map_err(|e| e.to_string())?;
        let lower = query.to_lowercase();
        let by_id: Vec<&DeviceEntry> = if query.len() >= 4 && query.chars().all(|c| c.is_ascii_hexdigit()) {
            members.iter().filter(|d| d.id.to_hex().starts_with(&lower)).collect()
        } else {
            Vec::new()
        };
        let found: Vec<&DeviceEntry> =
            if by_id.is_empty() { members.iter().filter(|d| d.name.to_lowercase() == lower).collect() } else { by_id };
        match found.as_slice() {
            [one] => Ok((*one).clone()),
            [] => Err(format!("no device of the group is called or has the id `{query}`")),
            many => Err(format!(
                "`{query}` fits {} devices: {}; name one by its id",
                many.len(),
                many.iter().map(|d| format!("{} ({})", d.name, d.id.short())).collect::<Vec<_>>().join(", ")
            )),
        }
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
        // Machine records: signed by the group key, for a device of the merged list, newer than the one held.
        for signed in &other.machines {
            let record = signed.verify_from(self.group.as_bytes())?;
            if record.group != self.group {
                return Err(IdentityError::WrongGroup);
            }
            let listed = merged_list.devices.iter().any(|d| d.id == record.device);
            let newer = merged
                .machines
                .iter()
                .filter_map(|s| s.verify().ok())
                .find(|held| held.device == record.device)
                .is_none_or(|held| record.at > held.at);
            if listed && newer {
                merged.put_machine(signed.clone());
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
            Err(_) => match postcard::from_bytes::<NamedState>(bytes) {
                Ok(old) => Self {
                    group: old.group,
                    list: old.list,
                    revocations: old.revocations,
                    names: old.names,
                    machines: Vec::new(),
                },
                Err(_) => {
                    let old: LegacyState =
                        postcard::from_bytes(bytes).map_err(|_| IdentityError::Malformed("group state"))?;
                    Self {
                        group: old.group,
                        list: old.list,
                        revocations: old.revocations,
                        names: Vec::new(),
                        machines: Vec::new(),
                    }
                }
            },
        };
        state.list()?;
        for signed in &state.machines {
            let record = signed.verify_from(state.group.as_bytes())?;
            if record.group != state.group {
                return Err(IdentityError::WrongGroup);
            }
        }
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
    fn a_member_removes_another_but_not_itself_and_not_twice() {
        let mut s = setup();
        let mut elsewhere = s.state.clone();
        assert!(matches!(s.state.remove_device(&s.a, s.a.id(), 300), Err(IdentityError::Malformed(_))));
        s.state.remove_device(&s.a, s.b.id(), 300).unwrap();
        assert!(!s.state.admits(&s.b.id()));
        assert!(matches!(s.state.remove_device(&s.a, s.b.id(), 301), Err(IdentityError::Revoked)));
        let stranger = DeviceKey::generate();
        assert!(matches!(s.state.remove_device(&s.a, stranger.id(), 302), Err(IdentityError::NotMember)));
        // The removal travels with a merge, like any revocation.
        elsewhere.merge(&s.state).unwrap();
        assert!(!elsewhere.admits(&s.b.id()));
    }

    #[test]
    fn a_member_is_found_by_id_prefix_or_name_and_a_guess_is_refused() {
        let mut s = setup();
        assert_eq!(s.state.find_member(&s.b.id().short()).unwrap().id, s.b.id());
        assert_eq!(s.state.find_member(&s.b.id().to_hex()).unwrap().id, s.b.id());
        assert_eq!(s.state.find_member(" Tablet ").unwrap().id, s.b.id());
        assert!(s.state.find_member("phone").is_err());
        assert!(s.state.find_member("").is_err());
        let twin = DeviceKey::generate();
        s.state.add_device(&s.group_key, twin.id(), "tablet", 250).unwrap();
        let err = s.state.find_member("tablet").unwrap_err();
        assert!(err.contains("fits 2 devices"), "{err}");
        // A removed member is not found any more.
        s.state.remove_device(&s.a, twin.id(), 300).unwrap();
        assert_eq!(s.state.find_member("tablet").unwrap().id, s.b.id());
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
    fn hint(gk: &GroupKey, raw: &str) -> MachineHint {
        MachineHint::derive(&gk.id(), raw).unwrap()
    }

    #[test]
    fn a_machine_hint_finds_the_member_from_the_same_machine() {
        let (gk, a, b, mut s) = trio();
        let tablet = hint(&gk, "fake-tablet-id");
        s.record_machine(&gk, b.id(), tablet, 210).unwrap();
        assert_eq!(s.machine_of(&b.id()), Some(tablet));
        assert_eq!(s.machine_of(&a.id()), None);
        assert_eq!(s.same_machine(&tablet, &[]).map(|d| d.id), Some(b.id()));
        assert!(s.same_machine(&tablet, &[b.id()]).is_none(), "the introducer and the joiner are left out");
        assert!(s.same_machine(&hint(&gk, "fake-other-id"), &[]).is_none());
    }

    #[test]
    fn a_replacement_revokes_the_old_key_and_keeps_its_name() {
        let (gk, a, b, mut s) = trio();
        let tablet = hint(&gk, "fake-tablet-id");
        s.record_machine(&gk, b.id(), tablet, 210).unwrap();
        let again = DeviceKey::generate();
        s.replace_device(&gk, &a, b.id(), again.id(), tablet, 400).unwrap();
        assert!(s.is_revoked(&b.id()) && !s.admits(&b.id()));
        assert!(s.admits(&again.id()));
        assert_eq!(s.name_of(&again.id()).as_deref(), Some("tablet"));
        assert_eq!(s.machine_of(&again.id()), Some(tablet));
        assert_eq!(s.members().unwrap().len(), 2, "the list did not grow");
        // The old key stays out for good, and the revocation names the introducer.
        assert!(s.add_device(&gk, b.id(), "tablet", 500).is_err());
        let back = GroupState::from_bytes(&s.to_bytes().unwrap()).unwrap();
        assert!(back.admits(&again.id()) && !back.admits(&b.id()));
        assert_eq!(back.same_machine(&tablet, &[]).map(|d| d.id), Some(again.id()));
    }

    #[test]
    fn a_replacement_that_cannot_work_changes_nothing() {
        let (gk, a, b, mut s) = trio();
        let tablet = hint(&gk, "fake-tablet-id");
        let before = s.to_bytes().unwrap();
        let new = DeviceKey::generate().id();
        // The introducer is not replaced by itself, a stranger is not replaced, a stranger cannot replace.
        assert!(s.replace_device(&gk, &a, a.id(), new, tablet, 400).is_err());
        assert!(s.replace_device(&gk, &a, DeviceKey::generate().id(), new, tablet, 400).is_err());
        assert!(s.replace_device(&gk, &DeviceKey::generate(), b.id(), new, tablet, 400).is_err());
        assert!(s.replace_device(&GroupKey::generate(), &a, b.id(), new, tablet, 400).is_err());
        assert_eq!(s.to_bytes().unwrap(), before);
    }

    #[test]
    fn machine_records_travel_with_a_merge_and_only_for_listed_devices() {
        let (gk, a, b, mut at_a) = trio();
        let mut at_b = at_a.clone();
        let tablet = hint(&gk, "fake-tablet-id");
        at_a.record_machine(&gk, b.id(), tablet, 210).unwrap();
        at_b.merge(&at_a).unwrap();
        assert_eq!(at_b.machine_of(&b.id()), Some(tablet));
        // A record signed by a device key, or for another group's key, does not load.
        let forged = MachineRecord { group: at_a.group, device: a.id(), hint: tablet, at: 1 };
        let mut bad = at_a.clone();
        bad.machines.push(Signed::sign(&a, &forged).unwrap());
        assert!(GroupState::from_bytes(&bad.to_bytes().unwrap()).is_err());
        assert!(at_b.merge(&bad).is_err());
    }

    #[test]
    fn a_state_with_names_but_without_machine_records_still_loads() {
        let (gk, _a, b, mut s) = trio();
        s.rename_self(&b, "kept", 5).unwrap();
        let named = {
            #[derive(Serialize)]
            struct Old<'a> {
                group: GroupId,
                list: &'a Signed<DeviceList>,
                revocations: &'a Vec<Signed<Revocation>>,
                names: &'a Vec<Signed<NameRecord>>,
            }
            postcard::to_stdvec(&Old { group: s.group, list: &s.list, revocations: &s.revocations, names: &s.names })
                .unwrap()
        };
        let loaded = GroupState::from_bytes(&named).unwrap();
        assert_eq!(loaded.name_of(&b.id()).as_deref(), Some("kept"));
        assert_eq!(loaded.machine_of(&b.id()), None);
        // And an earlier reader takes the new encoding by ignoring what follows the names.
        let mut with = loaded;
        with.record_machine(&gk, b.id(), hint(&gk, "fake-tablet-id"), 9).unwrap();
        let bytes = with.to_bytes().unwrap();
        #[derive(Deserialize)]
        struct Earlier {
            _group: GroupId,
            _list: Signed<DeviceList>,
            _revocations: Vec<Signed<Revocation>>,
            names: Vec<Signed<NameRecord>>,
        }
        assert_eq!(postcard::from_bytes::<Earlier>(&bytes).unwrap().names.len(), 1);
    }
}
