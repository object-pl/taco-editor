//! What the group panel reads: two nodes in one process over real endpoints on loopback, and a
//! third device that is in the group and never starts. Names are invented.

mod common;

use common::free_port;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node::group::{DeviceView, GroupView};
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::log::Logger;
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_policy::MachineSettings;

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn temp(name: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("taco-group-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn config(dir: &Path, name: &str, port: u16, machine: &str, form: FormFactor) -> RunConfig {
    let mut c = RunConfig::new(GroupDir::new(dir), name);
    c.bind = Some(format!("127.0.0.1:{port}").parse().unwrap());
    c.relay = RelayChoice::None;
    c.form_factor = form;
    c.machine = MachineSettings::from_toml(machine).unwrap();
    c.gossip_interval = Duration::from_millis(150);
    c.gossip_idle = Some(Duration::from_millis(500));
    c.peers_poll = Duration::from_millis(300);
    c.log = Logger::silent();
    c.output = std::sync::Arc::new(|_| {});
    c
}

fn wait_for(what: &str, node: &Node, done: impl Fn(&GroupView) -> bool) -> GroupView {
    let connector = node.group_connector();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let view = connector.view();
        if done(&view) {
            return view;
        }
        assert!(Instant::now() < deadline, "{what}: {view:#?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn device<'a>(v: &'a GroupView, name: &str) -> &'a DeviceView {
    v.devices.iter().find(|d| d.name == name).unwrap_or_else(|| panic!("no device {name}: {v:#?}"))
}

#[test]
fn the_group_view_lists_this_node_first_then_the_others_with_what_they_take() {
    let (a_dir, b_dir) = (temp("a"), temp("b"));
    let (a, b) = (GroupDir::new(&a_dir), GroupDir::new(&b_dir));
    let a_id = a.init("alpha").unwrap();
    let b_id = b.new_device().unwrap();
    // A device that is in the group and has no node running.
    let c_id = GroupDir::new(temp("c")).new_device().unwrap();
    a.enroll(b_id, "beta").unwrap();
    a.enroll(c_id, "gamma").unwrap();
    std::fs::copy(a_dir.join("group.state"), b_dir.join("group.state")).unwrap();
    let (a_port, b_port) = (free_port(), free_port());
    std::fs::write(a_dir.join("peers.txt"), format!("{b_id} addr=127.0.0.1:{b_port}\n")).unwrap();
    std::fs::write(b_dir.join("peers.txt"), format!("{a_id} addr=127.0.0.1:{a_port}\n")).unwrap();

    let alpha = Node::start(config(
        &a_dir,
        "alpha",
        a_port,
        "[[exclude]]\nkind = \"build\"\n[[exclude]]\nkind = \"test\"\nproject = \"demo\"\n",
        FormFactor::Laptop,
    ))
    .expect("alpha starts");
    let beta = Node::start(config(&b_dir, "beta", b_port, "[[exclude]]\nkind = \"agent\"\n", FormFactor::Desktop))
        .expect("beta starts");

    let view = wait_for("beta answers gossip", &alpha, |v| v.devices.iter().any(|d| d.name == "beta" && d.online));
    // This device is first and always online; its own settings are shown in full, projects included.
    assert_eq!(view.devices[0].name, "alpha");
    assert!(view.devices[0].this && view.devices[0].online);
    assert_eq!(view.devices[0].form_factor.as_deref(), Some("laptop"));
    assert_eq!(view.devices[0].refuses(), ["build"]);
    let test = view.devices[0].accepts.iter().find(|a| a.kind == "test").unwrap();
    assert!(test.accepted && test.except == ["demo"]);
    assert!(view.devices[0].cores.is_some_and(|c| c >= 1) && view.devices[0].power.is_some());
    // The other device: what it announced by gossip.
    let b = device(&view, "beta");
    assert_eq!(b.form_factor.as_deref(), Some("desktop"));
    assert_eq!(b.refuses(), ["agent"]);
    assert!(b.takes().contains(&"build") && b.takes().contains(&"lsp"));
    assert!(!b.paused && b.running_count == 0);
    assert!(b.cores.is_some_and(|c| c >= 1));
    // A member that never answered is listed by the name of the group list, offline, with nothing known.
    let c = device(&view, "gamma");
    assert!(!c.online && c.last_seen_secs.is_none() && c.accepts.is_empty());
    assert_eq!(view.online(), 2);
    assert_eq!(view.devices.len(), 3);

    // The owner pauses beta: the group sees it.
    beta.set_paused(true);
    let view = wait_for("the pause reaches alpha", &alpha, |v| device(v, "beta").paused);
    assert!(!device(&view, "beta").accepts_kind("build"));
    beta.set_paused(false);
    wait_for("the resume reaches alpha", &alpha, |v| !device(v, "beta").paused);

    // Beta goes away: it stays in the list as offline, with the time it was last heard from.
    beta.stop().unwrap();
    let view = wait_for("beta drops out", &alpha, |v| !device(v, "beta").online);
    assert!(device(&view, "beta").last_seen_secs.is_some());
    assert_eq!(view.online(), 1);
}

/// Two nodes whose gossip is as slow as it gets (one round in ten minutes), so that whatever the
/// other one learns within seconds was sent at once and not at the next round.
fn slow_pair(tag: &str) -> (Node, Node) {
    let (a_dir, b_dir) = (temp(&format!("{tag}-a")), temp(&format!("{tag}-b")));
    let (a, b) = (GroupDir::new(&a_dir), GroupDir::new(&b_dir));
    let a_id = a.init("alpha").unwrap();
    let b_id = b.new_device().unwrap();
    a.enroll(b_id, "beta").unwrap();
    std::fs::copy(a_dir.join("group.state"), b_dir.join("group.state")).unwrap();
    let (a_port, b_port) = (free_port(), free_port());
    std::fs::write(a_dir.join("peers.txt"), format!("{b_id} addr=127.0.0.1:{b_port}\n")).unwrap();
    std::fs::write(b_dir.join("peers.txt"), format!("{a_id} addr=127.0.0.1:{a_port}\n")).unwrap();
    let slow = |mut c: RunConfig| {
        c.gossip_interval = Duration::from_secs(600);
        c.gossip_idle = Some(Duration::from_secs(600));
        c
    };
    let alpha = Node::start(slow(config(&a_dir, "alpha", a_port, "", FormFactor::Laptop))).unwrap();
    let beta = Node::start(slow(config(&b_dir, "beta", b_port, "", FormFactor::Desktop))).unwrap();
    wait_for("beta answers gossip", &alpha, |v| device(v, "beta").online);
    wait_for("alpha answers gossip", &beta, |v| device(v, "alpha").online);
    (alpha, beta)
}

#[test]
fn a_pause_reaches_the_connected_peers_within_seconds_and_not_at_the_next_round() {
    let (alpha, beta) = slow_pair("pause");
    let started = Instant::now();
    beta.set_paused(true);
    wait_for("the pause reaches alpha", &alpha, |v| device(v, "beta").paused);
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    beta.set_paused(false);
    wait_for("the resume reaches alpha", &alpha, |v| !device(v, "beta").paused);
}

#[test]
fn a_node_that_goes_to_the_background_is_shown_as_idle_at_once_and_online_when_it_comes_back() {
    let (alpha, beta) = slow_pair("background");
    assert!(!device(&beta.group_connector().view(), "alpha").idle);
    let started = Instant::now();
    alpha.group_connector().set_foreground(false);
    let view = wait_for("beta shows alpha as idle", &beta, |v| device(v, "alpha").idle);
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert!(device(&view, "alpha").online, "idle is reachable, not offline");
    // The node itself does not show itself as idle, and its own panel keeps working.
    assert!(!alpha.group_connector().view().devices[0].idle);
    // Coming back is as quick, and calling it twice changes nothing.
    alpha.group_connector().set_foreground(true);
    alpha.group_connector().set_foreground(true);
    wait_for("beta shows alpha as online", &beta, |v| !device(v, "alpha").idle);
}

#[test]
fn a_node_in_the_background_still_answers_what_comes_in() {
    let (alpha, beta) = slow_pair("answers");
    beta.group_connector().set_foreground(false);
    wait_for("alpha shows beta as idle", &alpha, |v| device(v, "beta").idle);
    // Alpha asks beta for its state again by a real action (a round); beta answers from the background.
    let handles = alpha.handles().clone();
    handles.runtime.block_on(handles.net.gossip_round());
    let view = alpha.group_connector().view();
    assert!(device(&view, "beta").online && device(&view, "beta").idle, "{view:#?}");
}
