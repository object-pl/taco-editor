//! The network of an app in the background: a node closes its endpoint and is built again from the
//! same folder. Two nodes in one process over real endpoints on loopback, one of them the tablet.
//! Names are invented.
#![cfg_attr(not(unix), allow(unused))]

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
use taco_node_runner::suspend::{SuspendPolicy, Suspender, Verdict};
use taco_policy::MachineSettings;

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn temp(name: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("taco-bgclose-{name}-{}-{n}", std::process::id()));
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

const TABLET_MACHINE: &str = "[[exclude]]\nkind = \"shell\"\n";

/// The tablet (takes no shell) and the builder (hosts one), in one group. The tablet knows where the builder
/// is, the builder only learns where the tablet is from its hello, as after a pairing.
struct Pair {
    tablet: Node,
    host: Node,
    tablet_dir: PathBuf,
    tablet_port: u16,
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

fn pair() -> Pair {
    let (a_dir, b_dir) = (temp("tablet"), temp("host"));
    let (a, b) = (GroupDir::new(&a_dir), GroupDir::new(&b_dir));
    a.init("tablet").unwrap();
    let b_id = b.new_device().unwrap();
    a.enroll(b_id, "builder").unwrap();
    std::fs::copy(a_dir.join("group.state"), b_dir.join("group.state")).unwrap();
    let (a_port, b_port) = (free_port(), free_port());
    std::fs::write(a_dir.join("peers.txt"), format!("{b_id} addr=127.0.0.1:{b_port}\n")).unwrap();
    let tablet = Node::start(config(&a_dir, "tablet", a_port, TABLET_MACHINE, FormFactor::Tablet)).unwrap();
    // A plain `sh` whatever the shell of the person running the tests is.
    let host =
        Node::start(config(&b_dir, "builder", b_port, "[shell]\nprogram = \"sh\"\n", FormFactor::Desktop)).unwrap();
    wait_for("the tablet sees the builder", &tablet, |v| device(v, "builder").online);
    wait_for("the builder sees the tablet", &host, |v| device(v, "tablet").online);
    Pair { tablet, host, tablet_dir: a_dir, tablet_port: a_port }
}

#[test]
fn the_peers_show_a_device_that_closed_its_network_as_idle_and_not_as_offline() {
    let Pair { tablet, host, .. } = pair();
    let started = Instant::now();
    tablet.close_for_background().unwrap();
    // Told by the closed connection, within seconds.
    let view = wait_for("the builder shows the tablet as idle", &host, |v| device(v, "tablet").idle);
    assert!(started.elapsed() < Duration::from_secs(15), "{:?}", started.elapsed());
    assert!(device(&view, "tablet").online, "idle is reachable on demand, not offline");

    // Three dials in a row fail, which is what makes any other device offline.
    let handles = host.handles().clone();
    for _ in 0..3 {
        handles.runtime.block_on(handles.net.gossip_round());
    }
    let view = host.group_connector().view();
    let tablet_view = device(&view, "tablet");
    assert!(tablet_view.online && tablet_view.idle, "{view:#?}");
    assert!(tablet_view.failure.is_none(), "a closed network is no failure: {:?}", tablet_view.failure);
}

#[cfg(unix)]
#[test]
fn the_device_comes_back_with_its_key_at_a_new_address_and_its_services_work() {
    use taco_node::shell::TerminalEvent;

    let Pair { tablet, host, tablet_dir, tablet_port } = pair();
    let host_view = host.group_connector().view();
    let tablet_short = device(&host_view, "tablet").id.clone();
    let tablet_device =
        host.handles().membership.snapshot().members().unwrap().into_iter().find(|m| m.name == "tablet");
    let tablet_device = tablet_device.expect("the tablet is a member").id;
    let old = host.handles().peers.get(&tablet_device).expect("the builder knows the tablet").direct;

    tablet.close_for_background().unwrap();
    // No handle of the closed node keeps its socket.
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::net::UdpSocket::bind(("127.0.0.1", tablet_port)).is_err() {
        assert!(Instant::now() < deadline, "the port of the closed node is still in use");
        std::thread::sleep(Duration::from_millis(50));
    }
    wait_for("the builder shows the tablet as idle", &host, |v| device(v, "tablet").idle);

    // The same folder, the same key, a new port.
    let new_port = free_port();
    assert_ne!(new_port, tablet_port);
    let again = Node::start(config(&tablet_dir, "tablet", new_port, TABLET_MACHINE, FormFactor::Tablet)).unwrap();
    let view = wait_for("the builder shows the tablet as online again", &host, |v| {
        device(v, "tablet").online && !device(v, "tablet").idle
    });
    assert_eq!(device(&view, "tablet").id, tablet_short, "the device id is the key and does not change");
    let new = host.handles().peers.get(&tablet_device).expect("still known").direct;
    assert_ne!(new, old, "the builder learned the new address from the hello");
    assert!(new.iter().any(|a| a.port() == new_port), "{new:?}");

    // The new node reaches the group: it sees the builder, and a shell opens on it.
    wait_for("the tablet sees the builder again", &again, |v| device(v, "builder").online);
    let mut shell = again.shell_connector().open("builder", "", 24, 100).expect("a shell opens after the return");
    shell.write(b"echo back-$((40+2))-again\r").unwrap();
    let mut out = String::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !out.contains("back-42-again") {
        assert!(Instant::now() < deadline, "no output: {out:?}");
        if let Some(TerminalEvent::Output(bytes)) = shell.poll(Duration::from_millis(200)) {
            out.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    // And the builder reaches the tablet: a round of gossip from its side is answered.
    let handles = host.handles().clone();
    handles.runtime.block_on(handles.net.gossip_round());
    assert!(!device(&host.group_connector().view(), "tablet").idle);
}

fn wait_for_verdict(suspender: &Suspender, node: &Node, want: Verdict) -> Option<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (verdict, busy) = suspender.look(Some(node));
        if verdict == want {
            return busy;
        }
        assert!(Instant::now() < deadline, "wanted {want:?}, the verdict is {verdict:?} ({busy:?})");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[test]
fn something_going_on_holds_the_network_open_until_the_cap_and_not_longer() {
    let Pair { tablet, host: _host, .. } = pair();
    let policy = SuspendPolicy { enabled: true, grace: Duration::from_millis(300), cap: Duration::from_millis(1500) };
    let suspender = Suspender::new(policy);
    assert_eq!(suspender.look(Some(&tablet)), (Verdict::Stay, None), "in front");
    assert_eq!(tablet.busy(), None);

    // A shell on another node is going on.
    let mut shell = tablet.shell_connector().open("builder", "", 24, 100).expect("the shell opens");
    assert!(tablet.busy().is_some_and(|b| b.contains("remote shell")), "{:?}", tablet.busy());
    suspender.set_foreground(false);
    assert_eq!(suspender.look(Some(&tablet)).0, Verdict::Stay, "inside the grace period");
    let busy = wait_for_verdict(&suspender, &tablet, Verdict::Wait);
    assert!(busy.is_some_and(|b| b.contains("remote shell")));
    // It does not wait for ever: after the cap the network closes and the shell is lost with a line.
    wait_for_verdict(&suspender, &tablet, Verdict::CloseAnyway);

    // What was going on ended: the next look closes it without the cap.
    shell.kill().unwrap();
    assert_eq!(tablet.busy(), None, "an ended shell holds nothing");
    wait_for_verdict(&suspender, &tablet, Verdict::Close);

    // The app says a pairing is open: the network waits for that as well (a new stay in the background, a new clock).
    suspender.set_foreground(true);
    suspender.set_foreground(false);
    suspender.set_external(Some("a pairing code is shown".to_owned()));
    let busy = wait_for_verdict(&suspender, &tablet, Verdict::Wait);
    assert_eq!(busy.as_deref(), Some("a pairing code is shown"));
    suspender.set_external(None);
    wait_for_verdict(&suspender, &tablet, Verdict::Close);

    // The app is in front again: nothing closes.
    suspender.set_foreground(true);
    assert_eq!(suspender.look(Some(&tablet)), (Verdict::Stay, None));
}

#[cfg(unix)]
#[test]
fn a_shell_open_when_the_network_closes_ends_with_a_line_that_says_why() {
    use taco_node::shell::TerminalEvent;

    let Pair { tablet, host: _host, .. } = pair();
    let mut shell = tablet.shell_connector().open("builder", "", 24, 100).expect("the shell opens");
    shell.write(b"echo alive\r").unwrap();
    tablet.close_for_background().unwrap();
    // The terminal reads its end: a line with the reason, then the exit.
    let mut text = String::new();
    let mut exited = false;
    let deadline = Instant::now() + Duration::from_secs(30);
    while !exited {
        assert!(Instant::now() < deadline, "the shell never ended: {text:?}");
        match shell.poll(Duration::from_millis(200)) {
            Some(TerminalEvent::Output(bytes)) => text.push_str(&String::from_utf8_lossy(&bytes)),
            Some(TerminalEvent::Exit(_)) => exited = true,
            None => {}
        }
    }
    assert!(text.contains("background"), "{text:?}");
}
