//! The editor's way to the group: `Node::launcher` announces a task through a running node, the
//! group bids, another node runs it on a snapshot, and the output, the place and the end come
//! back as events. Two nodes in one process over real endpoints on loopback.

use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use taco_exec::{Command as ExecCommand, WorkKind};
use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node::launch::{LaunchEvent, LaunchHandle, LaunchSpec, RunReport, Snapshot};
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::log::Logger;
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_policy::MachineSettings;

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn temp(name: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("taco-launch-{name}-{}-{n}", std::process::id()));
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

struct Pair {
    announcer: Node,
    _runner: Node,
    repo: PathBuf,
    head: String,
}

/// An announcer that runs no builds or tests (a tablet) and a node that does, one group.
fn pair() -> Pair {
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
    let runner = Node::start(config(&b_dir, "b", b_port, "")).expect("the runner starts");
    let announcer =
        Node::start(config(&a_dir, "a", a_port, "[[exclude]]\nkind = \"build\"\n[[exclude]]\nkind = \"test\"\n"))
            .expect("the announcer starts");
    Pair { announcer, _runner: runner, repo, head }
}

fn spec(p: &Pair, program: &str, args: &[&str], kind: WorkKind) -> LaunchSpec {
    LaunchSpec {
        project: "demo".into(),
        kind,
        command: ExecCommand::new(program, args),
        root: p.repo.clone(),
        snapshot: Snapshot::Commit { id: p.head.clone(), refname: None },
        remote: Some(p.repo.to_string_lossy().into_owned()),
        token: None,
        pin: None,
    }
}

fn slow(secs: u32) -> (String, Vec<String>) {
    if cfg!(windows) {
        // Not cmd.exe: on Ctrl+C it stops only the running command and goes on with the line.
        (
            "powershell".into(),
            vec!["-NoProfile".into(), "-Command".into(), format!("echo one; Start-Sleep -Seconds {secs}; echo two")],
        )
    } else {
        ("sh".into(), vec!["-c".into(), format!("echo one; sleep {secs}; echo two")])
    }
}

struct Seen {
    placed: Vec<(Option<String>, String)>,
    output: String,
    report: RunReport,
    /// When the first output arrived and when the report did.
    first_output: Option<Instant>,
    done_at: Instant,
}

fn collect(handle: &LaunchHandle, mut on_output: impl FnMut(&str)) -> Seen {
    let mut seen = Seen {
        placed: Vec::new(),
        output: String::new(),
        report: RunReport {
            exit_code: -99,
            cancelled: false,
            elapsed_ms: 0,
            node: None,
            why_here: String::new(),
            error: None,
        },
        first_output: None,
        done_at: Instant::now(),
    };
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        assert!(Instant::now() < deadline, "the task never ended: {seen_output:?}", seen_output = seen.output);
        match handle.events.recv_timeout(Duration::from_millis(200)) {
            Ok(LaunchEvent::Placed { node, why_here }) => seen.placed.push((node, why_here)),
            Ok(LaunchEvent::Output(b)) => {
                seen.first_output.get_or_insert_with(Instant::now);
                seen.output.push_str(&String::from_utf8_lossy(&b));
                on_output(&seen.output);
            }
            Ok(LaunchEvent::Done(r)) => {
                seen.report = r;
                seen.done_at = Instant::now();
                return seen;
            }
            Err(_) => {}
        }
    }
}

#[test]
fn a_task_announced_through_the_node_runs_on_another_node_and_streams_back() {
    let p = pair();
    let (program, args) = slow(3);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let handle = p.announcer.launcher().launch(spec(&p, &program, &args, WorkKind::Test)).expect("launched");
    let seen = collect(&handle, |_| {});
    assert_eq!(seen.report.error, None, "{}", seen.report.why_here);
    assert_eq!((seen.report.exit_code, seen.report.cancelled), (0, false), "{}", seen.output);
    assert_eq!(seen.report.node.as_deref(), Some("b"));
    assert!(seen.output.contains("one") && seen.output.contains("two"), "{}", seen.output);
    // The place came before the end, with the reason: the announcer excludes tests.
    assert_eq!(seen.placed.first().and_then(|(n, _)| n.as_deref()), Some("b"));
    let why = &seen.report.why_here;
    assert!(why.contains('a') && why.to_lowercase().contains("exclu"), "the record names the dropout: {why}");
    // Streaming: the first line came well before the end of a three second task.
    let early = seen.done_at.duration_since(seen.first_output.expect("output")).as_secs_f64();
    assert!(early > 1.5, "output arrived {early:.1} s before the end");
}

#[test]
fn cancel_stops_the_task_on_the_other_node_and_the_report_says_so() {
    let p = pair();
    let (program, args) = slow(60);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let handle = p.announcer.launcher().launch(spec(&p, &program, &args, WorkKind::Build)).expect("launched");
    let mut cancelled_at = None;
    let seen = {
        let mut asked = false;
        collect(&handle, |out| {
            if out.contains("one") && !asked {
                asked = true;
                handle.cancel();
                cancelled_at = Some(Instant::now());
            }
        })
    };
    assert!(seen.report.cancelled, "{:?}", seen.report);
    // cmd.exe or PowerShell can end with 0 on Ctrl+C under ConPTY: `cancelled` is the answer.
    assert!(!seen.output.contains("two"));
    let took = seen.done_at.duration_since(cancelled_at.expect("cancel was asked"));
    assert!(took < Duration::from_secs(20), "stopped after {took:?}");
}

#[test]
fn nobody_to_run_it_is_an_error_with_the_reason_and_not_a_hang() {
    let p = pair();
    // Pin to a node that is not there.
    let mut s = spec(&p, "echo", &["x"], WorkKind::Build);
    s.pin = Some("nobody".into());
    let handle = p.announcer.launcher().launch(s).expect("launched");
    let seen = collect(&handle, |_| {});
    assert!(seen.report.error.is_some(), "{:?}", seen.report);
    assert!(seen.report.node.is_none());
    assert!(!seen.report.why_here.is_empty());
}
