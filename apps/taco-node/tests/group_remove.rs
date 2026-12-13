//! Removing a device from the group with the recovery code: the lists signed with the code go to
//! one node, reach a third node that was not part of it, the removed device is refused by every
//! node from then on, and the same machine can pair again. `taco-node group remove` sends the lists
//! to the inbox of the running node, which merges them; the devices only the removed one added go
//! with it. Nodes in one process over real endpoints on loopback, no relay, no internet. Names are
//! invented.

mod common;

use common::free_port;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use taco_identity::{DeviceId, DeviceKey, MachineHint, RecoveryCode};
use taco_net::contract::NODE_ALPN;
use taco_net::{Direct, NetConfig, NetError, PeerAddr, RelayChoice, Transport as _};
use taco_node::caps::FormFactor;
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::log::Logger;
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_policy::MachineSettings;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taco-remove-{name}-{}", std::process::id()));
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

/// The devices a node lists: (name, online).
fn listed(node: &Node) -> Vec<(String, bool)> {
    node.group_connector().view().devices.into_iter().map(|d| (d.name, d.online)).collect()
}

fn lists(node: &Node, name: &str) -> bool {
    listed(node).iter().any(|(n, _)| n == name)
}

fn online(node: &Node, name: &str) -> bool {
    listed(node).iter().any(|(n, on)| n == name && *on)
}

/// A group of `desk-a` (which created it), `tablet` and `laptop-c`, each knowing where the others
/// are, and its recovery code.
fn three(tag: &str) -> ([PathBuf; 3], [DeviceId; 3], [u16; 3], RecoveryCode) {
    let dirs = [temp(&format!("{tag}-a")), temp(&format!("{tag}-b")), temp(&format!("{tag}-c"))];
    let a = GroupDir::new(&dirs[0]);
    let (a_id, code) = a.init_with_code("desk-a").unwrap();
    let b_id = GroupDir::new(&dirs[1]).new_device().unwrap();
    let c_id = GroupDir::new(&dirs[2]).new_device().unwrap();
    a.enroll(b_id, "tablet").unwrap();
    a.enroll(c_id, "laptop-c").unwrap();
    for d in &dirs[1..] {
        std::fs::copy(dirs[0].join("group.state"), d.join("group.state")).unwrap();
    }
    let ids = [a_id, b_id, c_id];
    let ports = [free_port(), free_port(), free_port()];
    for (i, dir) in dirs.iter().enumerate() {
        let lines: String =
            (0..3).filter(|j| *j != i).map(|j| format!("{} addr=127.0.0.1:{}\n", ids[j], ports[j])).collect();
        std::fs::write(dir.join("peers.txt"), lines).unwrap();
    }
    (dirs, ids, ports, code)
}

/// What the editor's window does with the code: signs the next list on the state on disk.
fn signed_removal(dir: &Path, code: &RecoveryCode, targets: &[DeviceId]) -> Vec<u8> {
    let mut state = GroupDir::new(dir).read_state().unwrap();
    state.remove_with_code(&code.key(), targets, taco_pair::identity::unix_now()).unwrap();
    state.member_lists().to_bytes().unwrap()
}

/// One call to the node service of `to` from a fresh endpoint with the key of `dir`: `Ok` when the
/// node admits the device (it answers, even with an error about the garbled request), the refusal otherwise.
async fn knock(dir: &Path, to: DeviceId, port: u16) -> Result<(), NetError> {
    let text = std::fs::read_to_string(dir.join("device.key")).unwrap();
    let bytes: Vec<u8> = (0..32).map(|i| u8::from_str_radix(&text.trim()[2 * i..2 * i + 2], 16).unwrap()).collect();
    let key = DeviceKey::from_secret_bytes(bytes.try_into().unwrap());
    let config = NetConfig::default().with_relay(RelayChoice::None).with_bind("127.0.0.1:0".parse().unwrap());
    let node = taco_net::Node::bind(&key, &config).await.unwrap();
    let peer = PeerAddr { direct: vec![format!("127.0.0.1:{port}").parse().unwrap()], ..PeerAddr::new(to) };
    let answer = node.transport(NODE_ALPN, Direct).call(&peer, b"not a request".to_vec()).await;
    node.close().await;
    match answer {
        Ok(_) | Err(NetError::Remote(_)) => Ok(()),
        Err(e) => Err(e),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_reaches_a_third_device_the_removed_one_is_refused_and_pairs_again() {
    let (dirs, [a_id, b_id, c_id], [a_port, b_port, c_port], code) = three("spread");
    let node_a = start(config(&dirs[0], "desk-a", a_port)).await;
    let node_b = start(config(&dirs[1], "tablet", b_port)).await;
    let node_c = start(config(&dirs[2], "laptop-c", c_port)).await;
    wait_for("a and c do not see the tablet online", || online(&node_a, "tablet") && online(&node_c, "tablet")).await;
    assert!(knock(&dirs[1], c_id, c_port).await.is_ok(), "the tablet is a member before the removal");

    // "Remove from group" on a, as the editor's window does it: the lists signed with the code go to
    // the node, which never sees the code.
    let tablet = node_a.group_connector().view().devices.into_iter().find(|d| d.name == "tablet").unwrap();
    assert_eq!(tablet.device, b_id.to_hex());
    let signed = signed_removal(&dirs[0], &code, &[b_id]);
    let connector = node_a.group_connector();
    let sent = signed.clone();
    let removed = tokio::task::spawn_blocking(move || connector.remove(&sent)).await.unwrap();
    assert_eq!(removed, Ok(vec!["tablet".to_owned()]));
    assert!(!lists(&node_a, "tablet"), "a no longer lists the tablet");
    // The same lists again, and bytes that are no lists, are refused.
    let connector = node_a.group_connector();
    let twice = tokio::task::spawn_blocking(move || connector.remove(&signed)).await.unwrap();
    assert!(twice.unwrap_err().contains("removes nothing"));
    let connector = node_a.group_connector();
    assert!(tokio::task::spawn_blocking(move || connector.remove(b"not lists")).await.unwrap().is_err());

    // c was not part of it and takes the removal over from a: in memory, in its view and on disk.
    wait_for("c still lists the tablet", || !lists(&node_c, "tablet")).await;
    wait_for("c has not saved the removal", || GroupDir::new(&dirs[2]).load().is_ok_and(|l| l.state.is_removed(&b_id)))
        .await;

    // The tablet's key is refused by both nodes, on a new connection.
    for (to, port) in [(a_id, a_port), (c_id, c_port)] {
        let err = knock(&dirs[1], to, port).await.unwrap_err();
        assert!(matches!(err, NetError::Refused(_)), "{} let the removed tablet in: {err:?}", to.short());
    }

    // The same machine pairs again: it leaves (its node stops, the device key stays), joins with a code
    // of a, is refused under its old key and joins under a new one.
    stop(node_b).await;
    let pair_dir = taco_pair::identity::GroupDir::new(&dirs[1]);
    pair_dir.leave().unwrap();
    let identity = taco_pair::identity::GroupDir::new(&dirs[0]).load().unwrap();
    let host = taco_pair::pair::PairHost::start(&identity, std::net::Ipv4Addr::LOCALHOST.into(), 0, 60).unwrap();
    let code = host.code().to_owned();
    let joiner = pair_dir.clone();
    let hint = |group: &taco_identity::GroupId| MachineHint::derive(group, "fake-tablet");
    let members = tokio::task::spawn_blocking(move || taco_pair::pair::join_from(&joiner, &code, "tablet", None, hint))
        .await
        .unwrap()
        .expect("the removed machine pairs again");
    assert_eq!(members, 3, "desk-a, laptop-c and the tablet under its new key");
    let new_id = pair_dir.ensure_device().unwrap().id();
    assert_ne!(new_id, b_id, "the old key stays out; the machine has a new one");
    wait_for("a does not list the tablet again", || lists(&node_a, "tablet")).await;
    let state = GroupDir::new(&dirs[0]).load().unwrap().state;
    assert!(state.admits(&new_id) && state.is_removed(&b_id));
    drop(host);

    for node in [node_a, node_c] {
        stop(node).await;
    }
    for d in &dirs {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_remove_on_the_command_line_is_taken_over_by_the_running_node() {
    let (dirs, [a_id, b_id, _c_id], [a_port, b_port, _c_port], code) = three("cli");
    let node_a = start(config(&dirs[0], "desk-a", a_port)).await;
    let node_b = start(config(&dirs[1], "tablet", b_port)).await;
    wait_for("a does not see the tablet online", || online(&node_a, "tablet")).await;
    assert!(knock(&dirs[1], a_id, a_port).await.is_ok());
    // The node notes that it heard the group, for the warning of `group remove`.
    let dir = GroupDir::new(&dirs[0]);
    wait_for("a did not note that it heard the group", || dir.last_seen().is_some()).await;

    // The tablet adds a phone while its node runs: `enroll` goes through the inbox of the tablet's
    // node, which signs the `Add`; the hello brings it to a.
    let phone = DeviceKey::generate().id();
    let tablet_dir = GroupDir::new(&dirs[1]);
    tokio::task::spawn_blocking(move || tablet_dir.enroll(phone, "phone")).await.unwrap().unwrap();
    wait_for("a has not heard of the phone", || lists(&node_a, "phone")).await;

    // The folder lists the devices; a guess, this device and a stranger are refused.
    let lines = dir.member_lines().unwrap();
    assert!(lines.iter().any(|l| l.starts_with("desk-a (this device)")), "{lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("tablet") && l.contains(&b_id.to_hex())), "{lines:?}");
    assert!(dir.removable("desk-a").is_err());
    assert!(dir.removable("printer").is_err());
    // What `group remove tablet` shows: the phone goes with the tablet, which alone added it.
    let plan = dir.plan_removal(&b_id.short(), false).unwrap();
    assert_eq!(plan.targets, vec![(b_id, "tablet".to_owned()), (phone, "phone".to_owned())]);
    assert_eq!(plan.behind, None, "a heard the group a moment ago");
    assert_eq!(dir.plan_removal("tablet", true).unwrap().targets.len(), 1, "--only keeps the phone");
    let targets: Vec<DeviceId> = plan.targets.iter().map(|(id, _)| *id).collect();
    let removed = tokio::task::spawn_blocking(move || dir.remove_with(code.key(), &targets)).await.unwrap().unwrap();
    assert_eq!(removed.devices, plan.targets);

    // The running node merges the signed lists from its inbox: it drops both, refuses the tablet,
    // and its own saves keep the removal.
    wait_for("the node still lists the tablet", || !lists(&node_a, "tablet") && !lists(&node_a, "phone")).await;
    let err = knock(&dirs[1], a_id, a_port).await.unwrap_err();
    assert!(matches!(err, NetError::Refused(_)), "{err:?}");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let state = GroupDir::new(&dirs[0]).read_state().unwrap();
    assert!(state.is_removed(&b_id) && state.is_removed(&phone), "the removal stays on disk");
    let lines = GroupDir::new(&dirs[0]).member_lines().unwrap();
    assert!(lines.iter().any(|l| l == "Removed with the recovery code:"), "{lines:?}");

    for node in [node_a, node_b] {
        stop(node).await;
    }
    for d in &dirs {
        let _ = std::fs::remove_dir_all(d);
    }
}
