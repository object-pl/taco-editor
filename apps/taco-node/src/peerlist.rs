//! The signed peer list in `refs/taco/<group>/peers` (spec 6.1, 10): where a node publishes its
//! own address and where it learns the others'. The repository is the meeting point, so a node
//! needs no discovery server and no `peers.txt`; that file stays as a bootstrap and an override.
//!
//! The ref points at one blob, the encoded [`PeerList`]. A reader keeps only the records that
//! verify against the group's signed device list, so a collaborator with write access to the
//! remote can delete the ref but cannot put an address of their own in it.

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

impl PeerRemote {
    /// `git_dir` is a bare repository the store keeps objects in (created if missing).
    pub fn new(url: &str, token: Option<&str>, git_dir: &Path, group: &GroupId) -> Result<Self, String> {
        let auth = token.map_or(Auth::None, |t| Auth::basic("taco", t.to_owned()));
        let store = GitCliStore::new(url, auth, git_dir).map_err(store_err)?;
        Ok(Self { store, name: peers_ref(group) })
    }

    /// The list as it is on the remote now; empty if nobody published yet. Records that do not
    /// verify are dropped (their number is the second value).
    pub fn load(&self, state: &GroupState) -> Result<(PeerList, usize), String> {
        if self.store.read(&self.name).map_err(store_err)?.is_none() {
            return Ok((PeerList::new(), 0));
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
        let loaded = PeerList::from_bytes(&blob.data, state).map_err(|e| e.to_string())?;
        Ok((loaded.list, loaded.ignored))
    }

    /// Addresses of the admitted devices that published.
    pub fn peers(&self, state: &GroupState) -> Result<Vec<PeerAddr>, String> {
        let (list, _) = self.load(state)?;
        Ok(list.verified(state).into_iter().map(|r| r.addr).collect())
    }

    /// Publishes this device's address, replacing its earlier record. Another device may write
    /// at the same time; the update is conditional and is retried on top of the newer list.
    pub fn publish(&self, key: &DeviceKey, state: &GroupState, addr: PeerAddr, now: u64) -> Result<(), String> {
        for _ in 0..5 {
            let before = self.store.read(&self.name).map_err(store_err)?;
            let (mut list, _) = self.load(state)?;
            list.publish(key, addr.clone(), now).map_err(|e| e.to_string())?;
            let blob = Object::new(Kind::Blob, list.to_bytes().map_err(|e| e.to_string())?);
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
