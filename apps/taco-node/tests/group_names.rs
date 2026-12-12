//! Device names in the group: a node that starts under another name than the group list has for it
//! announces its own, a rename from the editor does the same and is kept in `machine.toml`, and the
//! other nodes show the new name without anyone holding the group key but the introducer. Three nodes
//! in one process over real endpoints on loopback. Names are invented.

mod common;

use common::free_port;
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
    let dir = std::env::temp_dir().join(format!("taco-names-{name}-{}", std::process::id()));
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

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn names_in(node: &Node) -> Vec<String> {
    let mut names: Vec<String> = node.group_connector().view().devices.into_iter().map(|d| d.name).collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_announces_its_own_name_and_a_rename_is_kept_and_shown_by_the_others() {
    let (a_dir, b_dir, c_dir) = (temp("a"), temp("b"), temp("c"));
    let a = GroupDir::new(&a_dir);
    let a_id = a.init("desk-a").unwrap();
    // Two tablets paired earlier under the generic name.
    let b_id = GroupDir::new(&b_dir).new_device().unwrap();
    let c_id = GroupDir::new(&c_dir).new_device().unwrap();
    a.enroll(b_id, "tablet").unwrap();
    a.enroll(c_id, "tablet").unwrap();
    for d in [&b_dir, &c_dir] {
        std::fs::copy(a_dir.join("group.state"), d.join("group.state")).unwrap();
    }
    let (a_port, b_port, c_port) = (free_port(), free_port(), free_port());
    std::fs::write(
        a_dir.join("peers.txt"),
        format!("{b_id} addr=127.0.0.1:{b_port}\n{c_id} addr=127.0.0.1:{c_port}\n"),
    )
    .unwrap();
    std::fs::write(
        b_dir.join("peers.txt"),
        format!("{a_id} addr=127.0.0.1:{a_port}\n{c_id} addr=127.0.0.1:{c_port}\n"),
    )
    .unwrap();
    std::fs::write(
        c_dir.join("peers.txt"),
        format!("{a_id} addr=127.0.0.1:{a_port}\n{b_id} addr=127.0.0.1:{b_port}\n"),
    )
    .unwrap();

    // b starts under the name the system gave it; c under the generic one the list has.
    let node_a = start(config(&a_dir, "desk-a", a_port)).await;
    let node_b = start(config(&b_dir, "Fake Tab S9", b_port)).await;
    let node_c = start(config(&c_dir, "tablet", c_port)).await;
    let expect = ["Fake Tab S9", "desk-a", "tablet"].map(String::from).to_vec();
    wait_for("the nodes do not show b under its own name", || {
        names_in(&node_a) == expect && names_in(&node_c) == expect
    })
    .await;
    // The group list that a saved still has the name the group signed; the name is b's own record.
    // The node shows the name before it has written the file, so the file is waited for too.
    wait_for("a does not save b's own name", || {
        GroupDir::new(&a_dir).load().ok().and_then(|g| g.state.name_of(&b_id)).as_deref() == Some("Fake Tab S9")
    })
    .await;

    // "Rename this device" on c: announced, and kept in machine.toml for the next start.
    let connector = node_c.group_connector();
    tokio::task::spawn_blocking(move || connector.rename("  Fake Tab A9 ")).await.unwrap().unwrap();
    wait_for("a and b do not show the rename of c", || {
        let want = ["Fake Tab A9", "Fake Tab S9", "desk-a"].map(String::from).to_vec();
        names_in(&node_a) == want && names_in(&node_b) == want
    })
    .await;
    let kept = MachineSettings::from_toml(&std::fs::read_to_string(c_dir.join("machine.toml")).unwrap()).unwrap();
    assert_eq!(kept.device.name.as_deref(), Some("Fake Tab A9"));
    let connector = node_c.group_connector();
    let empty = tokio::task::spawn_blocking(move || connector.rename("   ")).await.unwrap();
    assert!(empty.is_err(), "an empty name is refused");

    for node in [node_a, node_b, node_c] {
        tokio::task::spawn_blocking(move || node.stop()).await.unwrap().unwrap();
    }
    for d in [&a_dir, &b_dir, &c_dir] {
        let _ = std::fs::remove_dir_all(d);
    }
}
