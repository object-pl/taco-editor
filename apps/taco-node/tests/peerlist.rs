//! The signed peer list in `refs/taco/<group>/peers`, kept on a bare repository: devices publish
//! their own addresses, readers get the admitted ones, and a record from outside the group is
//! dropped.

use std::path::PathBuf;
use std::process::Command;

use taco_identity::{DeviceKey, GroupState, RecoveryKey};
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
    group_with_code(keys).0
}

fn group_with_code(keys: &[&DeviceKey]) -> (GroupState, RecoveryKey) {
    let code = RecoveryKey::generate();
    let mut state = GroupState::create(&code, keys[0], "first", 1).unwrap();
    for k in &keys[1..] {
        state.add_device(keys[0], k.id(), "next", 2).unwrap();
    }
    (state, code)
}

/// A removal signed with the code reaches a member through `refs/taco/<group>/members` alone; the
/// ref is in clear and holds no name. A list put there by someone without the code changes nothing,
/// and the next sync writes the union back over it.
#[test]
fn member_lists_travel_through_the_remote_and_a_forged_ref_changes_nothing() {
    let bare = temp("members");
    assert!(Command::new("git").args(["init", "-q", "--bare"]).arg(&bare).status().unwrap().success());
    let url = bare.to_string_lossy().into_owned();
    let (a, b, c) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
    let (state, code) = group_with_code(&[&a, &b, &c]);
    let gid = state.group();
    let remote_a = PeerRemote::new(&url, None, &temp("ma-git"), &gid).unwrap();
    let remote_b = PeerRemote::new(&url, None, &temp("mb-git"), &gid).unwrap();
    assert!(remote_a.member_lists().unwrap().is_none());

    // a removes c with the code and syncs; b, which heard nothing else, syncs and has the removal.
    let mut at_a = state.clone();
    at_a.remove_with_code(&code, &[c.id()], 3).unwrap();
    assert!(!remote_a.sync_members(&mut at_a).unwrap(), "the remote had nothing a lacked");
    let mut at_b = state.clone();
    assert!(remote_b.sync_members(&mut at_b).unwrap());
    assert!(at_b.is_removed(&c.id()) && at_b.admits(&b.id()));
    let blob = ref_blob_of(&bare, &taco_net::members_ref(&gid));
    assert!(!taco_net::is_encrypted(&blob), "the lists are in clear");
    assert!(!String::from_utf8_lossy(&blob).contains("next"), "no device name");

    // Someone with write access but without the code puts lists of their own group under this ref,
    // which would bring c back. Nobody takes them; the next sync replaces them.
    let thief = RecoveryKey::generate();
    let forged = GroupState::create(&thief, &c, "c", 4).unwrap();
    let thief_remote = PeerRemote::new(&url, None, &temp("mt-git"), &gid).unwrap();
    let mut forged_state = forged.clone();
    thief_remote.sync_members(&mut forged_state).unwrap();
    let mut fresh = state.clone();
    fresh.remove_with_code(&code, &[c.id()], 3).unwrap();
    let before = fresh.to_bytes().unwrap();
    assert!(!remote_b.sync_members(&mut fresh).unwrap());
    assert_eq!(fresh.to_bytes().unwrap(), before);
    assert!(!fresh.admits(&c.id()));
    let back = remote_a.member_lists().unwrap().unwrap();
    assert_eq!(back.group, gid, "the union went back over the forged ref");
    let _ = std::fs::remove_dir_all(bare);
}

/// A peer blob written before a removal, put back on the remote by the git host or a former member,
/// gives a member past the removal no address at all.
#[test]
fn a_peer_blob_of_an_earlier_epoch_gives_no_address() {
    let bare = temp("stale");
    assert!(Command::new("git").args(["init", "-q", "--bare"]).arg(&bare).status().unwrap().success());
    let url = bare.to_string_lossy().into_owned();
    let (a, b, c) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
    let (state, code) = group_with_code(&[&a, &b, &c]);
    let gid = state.group();
    let remote = PeerRemote::new(&url, None, &temp("s-git"), &gid).unwrap();
    remote.publish(&a, &state, addr(&a, 1111), 10).unwrap();
    let old_tip = ref_tip(&bare, &taco_net::peers_ref(&gid));
    let mut after = state.clone();
    after.remove_with_code(&code, &[c.id()], 11).unwrap();
    remote.publish(&a, &after, addr(&a, 2222), 12).unwrap();
    assert_eq!(remote.peers(&b, &after).unwrap(), vec![addr(&a, 2222)]);

    // The old blob comes back.
    let refname = taco_net::peers_ref(&gid);
    assert!(
        Command::new("git")
            .args(["-C"])
            .arg(&bare)
            .args(["update-ref", &refname, &old_tip])
            .status()
            .unwrap()
            .success()
    );
    let read = remote.load(&b, &after).unwrap();
    assert!(read.stale);
    assert!(remote.peers(&b, &after).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(bare);
}

fn ref_tip(bare: &std::path::Path, refname: &str) -> String {
    let out = Command::new("git").args(["-C"]).arg(bare).args(["rev-parse", refname]).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn ref_blob_of(bare: &std::path::Path, refname: &str) -> Vec<u8> {
    let out = Command::new("git").args(["-C"]).arg(bare).args(["cat-file", "blob", refname]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    out.stdout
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
    assert!(remote_a.peers(&a, &state).unwrap().is_empty(), "nothing published yet");

    remote_a.publish(&a, &state, addr(&a, 1111), 10).unwrap();
    remote_b.publish(&b, &state, addr(&b, 2222), 11).unwrap();
    let seen = remote_a.peers(&a, &state).unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen.contains(&addr(&a, 1111)) && seen.contains(&addr(&b, 2222)));

    // A device moves: its record is replaced, not duplicated.
    remote_a.publish(&a, &state, addr(&a, 3333), 12).unwrap();
    let seen = remote_b.peers(&b, &state).unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen.contains(&addr(&a, 3333)) && !seen.contains(&addr(&a, 1111)));

    // What the git host holds is ciphertext: no address, no relay URL.
    let blob = ref_blob(&bare, &gid);
    assert!(taco_net::is_encrypted(&blob), "the ref points at an age file");
    let text = String::from_utf8_lossy(&blob);
    assert!(!text.contains("192.0.2.1") && !text.contains("relay"), "no address in clear");

    // Someone outside the group replaces the ref with a list of their own, encrypted to their
    // own group. A member cannot read it and sees an empty list, not an error.
    let foreign = group(&[&outsider]);
    let foreign_remote = PeerRemote::new(&url, None, &temp("o-git"), &gid).unwrap();
    foreign_remote.publish(&outsider, &foreign, addr(&outsider, 4444), 13).unwrap();
    let read = remote_a.load(&a, &state).unwrap();
    assert!(read.not_for_this_device);
    assert!(read.list.verified(&state).is_empty());

    // A member publishes again over it; the list is readable and has only members.
    remote_a.publish(&a, &state, addr(&a, 5555), 14).unwrap();
    let seen = remote_b.peers(&b, &state).unwrap();
    assert_eq!(seen, vec![addr(&a, 5555)]);
    let _ = std::fs::remove_dir_all(bare);
}

/// A list written unencrypted by an earlier version is read, and the next publish encrypts it.
#[test]
fn a_plain_list_of_an_earlier_version_is_read_and_replaced_by_an_encrypted_one() {
    let bare = temp("legacy");
    assert!(Command::new("git").args(["init", "-q", "--bare"]).arg(&bare).status().unwrap().success());
    let url = bare.to_string_lossy().into_owned();
    let (a, b) = (DeviceKey::generate(), DeviceKey::generate());
    let state = group(&[&a, &b]);
    let gid = state.group();
    let mut plain = taco_net::PeerList::new();
    plain.publish(&a, addr(&a, 1111), 10).unwrap();
    // Of this group's epoch: a list of an earlier epoch gives no records at all.
    plain.stamp(&state);
    let mut child = Command::new("git")
        .args(["-C"])
        .arg(&bare)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), &plain.to_bytes().unwrap()).unwrap();
    let out = child.wait_with_output().unwrap();
    let id = String::from_utf8(out.stdout).unwrap().trim().to_owned();
    let refname = taco_net::peers_ref(&gid);
    assert!(
        Command::new("git").args(["-C"]).arg(&bare).args(["update-ref", &refname, &id]).status().unwrap().success()
    );

    let remote_b = PeerRemote::new(&url, None, &temp("l-git"), &gid).unwrap();
    let read = remote_b.load(&b, &state).unwrap();
    assert!(read.legacy_plain);
    assert_eq!(read.list.verified(&state).len(), 1);
    remote_b.publish(&b, &state, addr(&b, 2222), 11).unwrap();
    assert!(taco_net::is_encrypted(&ref_blob(&bare, &gid)));
    let read = remote_b.load(&b, &state).unwrap();
    assert!(!read.legacy_plain);
    assert_eq!(read.list.verified(&state).len(), 2, "the old record survived the rewrite");
    let _ = std::fs::remove_dir_all(bare);
}

/// The bytes of the blob the peers ref of a bare repository points at.
fn ref_blob(bare: &std::path::Path, gid: &taco_identity::GroupId) -> Vec<u8> {
    let out = Command::new("git")
        .args(["-C"])
        .arg(bare)
        .args(["cat-file", "blob", &taco_net::peers_ref(gid)])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

/// A bare repository behind `git http-backend` (the helper of the session tests); `None` without python3.
fn http_server(name: &str) -> Option<(std::process::Child, String)> {
    use std::io::BufRead;
    let python = ["python3", "python"]
        .into_iter()
        .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))?;
    let root = temp(name);
    let bare = root.join("repo.git");
    assert!(Command::new("git").args(["init", "-q", "--bare"]).arg(&bare).status().unwrap().success());
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&bare)
            .args(["config", "http.receivepack", "true"])
            .status()
            .unwrap()
            .success()
    );
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/taco-session/tests/support/http_backend.py");
    let mut child = Command::new(python)
        .arg(script)
        .arg(&root)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("the http backend starts");
    let mut port = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut port).unwrap();
    Some((child, format!("http://127.0.0.1:{}/repo.git", port.trim())))
}

/// The tablet has no `git` binary: its node reads and publishes the peer list over smart HTTP, and a node that
/// uses `git` reads what it wrote and the other way round.
#[test]
fn the_peer_list_works_over_smart_http_and_across_adapters() {
    let Some((mut server, url)) = http_server("http") else { return };
    let (a, b) = (DeviceKey::generate(), DeviceKey::generate());
    let state = group(&[&a, &b]);
    let gid = state.group();
    let via_http = PeerRemote::with_adapter(&url, None, &temp("h-git"), &gid, false).unwrap();
    let via_git = PeerRemote::with_adapter(&url, None, &temp("g-git"), &gid, true).unwrap();
    assert!(via_http.peers(&a, &state).unwrap().is_empty());
    via_http.publish(&a, &state, addr(&a, 1111), 10).unwrap();
    via_git.publish(&b, &state, addr(&b, 2222), 11).unwrap();
    for (remote, key) in [(&via_http, &a), (&via_git, &b)] {
        let seen = remote.peers(key, &state).unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen.contains(&addr(&a, 1111)) && seen.contains(&addr(&b, 2222)));
    }
    let _ = server.kill();
}
