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
//! version is still read; the next publish replaces it. The blob carries the epoch of its writer's
//! member list; a reader in a later epoch takes none of its records (`ListRead::stale`), so a blob
//! put back from before a removal changes nothing.
//!
//! Next to it, `refs/taco/<group>/members` holds the member lists signed with the recovery code, in
//! clear (`taco_identity::MemberLists`). Every node merges what it reads there and writes back the
//! union with its own. The git host or a former member with write access can delete the ref or put
//! an older one back, which delays a removal for a device that relies on the remote; forging a
//! list needs the code.

use std::path::Path;

use taco_identity::{DeviceKey, GroupId, GroupState, MemberLists};
use taco_net::{PeerAddr, PeerList, members_ref, peers_ref};
use taco_session::config::RemoteSpec;
use taco_session::git::{Auth, GitSessionStore, Kind, Object};
use taco_session::{RefUpdate, StoreError};

pub struct PeerRemote {
    /// Behind a lock because the node shares the remote between its threads and the stores are not `Sync`.
    store: std::sync::Mutex<Box<dyn GitSessionStore + Send>>,
    name: String,
    members: String,
}

fn store_err(e: StoreError) -> String {
    e.to_string()
}

/// Whether a `git` binary can be run: the node of the app on Android cannot.
fn git_is_installed() -> bool {
    std::process::Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success())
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
    /// The blob was written in an earlier epoch than this device's: none of its records were taken.
    pub stale: bool,
}

impl PeerRemote {
    fn store(&self) -> std::sync::MutexGuard<'_, Box<dyn GitSessionStore + Send>> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `git_dir` is a bare repository the store keeps objects in (created if missing). A machine without
    /// a `git` binary (the tablet) talks smart HTTP itself, as the session of the app does; that needs an
    /// `https://` (or loopback `http://`) URL.
    pub fn new(url: &str, token: Option<&str>, git_dir: &Path, group: &GroupId) -> Result<Self, String> {
        Self::with_adapter(url, token, git_dir, group, git_is_installed())
    }

    /// Like [`new`](Self::new), with the adapter chosen: `git_cli` runs `git`, otherwise smart HTTP.
    pub fn with_adapter(
        url: &str,
        token: Option<&str>,
        git_dir: &Path,
        group: &GroupId,
        git_cli: bool,
    ) -> Result<Self, String> {
        let auth = token.map_or(Auth::None, |t| Auth::basic("taco", t.to_owned()));
        let spec = if git_cli { RemoteSpec::git_cli(url, auth, git_dir) } else { RemoteSpec::http(url, auth) };
        let store = spec.open().map_err(store_err)?;
        Ok(Self { store: std::sync::Mutex::new(store), name: peers_ref(group), members: members_ref(group) })
    }

    /// The list as it is on the remote now; empty if nobody published yet.
    pub fn load(&self, key: &DeviceKey, state: &GroupState) -> Result<ListRead, String> {
        if self.store().read(&self.name).map_err(store_err)?.is_none() {
            return Ok(ListRead::default());
        }
        // The tip that came with the objects, not the one read a moment ago: another node may
        // have published in between.
        let fetched = self.store().fetch(std::slice::from_ref(&self.name), &[]).map_err(store_err)?;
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
                stale: loaded.stale,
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
            let before = self.store().read(&self.name).map_err(store_err)?;
            let mut list = self.load(key, state)?.list;
            list.publish(key, addr.clone(), now).map_err(|e| e.to_string())?;
            let blob = Object::new(Kind::Blob, list.to_encrypted(state).map_err(|e| e.to_string())?);
            self.store().stage(std::slice::from_ref(&blob)).map_err(store_err)?;
            let update = match before {
                Some(old) => RefUpdate::update(&self.name, old, blob.id().to_vec()),
                None => RefUpdate::create(&self.name, blob.id().to_vec()),
            };
            match self.store().write(&[update]) {
                Ok(()) => return Ok(()),
                Err(StoreError::Conflict(_)) => {}
                Err(e) => return Err(store_err(e)),
            }
        }
        Err("the peer list kept changing; gave up after 5 tries".into())
    }

    /// The member lists on the remote, if any. Lists that do not verify are dropped when they are
    /// merged, not here.
    pub fn member_lists(&self) -> Result<Option<MemberLists>, String> {
        if self.store().read(&self.members).map_err(store_err)?.is_none() {
            return Ok(None);
        }
        let fetched = self.store().fetch(std::slice::from_ref(&self.members), &[]).map_err(store_err)?;
        let tip = fetched.tip(&self.members).ok_or("the member lists ref vanished")?;
        let blob = fetched
            .objects
            .iter()
            .find(|o| o.kind == Kind::Blob && o.id() == tip)
            .ok_or("the member lists ref does not point at a blob")?;
        MemberLists::from_bytes(&blob.data).map(Some).map_err(|e| e.to_string())
    }

    /// Takes the lists of the remote into `state` (returns whether that changed anything), then
    /// writes the union back when the remote lacks something. A ref of another group or with lists
    /// that do not verify is overwritten with the union, which keeps only what verifies.
    pub fn sync_members(&self, state: &mut GroupState) -> Result<bool, String> {
        let mut changed = false;
        for _ in 0..5 {
            let before = self.store().read(&self.members).map_err(store_err)?;
            let remote = self.member_lists().unwrap_or(None);
            let remote_bytes = remote.as_ref().and_then(|l| l.to_bytes().ok());
            if let Some(lists) = &remote
                && lists.group == state.group()
            {
                changed |= state.merge_member_lists(lists).unwrap_or(false);
            }
            let ours = state.member_lists().to_bytes().map_err(|e| e.to_string())?;
            if remote_bytes.as_deref() == Some(&ours[..]) {
                return Ok(changed);
            }
            let blob = Object::new(Kind::Blob, ours);
            self.store().stage(std::slice::from_ref(&blob)).map_err(store_err)?;
            let update = match before {
                Some(old) => RefUpdate::update(&self.members, old, blob.id().to_vec()),
                None => RefUpdate::create(&self.members, blob.id().to_vec()),
            };
            match self.store().write(&[update]) {
                Ok(()) => return Ok(changed),
                Err(StoreError::Conflict(_)) => {}
                Err(e) => return Err(store_err(e)),
            }
        }
        Err("the member lists kept changing; gave up after 5 tries".into())
    }
}
