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
