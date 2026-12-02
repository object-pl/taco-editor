//! The signed, encrypted peer list in `refs/taco/<group>/peers` (spec 6.1, 10): where a node
//! publishes its own address and where it learns the others'. The repository is the meeting
//! point, so a node needs no discovery server and no `peers.txt`; that file stays as a bootstrap
//! and an override.
//!
//! The ref points at one blob: the encoded [`PeerList`] as age ciphertext for the devices the
//! group admits (`taco_net::peers`). The git host sees the blob and its size, not the addresses.
//! A reader decrypts with its device key and keeps only the records that verify against the
//! group's signed device list, so a collaborator with write access to the remote can delete the
//! ref but cannot put an address of their own in it. A blob written unencrypted by an earlier
//! version is still read; the next publish replaces it.

use std::path::Path;

use taco_identity::{DeviceKey, GroupId, GroupState};
use taco_net::{PeerAddr, PeerList, peers_ref};
use taco_session::git::{Auth, GitCliStore, GitSessionStore, Kind, Object};
use taco_session::{RefUpdate, SessionStore, StoreError};

pub struct PeerRemote {
    store: GitCliStore,
    name: String,
}

fn store_err(e: StoreError) -> String {
    e.to_string()
}

/// What reading the ref gave.
#[derive(Debug, Default)]
pub struct ListRead {
    pub list: PeerList,
    /// Records dropped because they did not verify.
    pub ignored: usize,
    /// The blob on the remote was not encrypted (written by an earlier version).
    pub legacy_plain: bool,
    /// The blob is encrypted to devices that do not include this one, which is what a device sees
    /// that joined after the last publish. The list is empty until another node publishes again.
    pub not_for_this_device: bool,
}

impl PeerRemote {
    /// `git_dir` is a bare repository the store keeps objects in (created if missing).
    pub fn new(url: &str, token: Option<&str>, git_dir: &Path, group: &GroupId) -> Result<Self, String> {
        let auth = token.map_or(Auth::None, |t| Auth::basic("taco", t.to_owned()));
        let store = GitCliStore::new(url, auth, git_dir).map_err(store_err)?;
        Ok(Self { store, name: peers_ref(group) })
    }

    /// The list as it is on the remote now; empty if nobody published yet.
    pub fn load(&self, key: &DeviceKey, state: &GroupState) -> Result<ListRead, String> {
        if self.store.read(&self.name).map_err(store_err)?.is_none() {
            return Ok(ListRead::default());
        }
        // The tip that came with the objects, not the one read a moment ago: another node may
        // have published in between.
        let fetched = self.store.fetch(std::slice::from_ref(&self.name), &[]).map_err(store_err)?;
        let tip = fetched.tip(&self.name).ok_or("the peer list ref vanished")?;
        let blob = fetched
            .objects
            .iter()
            .find(|o| o.kind == Kind::Blob && o.id() == tip)
            .ok_or("the peer list ref does not point at a blob")?;
        match PeerList::from_stored(&blob.data, key, state) {
            Ok(loaded) => Ok(ListRead {
                list: loaded.list,
                ignored: loaded.ignored,
                legacy_plain: loaded.legacy_plain,
                not_for_this_device: false,
            }),
            Err(_) if taco_net::is_encrypted(&blob.data) => {
                Ok(ListRead { not_for_this_device: true, ..ListRead::default() })
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Addresses of the admitted devices that published.
    pub fn peers(&self, key: &DeviceKey, state: &GroupState) -> Result<Vec<PeerAddr>, String> {
        let read = self.load(key, state)?;
        Ok(read.list.verified(state).into_iter().map(|r| r.addr).collect())
    }

    /// Publishes this device's address, replacing its earlier record. Another device may write
    /// at the same time; the update is conditional and is retried on top of the newer list.
    /// The blob is encrypted to the devices the group admits now.
    pub fn publish(&self, key: &DeviceKey, state: &GroupState, addr: PeerAddr, now: u64) -> Result<(), String> {
        for _ in 0..5 {
            let before = self.store.read(&self.name).map_err(store_err)?;
            let mut list = self.load(key, state)?.list;
            list.publish(key, addr.clone(), now).map_err(|e| e.to_string())?;
            let blob = Object::new(Kind::Blob, list.to_encrypted(state).map_err(|e| e.to_string())?);
            self.store.stage(std::slice::from_ref(&blob)).map_err(store_err)?;
            let update = match before {
                Some(old) => RefUpdate::update(&self.name, old, blob.id().to_vec()),
                None => RefUpdate::create(&self.name, blob.id().to_vec()),
            };
            match self.store.write(&[update]) {
                Ok(()) => return Ok(()),
                Err(StoreError::Conflict(_)) => {}
                Err(e) => return Err(store_err(e)),
            }
        }
        Err("the peer list kept changing; gave up after 5 tries".into())
    }
}
