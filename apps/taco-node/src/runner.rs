//! The node process: binds the endpoint, gossips, answers bids, runs awarded tasks through
//! `taco-exec`, keeps the session pushes going and, when asked, announces one task.

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use taco_exec::{Command, Task, WorkKind};
use taco_net::contract::{Awarded, ContractNet, ContractService, GossipCache, NODE_ALPN, PeerBook, Tail, TaskReport};
use taco_net::{Auto, Compressed, Logged, Membership, NetConfig, Node, Reconnecting, RelayChoice};
use taco_node::bid::NodeAgent;
use taco_node::caps::{Capabilities, FormFactor, NodeState, SystemPower};
use taco_node::sched::{Outcome, Pin, Scheduler};
use taco_node::score::BiddingProfile;
use taco_node::transport::Transport as NodeTransport;
use taco_policy::{MachineSettings, NodeId, ProjectPolicy};
use taco_session::IdentityCrypto;
use tokio::sync::mpsc;

use crate::groupdir::{GroupDir, peer_line};
use crate::session_host::{SessionConfig, SessionHost};

/// A task to announce once the group is in view.
pub struct Announce {
    pub program: String,
    pub args: Vec<String>,
    pub kind: WorkKind,
    pub project: String,
    /// Run only on this node (a one-off pin).
    pub pin: Option<String>,
    /// Wait until this many nodes (this one included) are in the gossip list.
    pub expect_members: usize,
    pub profile: BiddingProfile,
}

pub struct RunConfig {
    pub group_dir: GroupDir,
    /// The checkout tasks run in, and the project of the session.
    pub repo: Option<PathBuf>,
    pub name: String,
    pub bind: Option<SocketAddr>,
    pub relay: RelayChoice,
    pub form_factor: FormFactor,
    pub machine: MachineSettings,
    pub gossip_interval: Duration,
    pub session_remote: Option<String>,
    pub session_token: Option<String>,
    pub announce: Option<Announce>,
    /// Leave when the announced task has ended.
    pub exit_when_done: bool,
}

/// What an announced task came to: the "why here" record (with any later announcements) and
/// the report of the node that ran it. `report` is `None` when no node took the task.
#[derive(Debug)]
pub struct Finished {
    pub why_here: String,
    pub report: Option<TaskReport>,
}

type Wire = Reconnecting<Compressed<Logged<taco_net::IrohTransport<Auto>>>>;

fn say(line: impl AsRef<str>) {
    println!("{}", line.as_ref());
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn git_head(repo: &Path) -> String {
    std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".into())
}

fn now_millis() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Runs one awarded task in `repo` and describes how it ended.
fn run_task(node: &NodeId, task: &Task, repo: Option<&Path>) -> TaskReport {
    let failed = |tail: String| TaskReport {
        task: task.id,
        node: node.clone(),
        kind: task.kind,
        elapsed_ms: 0,
        exit_code: -1,
        tail,
    };
    let Some(repo) = repo else { return failed("this node has no --repo to run tasks in".into()) };
    let mut tail = Tail::default();
    let result = taco_node::bid::execute(node, task, repo, |event| {
        if let taco_exec::run::TaskEvent::Output(chunk) = event {
            tail.push(&chunk);
        }
    });
    match result {
        Ok((executed, _)) => TaskReport {
            task: task.id,
            node: node.clone(),
            kind: task.kind,
            elapsed_ms: executed.elapsed.as_millis() as u64,
            exit_code: executed.exit_code,
            tail: tail.text(),
        },
        Err(e) => failed(format!("cannot run the task: {e}")),
    }
}

/// Runs until `shutdown` resolves, or until the announced task ended if `exit_when_done`.
pub async fn run(config: RunConfig, shutdown: impl Future<Output = ()>) -> std::io::Result<Option<Finished>> {
    let loaded = config.group_dir.load()?;
    let me = loaded.device.id();
    let shared_state = Arc::new(std::sync::RwLock::new(loaded.state.clone()));
    let membership = Membership::new(loaded.state);

    let mut net_config = NetConfig::default().with_relay(config.relay.clone());
    if let Some(bind) = config.bind {
        net_config = net_config.with_bind(bind);
    }
    let node = Node::bind(&loaded.device, &net_config).await.map_err(|e| std::io::Error::other(e.to_string()))?;
    let addr = node.addr().await;
    config.group_dir.write_self_addr(&addr)?;
    say(format!("node {} listening as device {}", config.name, me.short()));
    say(format!("peer line: {}", peer_line(&addr)));

    let caps = Capabilities::gather_local(&config.machine, config.form_factor, &SystemPower);
    say(format!(
        "capabilities: {} {}, {} cores, {} MB, form factor {}",
        caps.os.map_or("unknown", |o| o.as_str()),
        caps.arch,
        caps.cores,
        caps.memory_mb.unwrap_or(0),
        caps.form_factor
    ));
    let agent = Arc::new(Mutex::new(NodeAgent::new(NodeState::new(&config.name, caps), config.machine.clone())));
    let cache = Arc::new(GossipCache::new(config.gossip_interval * 4));
    let (awards_tx, mut awards_rx) = mpsc::unbounded_channel::<Awarded>();
    let (reports_tx, mut reports_rx) = mpsc::unbounded_channel::<TaskReport>();

    let service = ContractService::new(agent.clone(), cache.clone(), awards_tx.clone(), reports_tx.clone());
    let _server = node.serve(membership).service(NODE_ALPN, Compressed(Logged::new("node", service))).spawn();
    let wire: Wire = Reconnecting::new(
        Compressed(Logged::new("node", node.transport(NODE_ALPN, Auto))),
        2,
        Duration::from_millis(100),
    );
    let peers = PeerBook::new(config.group_dir.read_peers()?);
    let net = ContractNet::new(me, agent.clone(), wire, peers, cache, awards_tx, Duration::from_secs(3));
    let _gossip = net.spawn_gossip(config.gossip_interval);

    // Peers may be added while the process runs.
    let reload = {
        let net = net.clone();
        let group_dir = GroupDir::new(config.group_dir.path());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                match group_dir.read_peers() {
                    Ok(peers) => net.set_peers(peers),
                    Err(e) => say(format!("peers.txt: {e}")),
                }
            }
        })
    };

    // The session: pushes go on while the process runs.
    let session = match (&config.session_remote, &config.repo) {
        (Some(remote), Some(repo)) => {
            let crypto = Arc::new(IdentityCrypto::new(loaded.device, shared_state));
            let cfg = SessionConfig {
                workdir: repo.clone(),
                remote: remote.clone(),
                git_dir: config.group_dir.session_git_dir(),
                token: config.session_token.clone(),
            };
            Some(SessionHost::start(crypto, cfg, say)?)
        }
        (Some(_), None) => {
            say("session: --session-remote needs --repo");
            None
        }
        _ => None,
    };

    // Awarded tasks run here. The announcer hears how they ended.
    let executor = {
        let net = net.clone();
        let agent = agent.clone();
        let repo = config.repo.clone();
        let name = NodeId::new(&config.name);
        let reports_tx = reports_tx.clone();
        tokio::spawn(async move {
            while let Some(Awarded { task, from }) = awards_rx.recv().await {
                let (net, agent, repo, name, reports_tx) =
                    (net.clone(), agent.clone(), repo.clone(), name.clone(), reports_tx.clone());
                tokio::spawn(async move {
                    say(format!(
                        "running {} ({}): {} {}",
                        task.id,
                        task.kind,
                        task.command.program,
                        task.command.args.join(" ")
                    ));
                    let task_for_run = task.clone();
                    let name_for_run = name.clone();
                    let report =
                        tokio::task::spawn_blocking(move || run_task(&name_for_run, &task_for_run, repo.as_deref()))
                            .await
                            .unwrap_or_else(|e| TaskReport {
                                task: task.id,
                                node: name.clone(),
                                kind: task.kind,
                                elapsed_ms: 0,
                                exit_code: -1,
                                tail: format!("the task thread failed: {e}"),
                            });
                    lock(&agent).finish(&task, report.exit_code == 0);
                    say(format!(
                        "finished {} with exit code {} in {} ms",
                        task.id, report.exit_code, report.elapsed_ms
                    ));
                    if from == me {
                        let _ = reports_tx.send(report);
                    } else if let Err(e) = net.report(&from, report).await {
                        say(format!("could not report {} to {}: {e}", task.id, from.short()));
                    }
                });
            }
        })
    };

    let announcing = async {
        let Some(spec) = &config.announce else { return std::future::pending::<Option<Finished>>().await };
        let finished = announce(&config, spec, &net, &mut reports_rx).await;
        if !config.exit_when_done {
            std::future::pending::<()>().await;
        }
        finished
    };

    let finished = tokio::select! {
        () = shutdown => {
            say("shutting down");
            None
        }
        finished = announcing => {
            say("announced task has ended");
            finished
        }
    };

    reload.abort();
    executor.abort();
    if let Some(session) = session {
        // Joins the session thread, which releases the lease.
        let _ = tokio::task::spawn_blocking(move || session.stop()).await;
    }
    node.close().await;
    Ok(finished)
}

async fn announce(
    config: &RunConfig,
    spec: &Announce,
    net: &ContractNet<Wire>,
    reports: &mut mpsc::UnboundedReceiver<TaskReport>,
) -> Option<Finished> {
    let wait = {
        let net = net.clone();
        let expect = spec.expect_members;
        tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while net.members().len() < expect && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            net.members().len()
        })
    };
    let seen = wait.await.unwrap_or(0);
    say(format!("{seen} node(s) in the gossip list"));

    let repo = config.repo.clone().unwrap_or_else(|| PathBuf::from("."));
    let policy = match std::fs::read_to_string(repo.join(".taco/policy.toml")) {
        Ok(text) => ProjectPolicy::from_toml(&text).unwrap_or_else(|e| {
            say(format!("policy.toml ignored: {e}"));
            ProjectPolicy::default()
        }),
        Err(_) => ProjectPolicy::default(),
    };
    let args: Vec<&str> = spec.args.iter().map(String::as_str).collect();
    let task = Task::new(now_millis(), &spec.project, &git_head(&repo), spec.kind, Command::new(&spec.program, &args));
    let task_id = task.id;

    let scheduler = Arc::new(Mutex::new(Scheduler::new(net.clone(), spec.profile.clone())));
    if let Some(pin) = &spec.pin {
        lock(&scheduler).pins.add(Pin { project: None, kind: None, node: NodeId::new(pin) });
    }
    let placement = {
        let scheduler = scheduler.clone();
        tokio::task::spawn_blocking(move || lock(&scheduler).place(&task, &policy, None)).await
    };
    let Ok(placement) = placement else {
        say("the scheduler thread failed");
        return None;
    };
    let mut why_here = format!("{}{}\n", placement.why.render(), placement.message());
    say("--- why here ---");
    say(&why_here);
    if !matches!(placement.outcome, Outcome::Awarded(_)) {
        return Some(Finished { why_here, report: None });
    }

    // Wait for the report. A node that stops answering loses its tasks to the next round.
    loop {
        tokio::select! {
            report = reports.recv() => {
                let report = report?;
                if report.task == task_id {
                    lock(&scheduler).finished(task_id);
                    say(format!(
                        "{} ran on {}: exit code {} in {} ms",
                        report.task, report.node, report.exit_code, report.elapsed_ms
                    ));
                    say("--- output (end) ---");
                    say(report.tail.trim_end());
                    return Some(Finished { why_here, report: Some(report) });
                }
            }
            () = tokio::time::sleep(Duration::from_secs(1)) => {
                let scheduler = scheduler.clone();
                let again = tokio::task::spawn_blocking(move || lock(&scheduler).reap()).await.unwrap_or_default();
                for p in again {
                    let text = format!("{}{}\n", p.why.render(), p.message());
                    say("--- announced again (a node disappeared) ---");
                    say(&text);
                    why_here.push_str("--- announced again (a node disappeared) ---\n");
                    why_here.push_str(&text);
                }
            }
        }
    }
}
