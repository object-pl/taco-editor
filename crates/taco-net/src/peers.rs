//! Where devices can be reached, and the signed peer list kept in `refs/taco/<group>/peers`
//! (spec 10, 11.2). The repository is the meeting point: no discovery server.
//!
//! Every device writes its own record, signed with its device key. A reader drops records
//! that are unsigned, badly signed, or signed by a device the group does not admit.
//!
//! The blob in the ref is age ciphertext (the format of the session document), encrypted to
//! the devices the group admits when it is written. The git host holds the ref and sees only
//! ciphertext: not the relay URLs, the IP addresses or the ports. The signatures are inside the
//! encryption and are checked after decryption, so a reader still takes only records that a
//! member signed. A blob that is not encrypted (written by an earlier version) is still read;
//! the next publish replaces it with an encrypted one.
//!
//! The blob carries the epoch of the group as its writer knew it. A reader whose group is in a
//! later epoch takes no records from it: a blob written before the recovery code was last used
//! may come from a device removed since, and its addresses may be what that device wants dialed
//! (docs/security.md, "Where the state lives and how it travels").

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};
use taco_identity::crypt::{decrypt_with_device, encrypt_to_devices};
use taco_identity::{DeviceId, DeviceKey, Document, GroupId, GroupState, Signed};

use crate::error::{NetError, Result};

/// How to reach one device: its id plus whatever address information is known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerAddr {
    pub device: DeviceId,
    /// URL of the relay the device is attached to.
    pub relay: Option<String>,
    /// Addresses reachable directly, for example on the LAN.
    pub direct: Vec<SocketAddr>,
}

impl PeerAddr {
    pub fn new(device: DeviceId) -> Self {
        Self { device, relay: None, direct: Vec::new() }
    }

    /// Fills what this address lacks from `older` (the same device): the relay URL is the part
    /// that outlives a change of network, and a path through the relay is the one that still
    /// works when a direct address is stale or blocked by a firewall. Direct addresses are not
    /// taken over; those of the newer address are the current ones.
    pub fn keep_relay_of(&mut self, older: &PeerAddr) {
        if self.relay.is_none() && self.device == older.device {
            self.relay = older.relay.clone();
        }
    }

    /// The address as text lines, the form the pairing code carries: `relay=URL`, `addr=IP:PORT`.
    pub fn to_hints(&self) -> Vec<String> {
        let mut hints = Vec::new();
        if let Some(relay) = &self.relay {
            hints.push(format!("relay={relay}"));
        }
        hints.extend(self.direct.iter().map(|a| format!("addr={a}")));
        hints
    }

    /// Reads what [`to_hints`](Self::to_hints) wrote. Unknown lines are skipped.
    pub fn from_hints(device: DeviceId, hints: &[String]) -> Self {
        let mut addr = Self::new(device);
        for hint in hints {
            if let Some(url) = hint.strip_prefix("relay=") {
                addr.relay = Some(url.to_owned());
            } else if let Some(socket) = hint.strip_prefix("addr=")
                && let Ok(socket) = socket.parse()
            {
                addr.direct.push(socket);
            }
        }
        addr
    }
}

/// One device's entry in the peer list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRecord {
    pub addr: PeerAddr,
    pub updated_at: u64,
}

impl Document for PeerRecord {
    const CONTEXT: &'static str = "taco/peer-record/1";
}

/// The name of the git ref that holds the peer list of a group.
pub fn peers_ref(group: &GroupId) -> String {
    format!("refs/taco/{group}/peers")
}

/// The name of the git ref that holds the member lists of a group, signed with the recovery code
/// and in clear (`taco_identity::MemberLists`).
pub fn members_ref(group: &GroupId) -> String {
    format!("refs/taco/{group}/members")
}

/// The signed records of a group, at most one per device.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PeerList {
    records: Vec<Signed<PeerRecord>>,
    /// The epoch of the group when the list was written.
    epoch: u64,
}

/// What came out of reading a list.
#[derive(Debug)]
pub struct Loaded {
    pub list: PeerList,
    /// Records dropped because they were unsigned, badly signed or from a non-member, or because
    /// the whole blob is of an earlier epoch.
    pub ignored: usize,
    /// The blob was not encrypted: written by an earlier version, readable by the git host.
    pub legacy_plain: bool,
    /// The blob was written in an earlier epoch than the reader's: none of its records were taken.
    pub stale: bool,
}

/// First bytes of an age file; a stored list that starts with them is encrypted.
const AGE_MAGIC: &[u8] = b"age-encryption.org/v1";

/// Whether a stored list is encrypted (and not the plain encoding of earlier versions).
pub fn is_encrypted(bytes: &[u8]) -> bool {
    bytes.starts_with(AGE_MAGIC)
}

impl PeerList {
    pub fn new() -> Self {
        Self::default()
    }

    /// Publishes this device's address, replacing its older record. The record is signed with
    /// the device key and names the same device in its address.
    pub fn publish(&mut self, key: &DeviceKey, addr: PeerAddr, now: u64) -> Result<()> {
        if addr.device != key.id() {
            return Err(NetError::Config("a device can only publish its own address".into()));
        }
        let signed = Signed::sign(key, &PeerRecord { addr, updated_at: now })?;
        self.records.retain(|r| r.signer() != key.id().as_bytes());
        self.records.push(signed);
        Ok(())
    }

    /// Records that verify and belong to admitted devices. A record signed by one device that
    /// names another device's address is dropped.
    pub fn verified(&self, group: &GroupState) -> Vec<PeerRecord> {
        self.records
            .iter()
            .filter_map(|signed| {
                let (sender, record) = group.open_from_member(signed).ok()?;
                (record.addr.device == sender).then_some(record)
            })
            .collect()
    }

    pub fn get(&self, group: &GroupState, device: &DeviceId) -> Option<PeerAddr> {
        self.verified(group).into_iter().find(|r| &r.addr.device == device).map(|r| r.addr)
    }

    /// Takes the newer record per device from `other`. Unverifiable records are not merged.
    pub fn merge(&mut self, other: &PeerList, group: &GroupState) {
        self.epoch = self.epoch.max(other.epoch);
        for signed in &other.records {
            let Ok((sender, record)) = group.open_from_member(signed) else { continue };
            if record.addr.device != sender {
                continue;
            }
            let mine = self.records.iter().position(|r| r.signer() == signed.signer());
            match mine {
                Some(i) => {
                    let older = self.records[i].verify().map(|r| r.updated_at).unwrap_or(0);
                    if record.updated_at > older {
                        self.records[i] = signed.clone();
                    }
                }
                None => self.records.push(signed.clone()),
            }
        }
    }

    /// The plain encoding, signatures included. Not what is stored: see
    /// [`to_encrypted`](Self::to_encrypted).
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        postcard::to_stdvec(self).map_err(|_| NetError::Frame("peer list does not encode"))
    }

    /// Marks the list with the epoch of `group`, as it is written.
    pub fn stamp(&mut self, group: &GroupState) {
        self.epoch = group.epoch();
    }

    /// The epoch the list was written in.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The bytes stored as the blob the ref points at: the list, marked with the group's epoch,
    /// encrypted to every device the group admits now.
    pub fn to_encrypted(&self, group: &GroupState) -> Result<Vec<u8>> {
        let devices: Vec<DeviceId> = group.members()?.into_iter().map(|m| m.id).collect();
        let mut list = self.clone();
        list.stamp(group);
        Ok(encrypt_to_devices(&devices, &list.to_bytes()?)?)
    }

    /// Reads a stored blob: decrypts it with this device's key, then drops what the group does
    /// not admit. A blob that is not age ciphertext is read as the plain encoding of earlier
    /// versions (`legacy_plain`). An encrypted blob this device is not a recipient of is an
    /// error, which is what a device sees that joined after the last publish.
    pub fn from_stored(bytes: &[u8], key: &DeviceKey, group: &GroupState) -> Result<Loaded> {
        if is_encrypted(bytes) {
            let plain = decrypt_with_device(key, bytes)?;
            Self::from_bytes(&plain, group)
        } else {
            let mut loaded = Self::from_bytes(bytes, group)?;
            loaded.legacy_plain = true;
            Ok(loaded)
        }
    }

    /// Reads the plain encoding and drops what the group does not admit. A list of an earlier
    /// epoch than the group's gives no records.
    pub fn from_bytes(bytes: &[u8], group: &GroupState) -> Result<Loaded> {
        let raw: PeerList = postcard::from_bytes(bytes).map_err(|_| NetError::Frame("peer list"))?;
        let mut list = PeerList { records: Vec::new(), epoch: raw.epoch };
        let stale = raw.epoch < group.epoch();
        if !stale {
            list.merge(&raw, group);
        }
        let ignored = raw.records.len() - list.records.len();
        Ok(Loaded { list, ignored, legacy_plain: false, stale })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use taco_identity::RecoveryKey;

    fn group_with(devices: &[&DeviceKey]) -> (RecoveryKey, GroupState) {
        let code = RecoveryKey::generate();
        let mut state = GroupState::create(&code, devices[0], "first", 1).unwrap();
        for d in &devices[1..] {
            state.add_device(devices[0], d.id(), "next", 2).unwrap();
        }
        (code, state)
    }

    fn plain(list: &PeerList, state: &GroupState) -> Vec<u8> {
        let mut list = list.clone();
        list.stamp(state);
        list.to_bytes().unwrap()
    }

    fn addr(key: &DeviceKey, port: u16) -> PeerAddr {
        PeerAddr {
            device: key.id(),
            relay: Some("https://relay.example/".into()),
            direct: vec![format!("192.0.2.7:{port}").parse().unwrap()],
        }
    }

    #[test]
    fn ref_name_contains_the_group() {
        let code = RecoveryKey::generate();
        assert_eq!(peers_ref(&code.id()), format!("refs/taco/{}/peers", code.id()));
    }

    #[test]
    fn hints_round_trip() {
        let key = DeviceKey::generate();
        let a = addr(&key, 4000);
        assert_eq!(PeerAddr::from_hints(key.id(), &a.to_hints()), a);
    }

    #[test]
    fn publish_serialize_and_read_back() {
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let (_, state) = group_with(&[&a, &b]);
        let mut list = PeerList::new();
        list.publish(&a, addr(&a, 1), 10).unwrap();
        list.publish(&b, addr(&b, 2), 11).unwrap();
        list.publish(&a, addr(&a, 3), 12).unwrap(); // replaces the first record of a
        let loaded = PeerList::from_bytes(&plain(&list, &state), &state).unwrap();
        assert_eq!(loaded.ignored, 0);
        assert_eq!(loaded.list.verified(&state).len(), 2);
        assert_eq!(loaded.list.get(&state, &a.id()).unwrap().direct[0].port(), 3);
    }

    #[test]
    fn records_of_strangers_and_removed_devices_are_ignored() {
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let stranger = DeviceKey::generate();
        let (code, mut state) = group_with(&[&a, &b]);
        let mut list = PeerList::new();
        list.publish(&a, addr(&a, 1), 10).unwrap();
        list.publish(&b, addr(&b, 2), 10).unwrap();
        list.publish(&stranger, addr(&stranger, 3), 10).unwrap();
        state.remove_with_code(&code, &[b.id()], 20).unwrap();
        let loaded = PeerList::from_bytes(&plain(&list, &state), &state).unwrap();
        assert_eq!(loaded.ignored, 2);
        assert!(loaded.list.get(&state, &b.id()).is_none());
        assert!(loaded.list.get(&state, &a.id()).is_some());
    }

    /// Fix 5 of the review: a blob written before the code was last used gives no records, also
    /// when its records are signed by devices that are still members.
    #[test]
    fn a_blob_of_an_earlier_epoch_gives_no_records() {
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let x = DeviceKey::generate();
        let (code, mut state) = group_with(&[&a, &b, &x]);
        let mut list = PeerList::new();
        list.publish(&a, addr(&a, 1), 10).unwrap();
        list.publish(&x, addr(&x, 6), 10).unwrap();
        // X keeps the blob of epoch 1, encrypted to it, and puts it back after its removal.
        let old = list.to_encrypted(&state).unwrap();
        state.remove_with_code(&code, &[x.id()], 20).unwrap();
        let loaded = PeerList::from_stored(&old, &b, &state).unwrap();
        assert!(loaded.stale);
        assert!(loaded.list.verified(&state).is_empty());
        assert_eq!(loaded.ignored, 2);
        // The same records written in the current epoch are read.
        let now = list.to_encrypted(&state).unwrap();
        let loaded = PeerList::from_stored(&now, &b, &state).unwrap();
        assert!(!loaded.stale);
        assert_eq!(loaded.list.epoch(), 2);
        assert_eq!(loaded.list.verified(&state).len(), 1);
    }

    #[test]
    fn a_device_cannot_publish_another_devices_address() {
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let mut list = PeerList::new();
        assert!(list.publish(&a, addr(&b, 1), 1).is_err());
    }

    #[test]
    fn stored_list_is_ciphertext_that_members_read_and_others_do_not() {
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let outsider = DeviceKey::generate();
        let (_, state) = group_with(&[&a, &b]);
        let mut list = PeerList::new();
        list.publish(&a, addr(&a, 1111), 10).unwrap();
        list.publish(&b, addr(&b, 2222), 11).unwrap();
        let stored = list.to_encrypted(&state).unwrap();
        assert!(is_encrypted(&stored));
        let text = String::from_utf8_lossy(&stored);
        assert!(!text.contains("192.0.2.7") && !text.contains("relay.example"));
        assert!(!stored.windows(5).any(|w| w == b"relay"));
        for key in [&a, &b] {
            let loaded = PeerList::from_stored(&stored, key, &state).unwrap();
            assert!(!loaded.legacy_plain);
            assert_eq!(loaded.list.verified(&state).len(), 2);
        }
        assert!(PeerList::from_stored(&stored, &outsider, &state).is_err());
    }

    #[test]
    fn signatures_are_checked_after_decryption() {
        // A member can encrypt a list too, so what counts is who signed the records inside.
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let stranger = DeviceKey::generate();
        let (_, state) = group_with(&[&a, &b]);
        let mut list = PeerList::new();
        list.publish(&a, addr(&a, 1), 10).unwrap();
        list.publish(&stranger, addr(&stranger, 2), 10).unwrap();
        let stored = list.to_encrypted(&state).unwrap();
        let loaded = PeerList::from_stored(&stored, &b, &state).unwrap();
        assert_eq!(loaded.ignored, 1);
        assert!(loaded.list.get(&state, &a.id()).is_some());
        assert!(loaded.list.get(&state, &stranger.id()).is_none());
    }

    #[test]
    fn a_removed_device_cannot_read_what_is_written_after_its_removal() {
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let (code, mut state) = group_with(&[&a, &b]);
        let mut list = PeerList::new();
        list.publish(&a, addr(&a, 1), 10).unwrap();
        state.remove_with_code(&code, &[b.id()], 20).unwrap();
        let stored = list.to_encrypted(&state).unwrap();
        assert!(PeerList::from_stored(&stored, &a, &state).is_ok());
        assert!(PeerList::from_stored(&stored, &b, &state).is_err());
    }

    #[test]
    fn plain_lists_of_earlier_versions_are_still_read() {
        let a = DeviceKey::generate();
        let (_, state) = group_with(&[&a]);
        let mut list = PeerList::new();
        list.publish(&a, addr(&a, 1), 10).unwrap();
        let plain = plain(&list, &state);
        assert!(!is_encrypted(&plain));
        let loaded = PeerList::from_stored(&plain, &a, &state).unwrap();
        assert!(loaded.legacy_plain);
        assert_eq!(loaded.list.verified(&state).len(), 1);
    }

    #[test]
    fn merge_keeps_the_newer_record() {
        let a = DeviceKey::generate();
        let (_, state) = group_with(&[&a]);
        let mut old = PeerList::new();
        old.publish(&a, addr(&a, 1), 10).unwrap();
        let mut new = PeerList::new();
        new.publish(&a, addr(&a, 2), 20).unwrap();
        old.merge(&new, &state);
        assert_eq!(old.get(&state, &a.id()).unwrap().direct[0].port(), 2);
        let mut older = PeerList::new();
        older.publish(&a, addr(&a, 9), 5).unwrap();
        old.merge(&older, &state);
        assert_eq!(old.get(&state, &a.id()).unwrap().direct[0].port(), 2);
    }
}
