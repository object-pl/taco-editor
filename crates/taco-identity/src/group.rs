//! The device list, revocations and the checks a node makes before it accepts a device.
//!
//! The device list is signed with the group key. A revocation is signed with the key of a
//! device that is in the list and not revoked itself, so the entry says who revoked whom.
//! A revoked device stays revoked: adding the same key again is refused.
//!
//! Removing a device also replaces the group key ([`KeyRotation`]), because the removed device
//! holds the old one. The group id stays: it is the public key of the first group key and the
//! anchor of the chain of rotations. Each rotation is an epoch; only a device list signed with the
//! key of the current epoch counts, and the devices a rotation removes stay removed. The new key is
//! sealed to each device that stays, inside the rotation, so it travels with the state.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::crypt::{decrypt_with_device, encrypt_to_devices};
use crate::error::{IdentityError, Result};
use crate::keys::{DeviceId, DeviceKey, GroupId, GroupKey};
use crate::machine::MachineHint;
use crate::signed::{Document, Signed, sign_raw, verify_raw};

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

/// The new group key sealed (age) to one device that stays after a rotation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyShare {
    pub device: DeviceId,
    pub sealed: Vec<u8>,
}

/// A change of the group key. Signed with the device key of `by` and endorsed with the key it
/// replaces (`previous`). `parent` is the device list as `by` held it, signed with `previous`; the
/// list of the new epoch is the same list one version higher, signed with `next`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeyRotation {
    pub group: GroupId,
    /// 1 for the first rotation of a group.
    pub epoch: u64,
    pub previous: [u8; 32],
    pub next: [u8; 32],
    pub by: DeviceId,
    /// The devices this rotation takes out for good: every device revoked when it was made.
    pub removed: Vec<DeviceId>,
    /// For each device of `removed`, a revocation of it signed by a device of `parent` that no
    /// earlier rotation removed.
    pub revocations: Vec<Signed<Revocation>>,
    pub parent: Signed<DeviceList>,
    pub shares: Vec<KeyShare>,
    /// For display; nothing is ordered by it.
    pub at: u64,
}

impl Document for KeyRotation {
    const CONTEXT: &'static str = "taco/key-rotation/1";
}

/// The context of the old key's signature over a rotation.
const ENDORSEMENT: &str = "taco/key-rotation-endorsement/1";

/// A rotation as the state keeps it: signed by the device, endorsed by the old group key.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct RotationRecord {
    rotation: Signed<KeyRotation>,
    endorsement: Vec<u8>,
}

impl RotationRecord {
    fn same(&self, other: &RotationRecord) -> bool {
        self.endorsement == other.endorsement && self.rotation.to_bytes().ok() == other.rotation.to_bytes().ok()
    }
}

/// A device that the group no longer admits, with the time of its removal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovedDevice {
    pub entry: DeviceEntry,
    /// When it was removed (unix seconds), as the device that removed it wrote it.
    pub at: u64,
}

/// Two rotations of the same epoch that each remove the other's signer. The state keeps the one
/// it held; see `docs/security.md`, "Rotating the group key".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RotationConflict {
    pub epoch: u64,
    pub kept_by: DeviceId,
    pub refused_by: DeviceId,
}

/// What the chain of rotations says, worked out when the state is loaded or changed.
#[derive(Clone, Debug, Default)]
struct Epoch {
    /// The public key the current device list must be signed with.
    key: [u8; 32],
    /// The devices removed for good: by a rotation of the chain or by a rotation that lost to one
    /// of the chain on the order alone (see [`GroupState::superseded`]).
    gone: Vec<DeviceId>,
    /// The part of `gone` that a rotation of the chain removed. A device of `gone` that is not
    /// here still holds a share of the current key until the next rotation.
    in_chain: Vec<DeviceId>,
}

/// The chain of rotations, checked.
struct Chain {
    bodies: Vec<KeyRotation>,
    /// `keys[i]` is the group key of epoch `i`; the last one is the current key.
    keys: Vec<[u8; 32]>,
    /// The devices the chain removed, in order. `gone_at[i]` of them were gone in epoch `i`.
    gone: Vec<DeviceId>,
    gone_at: Vec<usize>,
}

/// The device list and the revocations of one group, checked on every load and merge. Decoding
/// (also inside a grant) checks the chain of rotations and works out the current key.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "EncodedState")]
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
    /// The rotations of the group key, the first one first.
    rotations: Vec<RotationRecord>,
    /// Rotations that lost a merge to a rotation of the same epoch on the order alone: neither
    /// removed the other's signer. What they removed stays removed. Last in the encoding.
    superseded: Vec<RotationRecord>,
    #[serde(skip)]
    epoch: Epoch,
    /// The last competing rotation this state refused because both removed each other's signer.
    #[serde(skip)]
    conflict: Option<RotationConflict>,
}

/// The encoding of [`GroupState`], without what is worked out from it.
#[derive(Deserialize)]
struct EncodedState {
    group: GroupId,
    list: Signed<DeviceList>,
    revocations: Vec<Signed<Revocation>>,
    names: Vec<Signed<NameRecord>>,
    machines: Vec<Signed<MachineRecord>>,
    rotations: Vec<RotationRecord>,
    superseded: Vec<RotationRecord>,
}

impl TryFrom<EncodedState> for GroupState {
    type Error = IdentityError;

    fn try_from(e: EncodedState) -> Result<Self> {
        let mut state = GroupState {
            group: e.group,
            list: e.list,
            revocations: e.revocations,
            names: e.names,
            machines: e.machines,
            rotations: e.rotations,
            superseded: e.superseded,
            epoch: Epoch::default(),
            conflict: None,
        };
        state.work_out()?;
        Ok(state)
    }
}

/// The encoding before rotations existed.
#[derive(Deserialize)]
struct MachinedState {
    group: GroupId,
    list: Signed<DeviceList>,
    revocations: Vec<Signed<Revocation>>,
    names: Vec<Signed<NameRecord>>,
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
            rotations: Vec::new(),
            superseded: Vec::new(),
            epoch: Epoch { key: *group.as_bytes(), ..Epoch::default() },
            conflict: None,
        })
    }

    pub fn group(&self) -> GroupId {
        self.group
    }

    /// The number of rotations of the group key: 0 for a group whose key never changed.
    pub fn key_epoch(&self) -> u64 {
        self.rotations.len() as u64
    }

    /// Whether `key` is the group key of the current epoch.
    pub fn is_current_key(&self, key: &GroupKey) -> bool {
        key.public() == self.epoch.key
    }

    /// The last competing rotation this state refused because both rotations removed each other's
    /// signer, if a merge met one since the state was loaded.
    pub fn rotation_conflict(&self) -> Option<&RotationConflict> {
        self.conflict.as_ref()
    }

    /// Checks one rotation against the epoch before it, whose key is `key` and whose devices removed
    /// for good are `gone`: signed by its `by`, endorsed by `key`, numbered `epoch`, its parent list
    /// signed with `key`, made by a device of that list that it does not remove and that is not
    /// gone, and every device it removes revoked by a device of the parent list that is not gone.
    fn check_step(
        group: GroupId,
        key: &[u8; 32],
        gone: &[DeviceId],
        epoch: u64,
        record: &RotationRecord,
    ) -> Result<KeyRotation> {
        let rotation = record.rotation.verify()?;
        if record.rotation.signer() != rotation.by.as_bytes() {
            return Err(IdentityError::WrongSigner);
        }
        if rotation.group != group {
            return Err(IdentityError::WrongGroup);
        }
        if rotation.epoch != epoch || &rotation.previous != key {
            return Err(IdentityError::Malformed("key rotation out of order"));
        }
        verify_raw(key, ENDORSEMENT, record.rotation.body(), &record.endorsement)?;
        let parent = rotation.parent.verify_from(key)?;
        if parent.group != group {
            return Err(IdentityError::WrongGroup);
        }
        let by = rotation.by;
        if !parent.devices.iter().any(|d| d.id == by) || rotation.removed.contains(&by) || gone.contains(&by) {
            return Err(IdentityError::NotMember);
        }
        GroupId::from_bytes(rotation.next)?;
        for id in &rotation.removed {
            let covered = rotation.revocations.iter().any(|signed| {
                signed.verify().is_ok_and(|r| r.group == group && &r.device == id)
                    && parent.devices.iter().any(|d| d.id.as_bytes() == signed.signer())
                    && !gone.iter().any(|g| g.as_bytes() == signed.signer())
            });
            if !covered {
                return Err(IdentityError::Malformed("a rotation removes a device nobody revoked"));
            }
        }
        Ok(rotation)
    }

    /// Checks the chain of rotations from the group id, each rotation against the epoch before it.
    fn check_chain(group: GroupId, records: &[RotationRecord]) -> Result<Chain> {
        let mut chain = Chain { bodies: Vec::new(), keys: vec![*group.as_bytes()], gone: Vec::new(), gone_at: vec![0] };
        for (i, record) in records.iter().enumerate() {
            let rotation = Self::check_step(group, &chain.keys[i], &chain.gone, i as u64 + 1, record)?;
            for id in &rotation.removed {
                if !chain.gone.contains(id) {
                    chain.gone.push(*id);
                }
            }
            chain.keys.push(rotation.next);
            chain.gone_at.push(chain.gone.len());
            chain.bodies.push(rotation);
        }
        Ok(chain)
    }

    /// The rotations of `superseded` that count against the chain (`records`, checked as `chain`),
    /// in order, and the devices removed for good with them. One counts when it checks against the
    /// epoch before it like a rotation of the chain, differs from the chain's rotation of its epoch,
    /// and lost to it on the order alone: neither the chain from that epoch on nor it removes a
    /// signer of the other, and the chain's rotation has the smaller (signer, new key). Its signer
    /// must not be gone, also by one counted before it, and it must not remove the signer of one.
    /// The others are dropped.
    fn check_superseded(
        group: GroupId,
        records: &[RotationRecord],
        chain: &Chain,
        superseded: &[RotationRecord],
    ) -> (Vec<RotationRecord>, Vec<DeviceId>) {
        let mut kept: Vec<(RotationRecord, KeyRotation)> = Vec::new();
        let mut gone = chain.gone.clone();
        for record in superseded {
            let Ok(body) = record.rotation.verify() else { continue };
            let Some(e) = usize::try_from(body.epoch).ok().filter(|e| (1..=records.len()).contains(e)) else {
                continue;
            };
            if records[e - 1].same(record) || kept.iter().any(|(k, _)| k.same(record)) {
                continue;
            }
            let before = &chain.gone[..chain.gone_at[e - 1]];
            let Ok(rotation) = Self::check_step(group, &chain.keys[e - 1], before, body.epoch, record) else {
                continue;
            };
            let tail = &chain.bodies[e - 1..];
            let lone = std::slice::from_ref(&rotation);
            let lost = (tail[0].by.as_bytes(), tail[0].next) < (rotation.by.as_bytes(), rotation.next);
            if !lost || Self::cuts(tail, lone) || Self::cuts(lone, tail) {
                continue;
            }
            if gone.contains(&rotation.by) || kept.iter().any(|(_, k)| rotation.removed.contains(&k.by)) {
                continue;
            }
            for id in &rotation.removed {
                if !gone.contains(id) {
                    gone.push(*id);
                }
            }
            kept.push((record.clone(), rotation));
        }
        (kept.into_iter().map(|(r, _)| r).collect(), gone)
    }

    /// Works out the epoch from the chain and the superseded rotations, and drops the superseded
    /// rotations that do not count. Fails when the chain does not verify.
    fn work_out(&mut self) -> Result<Chain> {
        let chain = Self::check_chain(self.group, &self.rotations)?;
        let (superseded, gone) = Self::check_superseded(self.group, &self.rotations, &chain, &self.superseded);
        self.superseded = superseded;
        let key = *chain.keys.last().unwrap_or(self.group.as_bytes());
        self.epoch = Epoch { key, gone, in_chain: chain.gone.clone() };
        Ok(chain)
    }

    /// The verified device list.
    pub fn list(&self) -> Result<DeviceList> {
        let list = self.list.verify_from(&self.epoch.key)?;
        if list.group != self.group {
            return Err(IdentityError::WrongGroup);
        }
        Ok(list)
    }

    /// The revocations that count, with their signers. Their times play no part: a time is only what
    /// the signer wrote. A revocation counts when its signer is in the list, is not gone for good,
    /// and every revocation of the signer is either signed by the device it revokes (two devices
    /// that revoke each other are both out) or signed by a device that a counted revocation puts
    /// out. So a revoked device revokes nobody but the device that revoked it, whatever time it
    /// writes, and a device that revoked itself revokes nobody else. Worked out from nothing upward
    /// until nothing changes.
    fn effective_revocations(&self, list: &DeviceList) -> Vec<(Revocation, [u8; 32])> {
        let candidates: Vec<(Revocation, [u8; 32])> = self
            .revocations
            .iter()
            .filter_map(|signed| Some((signed.verify().ok()?, *signed.signer())))
            .filter(|(rev, signer)| {
                rev.group == self.group
                    && list.devices.iter().any(|d| d.id.as_bytes() == signer)
                    && !self.epoch.gone.iter().any(|g| g.as_bytes() == signer)
            })
            .collect();
        let mut counts = vec![false; candidates.len()];
        loop {
            let out: HashSet<[u8; 32]> =
                candidates.iter().zip(&counts).filter(|(_, c)| **c).map(|((r, _), _)| *r.device.as_bytes()).collect();
            let next: Vec<bool> = candidates
                .iter()
                .map(|(rev, signer)| {
                    candidates.iter().all(|(other, by)| {
                        other.device.as_bytes() != signer
                            || by == rev.device.as_bytes()
                            || (by != signer && out.contains(by))
                    })
                })
                .collect();
            if next == counts {
                break;
            }
            counts = next;
        }
        candidates.into_iter().zip(counts).filter(|(_, c)| *c).map(|(x, _)| x).collect()
    }

    /// The devices that are out: removed by a rotation or revoked.
    fn revoked(&self, list: &DeviceList) -> HashSet<DeviceId> {
        let mut out: HashSet<DeviceId> = self.epoch.gone.iter().copied().collect();
        out.extend(self.effective_revocations(list).into_iter().map(|(r, _)| r.device));
        out
    }

    pub fn is_revoked(&self, id: &DeviceId) -> bool {
        match self.list() {
            Ok(list) => self.revoked(&list).contains(id),
            Err(_) => true,
        }
    }

    /// Whether a node accepts a connection or a signed entry from this device.
    pub fn admits(&self, id: &DeviceId) -> bool {
        match self.list() {
            Ok(list) => list.devices.iter().any(|d| &d.id == id) && !self.revoked(&list).contains(id),
            Err(_) => false,
        }
    }

    /// The devices of the list that the group no longer admits, in list order, with the time of
    /// the revocation (or of the rotation that removed them, when no revocation counts).
    pub fn removed_devices(&self) -> Vec<RemovedDevice> {
        let Ok(list) = self.list() else { return Vec::new() };
        let revocations = self.effective_revocations(&list);
        let mut rotations = Self::check_chain(self.group, &self.rotations).map(|c| c.bodies).unwrap_or_default();
        rotations.extend(self.superseded.iter().filter_map(|r| r.rotation.verify().ok()));
        let revoked = self.revoked(&list);
        list.devices
            .into_iter()
            .filter(|d| revoked.contains(&d.id))
            .map(|mut entry| {
                let at = revocations
                    .iter()
                    .find(|(r, _)| r.device == entry.id)
                    .map(|(r, _)| r.at)
                    .or_else(|| rotations.iter().find(|r| r.removed.contains(&entry.id)).map(|r| r.at))
                    .unwrap_or(0);
                if let Some(name) = self.own_name(&entry.id) {
                    entry.name = name;
                }
                RemovedDevice { entry, at }
            })
            .collect()
    }

    /// The devices a node accepts, in list order.
    pub fn members(&self) -> Result<Vec<DeviceEntry>> {
        let list = self.list()?;
        let revoked = self.revoked(&list);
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
        if !self.is_current_key(group_key) {
            return Err(IdentityError::NotCurrentKey);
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
            .find(|s| s.verify_from(&self.epoch.key).is_ok_and(|r| &r.device == id && r.group == self.group))?;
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
        if !self.is_current_key(group_key) {
            return Err(IdentityError::NotCurrentKey);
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

    /// A device that joins again from the machine of `old`: `old` is revoked by `by`, the new
    /// device is added under the name `old` had, from the same machine, and the group key is
    /// replaced ([`rotate`](Self::rotate)), so `old` holds nothing current, also in a group whose key
    /// never changed before. `by` is the introducer, a device that is admitted and not `old` itself.
    /// Returns the new group key, the one the grant gives the new device; nothing changes when any
    /// step fails.
    pub fn replace_device(
        &mut self,
        group_key: &GroupKey,
        by: &DeviceKey,
        old: DeviceId,
        new: DeviceId,
        hint: MachineHint,
        now: u64,
    ) -> Result<GroupKey> {
        if old == by.id() || old == new {
            return Err(IdentityError::Malformed("a device cannot replace itself"));
        }
        let name = self.name_of(&old).ok_or(IdentityError::NotMember)?;
        let mut next = self.clone();
        next.revoke(by, old, now)?;
        next.add_device_from(group_key, new, &name, Some(hint), now)?;
        let key = next.rotate(by, group_key, now)?;
        *self = next;
        Ok(key)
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

    /// Removes another member from the group in one step: `by`, an admitted device, signs the
    /// revocation of `target`, and the group key is replaced by a new one ([`rotate`](Self::rotate)),
    /// which the removed device cannot read. `group_key` is the current key (see
    /// [`group_key`](Self::group_key)). A device does not remove itself this way (it leaves the
    /// group), and a device that is removed already is not removed twice. The key of `target`
    /// stays out for good: the machine returns only with a new key, by pairing again. Returns the
    /// new group key; nothing changes when a step fails.
    pub fn remove_device(
        &mut self,
        by: &DeviceKey,
        group_key: &GroupKey,
        target: DeviceId,
        now: u64,
    ) -> Result<GroupKey> {
        if target == by.id() {
            return Err(IdentityError::Malformed("this device leaves the group instead of removing itself"));
        }
        if self.is_revoked(&target) {
            return Err(IdentityError::Revoked);
        }
        if !self.is_current_key(group_key) {
            return Err(IdentityError::NotCurrentKey);
        }
        let mut next = self.clone();
        next.revoke(by, target, now)?;
        let key = next.rotate(by, group_key, now)?;
        *self = next;
        Ok(key)
    }

    /// Replaces the group key: a new key, the device list signed with it one version higher, the
    /// machine records signed again with it, and the new key sealed to every member. Every device
    /// that is revoked now, or gone with a superseded rotation, is removed for good, with the
    /// revocation that put it out. `by` must be admitted and `group_key` the current key. Returns
    /// the new key; nothing changes when a step fails.
    pub fn rotate(&mut self, by: &DeviceKey, group_key: &GroupKey, now: u64) -> Result<GroupKey> {
        if !self.is_current_key(group_key) {
            return Err(IdentityError::NotCurrentKey);
        }
        if !self.admits(&by.id()) {
            return Err(IdentityError::NotMember);
        }
        let parent = self.list()?;
        let revoked = self.revoked(&parent);
        let removed: Vec<DeviceId> = parent
            .devices
            .iter()
            .map(|d| d.id)
            .filter(|id| revoked.contains(id) && !self.epoch.in_chain.contains(id))
            .collect();
        let revocations = self.covering(&parent, &removed)?;
        let next = GroupKey::generate();
        let shares = self
            .members()?
            .iter()
            .map(|d| Ok(KeyShare { device: d.id, sealed: encrypt_to_devices(&[d.id], &next.secret_bytes())? }))
            .collect::<Result<Vec<_>>>()?;
        let rotation = KeyRotation {
            group: self.group,
            epoch: self.key_epoch() + 1,
            previous: self.epoch.key,
            next: next.public(),
            by: by.id(),
            removed,
            revocations,
            parent: self.list.clone(),
            shares,
            at: now,
        };
        let signed = Signed::sign(by, &rotation)?;
        let endorsement = sign_raw(group_key, ENDORSEMENT, signed.body());
        let mut state = self.clone();
        state.rotations.push(RotationRecord { rotation: signed, endorsement });
        let mut list = parent;
        list.version += 1;
        state.list = Signed::sign(&next, &list)?;
        let mut machines = Vec::with_capacity(self.machines.len());
        for record in self.machines.iter().filter_map(|s| s.verify_from(&self.epoch.key).ok()) {
            machines.push(Signed::sign(&next, &record)?);
        }
        state.machines = machines;
        state.work_out()?;
        state.list()?;
        *self = state;
        Ok(next)
    }

    /// For each device of `removed`, the revocation that put it out: one that counts, else one
    /// carried by a superseded rotation that removed it.
    fn covering(&self, parent: &DeviceList, removed: &[DeviceId]) -> Result<Vec<Signed<Revocation>>> {
        let counted = self.effective_revocations(parent);
        let carried: Vec<Signed<Revocation>> = self
            .superseded
            .iter()
            .filter_map(|r| r.rotation.verify().ok())
            .flat_map(|r| r.revocations)
            .filter(|s| {
                parent.devices.iter().any(|d| d.id.as_bytes() == s.signer())
                    && !self.epoch.in_chain.iter().any(|g| g.as_bytes() == s.signer())
            })
            .collect();
        removed
            .iter()
            .map(|id| {
                let names =
                    |s: &&Signed<Revocation>| s.verify().is_ok_and(|r| &r.device == id && r.group == self.group);
                self.revocations
                    .iter()
                    .filter(names)
                    .find(|s| s.verify().is_ok_and(|r| counted.iter().any(|(c, by)| c == &r && by == s.signer())))
                    .or_else(|| carried.iter().find(names))
                    .cloned()
                    .ok_or(IdentityError::Malformed("a revoked device without its revocation"))
            })
            .collect()
    }

    /// The group key of the current epoch for `device`: `held` when it is that key (the key of
    /// `group.key`, or of the grant), else this device's share of the last rotation, decrypted and
    /// checked against the key the rotation names. `None` for a device that has neither: one
    /// enrolled by hand before any rotation, or one the last rotation left out.
    pub fn group_key(&self, device: &DeviceKey, held: Option<&GroupKey>) -> Option<GroupKey> {
        if let Some(key) = held
            && self.is_current_key(key)
        {
            return Some(GroupKey::from_secret_bytes(key.secret_bytes()));
        }
        let rotation = self.rotations.last()?.rotation.verify().ok()?;
        let share = rotation.shares.iter().find(|s| s.device == device.id())?;
        let secret: [u8; 32] = decrypt_with_device(device, &share.sealed).ok()?.try_into().ok()?;
        let key = GroupKey::from_secret_bytes(secret);
        self.is_current_key(&key).then_some(key)
    }

    /// Rotates once more when a device of the list is out but no rotation of the chain removed it,
    /// so it may still hold the current key: the device a rotation that lost a merge removed (see
    /// [`merge`](Self::merge)), or one revoked without a rotation (by a node of an earlier version,
    /// or by [`revoke`](Self::revoke) alone). Any admitted device that holds the current key does
    /// it; when several do at once, their rotations meet in a merge like any others and remove the
    /// same devices. Returns the new key when it rotated.
    pub fn follow_up(&mut self, me: &DeviceKey, held: Option<&GroupKey>, now: u64) -> Result<Option<GroupKey>> {
        if !self.admits(&me.id()) {
            return Ok(None);
        }
        let list = self.list()?;
        let revoked = self.revoked(&list);
        if !list.devices.iter().any(|d| revoked.contains(&d.id) && !self.epoch.in_chain.contains(&d.id)) {
            return Ok(None);
        }
        let Some(key) = self.group_key(me, held) else { return Ok(None) };
        self.rotate(me, &key, now).map(Some)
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

    /// Whether a rotation of `chain` removes a device that signed a rotation of `other`.
    fn cuts(chain: &[KeyRotation], other: &[KeyRotation]) -> bool {
        other.iter().any(|o| chain.iter().any(|r| r.removed.contains(&o.by)))
    }

    /// Takes in what another copy of the state knows.
    ///
    /// The chain of rotations is compared from the first epoch where the two differ to the ends of
    /// both branches. Mine is kept when one of its rotations removes a device that signed one of
    /// theirs, in that epoch or later, or when this state holds such a signer as gone (theirs came
    /// from a device mine removed). Theirs is taken when the same holds the other way round, and a
    /// longer chain that extends mine is taken unless mine refuses it so. When both hold, mine is
    /// kept and the conflict recorded. Otherwise the branch whose first rotation has the smaller
    /// (signer, new key) wins, the same choice on every node, and the first rotation of the other
    /// is kept as superseded: what it removed stays removed.
    ///
    /// The device list: theirs when it is of the same chain and epoch and has a higher version; a
    /// list signed with an earlier key is ignored. Every revocation, and the name and machine
    /// records that are valid in the result. Returns an error and changes nothing if `other` does
    /// not verify.
    pub fn merge(&mut self, other: &GroupState) -> Result<()> {
        if other.group != self.group {
            return Err(IdentityError::WrongGroup);
        }
        let mut theirs = other.clone();
        let their_chain = theirs.work_out()?;
        let their_list = other.list.verify_from(&theirs.epoch.key)?;
        if their_list.group != self.group {
            return Err(IdentityError::WrongGroup);
        }
        let my_chain = Self::check_chain(self.group, &self.rotations)?;
        let mine = self.list()?;
        let common = self.rotations.iter().zip(&other.rotations).take_while(|(a, b)| a.same(b)).count();
        let (m, t) = (&my_chain.bodies[common..], &their_chain.bodies[common..]);
        let signed_by_one_of = |branch: &[KeyRotation], gone: &[DeviceId]| branch.iter().any(|r| gone.contains(&r.by));
        let mut merged = self.clone();
        let mut lost: Option<RotationRecord> = None;
        let take_theirs = if t.is_empty() {
            false
        } else if m.is_empty() {
            !signed_by_one_of(t, &self.epoch.gone)
        } else {
            let keep = Self::cuts(m, t) || signed_by_one_of(t, &self.epoch.gone);
            let take = Self::cuts(t, m) || signed_by_one_of(m, &theirs.epoch.gone);
            if keep && take {
                merged.conflict = Some(RotationConflict { epoch: m[0].epoch, kept_by: m[0].by, refused_by: t[0].by });
            }
            if keep || take {
                !keep
            } else {
                let theirs_first = (t[0].by.as_bytes(), t[0].next) < (m[0].by.as_bytes(), m[0].next);
                let loser = if theirs_first { &self.rotations[common] } else { &other.rotations[common] };
                lost = Some(loser.clone());
                theirs_first
            }
        };
        for record in other.superseded.iter().chain(&lost) {
            if !merged.superseded.iter().any(|r| r.same(record)) {
                merged.superseded.push(record.clone());
            }
        }
        if take_theirs {
            merged.rotations = other.rotations.clone();
            merged.list = other.list.clone();
        } else if common == self.rotations.len() && common == other.rotations.len() && their_list.version > mine.version
        {
            merged.list = other.list.clone();
        }
        merged.work_out()?;
        if take_theirs {
            // Machine records signed with the key this state had do not count under the new one.
            let key = merged.epoch.key;
            merged.machines.retain(|s| s.verify_from(&key).is_ok());
        }
        for signed in &other.revocations {
            // Only entries that verify and name this group are kept.
            let rev = signed.verify()?;
            if rev.group != self.group {
                return Err(IdentityError::WrongGroup);
            }
            // A device a rotation removed signs nothing that counts; it is not kept either.
            if merged.epoch.gone.iter().any(|g| g.as_bytes() == signed.signer()) {
                continue;
            }
            let known = merged
                .revocations
                .iter()
                .any(|r| r.signer() == signed.signer() && r.verify().map(|x| x == rev).unwrap_or(false));
            if !known {
                merged.revocations.push(signed.clone());
            }
        }
        // Name records: one counts when its signer is the device it names, that device is admitted by
        // the merged state (a removed device renames nothing), the name is clean, and it is newer than
        // the one held. Others are skipped.
        let merged_list = merged.list()?;
        let revoked = merged.revoked(&merged_list);
        for signed in &other.names {
            let record = signed.verify()?;
            if record.group != self.group {
                return Err(IdentityError::WrongGroup);
            }
            let valid = record.device.as_bytes() == signed.signer()
                && merged_list.devices.iter().any(|d| d.id == record.device)
                && !revoked.contains(&record.device)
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
        // Machine records: signed by the current group key, for a device of the merged list, newer
        // than the one held. Records of an earlier epoch (from a device that has not heard of the
        // rotation) are skipped.
        for signed in &other.machines {
            let Ok(record) = signed.verify_from(&merged.epoch.key) else { continue };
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

    /// Decodes and verifies. A state whose chain of rotations, list, records or revocations do not
    /// verify is refused.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let earlier = |group, list, revocations, names, machines| Self {
            group,
            list,
            revocations,
            names,
            machines,
            rotations: Vec::new(),
            superseded: Vec::new(),
            epoch: Epoch::default(),
            conflict: None,
        };
        let mut state: Self = match postcard::from_bytes(bytes) {
            Ok(state) => state,
            Err(_) => match postcard::from_bytes::<MachinedState>(bytes) {
                Ok(old) => earlier(old.group, old.list, old.revocations, old.names, old.machines),
                Err(_) => match postcard::from_bytes::<NamedState>(bytes) {
                    Ok(old) => earlier(old.group, old.list, old.revocations, old.names, Vec::new()),
                    Err(_) => {
                        let old: LegacyState =
                            postcard::from_bytes(bytes).map_err(|_| IdentityError::Malformed("group state"))?;
                        earlier(old.group, old.list, old.revocations, Vec::new(), Vec::new())
                    }
                },
            },
        };
        state.work_out()?;
        state.list()?;
        for signed in &state.machines {
            let record = signed.verify_from(&state.epoch.key)?;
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
        let gk = &s.group_key;
        assert!(matches!(s.state.remove_device(&s.a, gk, s.a.id(), 300), Err(IdentityError::Malformed(_))));
        let new_key = s.state.remove_device(&s.a, gk, s.b.id(), 300).unwrap();
        assert!(!s.state.admits(&s.b.id()));
        assert!(matches!(s.state.remove_device(&s.a, &new_key, s.b.id(), 301), Err(IdentityError::Revoked)));
        let stranger = DeviceKey::generate();
        assert!(matches!(s.state.remove_device(&s.a, &new_key, stranger.id(), 302), Err(IdentityError::NotMember)));
        // The old key no longer removes anyone.
        let c = DeviceKey::generate();
        s.state.add_device(&new_key, c.id(), "laptop", 303).unwrap();
        assert!(matches!(s.state.remove_device(&s.a, gk, c.id(), 304), Err(IdentityError::NotCurrentKey)));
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
        s.state.remove_device(&s.a, &s.group_key, twin.id(), 300).unwrap();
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
        // A record signed by a device key, or for another group's key, does not load, and a merge skips
        // it (as it skips a record of an earlier epoch).
        let forged = MachineRecord { group: at_a.group, device: a.id(), hint: tablet, at: 1 };
        let mut bad = at_a.clone();
        bad.machines.push(Signed::sign(&a, &forged).unwrap());
        assert!(GroupState::from_bytes(&bad.to_bytes().unwrap()).is_err());
        at_b.merge(&bad).unwrap();
        assert_eq!(at_b.machine_of(&a.id()), None);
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

#[cfg(test)]
mod rotation_tests {
    use super::*;

    /// `desk-a`, `tablet` (the device that will be removed) and `laptop-c`, all with the first key.
    struct Group {
        gk: GroupKey,
        a: DeviceKey,
        b: DeviceKey,
        c: DeviceKey,
        state: GroupState,
    }

    fn group() -> Group {
        let gk = GroupKey::generate();
        let (a, b, c) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
        let mut state = GroupState::create(&gk, &a, "desk-a", 100).unwrap();
        state.add_device(&gk, b.id(), "tablet", 110).unwrap();
        state.add_device(&gk, c.id(), "laptop-c", 120).unwrap();
        Group { gk, a, b, c, state }
    }

    /// What the removed tablet can make from its own copy and the old key: a list a few versions
    /// higher that adds a key of its own.
    fn forged_list(g: &Group, from: &GroupState) -> (GroupState, DeviceKey) {
        let mut forged = from.clone();
        let own = DeviceKey::generate();
        forged.add_device(&g.gk, own.id(), "tablet-2", 400).unwrap();
        for _ in 0..5 {
            let filler = DeviceKey::generate();
            forged.add_device(&g.gk, filler.id(), "filler", 401).unwrap();
        }
        (forged, own)
    }

    fn round_trip(state: &GroupState) -> GroupState {
        GroupState::from_bytes(&state.to_bytes().unwrap()).unwrap()
    }

    #[test]
    fn a_removal_rotates_the_key_and_only_the_devices_that_stay_can_read_it() {
        let mut g = group();
        let at_c_before = g.state.clone();
        let new_key = g.state.remove_device(&g.a, &g.gk, g.b.id(), 300).unwrap();
        assert_eq!(g.state.key_epoch(), 1);
        assert_eq!(g.state.group(), g.gk.id(), "the group id stays");
        assert_ne!(new_key.public(), g.gk.public());
        assert!(g.state.is_current_key(&new_key) && !g.state.is_current_key(&g.gk));
        assert!(!g.state.admits(&g.b.id()) && g.state.admits(&g.a.id()) && g.state.admits(&g.c.id()));

        // c reads its share from the state it takes over; it never needed a new grant.
        let mut at_c = at_c_before;
        at_c.merge(&round_trip(&g.state)).unwrap();
        let for_c = at_c.group_key(&g.c, Some(&g.gk)).expect("c has a share");
        assert_eq!(for_c.public(), new_key.public());
        // The removed tablet has the old key and no share.
        assert!(at_c.group_key(&g.b, Some(&g.gk)).is_none());
        assert!(round_trip(&g.state).group_key(&g.b, None).is_none());
        // a keeps working with the key it holds.
        assert_eq!(g.state.group_key(&g.a, Some(&new_key)).unwrap().public(), new_key.public());
    }

    #[test]
    fn a_list_signed_with_the_old_key_is_ignored_after_the_rotation() {
        let mut g = group();
        let at_b = g.state.clone();
        let at_c = g.state.clone();
        g.state.remove_device(&g.a, &g.gk, g.b.id(), 300).unwrap();
        let (forged, own) = forged_list(&g, &at_b);
        assert!(forged.list().unwrap().version > g.state.list().unwrap().version);

        // a, which removed the tablet, ignores the list.
        let mut at_a = g.state.clone();
        at_a.merge(&forged).unwrap();
        assert!(!at_a.admits(&own.id()) && !at_a.admits(&g.b.id()));
        assert_eq!(at_a.to_bytes().unwrap(), g.state.to_bytes().unwrap(), "nothing of it is kept");

        // c was offline. Hearing of the rotation first, it ignores the list as well.
        let mut first_rotation = at_c.clone();
        first_rotation.merge(&g.state).unwrap();
        first_rotation.merge(&forged).unwrap();
        assert!(!first_rotation.admits(&own.id()) && !first_rotation.admits(&g.b.id()));

        // Reached by the tablet first, c admits the new key until the rotation arrives, then not.
        let mut first_forged = at_c;
        first_forged.merge(&forged).unwrap();
        assert!(first_forged.admits(&own.id()), "the window before c hears of the rotation");
        first_forged.merge(&g.state).unwrap();
        assert!(!first_forged.admits(&own.id()) && !first_forged.admits(&g.b.id()));
        assert_eq!(first_forged.key_epoch(), 1);
        assert!(first_forged.group_key(&g.c, None).is_some());
        // And c, now on the new epoch, does not pass the list on.
        at_a.merge(&first_forged).unwrap();
        assert!(!at_a.admits(&own.id()));
        assert_eq!(at_a.list().unwrap(), g.state.list().unwrap());
        assert_eq!(at_a.key_epoch(), 1);
    }

    #[test]
    fn a_rotation_made_by_the_removed_device_with_the_old_key_loses() {
        let mut g = group();
        let at_b = g.state.clone();
        let at_c = g.state.clone();
        g.state.remove_device(&g.a, &g.gk, g.b.id(), 300).unwrap();
        // The tablet rotates on its own copy with the old key and adds a key of its own.
        let mut theirs = at_b;
        let its_key = theirs.rotate(&g.b, &g.gk, 310).unwrap();
        let own = DeviceKey::generate();
        theirs.add_device(&its_key, own.id(), "tablet-2", 311).unwrap();
        assert_eq!(theirs.key_epoch(), 1);

        // a keeps its rotation: the other one was signed by a device it removed.
        let mut at_a = g.state.clone();
        at_a.merge(&theirs).unwrap();
        assert!(!at_a.admits(&own.id()));
        assert!(at_a.group_key(&g.a, None).is_some());
        assert!(at_a.rotation_conflict().is_none());

        // c heard the tablet first and followed it; the rotation of a replaces it when it arrives.
        let mut at_c = at_c;
        at_c.merge(&theirs).unwrap();
        assert!(at_c.admits(&own.id()));
        at_c.merge(&g.state).unwrap();
        assert!(!at_c.admits(&own.id()) && !at_c.admits(&g.b.id()));
        assert_eq!(at_c.list().unwrap(), g.state.list().unwrap());
        assert_eq!(at_c.group_key(&g.c, None).unwrap().public(), g.state.group_key(&g.c, None).unwrap().public());
        // The tablet's key does not read the share of the winning rotation.
        assert!(at_c.group_key(&g.b, Some(&its_key)).is_none());
    }

    #[test]
    fn two_rotations_that_remove_each_others_signer_keep_the_one_held_and_say_so() {
        let mut g = group();
        let at_b = g.state.clone();
        g.state.remove_device(&g.a, &g.gk, g.b.id(), 300).unwrap();
        let mut theirs = at_b;
        theirs.remove_device(&g.b, &g.gk, g.a.id(), 1).unwrap();
        let mut at_a = g.state.clone();
        at_a.merge(&theirs).unwrap();
        assert!(at_a.admits(&g.a.id()) && !at_a.admits(&g.b.id()), "a keeps its own rotation");
        let conflict = at_a.rotation_conflict().unwrap();
        assert_eq!((conflict.kept_by, conflict.refused_by), (g.a.id(), g.b.id()));
        // Both orders: a node that held the tablet's rotation keeps it (the case of docs/security.md).
        let mut held = theirs.clone();
        held.merge(&g.state).unwrap();
        assert!(!held.admits(&g.a.id()));
        assert_eq!(held.rotation_conflict().unwrap().kept_by, g.b.id());
    }

    #[test]
    fn a_backdated_revocation_by_a_removed_device_counts_for_nothing() {
        let mut g = group();
        g.state.remove_device(&g.a, &g.gk, g.b.id(), 300).unwrap();
        let mut forged = g.state.clone();
        let backdated = Revocation { group: g.state.group(), device: g.a.id(), at: 1 };
        forged.revocations.push(Signed::sign(&g.b, &backdated).unwrap());
        let mut at_c = g.state.clone();
        at_c.merge(&forged).unwrap();
        assert!(at_c.admits(&g.a.id()) && !at_c.admits(&g.b.id()));
        assert!(round_trip(&at_c).admits(&g.a.id()));
    }

    #[test]
    fn a_removed_device_renames_nothing_and_its_revocations_are_not_kept() {
        let mut g = group();
        let mut at_b = g.state.clone();
        g.state.remove_device(&g.a, &g.gk, g.b.id(), 300).unwrap();
        at_b.rename_self(&g.b, "not-a-tablet", 310).unwrap();
        at_b.revoke(&g.b, g.c.id(), 311).unwrap();
        let mut at_a = g.state.clone();
        at_a.merge(&at_b).unwrap();
        assert!(at_a.admits(&g.c.id()));
        assert_eq!(at_a.revocations.len(), 1, "only the removal of the tablet");
        assert_eq!(at_a.removed_devices()[0].entry.name, "tablet");
    }

    #[test]
    fn two_members_removing_two_devices_at_once_end_with_one_key_that_neither_removed_device_holds() {
        let mut g = group();
        let (d, e) = (DeviceKey::generate(), DeviceKey::generate());
        g.state.add_device(&g.gk, d.id(), "phone-d", 130).unwrap();
        g.state.add_device(&g.gk, e.id(), "phone-e", 131).unwrap();
        let mut at_a = g.state.clone();
        let mut at_c = g.state.clone();
        let key_a = at_a.remove_device(&g.a, &g.gk, d.id(), 300).unwrap();
        let key_c = at_c.remove_device(&g.c, &g.gk, e.id(), 300).unwrap();
        let (left, right) = (at_a.clone(), at_c.clone());
        at_a.merge(&right).unwrap();
        at_c.merge(&left).unwrap();
        assert_eq!(at_a.epoch.key, at_c.epoch.key, "both choose the same rotation");
        assert_eq!(at_a.list().unwrap(), at_c.list().unwrap());
        for state in [&at_a, &at_c] {
            assert!(!state.admits(&d.id()) && !state.admits(&e.id()));
        }
        // The device the losing rotation removed is gone at once, and holds a share of the key that
        // won until the next rotation. Both members rotate once more; their rotations meet like any.
        for (state, me, held) in [(&mut at_a, &g.a, &key_a), (&mut at_c, &g.c, &key_c)] {
            assert!(state.follow_up(me, Some(held), 400).unwrap().is_some());
            assert_eq!(state.key_epoch(), 2);
            assert!(state.group_key(&d, None).is_none() && state.group_key(&e, None).is_none());
        }
        let (left, right) = (at_a.clone(), at_c.clone());
        at_a.merge(&right).unwrap();
        at_c.merge(&left).unwrap();
        assert_eq!(at_a.key_epoch(), 2);
        assert_eq!(at_a.epoch.key, at_c.epoch.key);
        assert_eq!(at_a.list().unwrap(), at_c.list().unwrap());
        assert!(at_a.follow_up(&g.a, Some(&key_a), 401).unwrap().is_none());
        assert!(at_c.follow_up(&g.c, Some(&key_c), 401).unwrap().is_none());
    }

    #[test]
    fn a_rotation_that_does_not_verify_is_refused() {
        let mut g = group();
        g.state.remove_device(&g.a, &g.gk, g.b.id(), 300).unwrap();
        // An endorsement by another key.
        let mut bad = g.state.clone();
        let body = bad.rotations[0].rotation.body().to_vec();
        bad.rotations[0].endorsement = sign_raw(&GroupKey::generate(), ENDORSEMENT, &body);
        assert!(GroupState::from_bytes(&bad.to_bytes().unwrap()).is_err());
        let mut at_c = group().state;
        assert!(at_c.merge(&bad).is_err());
        // A rotation signed by a device that is not in the list.
        let mut stranger_made = group();
        let outsider = DeviceKey::generate();
        let list = stranger_made.state.list.clone();
        let rotation = KeyRotation {
            group: stranger_made.state.group(),
            epoch: 1,
            previous: stranger_made.gk.public(),
            next: GroupKey::generate().public(),
            by: outsider.id(),
            removed: vec![],
            revocations: vec![],
            parent: list,
            shares: vec![],
            at: 1,
        };
        let signed = Signed::sign(&outsider, &rotation).unwrap();
        let endorsement = sign_raw(&stranger_made.gk, ENDORSEMENT, signed.body());
        stranger_made.state.rotations.push(RotationRecord { rotation: signed, endorsement });
        assert!(matches!(
            GroupState::check_chain(stranger_made.state.group(), &stranger_made.state.rotations),
            Err(IdentityError::NotMember)
        ));
        // A member's rotation that removes a device nobody revoked, or that the remover's own
        // revocation covers only because a device outside the parent list signed it.
        let g = group();
        let outsider = DeviceKey::generate();
        let foreign = Signed::sign(&outsider, &Revocation { group: g.state.group(), device: g.c.id(), at: 5 }).unwrap();
        for revocations in [vec![], vec![foreign]] {
            let rotation = KeyRotation {
                group: g.state.group(),
                epoch: 1,
                previous: g.gk.public(),
                next: GroupKey::generate().public(),
                by: g.a.id(),
                removed: vec![g.c.id()],
                revocations,
                parent: g.state.list.clone(),
                shares: vec![],
                at: 5,
            };
            let signed = Signed::sign(&g.a, &rotation).unwrap();
            let endorsement = sign_raw(&g.gk, ENDORSEMENT, signed.body());
            let records = [RotationRecord { rotation: signed, endorsement }];
            assert!(matches!(GroupState::check_chain(g.state.group(), &records), Err(IdentityError::Malformed(_))));
        }
    }

    #[test]
    fn machine_records_follow_the_key_and_the_encoding_survives() {
        let mut g = group();
        let hint = MachineHint::derive(&g.gk.id(), "fake-laptop").unwrap();
        g.state.record_machine(&g.gk, g.c.id(), hint, 150).unwrap();
        let new_key = g.state.remove_device(&g.a, &g.gk, g.b.id(), 300).unwrap();
        assert_eq!(g.state.machine_of(&g.c.id()), Some(hint));
        assert!(g.state.record_machine(&g.gk, g.c.id(), hint, 301).is_err());
        g.state.record_machine(&new_key, g.c.id(), hint, 302).unwrap();
        let back = round_trip(&g.state);
        assert_eq!(back.key_epoch(), 1);
        assert_eq!(back.machine_of(&g.c.id()), Some(hint));
        assert_eq!(
            back.removed_devices().iter().map(|r| (r.entry.name.as_str(), r.at)).collect::<Vec<_>>(),
            [("tablet", 300)]
        );
    }

    /// Five devices with the first key: `a`, `x`, `y`, `d` and `m`.
    struct Five {
        k0: GroupKey,
        a: DeviceKey,
        x: DeviceKey,
        y: DeviceKey,
        d: DeviceKey,
        m: DeviceKey,
        state: GroupState,
    }

    fn five() -> Five {
        let k0 = GroupKey::generate();
        let [a, x, y, d, m] = std::array::from_fn(|_| DeviceKey::generate());
        let mut state = GroupState::create(&k0, &a, "desk-a", 100).unwrap();
        for (key, name) in [(&x, "laptop-x"), (&y, "tablet-y"), (&d, "phone-d"), (&m, "mini-m")] {
            state.add_device(&k0, key.id(), name, 110).unwrap();
        }
        Five { k0, a, x, y, d, m, state }
    }

    #[test]
    fn a_device_removed_in_a_later_epoch_cannot_fork_the_chain_at_an_earlier_one() {
        let f = five();
        let at_d_before = f.state.clone();
        // x removes y (epoch 1); d stays and gets a share of the new key.
        let mut at_x = f.state.clone();
        at_x.remove_device(&f.x, &f.k0, f.y.id(), 300).unwrap();
        let mut at_m = f.state.clone();
        at_m.merge(&at_x).unwrap();
        assert!(at_m.group_key(&f.d, None).is_some() && at_m.group_key(&f.m, None).is_some());
        // a removes d (epoch 2); m is offline from here on.
        let mut at_a = f.state.clone();
        at_a.merge(&at_x).unwrap();
        let k1 = at_a.group_key(&f.a, None).unwrap();
        at_a.remove_device(&f.a, &k1, f.d.id(), 400).unwrap();
        assert_eq!(at_a.key_epoch(), 2);

        // d takes its copy of epoch 0 and the first key and rotates there, removing x.
        let mut forked = at_d_before;
        let its_key = forked.remove_device(&f.d, &f.k0, f.x.id(), 410).unwrap();
        assert_eq!(forked.key_epoch(), 1);

        // m, which never heard of epoch 2, is reached by d first.
        at_m.merge(&forked).unwrap();
        // a then hears m and keeps its chain: the fork was signed by a device that chain removes.
        let held = at_a.clone();
        at_a.merge(&at_m).unwrap();
        assert_eq!(at_a.key_epoch(), 2);
        assert!(!at_a.is_current_key(&its_key));
        assert!(!at_a.admits(&f.d.id()) && !at_a.admits(&f.y.id()));
        assert!(at_a.admits(&f.a.id()) && at_a.admits(&f.x.id()));
        assert_eq!(at_a.list().unwrap(), held.list().unwrap());
        assert_eq!(at_a.epoch.key, held.epoch.key);
        // So does a device that heard of epoch 2 before the fork, from any epoch it held.
        for start in [f.state.clone(), at_x.clone()] {
            let mut other = start;
            other.merge(&held).unwrap();
            other.merge(&at_m).unwrap();
            other.merge(&forked).unwrap();
            assert_eq!(other.epoch.key, held.epoch.key);
        }
        // What is left: m, reached by d first, holds a chain that removes x, the signer of epoch 1,
        // while epoch 2 removes d. Each removes the other's signer, so m keeps what it holds and
        // says so (docs/security.md, "Rotating the group key", the worst case).
        at_m.merge(&held).unwrap();
        assert!(at_m.is_current_key(&its_key));
        let conflict = at_m.rotation_conflict().expect("m reports the conflict");
        assert_eq!((conflict.epoch, conflict.kept_by, conflict.refused_by), (1, f.d.id(), f.x.id()));
    }

    #[test]
    fn a_device_replaced_at_pairing_cannot_backdate_its_way_back_or_sign_a_list() {
        let g = group();
        let tablet = MachineHint::derive(&g.gk.id(), "fake-tablet-id").unwrap();
        let at_b_before = g.state.clone();
        // a pairs the tablet's machine again: the old key b is replaced by a new one, in a group
        // whose key never changed.
        let again = DeviceKey::generate();
        let mut at_a = g.state.clone();
        let _ = at_a.replace_device(&g.gk, &g.a, g.b.id(), again.id(), tablet, 400).unwrap();
        assert!(at_a.admits(&again.id()) && !at_a.admits(&g.b.id()));

        // b signs a revocation of a dated before its own, and a list with the first key that adds a
        // key of its own, a few versions higher.
        let mut from_b = at_a.clone();
        let backdated = Revocation { group: g.state.group(), device: g.a.id(), at: 399 };
        from_b.revocations.push(Signed::sign(&g.b, &backdated).unwrap());
        let mut list_b = at_b_before;
        let own = DeviceKey::generate();
        for (i, key) in [own.id(), DeviceKey::generate().id(), DeviceKey::generate().id()].into_iter().enumerate() {
            list_b.add_device(&g.gk, key, "tablet-2", 410 + i as u64).unwrap();
        }
        for state in [&at_a, &round_trip(&at_a)] {
            let mut at_c = g.state.clone();
            at_c.merge(state).unwrap();
            at_c.merge(&from_b).unwrap();
            at_c.merge(&list_b).unwrap();
            assert!(at_c.admits(&g.a.id()) && at_c.admits(&again.id()) && at_c.admits(&g.c.id()));
            assert!(!at_c.admits(&g.b.id()) && !at_c.admits(&own.id()));
            assert!(at_c.group_key(&g.c, None).is_some());
        }
        assert!(at_a.group_key(&g.b, Some(&g.gk)).is_none(), "the old key holds nothing current");
    }

    #[test]
    fn the_device_the_losing_removal_named_cannot_stop_the_follow_up_by_backdating() {
        let mut g = group();
        let (d, e) = (DeviceKey::generate(), DeviceKey::generate());
        g.state.add_device(&g.gk, d.id(), "phone-d", 130).unwrap();
        g.state.add_device(&g.gk, e.id(), "phone-e", 131).unwrap();
        let mut at_a = g.state.clone();
        let mut at_c = g.state.clone();
        let key_a = at_a.remove_device(&g.a, &g.gk, d.id(), 300).unwrap();
        let key_c = at_c.remove_device(&g.c, &g.gk, e.id(), 300).unwrap();
        let (left, right) = (at_a.clone(), at_c.clone());
        at_a.merge(&right).unwrap();
        at_c.merge(&left).unwrap();
        // Name the two sides by the outcome: `loser` signed the rotation that lost, `target` is the
        // device it removed, which holds a share of the key that won.
        let (loser, target, winner) = if at_a.is_current_key(&key_a) { (&g.c, &e, &g.a) } else { (&g.a, &d, &g.c) };
        assert!(at_a.group_key(target, None).is_some(), "the target holds a share of the winning key");

        // The target revokes its remover with a time before the remover's revocation of it.
        let mut from_target = at_a.clone();
        let backdated = Revocation { group: g.state.group(), device: loser.id(), at: 1 };
        from_target.revocations.push(Signed::sign(target, &backdated).unwrap());
        for state in [&mut at_a, &mut at_c] {
            state.merge(&from_target).unwrap();
            assert!(state.admits(&loser.id()) && state.admits(&winner.id()));
            assert!(!state.admits(&target.id()));
        }
        // The follow-up still happens, and afterwards neither removed device holds the current key.
        let mut followed = 0;
        for (state, me, held) in [(&mut at_a, &g.a, &key_a), (&mut at_c, &g.c, &key_c)] {
            followed += usize::from(state.follow_up(me, Some(held), 400).unwrap().is_some());
        }
        assert!(followed >= 1);
        let (left, right) = (at_a.clone(), at_c.clone());
        at_a.merge(&right).unwrap();
        at_c.merge(&left).unwrap();
        assert_eq!(at_a.epoch.key, at_c.epoch.key);
        for state in [&at_a, &at_c, &round_trip(&at_a)] {
            assert!(state.group_key(&d, None).is_none() && state.group_key(&e, None).is_none());
            assert!(state.admits(&g.a.id()) && state.admits(&g.c.id()) && state.admits(&g.b.id()));
            assert!(!state.admits(&d.id()) && !state.admits(&e.id()));
        }
    }

    /// A rotation made by hand, as a changed program would make it: `by` removes `target` with its
    /// own revocation, on top of `parent` signed with `key`, numbered `epoch`. Returns the record
    /// and the device list of the epoch it starts, signed with its new key.
    fn hand_made(
        by: &DeviceKey,
        key: &GroupKey,
        epoch: u64,
        parent: &Signed<DeviceList>,
        target: DeviceId,
    ) -> (RotationRecord, Signed<DeviceList>) {
        let next = GroupKey::generate();
        let list = parent.verify_from(&key.public()).unwrap();
        let revocation = Signed::sign(by, &Revocation { group: list.group, device: target, at: 1 }).unwrap();
        let rotation = KeyRotation {
            group: list.group,
            epoch,
            previous: key.public(),
            next: next.public(),
            by: by.id(),
            removed: vec![target],
            revocations: vec![revocation],
            parent: parent.clone(),
            shares: vec![],
            at: 1,
        };
        let signed = Signed::sign(by, &rotation).unwrap();
        let endorsement = sign_raw(key, ENDORSEMENT, signed.body());
        let new_list = DeviceList { version: list.version + 1, ..list };
        (RotationRecord { rotation: signed, endorsement }, Signed::sign(&next, &new_list).unwrap())
    }

    #[test]
    fn the_device_a_losing_rotation_removed_cannot_extend_the_chain_or_bring_its_own_lost_rotation() {
        let mut g = group();
        let (d, e) = (DeviceKey::generate(), DeviceKey::generate());
        g.state.add_device(&g.gk, d.id(), "phone-d", 130).unwrap();
        g.state.add_device(&g.gk, e.id(), "phone-e", 131).unwrap();
        let before = g.state.clone();
        let mut at_a = g.state.clone();
        let mut at_c = g.state.clone();
        let key_a = at_a.remove_device(&g.a, &g.gk, d.id(), 300).unwrap();
        at_c.remove_device(&g.c, &g.gk, e.id(), 300).unwrap();
        let right = at_c.clone();
        at_a.merge(&right).unwrap();
        let (loser, target) = if at_a.is_current_key(&key_a) { (&g.c, &e) } else { (&g.a, &d) };
        let won = at_a.group_key(target, None).expect("the target holds a share of the key that won");

        // The target rotates on top of the chain with that share and removes its remover.
        let mut extended = at_a.clone();
        let (record, list) = hand_made(target, &won, 2, &at_a.list, loser.id());
        extended.rotations.push(record);
        extended.list = list;
        extended.work_out().unwrap();
        // Or brings a rotation of epoch 1 of its own, made with the first key, as a lost one.
        let mut brought = at_a.clone();
        brought.superseded.insert(0, hand_made(target, &g.gk, 1, &before.list, loser.id()).0);
        for state in [&extended, &brought] {
            let mut at_b = at_a.clone();
            at_b.merge(state).unwrap();
            for kept in [&at_b, &round_trip(&at_b)] {
                assert_eq!(kept.key_epoch(), 1);
                assert!(kept.admits(&loser.id()) && !kept.admits(&target.id()));
                assert_eq!(kept.superseded.len(), 1);
            }
        }
    }

    #[test]
    fn revocations_count_by_who_signed_them_not_by_their_times() {
        let mut g = group();
        let d = DeviceKey::generate();
        g.state.add_device(&g.gk, d.id(), "phone-d", 130).unwrap();
        let sign = |by: &DeviceKey, target: &DeviceKey, at: u64| {
            Signed::sign(by, &Revocation { group: g.state.group(), device: target.id(), at }).unwrap()
        };
        // a revokes b; b's revocation of c counts for nothing, whatever its time.
        for at in [1, 500] {
            let mut s = g.state.clone();
            s.revocations = vec![sign(&g.a, &g.b, 300), sign(&g.b, &g.c, at)];
            assert!(s.admits(&g.a.id()) && s.admits(&g.c.id()) && !s.admits(&g.b.id()));
        }
        // a and b revoke each other: both are out, in any order and with any times.
        for (first, second) in [(300, 1), (1, 300)] {
            let mut s = g.state.clone();
            s.revocations = vec![sign(&g.b, &g.a, first), sign(&g.a, &g.b, second)];
            assert!(!s.admits(&g.a.id()) && !s.admits(&g.b.id()) && s.admits(&g.c.id()));
        }
        // b revokes a, but b is revoked by c, whom nobody revoked: a stays.
        let mut s = g.state.clone();
        s.revocations = vec![sign(&g.b, &g.a, 1), sign(&g.c, &g.b, 300)];
        assert!(s.admits(&g.a.id()) && !s.admits(&g.b.id()));
        // A device that left revokes nobody afterwards, nor before.
        let mut s = g.state.clone();
        s.revocations = vec![sign(&d, &d, 300), sign(&d, &g.a, 1)];
        assert!(s.admits(&g.a.id()) && !s.admits(&d.id()));
        // A revocation without a rotation is made final by the next one, which any member makes.
        let mut s = g.state.clone();
        s.revoke(&g.a, d.id(), 300).unwrap();
        assert!(s.follow_up(&g.c, Some(&g.gk), 301).unwrap().is_some());
        assert!(s.group_key(&d, Some(&g.gk)).is_none() && s.epoch.in_chain.contains(&d.id()));
        assert!(s.follow_up(&g.a, None, 302).unwrap().is_none());
    }

    #[test]
    fn a_state_of_the_encoding_before_rotations_still_loads() {
        let g = group();
        #[derive(Serialize)]
        struct Old<'a> {
            group: GroupId,
            list: &'a Signed<DeviceList>,
            revocations: &'a Vec<Signed<Revocation>>,
            names: &'a Vec<Signed<NameRecord>>,
            machines: &'a Vec<Signed<MachineRecord>>,
        }
        let s = &g.state;
        let bytes = postcard::to_stdvec(&Old {
            group: s.group,
            list: &s.list,
            revocations: &s.revocations,
            names: &s.names,
            machines: &s.machines,
        })
        .unwrap();
        let loaded = GroupState::from_bytes(&bytes).unwrap();
        assert_eq!(loaded.key_epoch(), 0);
        assert_eq!(loaded.members().unwrap().len(), 3);
        assert!(loaded.is_current_key(&g.gk));
    }
}
