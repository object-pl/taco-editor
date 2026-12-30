//! A measurement, not a check: what an idle node costs in CPU time. One node hosts four sessions of
//! the scripted agent; three are stopped and one is idle. The test then measures the process for
//! `TACO_IDLE_SECONDS` (default 20) twice: alone, and with an editor-like client that asks the node
//! once a second over IPC (`Info`, `List`, `Approvals` and `ActivityLog` of the idle session), as the
//! Agents panel does. It prints the CPU time of the process, of its children (git) and of its busiest
//! threads. Linux only, because it reads `/proc`.
//!
//! ```sh
//! cargo test --release -p taco-node-runner --test idle_cpu -- --ignored --nocapture
//! ```

#![cfg(target_os = "linux")]

mod common;

use common::free_port;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use taco_agents::{AgentRequest, AgentResponse, AgentStatus, StartSpec};
use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::ipc::{Hub, IpcClient, IpcServer, Services};
use taco_node_runner::log::Logger;
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_policy::MachineSettings;

const FAKE: &str = env!("CARGO_BIN_EXE_taco-fake-agent");

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// Clock ticks of user and system time: of the process itself, and of its children that ended.
fn process_ticks() -> (u64, u64) {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let fields: Vec<u64> =
        stat.rsplit_once(')').unwrap().1.split_whitespace().skip(11).take(4).map(|f| f.parse().unwrap()).collect();
    (fields[0] + fields[1], fields[2] + fields[3])
}

/// Clock ticks of every thread by its name.
fn thread_ticks() -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for entry in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else { continue };
        let Some((head, rest)) = stat.rsplit_once(')') else { continue };
        let name = head.split_once('(').map_or("?", |(_, n)| n).to_owned();
        let f: Vec<u64> = rest.split_whitespace().skip(11).take(2).filter_map(|x| x.parse().ok()).collect();
        if f.len() == 2 {
            *out.entry(name).or_insert(0) += f[0] + f[1];
        }
    }
    out
}

fn measure(label: &str, seconds: u64, mut each_second: impl FnMut()) {
    let ticks_per_second = 100.0; // USER_HZ on Linux
    let (own0, children0) = process_ticks();
    let threads0 = thread_ticks();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        let tick = Instant::now();
        each_second();
        std::thread::sleep(Duration::from_secs(1).saturating_sub(tick.elapsed()));
    }
    let wall = start.elapsed().as_secs_f64();
    let (own1, children1) = process_ticks();
    let threads1 = thread_ticks();
    let percent = |ticks: u64| ticks as f64 / ticks_per_second / wall * 100.0;
    println!(
        "{label}: process {:.2}% CPU, children (git) {:.2}% CPU over {wall:.0} s",
        percent(own1 - own0),
        percent(children1 - children0)
    );
    let mut busiest: Vec<(String, u64)> =
        threads1.iter().map(|(n, t)| (n.clone(), t.saturating_sub(*threads0.get(n).unwrap_or(&0)))).collect();
    busiest.sort_by_key(|(_, t)| std::cmp::Reverse(*t));
    for (name, ticks) in busiest.into_iter().take(6).filter(|(_, t)| *t > 0) {
        println!("  {name:<20} {:.2}%", percent(ticks));
    }
}

#[test]
#[ignore = "a measurement of an idle node; run it by hand in release, see the file's comment"]
fn an_idle_node_with_stopped_sessions_measured() {
    let seconds: u64 = std::env::var("TACO_IDLE_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(20);
    let root = std::env::temp_dir().join(format!("taco-idle-cpu-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("node");
    GroupDir::new(&dir).init("b").unwrap();
    let repo: PathBuf = root.join("demo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    for i in 0..300 {
        std::fs::write(repo.join(format!("src/f{i}.rs")), format!("pub fn f{i}() {{}}\n")).unwrap();
    }
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let machine = format!(
        "[agents.repos]\ndemo = {repo:?}\n[agents.kinds.fake]\nprogram = {FAKE:?}\n",
        repo = repo.to_string_lossy()
    );
    let mut config = RunConfig::new(GroupDir::new(&dir), "b");
    config.bind = Some(format!("127.0.0.1:{}", free_port()).parse().unwrap());
    config.relay = RelayChoice::None;
    config.form_factor = FormFactor::Desktop;
    config.machine = MachineSettings::from_toml(&machine).unwrap();
    config.log = Logger::silent();
    let node = Node::start(config).unwrap();
    let hub = Hub::new("starting");
    let _ipc = IpcServer::start(&dir, hub.clone()).unwrap();
    hub.serve(Services::of(&node));
    let client = IpcClient::new(&dir, Arc::new(|| {}));
    let link = client.connectors();
    let agents = link.agents.clone();

    let names = ["s1", "s2", "s3", "s4"];
    for name in names {
        let start = StartSpec {
            name: name.into(),
            kind: "fake".into(),
            repo: "demo".into(),
            base: String::new(),
            task: "say hello".into(),
            title: None,
        };
        assert_eq!(agents.call("b", &AgentRequest::Start(start)).unwrap(), AgentResponse::Done);
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let AgentResponse::Agents(all) = agents.call("b", &AgentRequest::List).unwrap() else { panic!("not a list") };
        if all.len() == names.len() && all.iter().all(|a| a.status == AgentStatus::Idle) {
            break;
        }
        assert!(Instant::now() < deadline, "the sessions did not become idle: {all:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
    for name in &names[1..] {
        agents.call("b", &AgentRequest::Stop { agent: (*name).into() }).unwrap();
    }
    std::thread::sleep(Duration::from_secs(2));

    measure("node alone", seconds, || {});
    measure("node polled like the editor", seconds, || {
        for request in [
            AgentRequest::Info,
            AgentRequest::List,
            AgentRequest::Approvals,
            AgentRequest::ActivityLog { agent: "s1".into(), since: 0 },
        ] {
            let _ = agents.call("b", &request);
        }
    });
    drop(node);
    let _ = std::fs::remove_dir_all(&root);
}
