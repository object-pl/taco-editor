#![cfg(unix)]
//! A shell on another node of the group: two nodes in one process over real endpoints on loopback,
//! the client opens an interactive shell on the other and types into it. Names are invented.
//! The tests run on Unix: they type POSIX shell commands, and PowerShell is the Windows shell.

mod common;

use common::free_port;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node::shell::{RemoteTerminal, TerminalEvent};
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::log::Logger;
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_policy::MachineSettings;

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn temp(name: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("taco-shell-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn config(dir: &Path, name: &str, port: u16, machine: &str) -> RunConfig {
    let mut c = RunConfig::new(GroupDir::new(dir), name);
    c.bind = Some(format!("127.0.0.1:{port}").parse().unwrap());
    c.relay = RelayChoice::None;
    c.form_factor = FormFactor::Desktop;
    c.machine = MachineSettings::from_toml(machine).unwrap();
    c.gossip_interval = Duration::from_millis(150);
    c.peers_poll = Duration::from_millis(300);
    c.log = Logger::silent();
    c.output = std::sync::Arc::new(|_| {});
    c
}

/// A client without shells (a tablet) and a node that takes them, in one group.
struct Pair {
    client: Node,
    host: Node,
    host_dir: PathBuf,
}

fn pair(host_machine: &str) -> Pair {
    let (a_dir, b_dir) = (temp("client"), temp("host"));
    let (a, b) = (GroupDir::new(&a_dir), GroupDir::new(&b_dir));
    let a_id = a.init("tablet").unwrap();
    let b_id = b.new_device().unwrap();
    a.enroll(b_id, "builder").unwrap();
    std::fs::copy(a_dir.join("group.state"), b_dir.join("group.state")).unwrap();
    let (a_port, b_port) = (free_port(), free_port());
    std::fs::write(a_dir.join("peers.txt"), format!("{b_id} addr=127.0.0.1:{b_port}\n")).unwrap();
    std::fs::write(b_dir.join("peers.txt"), format!("{a_id} addr=127.0.0.1:{a_port}\n")).unwrap();
    let client = Node::start(config(&a_dir, "tablet", a_port, "[[exclude]]\nkind = \"shell\"\n")).unwrap();
    // A plain `sh` whatever the shell of the person running the tests is.
    let machine = format!("[shell]\nprogram = \"sh\"\n{host_machine}");
    let host = Node::start(config(&b_dir, "builder", b_port, &machine)).unwrap();
    // The client knows the host once gossip has reached it.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !client.group_connector().view().devices.iter().any(|d| d.name == "builder" && d.online) {
        assert!(Instant::now() < deadline, "the host never answered gossip");
        std::thread::sleep(Duration::from_millis(100));
    }
    Pair { client, host, host_dir: b_dir }
}

/// Reads output until `done` holds for all of it, or panics after `secs`.
fn read_until(t: &mut dyn RemoteTerminal, secs: u64, done: impl Fn(&str) -> bool) -> (String, Option<i32>) {
    let mut out = String::new();
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        match t.poll(Duration::from_millis(200)) {
            Some(TerminalEvent::Output(b)) => {
                out.push_str(&String::from_utf8_lossy(&b));
                if done(&out) {
                    return (out, None);
                }
            }
            Some(TerminalEvent::Exit(code)) => return (out, Some(code)),
            None => {}
        }
    }
    panic!("not seen in {secs} s: {out:?}");
}

fn open(p: &Pair, project: &str) -> std::io::Result<Box<dyn RemoteTerminal>> {
    p.client.shell_connector().open("builder", project, 24, 100)
}

#[cfg(unix)]
#[test]
fn keys_reach_a_shell_on_another_node_and_its_output_comes_back() {
    let p = pair("");
    let mut t = open(&p, "").expect("the shell opens");
    assert!(t.started().contains("on builder"), "{}", t.started());
    // The first thing the shell sees is typed text; a marker that is not in the echo of the command.
    t.write(b"echo taco-$((20+22))-ok\r").unwrap();
    let (out, _) = read_until(t.as_mut(), 30, |o| o.contains("taco-42-ok"));
    assert!(out.contains("taco-42-ok"));
    assert_eq!(p.host.status().running.len(), 0, "a shell is not a task");
}

#[cfg(unix)]
#[test]
fn the_size_follows_the_panel_and_ctrl_c_stops_a_running_program_and_exit_ends_the_shell() {
    let p = pair("");
    let mut t = open(&p, "").expect("the shell opens");
    t.resize(30, 120).unwrap();
    t.write(b"stty size\r").unwrap();
    read_until(t.as_mut(), 30, |o| o.contains("30 120"));
    // Ctrl+C is the byte 3 through the PTY: the sleep ends and the shell takes the next line.
    t.write(b"sleep 300\r").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    t.write(&[3]).unwrap();
    t.write(b"echo after-$((1+1))\r").unwrap();
    read_until(t.as_mut(), 30, |o| o.contains("after-2"));
    // A long line of output arrives whole and in order.
    t.write(b"printf 'A%s' \"$(head -c 3000 /dev/zero | tr '\\0' x)\"; echo\r").unwrap();
    let long = format!("A{}", "x".repeat(3000));
    read_until(t.as_mut(), 30, |o| o.contains(&long));
    t.write(b"exit 3\r").unwrap();
    let (_, code) = read_until(t.as_mut(), 30, |_| false);
    assert_eq!(code, Some(3));
}

#[cfg(unix)]
#[test]
fn a_shell_starts_in_the_worktree_of_the_project_when_the_node_has_one_else_at_home() {
    let p = pair("");
    let worktree = p.host_dir.join("work").join("demo");
    std::fs::create_dir_all(&worktree).unwrap();
    let mut t = open(&p, "demo").expect("the shell opens");
    assert!(t.started().contains("sh on builder"), "{}", t.started());
    t.write(b"pwd\r").unwrap();
    let want = worktree.file_name().unwrap().to_string_lossy().into_owned();
    read_until(t.as_mut(), 30, |o| o.lines().any(|l| l.trim_end().ends_with(&format!("work/{want}"))));
    drop(t);
    // A project the node has no worktree for, and no project: the home folder.
    // `pwd` prints the real path; HOME may reach it through a link.
    let home = std::fs::canonicalize(std::env::var("HOME").expect("HOME")).unwrap().display().to_string();
    for project in ["", "unknown"] {
        let mut t = open(&p, project).expect("the shell opens");
        t.write(b"pwd\r").unwrap();
        read_until(t.as_mut(), 30, |o| o.lines().any(|l| l.trim_end().ends_with(&home)));
    }
}

#[test]
fn a_node_that_excludes_shells_refuses_and_says_why() {
    let p = pair("[[exclude]]\nkind = \"shell\"\n");
    let e = open(&p, "").err().expect("the node refuses");
    assert!(e.to_string().contains("excludes shells"), "{e}");
    // The group panel's view of the device says it refuses them, so the picker does not offer it.
    let view = p.client.group_connector().view();
    let d = view.devices.iter().find(|d| d.name == "builder").unwrap();
    assert!(d.refuses().contains(&"shell") && !d.accepts_kind("shell"));
}

#[cfg(unix)]
#[test]
fn an_exclusion_for_one_project_refuses_only_that_project_and_a_pause_refuses_all() {
    let p = pair("[[exclude]]\nkind = \"shell\"\nproject = \"secret\"\n");
    assert!(open(&p, "secret").err().expect("refused").to_string().contains("excludes shells"));
    let mut ok = open(&p, "other").expect("another project is fine");
    ok.write(b"exit\r").unwrap();
    p.host.set_paused(true);
    let e = open(&p, "other").err().expect("paused");
    assert!(e.to_string().contains("paused"), "{e}");
}

#[cfg(unix)]
#[test]
fn closing_the_terminal_ends_the_shell_on_the_node() {
    let p = pair("");
    let t = open(&p, "").expect("the shell opens");
    assert_eq!(p.host.handles().shell_host.count(), 1);
    drop(t);
    let deadline = Instant::now() + Duration::from_secs(20);
    while p.host.handles().shell_host.count() > 0 {
        assert!(Instant::now() < deadline, "the shell is still there");
        std::thread::sleep(Duration::from_millis(100));
    }
}
