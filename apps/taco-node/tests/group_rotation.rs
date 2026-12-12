//! The group key is replaced when a device is removed (`docs/security.md`, "Rotating the group
//! key"). Three nodes in one process over real endpoints on loopback, no relay, no internet:
//! the removal rotates the key on the node that removes and the third node takes the new key over;
//! a node that was offline at the removal takes it over when it comes back; the removed device signs
//! a device list with the old key that adds a key of its own, and no node admits that key, also the
//! one that was offline and heard the removed device first; the removed machine pairs again under
//! the new key. Names and keys are invented.

mod common;

use common::free_port;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use taco_identity::{DeviceId, DeviceKey, GroupKey, MachineHint};
use taco_net::contract::NODE_ALPN;
use taco_net::{Direct, NetConfig, NetError, PeerAddr, RelayChoice, Transport as _};
use taco_node::caps::FormFactor;
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::log::Logger;
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_policy::MachineSettings;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taco-rotate-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn config(dir: &Path, name: &str, port: u16) -> RunConfig {
    let mut c = RunConfig::new(GroupDir::new(dir), name);
    c.bind = Some(format!("127.0.0.1:{port}").parse().unwrap());
    c.relay = RelayChoice::None;
    c.form_factor = FormFactor::Desktop;
    c.machine = MachineSettings::from_toml("").unwrap();
    c.gossip_interval = Duration::from_millis(150);
    c.peers_poll = Duration::from_millis(300);
    c.log = Logger::silent();
    c.output = std::sync::Arc::new(|_| {});
    c
}

async fn start(config: RunConfig) -> Node {
    tokio::task::spawn_blocking(move || Node::start(config)).await.unwrap().expect("the node starts")
}

async fn stop(node: Node) {
    tokio::task::spawn_blocking(move || node.stop()).await.unwrap().unwrap();
}

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn hex32(text: &str) -> [u8; 32] {
    let text = text.trim();
    let bytes: Vec<u8> = (0..32).map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap()).collect();
    bytes.try_into().unwrap()
}

fn device_key(dir: &Path) -> DeviceKey {
    DeviceKey::from_secret_bytes(hex32(&std::fs::read_to_string(dir.join("device.key")).unwrap()))
}

/// The key epoch of the state a directory holds, and the public half of the current group key when
/// the directory's device can open it.
fn on_disk(dir: &Path) -> (u64, Option<[u8; 32]>) {
    match GroupDir::new(dir).load() {
        Ok(loaded) => (loaded.state.key_epoch(), loaded.current_group_key().map(|k| k.public())),
        Err(_) => (u64::MAX, None),
    }
}

fn lists(node: &Node, name: &str) -> bool {
    node.group_connector().view().devices.iter().any(|d| d.name == name)
}

fn online(node: &Node, name: &str) -> bool {
    node.group_connector().view().devices.iter().any(|d| d.name == name && d.online)
}

/// `desk-a`, `tablet` and `laptop-c`. All three hold the first group key, as devices paired with a
/// code do, and know where the others are.
fn three(tag: &str) -> ([PathBuf; 3], [DeviceId; 3], [u16; 3]) {
    let dirs = [temp(&format!("{tag}-a")), temp(&format!("{tag}-b")), temp(&format!("{tag}-c"))];
    let a = GroupDir::new(&dirs[0]);
    let a_id = a.init("desk-a").unwrap();
    let b_id = GroupDir::new(&dirs[1]).new_device().unwrap();
    let c_id = GroupDir::new(&dirs[2]).new_device().unwrap();
    a.enroll(b_id, "tablet").unwrap();
    a.enroll(c_id, "laptop-c").unwrap();
    for d in &dirs[1..] {
        std::fs::copy(dirs[0].join("group.state"), d.join("group.state")).unwrap();
        std::fs::copy(dirs[0].join("group.key"), d.join("group.key")).unwrap();
    }
    let ids = [a_id, b_id, c_id];
    let ports = [free_port(), free_port(), free_port()];
    for (i, dir) in dirs.iter().enumerate() {
        let lines: String =
            (0..3).filter(|j| *j != i).map(|j| format!("{} addr=127.0.0.1:{}\n", ids[j], ports[j])).collect();
        std::fs::write(dir.join("peers.txt"), lines).unwrap();
    }
    (dirs, ids, ports)
}

/// One call to the node service of `to` from a fresh endpoint with `key`: `Ok` when the node admits
/// the device (it answers, even with an error about the garbled request), the refusal otherwise.
async fn knock(key: &DeviceKey, to: DeviceId, port: u16) -> Result<(), NetError> {
    let config = NetConfig::default().with_relay(RelayChoice::None).with_bind("127.0.0.1:0".parse().unwrap());
    let node = taco_net::Node::bind(key, &config).await.unwrap();
    let peer = PeerAddr { direct: vec![format!("127.0.0.1:{port}").parse().unwrap()], ..PeerAddr::new(to) };
    let answer = node.transport(NODE_ALPN, Direct).call(&peer, b"not a request".to_vec()).await;
    node.close().await;
    match answer {
        Ok(_) | Err(NetError::Remote(_)) => Ok(()),
        Err(e) => Err(e),
    }
}

async fn remove_on(node: &Node, id: DeviceId) -> Result<String, String> {
    let connector = node.group_connector();
    let device = id.to_hex();
    tokio::task::spawn_blocking(move || connector.remove(&device)).await.unwrap()
}

/// What the removed tablet makes with the old group key on its own copy of the state: a list some
/// versions higher with a key of its own in it. The tablet's directory gets that state, so its node
/// offers it in every hello. Returns the new key.
fn forge_list(tablet_dir: &Path) -> DeviceKey {
    let loaded = GroupDir::new(tablet_dir).load().expect("the tablet's own copy still admits it");
    let old_key = GroupKey::from_secret_bytes(hex32(&std::fs::read_to_string(tablet_dir.join("group.key")).unwrap()));
    let mut state = loaded.state;
    let own = DeviceKey::generate();
    state.add_device(&old_key, own.id(), "tablet-2", 1).unwrap();
    for i in 0..5 {
        state.add_device(&old_key, DeviceKey::generate().id(), &format!("filler-{i}"), 2).unwrap();
    }
    GroupDir::new(tablet_dir).save_state(&state).unwrap();
    own
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_replaces_the_key_on_three_nodes_and_the_removed_one_cannot_open_it() {
    let (dirs, [a_id, b_id, c_id], [a_port, b_port, c_port]) = three("three");
    let node_a = start(config(&dirs[0], "desk-a", a_port)).await;
    let node_b = start(config(&dirs[1], "tablet", b_port)).await;
    let node_c = start(config(&dirs[2], "laptop-c", c_port)).await;
    wait_for("a and c do not see the tablet", || online(&node_a, "tablet") && online(&node_c, "tablet")).await;
    let first = on_disk(&dirs[0]);
    assert_eq!(first.0, 0);

    assert_eq!(remove_on(&node_a, b_id).await.as_deref(), Ok("tablet"));
    let (epoch, key) = on_disk(&dirs[0]);
    assert_eq!(epoch, 1, "the removal replaced the key on a");
    assert_ne!(key, first.1, "a holds the new key");

    // c takes the new key over by itself and opens its share; the key is the one a made.
    wait_for("c did not take the new key over", || on_disk(&dirs[2]) == (1, key)).await;
    // The tablet neither gets the state nor could open a share with its key.
    let state_a = GroupDir::new(&dirs[0]).load().unwrap().state;
    assert!(state_a.group_key(&device_key(&dirs[1]), None).is_none());
    assert_eq!(on_disk(&dirs[1]).0, 0, "nothing of the rotation reached the tablet");
    for (to, port) in [(a_id, a_port), (c_id, c_port)] {
        let err = knock(&device_key(&dirs[1]), to, port).await.unwrap_err();
        assert!(matches!(err, NetError::Refused(_)), "{} let the tablet in: {err:?}", to.short());
    }

    for node in [node_a, node_b, node_c] {
        stop(node).await;
    }
    for d in &dirs {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_offline_at_the_removal_gets_the_new_key_when_it_comes_back() {
    let (dirs, [_a_id, b_id, c_id], [a_port, _b_port, c_port]) = three("offline");
    // c is off. The tablet is removed on a meanwhile.
    let node_a = start(config(&dirs[0], "desk-a", a_port)).await;
    assert!(remove_on(&node_a, b_id).await.is_ok());
    let (_, key) = on_disk(&dirs[0]);
    assert_eq!(on_disk(&dirs[2]).0, 0, "c was off");

    // c comes back and takes the key over at its first hello with a, without anything done by hand.
    let node_c = start(config(&dirs[2], "laptop-c", c_port)).await;
    wait_for("c did not take the new key over after it came back", || on_disk(&dirs[2]) == (1, key)).await;
    wait_for("c still lists the tablet", || !lists(&node_c, "tablet")).await;
    let state_c = GroupDir::new(&dirs[2]).load().unwrap().state;
    assert!(state_c.is_revoked(&b_id) && state_c.admits(&c_id));

    for node in [node_a, node_c] {
        stop(node).await;
    }
    for d in &dirs {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_the_removed_device_signs_with_the_old_key_is_admitted_nowhere() {
    let (dirs, [a_id, b_id, c_id], [a_port, b_port, c_port]) = three("forged");
    // The tablet is removed on a while c is off.
    let node_a = start(config(&dirs[0], "desk-a", a_port)).await;
    assert!(remove_on(&node_a, b_id).await.is_ok());
    stop(node_a).await;
    let (_, key) = on_disk(&dirs[0]);

    // The tablet signs, with the old key, a list that adds a key of its own, and reaches c first: c
    // was off at the removal and still admits the tablet's old key.
    let own = forge_list(&dirs[1]);
    let node_b = start(config(&dirs[1], "tablet", b_port)).await;
    let node_c = start(config(&dirs[2], "laptop-c", c_port)).await;
    wait_for("c did not hear the tablet", || GroupDir::new(&dirs[2]).load().is_ok_and(|l| l.state.admits(&own.id())))
        .await;
    assert!(knock(&own, c_id, c_port).await.is_ok(), "the window of a device that has not heard of the removal");

    // a comes back: c takes the rotation over, and with it the list of the new key, which does not
    // have the tablet's key. a, for its part, ignores the old list c offers.
    let node_a = start(config(&dirs[0], "desk-a", a_port)).await;
    wait_for("c did not take the new key over", || on_disk(&dirs[2]) == (1, key)).await;
    for (node, dir) in [(&node_a, &dirs[0]), (&node_c, &dirs[2])] {
        wait_for("a node still lists the tablet", || !lists(node, "tablet") && !lists(node, "tablet-2")).await;
        let state = GroupDir::new(dir).load().unwrap().state;
        assert!(!state.admits(&own.id()) && !state.admits(&b_id));
        assert_eq!(state.key_epoch(), 1);
    }
    for (to, port) in [(a_id, a_port), (c_id, c_port)] {
        for key in [&own, &device_key(&dirs[1])] {
            let err = knock(key, to, port).await.unwrap_err();
            assert!(matches!(err, NetError::Refused(_)), "{} let {} in: {err:?}", to.short(), key.id().short());
        }
    }
    // The tablet offers its list again and again; after some more rounds nothing has changed.
    tokio::time::sleep(Duration::from_secs(2)).await;
    for dir in [&dirs[0], &dirs[2]] {
        assert!(!GroupDir::new(dir).load().unwrap().state.admits(&own.id()));
    }

    for node in [node_a, node_b, node_c] {
        stop(node).await;
    }
    for d in &dirs {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rotation_the_removed_device_makes_with_the_old_key_loses_on_every_node() {
    let (dirs, [a_id, b_id, c_id], [a_port, b_port, c_port]) = three("rival");
    let node_a = start(config(&dirs[0], "desk-a", a_port)).await;
    assert!(remove_on(&node_a, b_id).await.is_ok());
    stop(node_a).await;
    let (_, key) = on_disk(&dirs[0]);

    // The tablet rotates its own copy with the old key and adds a key of its own under its new key.
    let own = DeviceKey::generate();
    {
        let tablet = GroupDir::new(&dirs[1]).load().unwrap();
        let old_key = tablet.group_key.expect("the tablet holds the old key");
        let mut state = tablet.state;
        let its_key = state.rotate(&tablet.device, &old_key, 1).unwrap();
        state.add_device(&its_key, own.id(), "tablet-2", 2).unwrap();
        GroupDir::new(&dirs[1]).save_state(&state).unwrap();
    }
    // c, off at the removal, hears the tablet first and follows its rotation.
    let node_b = start(config(&dirs[1], "tablet", b_port)).await;
    let node_c = start(config(&dirs[2], "laptop-c", c_port)).await;
    wait_for("c did not hear the tablet", || GroupDir::new(&dirs[2]).load().is_ok_and(|l| l.state.admits(&own.id())))
        .await;
    // a comes back. Its rotation removed the signer of the other one, so c takes it; a keeps its own.
    let node_a = start(config(&dirs[0], "desk-a", a_port)).await;
    wait_for("c did not take the rotation of a", || on_disk(&dirs[2]) == (1, key)).await;
    for (node, dir) in [(&node_a, &dirs[0]), (&node_c, &dirs[2])] {
        wait_for("a node still lists a key of the tablet", || !lists(node, "tablet") && !lists(node, "tablet-2")).await;
        assert_eq!(on_disk(dir), (1, key));
    }
    for (to, port) in [(a_id, a_port), (c_id, c_port)] {
        let err = knock(&own, to, port).await.unwrap_err();
        assert!(matches!(err, NetError::Refused(_)), "{} let the tablet's new key in: {err:?}", to.short());
    }

    for node in [node_a, node_b, node_c] {
        stop(node).await;
    }
    for d in &dirs {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_removed_machine_pairs_again_after_the_rotation_and_gets_the_new_key() {
    let (dirs, [_a_id, b_id, c_id], [a_port, _b_port, c_port]) = three("again");
    let node_a = start(config(&dirs[0], "desk-a", a_port)).await;
    let node_c = start(config(&dirs[2], "laptop-c", c_port)).await;
    assert!(remove_on(&node_a, b_id).await.is_ok());
    let (_, key) = on_disk(&dirs[0]);
    wait_for("c did not take the new key over", || on_disk(&dirs[2]) == (1, key)).await;

    // The tablet leaves and joins with a code of c, which holds the new key through its share only.
    let pair_dir = taco_pair::identity::GroupDir::new(&dirs[1]);
    pair_dir.leave().unwrap();
    let identity = taco_pair::identity::GroupDir::new(&dirs[2]).load().unwrap();
    assert_eq!(identity.group_key().map(|k| k.public()), key, "c pairs with the key of the current epoch");
    let host = taco_pair::pair::PairHost::start(&identity, std::net::Ipv4Addr::LOCALHOST.into(), 0, 60).unwrap();
    let code = host.code().to_owned();
    let joiner = pair_dir.clone();
    let hint = |group: &taco_identity::GroupId| MachineHint::derive(group, "fake-tablet");
    let members = tokio::task::spawn_blocking(move || taco_pair::pair::join_from(&joiner, &code, "tablet", None, hint))
        .await
        .unwrap()
        .expect("the removed machine pairs again after the rotation");
    assert_eq!(members, 3);
    let new_id = pair_dir.ensure_device().unwrap().id();
    assert_ne!(new_id, b_id);
    // The grant brought the key of the current epoch; c's node takes the new device over, and so does a.
    assert_eq!(on_disk(&dirs[1]), (1, key));
    wait_for("a does not list the tablet again", || lists(&node_a, "tablet")).await;
    wait_for("a has not saved the new device", || {
        GroupDir::new(&dirs[0]).load().is_ok_and(|l| l.state.admits(&new_id))
    })
    .await;
    let state = GroupDir::new(&dirs[0]).load().unwrap().state;
    assert!(state.is_revoked(&b_id) && state.admits(&c_id));
    assert_eq!(state.key_epoch(), 1, "pairing again needs no new rotation");
    drop(host);

    for node in [node_a, node_c] {
        stop(node).await;
    }
    for d in &dirs {
        let _ = std::fs::remove_dir_all(d);
    }
}
