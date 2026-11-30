//! The scenario both adapters must pass, on a local server and on GitHub.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use taco_session::git::{GitSessionStore, ObjectId, Snapshot, build_snapshot};
use taco_session::{RefUpdate, SessionStore, StoreError};

pub fn random_group() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos();
    format!("spike-{}{:05}", nanos % 100_000, std::process::id() % 100_000)
}

pub fn snap(files: &[(&str, &str)], parents: &[ObjectId], msg: &str) -> Snapshot {
    let map: BTreeMap<String, Vec<u8>> = files.iter().map(|(p, c)| (p.to_string(), c.as_bytes().to_vec())).collect();
    build_snapshot(&map, parents, msg, 1_700_000_000).unwrap()
}

fn assert_conflict(r: Result<(), StoreError>, name: &str) {
    match r {
        Err(StoreError::Conflict(n)) => assert_eq!(n, name, "the conflict names the wrong ref"),
        other => panic!("expected a conflict on {name}, got {other:?}"),
    }
}

/// `observe` reads a ref by a path independent of the store under test.
///
/// Steps: create refs, conditional update, rejected update that changes nothing,
/// non-fast-forward with a lease, rejected create-over-existing, delete.
pub fn scenario(store: &dyn GitSessionStore, group: &str, observe: &dyn Fn(&str) -> Option<String>) {
    let lease = format!("refs/taco/{group}/lease");
    let wip = format!("refs/taco/{group}/wip/main");
    let prefix = format!("refs/taco/{group}/");
    let hex = |id: ObjectId| Some(id.to_hex());

    // 1. create two refs in one push
    let a1 = snap(&[("src/main.rs", "fn main() {}\n"), ("README", "one\n")], &[], "lease 1");
    let w1 = snap(&[("src/main.rs", "fn main() { 1 }\n"), ("src/lib.rs", "")], &[], "wip 1");
    store.stage(&a1.objects).unwrap();
    store.stage(&w1.objects).unwrap();
    store
        .write(&[RefUpdate::create(&lease, a1.commit.to_vec()), RefUpdate::create(&wip, w1.commit.to_vec())])
        .expect("create two refs");
    assert_eq!(observe(&lease), hex(a1.commit));
    assert_eq!(observe(&wip), hex(w1.commit));
    assert_eq!(store.read(&lease).unwrap(), Some(a1.commit.to_vec()));
    assert_eq!(store.list(&prefix).unwrap(), vec![lease.clone(), wip.clone()]);
    assert_eq!(store.read(&format!("{prefix}nothing")).unwrap(), None);

    // 2. conditional update with the right expected values
    let a2 = snap(&[("src/main.rs", "fn main() { 2 }\n"), ("README", "one\n")], &[a1.commit], "lease 2");
    let w2 = snap(&[("src/main.rs", "fn main() { 3 }\n"), ("src/lib.rs", "")], &[w1.commit], "wip 2");
    store.stage(&a2.objects).unwrap();
    store.stage(&w2.objects).unwrap();
    store
        .write(&[
            RefUpdate::update(&lease, a1.commit.to_vec(), a2.commit.to_vec()),
            RefUpdate::update(&wip, w1.commit.to_vec(), w2.commit.to_vec()),
        ])
        .expect("conditional update");
    assert_eq!(observe(&lease), hex(a2.commit));
    assert_eq!(observe(&wip), hex(w2.commit));

    // 3. one stale expected value: the whole write fails and nothing moves
    let a3 = snap(&[("README", "three\n")], &[a2.commit], "lease 3");
    let w3 = snap(&[("README", "three\n"), ("x", "y")], &[w2.commit], "wip 3");
    store.stage(&a3.objects).unwrap();
    store.stage(&w3.objects).unwrap();
    let r = store.write(&[
        RefUpdate::update(&lease, a1.commit.to_vec(), a3.commit.to_vec()), // stale: lease is at a2
        RefUpdate::update(&wip, w2.commit.to_vec(), w3.commit.to_vec()),   // right
    ]);
    assert_conflict(r, &lease);
    assert_eq!(observe(&lease), hex(a2.commit), "lease moved although the write failed");
    assert_eq!(observe(&wip), hex(w2.commit), "the innocent ref moved although the write failed");
    // and the same write with the right values goes through after the failure
    store
        .write(&[
            RefUpdate::update(&lease, a2.commit.to_vec(), a3.commit.to_vec()),
            RefUpdate::update(&wip, w2.commit.to_vec(), w3.commit.to_vec()),
        ])
        .expect("retry after a rejected write");
    assert_eq!(observe(&lease), hex(a3.commit));
    assert_eq!(observe(&wip), hex(w3.commit));

    // 4. non-fast-forward with a lease: wip jumps to a commit with no common history
    let u = snap(&[("unrelated", "history\n")], &[], "unrelated");
    store.stage(&u.objects).unwrap();
    store
        .write(&[RefUpdate::update(&wip, w3.commit.to_vec(), u.commit.to_vec())])
        .expect("non-fast-forward with a lease");
    assert_eq!(observe(&wip), hex(u.commit));
    // creating a ref that exists is a conflict as well
    let r = store.write(&[RefUpdate::create(&wip, w1.commit.to_vec())]);
    assert_conflict(r, &wip);
    assert_eq!(observe(&wip), hex(u.commit));

    // 5. delete: a stale expected value deletes nothing, the right one deletes both
    let r = store.write(&[
        RefUpdate::delete(&lease, a3.commit.to_vec()),
        RefUpdate::delete(&wip, w3.commit.to_vec()), // stale: wip is at u
    ]);
    assert_conflict(r, &wip);
    assert_eq!(observe(&lease), hex(a3.commit), "lease deleted although the write failed");
    assert_eq!(observe(&wip), hex(u.commit));
    store
        .write(&[RefUpdate::delete(&lease, a3.commit.to_vec()), RefUpdate::delete(&wip, u.commit.to_vec())])
        .expect("delete both");
    assert_eq!(observe(&lease), None);
    assert_eq!(observe(&wip), None);
    assert!(store.list(&prefix).unwrap().is_empty());
}

/// Deletes whatever is left under the prefix, so a failed run leaves nothing behind.
pub fn cleanup(store: &dyn SessionStore, prefix: &str) {
    if let Ok(names) = store.list(prefix) {
        for n in names {
            if let Ok(Some(v)) = store.read(&n) {
                let _ = store.write(&[RefUpdate::delete(&n, v)]);
            }
        }
    }
}
