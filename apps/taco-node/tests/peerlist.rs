//! The signed peer list in `refs/taco/<group>/peers`, kept on a bare repository: devices publish
//! their own addresses, readers get the admitted ones, and a record from outside the group is
//! dropped.

use std::path::PathBuf;
use std::process::Command;

use taco_identity::{DeviceKey, GroupKey, GroupState};
use taco_net::PeerAddr;
use taco_node_runner::peerlist::PeerRemote;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taco-pl-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn addr(key: &DeviceKey, port: u16) -> PeerAddr {
    PeerAddr { device: key.id(), relay: None, direct: vec![format!("192.0.2.1:{port}").parse().unwrap()] }
}

fn group(keys: &[&DeviceKey]) -> GroupState {
    let gk = GroupKey::generate();
    let mut state = GroupState::create(&gk, keys[0], "first", 1).unwrap();
    for k in &keys[1..] {
        state.add_device(&gk, k.id(), "next", 2).unwrap();
    }
    state
}

#[test]
fn devices_publish_and_read_each_others_addresses_and_outsiders_are_ignored() {
    let bare = temp("bare");
    assert!(Command::new("git").args(["init", "-q", "--bare"]).arg(&bare).status().unwrap().success());
    let url = bare.to_string_lossy().into_owned();
    let (a, b, outsider) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
    let state = group(&[&a, &b]);
    let gid = state.group();

    let remote_a = PeerRemote::new(&url, None, &temp("a-git"), &gid).unwrap();
    let remote_b = PeerRemote::new(&url, None, &temp("b-git"), &gid).unwrap();
    assert!(remote_a.peers(&state).unwrap().is_empty(), "nothing published yet");

    remote_a.publish(&a, &state, addr(&a, 1111), 10).unwrap();
    remote_b.publish(&b, &state, addr(&b, 2222), 11).unwrap();
    let seen = remote_a.peers(&state).unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen.contains(&addr(&a, 1111)) && seen.contains(&addr(&b, 2222)));

    // A device moves: its record is replaced, not duplicated.
    remote_a.publish(&a, &state, addr(&a, 3333), 12).unwrap();
    let seen = remote_b.peers(&state).unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen.contains(&addr(&a, 3333)) && !seen.contains(&addr(&a, 1111)));

    // Someone outside the group puts a record of their own in the ref. It does not verify
    // against this group's device list, so it is dropped on reading.
    let foreign = group(&[&outsider]);
    let foreign_remote = PeerRemote::new(&url, None, &temp("o-git"), &gid).unwrap();
    foreign_remote.publish(&outsider, &foreign, addr(&outsider, 4444), 13).unwrap();
    let (list, ignored) = remote_a.load(&state).unwrap();
    assert_eq!(ignored, 1, "the outsider's record");
    assert!(list.verified(&state).is_empty());
    let _ = std::fs::remove_dir_all(bare);
}
