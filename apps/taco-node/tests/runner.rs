//! Several node processes' worth of `run` in one process over real iroh endpoints on loopback.
//! A task is announced on a snapshot, a node that excludes the work does not bid, the other
//! fetches the snapshot into a warm worktree and runs it, the output streams to the announcer
//! while it runs, Ctrl+C on the announcer cancels it on the node, and the peers can come from
//! the signed list on the remote instead of `peers.txt`.

use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use taco_exec::WorkKind;
use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::runner::{Announce, Finished, OutputSink, RunConfig, run};
use taco_policy::MachineSettings;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taco-runner-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn free_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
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

/// A project checkout with one commit, and the commit id. The checkout doubles as the remote
/// nodes fetch the snapshot from (a local path both "machines" can reach).
fn project(name: &str) -> (PathBuf, String) {
    let repo = temp(name);
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("hello.txt"), "hello from the snapshot\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    (repo, head)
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
    c
}

/// A sink that keeps what arrived and when.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Chunks>>);

/// Chunks of output with the time each arrived.
type Chunks = Vec<(Instant, Vec<u8>)>;

impl Recorder {
    fn sink(&self) -> OutputSink {
        let inner = self.0.clone();
        Arc::new(move |bytes| inner.lock().unwrap().push((Instant::now(), bytes.to_vec())))
    }

    fn text(&self) -> String {
        let all: Vec<u8> = self.0.lock().unwrap().iter().flat_map(|(_, b)| b.clone()).collect();
        String::from_utf8_lossy(&all).into_owned()
    }

    /// When the first chunk that makes the text contain `needle` arrived.
    fn when(&self, needle: &str) -> Option<Instant> {
        let mut seen = Vec::new();
        for (t, bytes) in self.0.lock().unwrap().iter() {
            seen.extend_from_slice(bytes);
            if String::from_utf8_lossy(&seen).contains(needle) {
                return Some(*t);
            }
        }
        None
    }
}

/// Two devices in one group, the first created the group. Returns (a, b) group directories.
fn two_devices(tag: &str) -> (PathBuf, PathBuf, taco_identity::DeviceId, taco_identity::DeviceId) {
    let (a_dir, b_dir) = (temp(&format!("{tag}-a")), temp(&format!("{tag}-b")));
    let (a, b) = (GroupDir::new(&a_dir), GroupDir::new(&b_dir));
    let a_id = a.init("a").unwrap();
    let b_id = b.new_device().unwrap();
    a.enroll(b_id, "b").unwrap();
    std::fs::copy(a_dir.join("group.state"), b_dir.join("group.state")).unwrap();
    (a_dir, b_dir, a_id, b_id)
}

fn write_peers(dir: &Path, other: taco_identity::DeviceId, port: u16) {
    std::fs::write(dir.join("peers.txt"), format!("{other} addr=127.0.0.1:{port}\n")).unwrap();
}

fn spawn_node(config: RunConfig) -> (tokio::sync::oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        run(config, async {
            let _ = stopped.await;
        })
        .await
        .unwrap();
    });
    (stop, handle)
}

fn cleanup(dirs: &[&Path]) {
    for d in dirs {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A command that prints `one`, stays alive for `secs` seconds and prints `two`, on either system.
fn slow_command(secs: u32) -> (&'static str, Vec<String>) {
    if cfg!(windows) {
        // Not cmd.exe: on Ctrl+C it stops only the running command and goes on with the rest
        // of the line, so the run would still print "two".
        (
            "powershell",
            vec!["-NoProfile".into(), "-Command".into(), format!("echo one; Start-Sleep -Seconds {secs}; echo two")],
        )
    } else {
        ("sh", vec!["-c".into(), format!("echo one; sleep {secs}; echo two")])
    }
}

fn announce_with(program: &str, args: Vec<String>, snapshot: &str, remote: &Path) -> Announce {
    let mut spec = Announce::new(program, &[], WorkKind::Build, "demo");
    spec.args = args;
    spec.snapshot = Some(snapshot.to_owned());
    spec.remote = Some(remote.to_string_lossy().into_owned());
    spec
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_runs_on_the_snapshot_in_the_other_nodes_worktree_and_the_history_grows() {
    let (a_dir, b_dir, a_id, b_id) = two_devices("snap");
    let (repo, head) = project("snap-repo");
    let (a_port, b_port) = (free_port(), free_port());
    write_peers(&a_dir, b_id, b_port);
    write_peers(&b_dir, a_id, a_port);

    // b has no checkout of the project at all: it fetches the snapshot.
    let (stop_b, b_task) = spawn_node(config(&b_dir, "b", b_port, ""));

    let seen = Recorder::default();
    let mut a_config = config(&a_dir, "a", a_port, "[[exclude]]\nkind = \"build\"\n");
    a_config.repo = Some(repo.clone());
    a_config.exit_when_done = true;
    a_config.output = seen.sink();
    a_config.announce = Some(announce_with("git", vec!["rev-parse".into(), "HEAD".into()], &head, &repo));
    let finished: Finished = tokio::time::timeout(Duration::from_secs(90), run(a_config, std::future::pending()))
        .await
        .expect("the announced task ended in time")
        .unwrap()
        .expect("a result");

    let report = finished.report.expect("a node ran the task");
    assert_eq!(report.node.0, "b");
    assert_eq!(report.exit_code, 0, "{}", report.tail);
    assert!(!report.cancelled);
    assert!(!report.warm, "the first run on b has no target/");
    // The task saw the snapshot: git in b's own worktree reports the commit.
    assert!(seen.text().contains(&head), "output was {:?}", seen.text());
    assert_eq!(finished.snapshot, head);
    assert!(finished.why_here.contains("chosen: b"), "{}", finished.why_here);
    assert!(finished.why_here.contains("dropped out: a"), "a excludes builds: {}", finished.why_here);
    assert!(b_dir.join("work/demo/hello.txt").is_file(), "b has a worktree of the project");
    // Only a successful run is a sample.
    let history = std::fs::read_to_string(a_dir.join("history.txt")).unwrap();
    assert!(history.starts_with("demo build cold"), "{history}");

    let _ = stop_b.send(());
    b_task.await.unwrap();
    cleanup(&[&a_dir, &b_dir, &repo]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn output_arrives_while_the_task_runs() {
    let (a_dir, b_dir, a_id, b_id) = two_devices("live");
    let (repo, head) = project("live-repo");
    let (a_port, b_port) = (free_port(), free_port());
    write_peers(&a_dir, b_id, b_port);
    write_peers(&b_dir, a_id, a_port);
    let (stop_b, b_task) = spawn_node(config(&b_dir, "b", b_port, ""));

    let seen = Recorder::default();
    let mut a_config = config(&a_dir, "a", a_port, "[[exclude]]\nkind = \"build\"\n");
    a_config.repo = Some(repo.clone());
    a_config.exit_when_done = true;
    a_config.output = seen.sink();
    let (program, args) = slow_command(4);
    a_config.announce = Some(announce_with(program, args, &head, &repo));
    let finished = tokio::time::timeout(Duration::from_secs(90), run(a_config, std::future::pending()))
        .await
        .expect("the task ended in time")
        .unwrap()
        .expect("a result");

    let report = finished.report.expect("ran");
    assert_eq!(report.exit_code, 0, "{}", report.tail);
    let (one, two) = (seen.when("one").expect("one arrived"), seen.when("two").expect("two arrived"));
    assert!(
        two.duration_since(one) >= Duration::from_secs(2),
        "`one` came {:?} before `two`: the output was not streamed live",
        two.duration_since(one)
    );

    let _ = stop_b.send(());
    b_task.await.unwrap();
    cleanup(&[&a_dir, &b_dir, &repo]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ctrl_c_on_the_announcer_cancels_the_task_on_the_node() {
    let (a_dir, b_dir, a_id, b_id) = two_devices("cancel");
    let (repo, head) = project("cancel-repo");
    let (a_port, b_port) = (free_port(), free_port());
    write_peers(&a_dir, b_id, b_port);
    write_peers(&b_dir, a_id, a_port);
    let (stop_b, b_task) = spawn_node(config(&b_dir, "b", b_port, ""));

    let seen = Recorder::default();
    let (interrupt_tx, interrupt_rx) = tokio::sync::oneshot::channel::<()>();
    // The user presses Ctrl+C as soon as the first line of output is on the screen.
    let trigger = Arc::new(Mutex::new(Some(interrupt_tx)));
    let sink: OutputSink = {
        let inner = seen.sink();
        let seen = seen.clone();
        Arc::new(move |bytes| {
            inner(bytes);
            if seen.text().contains("one")
                && let Some(tx) = trigger.lock().unwrap().take()
            {
                let _ = tx.send(());
            }
        })
    };
    let mut a_config = config(&a_dir, "a", a_port, "[[exclude]]\nkind = \"build\"\n");
    a_config.repo = Some(repo.clone());
    a_config.exit_when_done = true;
    a_config.output = sink;
    let (program, args) = slow_command(60);
    a_config.announce = Some(announce_with(program, args, &head, &repo));

    let started = Instant::now();
    let finished = tokio::time::timeout(
        Duration::from_secs(90),
        run(a_config, async {
            let _ = interrupt_rx.await;
        }),
    )
    .await
    .expect("the cancelled task ended in time")
    .unwrap()
    .expect("a result");

    let report = finished.report.expect("the node reported");
    assert!(report.cancelled, "the report says the task was cancelled");
    // The exit code is whatever the program returned when it was stopped: cmd.exe under
    // ConPTY can end with 0 on Ctrl+C. `cancelled` is what says the run did not complete.
    assert!(started.elapsed() < Duration::from_secs(40), "the 60 s task was cut short: {:?}", started.elapsed());
    assert!(!seen.text().contains("two"), "the task did not run to its end");
    // A cancelled run is not a sample of how long the task takes.
    assert!(!a_dir.join("history.txt").exists());

    let _ = stop_b.send(());
    b_task.await.unwrap();
    cleanup(&[&a_dir, &b_dir, &repo]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peers_come_from_the_signed_list_on_the_remote_without_a_peers_file() {
    let (a_dir, b_dir, _, _) = two_devices("list");
    let (repo, head) = project("list-repo");
    let (a_port, b_port) = (free_port(), free_port());
    // No peers.txt anywhere. The bare remote is the meeting point.
    let remote = temp("list-remote");
    git(&remote, &["init", "-q", "--bare"]);
    let remote_url = remote.to_string_lossy().into_owned();

    let mut b_config = config(&b_dir, "b", b_port, "");
    b_config.peers_remote = Some(remote_url.clone());
    let (stop_b, b_task) = spawn_node(b_config);

    let seen = Recorder::default();
    let mut a_config = config(&a_dir, "a", a_port, "[[exclude]]\nkind = \"build\"\n");
    a_config.repo = Some(repo.clone());
    a_config.peers_remote = Some(remote_url);
    a_config.exit_when_done = true;
    a_config.output = seen.sink();
    a_config.announce = Some(announce_with("git", vec!["rev-parse".into(), "HEAD".into()], &head, &repo));
    let finished = tokio::time::timeout(Duration::from_secs(90), run(a_config, std::future::pending()))
        .await
        .expect("the task ended in time")
        .unwrap()
        .expect("a result");
    let report = finished.report.expect("b was found through the list on the remote");
    assert_eq!(report.node.0, "b");
    assert_eq!(report.exit_code, 0, "{}", report.tail);
    assert!(!a_dir.join("peers.txt").exists() && !b_dir.join("peers.txt").exists());

    let _ = stop_b.send(());
    b_task.await.unwrap();
    cleanup(&[&a_dir, &b_dir, &repo, &remote]);
}
