//! Two node processes' worth of `run` in one process over real iroh endpoints on loopback:
//! one announces a task and the other, the only machine that takes builds, bids and runs it.

use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::time::Duration;

use taco_exec::WorkKind;
use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node::score::BiddingProfile;
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::runner::{Announce, RunConfig, run};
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

fn config(dir: &Path, repo: &Path, name: &str, port: u16, machine: &str) -> RunConfig {
    RunConfig {
        group_dir: GroupDir::new(dir),
        repo: Some(repo.to_owned()),
        name: name.into(),
        bind: Some(format!("127.0.0.1:{port}").parse().unwrap()),
        relay: RelayChoice::None,
        form_factor: FormFactor::Desktop,
        machine: MachineSettings::from_toml(machine).unwrap(),
        gossip_interval: Duration::from_millis(150),
        session_remote: None,
        session_token: None,
        announce: None,
        exit_when_done: false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_announcer_that_excludes_builds_sees_the_other_node_run_the_task() {
    let a_dir = temp("a");
    let b_dir = temp("b");
    let repo = temp("repo");
    let a = GroupDir::new(&a_dir);
    let b = GroupDir::new(&b_dir);
    let a_id = a.init("a").unwrap();
    let b_id = b.new_device().unwrap();
    a.enroll(b_id, "b").unwrap();
    std::fs::copy(a_dir.join("group.state"), b_dir.join("group.state")).unwrap();
    let (a_port, b_port) = (free_port(), free_port());
    std::fs::write(a_dir.join("peers.txt"), format!("{b_id} addr=127.0.0.1:{b_port}\n")).unwrap();
    std::fs::write(b_dir.join("peers.txt"), format!("{a_id} addr=127.0.0.1:{a_port}\n")).unwrap();

    let (stop_b, stopped) = tokio::sync::oneshot::channel::<()>();
    let b_config = config(&b_dir, &repo, "b", b_port, "");
    let b_task = tokio::spawn(async move {
        run(b_config, async {
            let _ = stopped.await;
        })
        .await
    });

    let mut a_config = config(&a_dir, &repo, "a", a_port, "[[exclude]]\nkind = \"build\"\n");
    a_config.exit_when_done = true;
    a_config.announce = Some(Announce {
        program: "rustc".into(),
        args: vec!["--version".into()],
        kind: WorkKind::Build,
        project: "demo".into(),
        pin: None,
        expect_members: 2,
        profile: BiddingProfile::standard(),
    });
    let finished = tokio::time::timeout(Duration::from_secs(60), run(a_config, std::future::pending()))
        .await
        .expect("the announced task ended in time")
        .unwrap()
        .expect("a result");

    let report = finished.report.expect("a node ran the task");
    assert_eq!(report.node.0, "b");
    assert_eq!(report.exit_code, 0, "{}", report.tail);
    assert!(report.tail.contains("rustc"), "{}", report.tail);
    assert!(finished.why_here.contains("chosen: b"), "{}", finished.why_here);
    assert!(finished.why_here.contains("dropped out: a"), "a excludes builds: {}", finished.why_here);

    let _ = stop_b.send(());
    b_task.await.unwrap().unwrap();
    for d in [a_dir, b_dir, repo] {
        let _ = std::fs::remove_dir_all(d);
    }
}
