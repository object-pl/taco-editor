//! A device that pairs sees the other nodes of the group at once, with no `peers.txt` on it.
//!
//! `a` and `c` are a group of two that know each other from `peers.txt`. `b` pairs with `a` over
//! the LAN pairing of `taco-pair` (the code, the grant) and then starts its node. Nothing is
//! written to `b`'s `peers.txt`. `b` has to find `a` and `c`, `a` has to find `b`, and `c` has to
//! learn that `b` is a member and where it is.

mod common;

use common::free_port;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::log::Logger;
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_policy::MachineSettings;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taco-pair-peers-{name}-{}", std::process::id()));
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

fn hears(node: &Node) -> Vec<String> {
    node.status().peers_online.into_iter().map(|p| p.name).collect()
}

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_paired_finds_the_group_without_a_peers_file() {
    let (a_dir, b_dir, c_dir) = (temp("a"), temp("b"), temp("c"));
    let (a, c) = (GroupDir::new(&a_dir), GroupDir::new(&c_dir));
    let a_id = a.init("a").unwrap();
    let c_id = c.new_device().unwrap();
    a.enroll(c_id, "c").unwrap();
    std::fs::copy(a_dir.join("group.state"), c_dir.join("group.state")).unwrap();
    let (a_port, b_port, c_port) = (free_port(), free_port(), free_port());
    std::fs::write(a_dir.join("peers.txt"), format!("{c_id} addr=127.0.0.1:{c_port}\n")).unwrap();
    std::fs::write(c_dir.join("peers.txt"), format!("{a_id} addr=127.0.0.1:{a_port}\n")).unwrap();
    let node_a = start(config(&a_dir, "a", a_port)).await;
    let node_c = start(config(&c_dir, "c", c_port)).await;
    wait_for("a and c do not hear each other", || hears(&node_a) == ["c"] && hears(&node_c) == ["a"]).await;
    // The node of the introducer has written where it can be reached.
    assert!(a_dir.join("self.addr").exists());

    // The pairing, over the LAN pairing of the editor and the tray, on the folder of the node of a.
    let identity = taco_pair::identity::GroupDir::new(&a_dir).load().unwrap();
    let host = taco_pair::pair::PairHost::start(&identity, IpAddr::V4(Ipv4Addr::LOCALHOST), 0, 60).unwrap();
    let code = host.code().to_owned();
    let b_pair_dir = b_dir.clone();
    let members = tokio::task::spawn_blocking(move || {
        taco_pair::pair::join(&taco_pair::identity::GroupDir::new(&b_pair_dir), &code, "b")
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(members, 3);
    drop(host);
    let b = GroupDir::new(&b_dir);
    let b_id = b.device_id().unwrap();
    assert!(!b_dir.join("peers.txt").exists(), "nobody writes a peers.txt");
    let known: Vec<_> = b.read_known().into_iter().map(|p| p.device).collect();
    assert!(known.contains(&a_id), "the introducer is named in the grant");
    assert!(known.contains(&c_id), "so is the third node, which a knows from peers.txt");

    let node_b = start(config(&b_dir, "b", b_port)).await;
    wait_for("b does not hear a and c", || {
        let mut names = hears(&node_b);
        names.sort();
        names == ["a", "c"]
    })
    .await;
    wait_for("a does not hear b", || hears(&node_a).contains(&"b".to_owned())).await;
    wait_for("c does not hear b", || hears(&node_c).contains(&"b".to_owned())).await;
    // c took in the device list with b in it, and kept it on disk.
    assert!(c.load().unwrap().state.admits(&b_id));
    assert!(!b_dir.join("peers.txt").exists());
    // The node of b keeps where it found the others, for its next start.
    wait_for("b does not write peers.known", || b.read_known().len() == 2).await;

    for node in [node_b, node_a, node_c] {
        tokio::task::spawn_blocking(move || node.stop()).await.unwrap().unwrap();
    }
    for d in [&a_dir, &b_dir, &c_dir] {
        let _ = std::fs::remove_dir_all(d);
    }
}
