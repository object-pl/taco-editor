//! The session scenarios of `session.rs` with the real `GroupCrypto` (`IdentityCrypto`: ed25519
//! device keys, the signed device list, age) instead of the fake. Needs `git` and `python3`.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use common::{Fixture, clone_device, fixture, read, wgit, write};
use taco_identity::{DeviceKey, GroupKey, GroupState};
use taco_session::git::{Auth, GitCliStore, GitSessionStore, HttpStore};
use taco_session::{
    Coordinator, GroupCrypto, IdentityCrypto, LeaseState, ManualClock, OpenOutcome, RestoredSession, Settings,
    StatusEvent,
};

const T0: u64 = 1_796_040_000_000;

/// A group of real devices that share one device list.
struct Group {
    group_key: GroupKey,
    state: Arc<RwLock<GroupState>>,
    keys: Vec<DeviceKey>,
}

impl Group {
    fn new(devices: usize) -> Self {
        let group_key = GroupKey::generate();
        let keys: Vec<DeviceKey> = (0..devices).map(|_| DeviceKey::generate()).collect();
        let mut state = GroupState::create(&group_key, &keys[0], "device 0", 1).unwrap();
        for (i, k) in keys.iter().enumerate().skip(1) {
            state.add_device(&group_key, k.id(), &format!("device {i}"), 2).unwrap();
        }
        Self { group_key, state: Arc::new(RwLock::new(state)), keys }
    }

    fn crypto(&self, i: usize) -> Arc<IdentityCrypto> {
        let key = DeviceKey::from_secret_bytes(self.keys[i].secret_bytes());
        Arc::new(IdentityCrypto::new(key, self.state.clone()))
    }

    fn revoke(&self, by: usize, target: usize) {
        self.state.write().unwrap().revoke(&self.keys[by], self.keys[target].id(), 100).unwrap();
    }
}

struct Device {
    dir: PathBuf,
    coord: Coordinator,
    clock: Arc<ManualClock>,
}

fn device(fx: &Fixture, group: &Group, i: usize, cli: bool) -> Device {
    let dir = clone_device(fx, &format!("real-{i}"));
    let clock = Arc::new(ManualClock::new(T0));
    let store: Box<dyn GitSessionStore + Send> = if cli {
        Box::new(GitCliStore::new(fx.url.clone(), Auth::None, dir.join(".git")).unwrap())
    } else {
        Box::new(HttpStore::new(fx.url.clone(), Auth::None))
    };
    let coord = Coordinator::new(store, group.crypto(i), clock.clone(), Settings::new(&dir)).unwrap();
    Device { dir, coord, clock }
}

fn opened(outcome: OpenOutcome) -> RestoredSession {
    match outcome {
        OpenOutcome::Opened(r) => *r,
        other => panic!("expected the session to open, got {other:?}"),
    }
}

#[test]
fn a_session_moves_between_two_real_devices_and_stays_encrypted() {
    let Some(fx) = fixture("real-handover") else { return };
    let group = Group::new(2);
    let mut a = device(&fx, &group, 0, false);
    let mut b = device(&fx, &group, 1, true);

    opened(a.coord.open().unwrap());
    write(&a.dir, "src/main.rs", "fn main() { real(); }\n");
    a.coord.record_edit("src/lib.rs", b"pub fn lib() { /* unsaved */ }\n".to_vec()).unwrap();
    let snap = a.coord.snapshot_now().unwrap().expect("a snapshot");
    a.coord.release().unwrap();

    // The session document is age ciphertext: nothing of the state is readable on the server.
    let session = format!("refs/taco/{}/session", group.crypto(0).group());
    let blob = wgit(&fx.bare, &["show", &format!("{session}:session.json")]);
    assert!(!blob.contains("src/lib.rs"), "{blob}");

    let restored = opened(b.coord.open().unwrap());
    assert_eq!(restored.snapshot, Some(snap.commit));
    assert_eq!(read(&b.dir, "src/main.rs").as_deref(), Some("fn main() { real(); }\n"));
    assert_eq!(restored.buffers["src/lib.rs"], b"pub fn lib() { /* unsaved */ }\n");
}

#[test]
fn a_taken_over_real_device_ends_on_a_fork_branch() {
    let Some(fx) = fixture("real-cut") else { return };
    let group = Group::new(2);
    let mut a = device(&fx, &group, 0, false);
    let mut b = device(&fx, &group, 1, false);

    opened(a.coord.open().unwrap());
    write(&a.dir, "kept.txt", "a's work\n");
    a.coord.snapshot_now().unwrap().unwrap();
    a.clock.advance(60_000);

    let busy = match b.coord.open().unwrap() {
        OpenOutcome::Busy(info) => info,
        other => panic!("expected Busy, got {other:?}"),
    };
    assert_eq!(busy.holder, group.crypto(0).device().clone());
    opened(b.coord.take_over().unwrap());

    // A's next push is refused as a whole; it saves what it has on a fork branch.
    write(&a.dir, "late.txt", "written after the cut\n");
    a.coord.record_edit("src/lib.rs", b"pub fn lib() { /* late */ }\n".to_vec()).unwrap();
    a.clock.advance(10_000);
    a.coord.tick();
    let status = a.coord.status();
    assert_eq!(status.state, LeaseState::Forked, "{:?}", a.coord.changes_since(0).events);
    let fork = format!("refs/heads/{}", status.fork_branch.unwrap());
    assert_eq!(wgit(&fx.bare, &["show", &format!("{fork}:late.txt")]), "written after the cut");
    assert_eq!(b.coord.status().state, LeaseState::Held);
}

#[test]
fn a_revoked_real_device_is_not_trusted_on_restore() {
    let Some(fx) = fixture("real-revoked") else { return };
    let group = Group::new(3);
    let mut a = device(&fx, &group, 0, false);
    opened(a.coord.open().unwrap());
    write(&a.dir, "x.txt", "x\n");
    a.coord.snapshot_now().unwrap().unwrap();
    a.coord.release().unwrap();

    // Device 1 revokes device 0. Device 2 does not restore 0's snapshot.
    group.revoke(1, 0);
    let mut c = device(&fx, &group, 2, false);
    let restored = opened(c.coord.open().unwrap());
    assert_eq!(restored.snapshot, None);
    assert_eq!(read(&c.dir, "x.txt"), None);
    let events: Vec<StatusEvent> = c.coord.changes_since(0).events.into_iter().map(|(_, e)| e).collect();
    assert!(events.iter().any(|e| matches!(e, StatusEvent::Warning(m) if m.contains("no valid signature"))));
    // The group key stays with the introducer: it is not part of what a device keeps.
    let _ = &group.group_key;
}
