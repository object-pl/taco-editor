//! The node as a library, without a tray: `Node::start` hosts the runner on its own thread, and
//! its status is what the tray shows. A second node announces tasks to it.

mod common;

use common::free_port;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use taco_exec::WorkKind;
use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::log::Logger;
use taco_node_runner::node::Node;
use taco_node_runner::runner::{Announce, RunConfig, run};
use taco_policy::MachineSettings;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taco-node-lib-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn config(dir: &Path, name: &str, port: u16, machine: &str) -> RunConfig {
    let mut c = RunConfig::new(GroupDir::new(dir), name);
    c.bind = Some(format!("127.0.0.1:{port}").parse().unwrap());
    c.relay = RelayChoice::None;
    c.form_factor = FormFactor::Desktop;
    c.machine = MachineSettings::from_toml(machine).unwrap();
    c.gossip_interval = Duration::from_millis(150);
    c.peers_poll = Duration::from_millis(300);
    c.cancel_grace = Duration::from_secs(1);
    c.log = Logger::silent();
    c.output = std::sync::Arc::new(|_| {});
    c
}

fn slow_command(secs: u32) -> (&'static str, Vec<String>) {
    if cfg!(windows) {
        ("cmd", vec!["/c".into(), format!("echo one & ping -n {} 127.0.0.1 >nul & echo two", secs + 1)])
    } else {
        ("sh", vec!["-c".into(), format!("echo one; sleep {secs}; echo two")])
    }
}

/// The announcer of an earlier step may still hold its port for a moment after it returned (the endpoint
/// closes on its own thread), so a start that fails to bind is tried again for a few seconds.
async fn run_when_the_port_is_free(
    config: impl Fn() -> RunConfig,
) -> std::io::Result<Option<taco_node_runner::runner::Finished>> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match run(config(), std::future::pending()).await {
            Err(e) if e.to_string().contains("bind") && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            other => return other,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_status_shows_the_group_the_peer_the_task_and_the_warm_project_and_a_pause_declines() {
    let (a_dir, b_dir) = (temp("a"), temp("b"));
    let (a, b) = (GroupDir::new(&a_dir), GroupDir::new(&b_dir));
    let a_id = a.init("a").unwrap();
    let b_id = b.new_device().unwrap();
    a.enroll(b_id, "b").unwrap();
    std::fs::copy(a_dir.join("group.state"), b_dir.join("group.state")).unwrap();
    let (a_port, b_port) = (free_port(), free_port());
    std::fs::write(a_dir.join("peers.txt"), format!("{b_id} addr=127.0.0.1:{b_port}\n")).unwrap();
    std::fs::write(b_dir.join("peers.txt"), format!("{a_id} addr=127.0.0.1:{a_port}\n")).unwrap();
    let repo = temp("repo");
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("hello.txt"), "hello\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);

    let b_config = config(&b_dir, "b", b_port, "");
    let node = tokio::task::spawn_blocking(move || Node::start(b_config)).await.unwrap().expect("the node starts");
    assert_eq!(node.name(), "b");
    let before = node.status();
    assert_eq!((before.name.as_str(), before.paused, before.running.len()), ("b", false, 0));
    assert!(!before.group.is_empty() && before.peers_known == 1, "{before:?}");

    // a announces a slow build; it excludes builds itself, so b runs it.
    let announce = |secs: u32| {
        let mut c = config(&a_dir, "a", a_port, "[[exclude]]\nkind = \"build\"\n");
        c.repo = Some(repo.clone());
        c.exit_when_done = true;
        let (program, args) = slow_command(secs);
        let mut spec = Announce::new(program, &[], WorkKind::Build, "demo");
        spec.args = args;
        spec.snapshot = Some(head.clone());
        spec.remote = Some(repo.to_string_lossy().into_owned());
        c.announce = Some(spec);
        c
    };
    let first = tokio::spawn(run(announce(4), std::future::pending()));
    let deadline = Instant::now() + Duration::from_secs(60);
    let running = loop {
        let s = node.status();
        if !s.running.is_empty() {
            break s;
        }
        assert!(Instant::now() < deadline, "the task never showed in the status of b");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(running.peers_online.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["a"]);
    let task = &running.running[0];
    assert_eq!((task.kind.as_str(), task.project.as_str()), ("build", "demo"));
    assert!(task.why_here.contains("no warm worktree of demo yet"), "{}", task.why_here);
    assert!(task.why_here.contains("cores"), "{}", task.why_here);

    let finished = tokio::time::timeout(Duration::from_secs(90), first).await.unwrap().unwrap().unwrap().unwrap();
    assert_eq!(finished.report.expect("b ran it").exit_code, 0);
    let after = node.status();
    assert!(after.running.is_empty());
    assert_eq!(after.warm_projects, ["demo"], "a successful build leaves a warm project");

    // Paused: b declines and says the owner paused it; a has nobody else, so no node runs it.
    node.set_paused(true);
    assert!(node.status().paused);
    let declined = tokio::time::timeout(Duration::from_secs(60), run_when_the_port_is_free(|| announce(1)))
        .await
        .unwrap()
        .unwrap()
        .expect("a result");
    assert!(declined.report.is_none(), "nobody ran it");
    assert!(declined.why_here.contains("paused"), "{}", declined.why_here);
    node.set_paused(false);
    let resumed = tokio::time::timeout(Duration::from_secs(90), run_when_the_port_is_free(|| announce(1)))
        .await
        .unwrap()
        .unwrap()
        .expect("a result");
    assert_eq!(resumed.report.expect("b ran it after the resume").exit_code, 0);

    tokio::task::spawn_blocking(move || node.stop()).await.unwrap().unwrap();
    for d in [&a_dir, &b_dir, &repo] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_that_cannot_start_reports_why_instead_of_hanging() {
    let dir = temp("empty");
    let c = config(&dir, "x", free_port(), "");
    let error = tokio::task::spawn_blocking(move || Node::start(c)).await.unwrap().err().expect("no group, no node");
    assert!(!error.to_string().is_empty());
    let _ = std::fs::remove_dir_all(dir);
}
