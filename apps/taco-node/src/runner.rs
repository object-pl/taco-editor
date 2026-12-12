//! The node process: binds the endpoint, gossips, answers bids, runs awarded tasks on snapshots
//! in warm worktrees, streams their output to the announcer, keeps the session pushes going and,
//! when asked, announces one task.

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use taco_agents::{AGENTS_ALPN, AgentHost};
use taco_exec::{Command, SnapshotSource, Task, TaskId, WorkKind};
use taco_identity::DeviceId;
use taco_net::contract::{
    Awarded, ContractNet, ContractService, GossipCache, GroupLink, NODE_ALPN, PeerBook, TaskOutput, TaskReport,
};
use taco_net::lsp::LSP_ALPN;
use taco_net::presence::Pace;
use taco_net::shell::SHELL_ALPN;
use taco_net::{Compressed, Logged, Membership, NetConfig, Node, Paths, PeerAddr, Reconnecting, RelayChoice};
use taco_node::bid::NodeAgent;
use taco_node::caps::{Capabilities, FormFactor, NodeState, SystemPower};
use taco_node::history::History;
use taco_node::launch::{LaunchEvent, RunReport};
use taco_node::sched::{Outcome, Pin, Scheduler};
use taco_node::score::BiddingProfile;
use taco_node::transport::Transport as NodeTransport;
use taco_policy::{MachineSettings, NodeId, ProjectPolicy};
use taco_session::IdentityCrypto;
use tokio::sync::{Notify, mpsc};

use crate::agent_service::{AGENTS_LABEL, AgentService, host_config, hosts_agents};
use crate::executor::{DEFAULT_GRACE, Executor, sccache_on_path};
use crate::groupdir::{GroupDir, peer_line};
use crate::log::Logger;
use crate::lsp_host::{LspHost, LspHostConfig};
use crate::peerlist::PeerRemote;
use crate::session_host::{SessionConfig, SessionHandle, SessionHost, project_git_dir};
use crate::shell_host::ShellHost;
use crate::worktree::{WarmWorktrees, remote_ref};

/// Receives the raw terminal bytes of the task this node announced, as they arrive.
pub type OutputSink = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// Writes the bytes to this process's standard output, escape sequences included.
pub fn stdout_sink() -> OutputSink {
    Arc::new(|bytes| {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(bytes);
        let _ = out.flush();
    })
}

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
    /// The snapshot to run on: a commit id, `wip` for the tip of this session's snapshot chain on
    /// the remote, or `None` for `HEAD` of `--repo`.
    pub snapshot: Option<String>,
    /// The remote the snapshot is fetched from; the session remote when `None`.
    pub remote: Option<String>,
    /// The checkout the policy and (without a snapshot) `HEAD` are read from; `RunConfig::repo`
    /// when `None`.
    pub repo: Option<PathBuf>,
    /// A token for the remote; `RunConfig::session_token` when `None`.
    pub token: Option<String>,
    /// The ref on the remote that holds a snapshot given as a commit id.
    pub snapshot_ref: Option<String>,
    pub env: Vec<(String, String)>,
    /// The folder the command runs in, relative to the worktree root.
    pub cwd: String,
    /// How long to wait for the group to be in view before bidding.
    pub wait: Duration,
}

impl Announce {
    pub fn new(program: &str, args: &[&str], kind: WorkKind, project: &str) -> Self {
        Self {
            program: program.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            kind,
            project: project.to_owned(),
            pin: None,
            expect_members: 2,
            profile: BiddingProfile::standard(),
            snapshot: None,
            remote: None,
            repo: None,
            token: None,
            snapshot_ref: None,
            env: Vec::new(),
            cwd: String::new(),
            wait: Duration::from_secs(30),
        }
    }
}

pub struct RunConfig {
    pub group_dir: GroupDir,
    /// The checkout of the project: the session works on it and an announcement reads the policy
    /// and `HEAD` from it. Tasks never run in it; they run on snapshots in warm worktrees.
    pub repo: Option<PathBuf>,
    pub name: String,
    pub bind: Option<SocketAddr>,
    pub relay: RelayChoice,
    /// `Paths::RelayOnly`: no IP transport, every call goes through the relay (`--paths relay`).
    pub paths: Paths,
    pub form_factor: FormFactor,
    pub machine: MachineSettings,
    /// The gossip interval while something is going on (a task, a bid, a report); an idle node gossips
    /// every `gossip_interval * 150` (5 min for the default 2 s) unless `gossip_idle` says otherwise, and a
    /// node of an app in the background does not gossip.
    pub gossip_interval: Duration,
    pub gossip_idle: Option<Duration>,
    /// What the node does about gossip while its app is in the background: nothing (the default, an
    /// app on a tablet) or one idle round at a time (the node of a desktop, which accepts tasks and
    /// has to stay visible to the group).
    pub background: taco_net::presence::Background,
    pub session_remote: Option<String>,
    pub session_token: Option<String>,
    /// The remote that holds `refs/taco/<group>/peers`; the session remote when `None`.
    pub peers_remote: Option<String>,
    /// How often the peer list on the remote is read.
    pub peers_poll: Duration,
    /// A remote this node fetches a project's snapshots from instead of the announcer's.
    pub project_remotes: BTreeMap<String, String>,
    /// Time a task gets to end after Ctrl+C before it is killed.
    pub cancel_grace: Duration,
    pub announce: Option<Announce>,
    /// Leave when the announced task has ended.
    pub exit_when_done: bool,
    /// Where the output of the announced task goes.
    pub output: OutputSink,
    /// Where the log lines go.
    pub log: Logger,
    /// The language servers this node runs for other devices.
    pub lsp: LspHostConfig,
    /// Serve a session to the browser: its working tree, pairing and the bundle.
    pub web: Option<crate::web::WebConfig>,
}

impl RunConfig {
    pub fn new(group_dir: GroupDir, name: &str) -> Self {
        Self {
            group_dir,
            repo: None,
            name: name.to_owned(),
            bind: None,
            relay: RelayChoice::Public,
            paths: Paths::Auto,
            form_factor: FormFactor::Laptop,
            machine: MachineSettings::default(),
            gossip_interval: Duration::from_secs(2),
            gossip_idle: None,
            background: taco_net::presence::Background::Silent,
            session_remote: None,
            session_token: None,
            peers_remote: None,
            peers_poll: Duration::from_secs(5),
            project_remotes: BTreeMap::new(),
            cancel_grace: DEFAULT_GRACE,
            announce: None,
            exit_when_done: false,
            output: stdout_sink(),
            log: Logger::stderr(),
            lsp: LspHostConfig::default(),
            web: None,
        }
    }
}

/// What an announced task came to: the "why here" record (with any later announcements) and
/// the report of the node that ran it. `report` is `None` when no node took the task.
#[derive(Debug)]
pub struct Finished {
    pub why_here: String,
    pub report: Option<TaskReport>,
    /// The snapshot the task ran on.
    pub snapshot: String,
}

/// The calling transport of the node's services: compressed, logged and reconnecting.
pub type Wire = Reconnecting<Compressed<Logged<taco_net::IrohTransport<Paths>>>>;

/// A sentence for the tray: what this node had going for it when the task came.
fn why_here_of(agent: &NodeAgent, task: &Task) -> String {
    let state = &agent.state;
    let warm = if state.warm_projects.contains(&task.project) {
        format!("warm worktree of {}", task.project)
    } else {
        format!("no warm worktree of {} yet", task.project)
    };
    format!(
        "{warm}; {} cores, {:.0}% busy, {}",
        state.caps.cores,
        state.load() * 100.0,
        match state.caps.power {
            taco_policy::PowerState::Mains => "on mains power",
            taco_policy::PowerState::Battery => "on battery",
        }
    )
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn git_line(repo: &Path, args: &[&str]) -> Option<String> {
    taco_exec::quiet(std::process::Command::new("git").arg("-C").arg(repo).args(args))
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
}

fn now_millis() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// How long a node keeps trying to reach the device that announced a task before it gives the
/// task up as abandoned and cancels it.
const ANNOUNCER_PATIENCE: Duration = Duration::from_secs(30);

/// Sends the chunks of a running task to the device that announced it, in order. While one call
/// is in flight the chunks that come meanwhile are joined into the next, so a slow link batches
/// output and never reorders it. A batch that was not acknowledged is sent again unchanged under
/// the same number (the announcer drops a number it has seen), and if the announcer stays
/// unreachable for [`ANNOUNCER_PATIENCE`] the task is cancelled: its result has nowhere to go and
/// the announcer, seeing this node gone, announces the task again.
async fn forward_output(
    net: ContractNet<Wire>,
    executor: Arc<Executor>,
    to: taco_identity::DeviceId,
    task: TaskId,
    node: NodeId,
    mut chunks: mpsc::UnboundedReceiver<Vec<u8>>,
    log: Logger,
) {
    const MAX_BATCH: usize = 256 * 1024;
    let mut seq = 0u64;
    let mut abandoned = false;
    while let Some(mut bytes) = chunks.recv().await {
        while bytes.len() < MAX_BATCH
            && let Ok(more) = chunks.try_recv()
        {
            bytes.extend_from_slice(&more);
        }
        if abandoned {
            continue;
        }
        let chunk = TaskOutput { task, node: node.clone(), seq, bytes };
        let started = std::time::Instant::now();
        loop {
            match net.output(&to, chunk.clone()).await {
                Ok(()) => {
                    seq += 1;
                    break;
                }
                Err(e) if started.elapsed() < ANNOUNCER_PATIENCE => {
                    log.say(format!("output of {task} not delivered to {} yet: {e}", to.short()));
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Err(e) => {
                    log.say(format!("{} is gone ({e}): cancelling {task}", to.short()));
                    executor.cancel(task);
                    abandoned = true;
                    break;
                }
            }
        }
    }
}

/// Merges the peers of the remote list with the local file; the file wins for a device in both.
pub fn merge_peers(remote: Vec<PeerAddr>, file: Vec<PeerAddr>) -> Vec<PeerAddr> {
    let mut out: Vec<PeerAddr> =
        remote.iter().filter(|r| !file.iter().any(|f| f.device == r.device)).cloned().collect();
    // The file wins, but a line with an IP only keeps the relay that the list has for the device.
    out.extend(file.into_iter().map(|mut f| {
        if let Some(r) = remote.iter().find(|r| r.device == f.device) {
            f.keep_relay_of(r);
        }
        f
    }));
    out
}

fn unix_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Runs until `shutdown` resolves, or until the announced task has ended if `exit_when_done`.
/// On a node that announced a task, `shutdown` is Ctrl+C for that task: it is cancelled on the
/// node that runs it, and the process leaves once the task has ended.
pub async fn run(config: RunConfig, shutdown: impl Future<Output = ()>) -> std::io::Result<Option<Finished>> {
    run_with(config, shutdown, None).await
}

/// A task that runs on this node now, for the tray's menu.
#[derive(Clone, Debug)]
pub struct RunningTask {
    pub id: TaskId,
    pub kind: WorkKind,
    pub project: String,
    pub command: String,
    /// The device that announced the task.
    pub from: DeviceId,
    /// What this node knew when it won: the warm worktree, the cores, the power.
    pub why_here: String,
    pub started: std::time::Instant,
}

/// A task the hosting code (the editor) asks this node to announce to the group.
pub struct AnnounceRequest {
    pub spec: Announce,
    pub events: std::sync::mpsc::Sender<LaunchEvent>,
    pub cancel: Arc<Notify>,
}

/// The report the editor gets for a finished announcement.
fn report_of(finished: Option<Finished>, elapsed: Duration) -> RunReport {
    match finished {
        Some(Finished { why_here, report: Some(r), .. }) => RunReport {
            exit_code: r.exit_code,
            cancelled: r.cancelled,
            elapsed_ms: r.elapsed_ms,
            node: Some(r.node.0.clone()),
            why_here,
            error: None,
        },
        Some(Finished { why_here, report: None, .. }) => RunReport {
            exit_code: -1,
            cancelled: false,
            elapsed_ms: elapsed.as_millis() as u64,
            node: None,
            error: Some("no node ran the task".to_owned()),
            why_here,
        },
        None => RunReport {
            exit_code: -1,
            cancelled: false,
            elapsed_ms: elapsed.as_millis() as u64,
            node: None,
            why_here: String::new(),
            error: Some("the announcement failed".to_owned()),
        },
    }
}

/// Renames this device in the group; true when the name changed.
pub type RenameFn = Arc<dyn Fn(&str) -> Result<bool, String> + Send + Sync>;

/// Removes another device from the group (named by its whole id); the name it had.
pub type RemoveFn = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// What a running node offers to the code that hosts it (the tray, a test): its state, the
/// tasks it runs, the language servers, and the transports to reach other nodes.
pub struct NodeHandles {
    pub name: String,
    pub device: DeviceId,
    pub group: String,
    pub agent: Arc<Mutex<NodeAgent>>,
    pub cache: Arc<GossipCache>,
    /// The devices of the group and their names.
    pub membership: Membership,
    /// Renames this device in the group (and in `machine.toml`); true when the name changed.
    pub rename: RenameFn,
    /// Removes another device from the group: a revocation signed by this device, saved to
    /// `group.state` and carried to the others by the hello.
    pub remove: RemoveFn,
    pub peers: PeerBook,
    pub net: ContractNet<Wire>,
    /// The calling transport of the language server service.
    pub lsp_wire: Arc<Wire>,
    pub lsp_host: Arc<LspHost>,
    /// The calling transport of the shell service.
    pub shell_wire: Arc<Wire>,
    /// The shells this node hosts for other devices.
    pub shell_host: Arc<ShellHost>,
    /// The agents this node hosts, when `[agents]` of machine.toml lists any.
    pub agent_host: Option<Arc<AgentHost>>,
    /// The calling transport of the agents service.
    pub agents_wire: Arc<Wire>,
    pub running: Arc<Mutex<BTreeMap<TaskId, RunningTask>>>,
    pub log: Logger,
    /// Tasks the hosting code asks this node to announce (see `launch`).
    pub announce_tx: mpsc::UnboundedSender<AnnounceRequest>,
    /// Where snapshots of projects come from by default, for language servers on other nodes.
    pub session_remote: Option<String>,
    /// The dials in progress of this node's transports: a device shows as "connecting" while one lasts.
    pub dials: Arc<taco_net::presence::Dials>,
    /// The endpoint of this node: closed for the background by `Node::close_for_background`.
    pub network: taco_net::Node,
    /// What is going on for a person (shells, announced tasks); the network is not closed in the background while it is.
    pub activity: Arc<crate::activity::Activity>,
    pub runtime: tokio::runtime::Handle,
}

/// Like [`run`]; `ready` receives the node's handles once it is up.
pub async fn run_with(
    config: RunConfig,
    shutdown: impl Future<Output = ()>,
    ready: Option<tokio::sync::oneshot::Sender<Arc<NodeHandles>>>,
) -> std::io::Result<Option<Finished>> {
    let log = config.log.clone();
    {
        // The log says which path (relay or direct) a connection settles on.
        let path_log = log.clone();
        taco_net::set_path_hook(move |line| path_log.say(line));
    }
    let loaded = config.group_dir.load()?;
    let me = loaded.device.id();
    let group_id = loaded.state.group();
    let shared_state = Arc::new(std::sync::RwLock::new(loaded.state.clone()));
    let membership = Membership::new(loaded.state.clone());
    let device_secret = loaded.device.secret_bytes();
    // The secret of group.key. The key of the current epoch is worked out from it and the state at
    // the moment it is needed (`GroupState::group_key`), so a rotation is followed without a restart.
    let held_group_secret = loaded.group_key.as_ref().map(|k| k.secret_bytes());

    let mut net_config = NetConfig::default().with_relay(config.relay.clone()).with_paths(config.paths);
    if let Some(bind) = config.bind {
        net_config = net_config.with_bind(bind);
    }
    let node = Node::bind(&loaded.device, &net_config).await.map_err(|e| std::io::Error::other(e.to_string()))?;
    let addr = node.addr().await;
    config.group_dir.write_self_addr(&addr)?;
    log.say(format!("node {} listening as device {}", config.name, me.short()));
    log.say(format!("peer line: {}", peer_line(&addr)));

    // A node that hosts agents says so in its labels, which gossip carries to the other devices.
    // The exclusions that hold for every project go out in the labels, so that the other devices (and the
    // group panel) know what this one takes.
    let mut machine = taco_node::caps::with_announced_exclusions(&config.machine);
    if hosts_agents(&machine) {
        machine.labels.insert(AGENTS_LABEL.to_owned());
    }
    machine.labels.insert(taco_node::caps::protocol_label(taco_node::caps::GROUP_PROTOCOL_VERSION));
    machine.labels.insert(taco_node::caps::build_version_label(crate::ipc::build_version()));
    let caps = Capabilities::gather_local(&machine, config.form_factor, &SystemPower);
    log.say(format!(
        "capabilities: {} {}, {} cores, {} MB, form factor {}",
        caps.os.map_or("unknown", |o| o.as_str()),
        caps.arch,
        caps.cores,
        caps.memory_mb.unwrap_or(0),
        caps.form_factor
    ));
    let cores = caps.cores;
    let agent = Arc::new(Mutex::new(NodeAgent::new(NodeState::new(&config.name, caps), machine)));
    let pace = Arc::new(
        match config.gossip_idle {
            Some(idle) => Pace::new(config.gossip_interval).with_idle(idle),
            None => Pace::new(config.gossip_interval),
        }
        .with_background(config.background),
    );
    let cache = Arc::new(GossipCache::for_sleeping_connections().with_away(node.away()));
    let activity = Arc::new(crate::activity::Activity::default());
    let (awards_tx, mut awards_rx) = mpsc::unbounded_channel::<Awarded>();
    let (reports_tx, mut reports_rx) = mpsc::unbounded_channel::<TaskReport>();
    let (outputs_tx, mut outputs_rx) = mpsc::unbounded_channel::<TaskOutput>();
    let (cancels_tx, mut cancels_rx) = mpsc::unbounded_channel::<TaskId>();

    let mut warm =
        WarmWorktrees::new(config.group_dir.work_dir(), config.project_remotes.clone(), config.session_token.clone());
    if let Some(web) = &config.web {
        warm = warm.with_served(&web.project, &web.workspace);
    }
    let worktrees = Arc::new(warm);
    // The allowlist of language servers: the flags and the `[lsp]` table of machine.toml.
    let mut lsp_config = config.lsp.clone();
    lsp_config.programs.extend(config.machine.lsp.programs.iter().cloned());
    let lsp_host = LspHost::new(worktrees.clone(), lsp_config, log.clone());
    let shell_host = ShellHost::new(agent.clone(), worktrees.clone(), log.clone());
    let agent_host: Option<Arc<AgentHost>> = {
        let group = membership.clone();
        let agents_log = log.clone();
        host_config(&config.name, &config.machine, &config.group_dir.work_dir(), Arc::new(move || group.snapshot()))
            .map(|mut host| {
                host.log = Arc::new(move |line| agents_log.say(line));
                AgentHost::start(host)
            })
    };
    // Where the other nodes are: peers.txt and the peer list on the remote fill `peers` (below);
    // addresses learned from the pairing (peers.known) and from the hello of other nodes are kept
    // next to them. A device list that came in by hello is merged into the live state and saved.
    let peers = PeerBook::new(config.group_dir.read_peers()?);
    for known in config.group_dir.read_known() {
        if known.device != me && loaded.state.admits(&known.device) {
            peers.learn(known, false);
        }
    }
    let group_link = {
        let live = shared_state.clone();
        let dir = GroupDir::new(config.group_dir.path());
        let log = log.clone();
        let on_disk = membership.clone();
        GroupLink::new(membership.clone()).on_change(move |state| {
            // What another process wrote meanwhile (`taco-node group remove`, a pairing in the editor)
            // is taken in first, so that saving the merged list does not write over it.
            let mut state = state.clone();
            if let Ok(bytes) = std::fs::read(dir.path().join("group.state"))
                && let Ok(disk) = taco_identity::GroupState::from_bytes(&bytes)
                && state.merge(&disk).is_ok()
            {
                let _ = on_disk.merge(&disk);
            }
            let _ = live.write().unwrap_or_else(|e| e.into_inner()).merge(&state);
            match dir.save_state(&state) {
                Ok(()) => log.say("group.state: a device list from another node was taken over"),
                Err(e) => log.say(format!("group.state: not saved: {e}")),
            }
        })
    };
    // The name of this device in the group: its own signed record (taco_identity::NameRecord), applied
    // here and carried to the others by the hello. A device can only rename itself.
    let announce_name: RenameFn = {
        let membership = membership.clone();
        let live = shared_state.clone();
        let dir = GroupDir::new(config.group_dir.path());
        let key = taco_identity::DeviceKey::from_secret_bytes(device_secret);
        let log = log.clone();
        Arc::new(move |name: &str| {
            let changed = membership
                .update(|s| s.rename_self(&key, name, taco_pair::identity::unix_now()))
                .map_err(|e| e.to_string())?;
            if changed {
                let state = membership.snapshot();
                let _ = live.write().unwrap_or_else(|e| e.into_inner()).merge(&state);
                dir.save_state(&state).map_err(|e| e.to_string())?;
                log.say(format!("this device is called `{}` in the group now", taco_identity::clean_name(name)));
            }
            Ok(changed)
        })
    };
    if let Err(e) = announce_name(&config.name) {
        log.say(format!("device name: {e}"));
    }
    // "Rename this device": announced, and kept in machine.toml so the next start uses it too.
    let rename: RenameFn = {
        let announce = announce_name.clone();
        let machine_path = config.group_dir.machine_settings_path();
        Arc::new(move |name: &str| {
            let name = taco_identity::clean_name(name);
            if name.is_empty() {
                return Err("the name is empty".to_owned());
            }
            let text = std::fs::read_to_string(&machine_path).unwrap_or_default();
            std::fs::write(&machine_path, MachineSettings::with_device_name(&text, &name))
                .map_err(|e| format!("{}: {e}", machine_path.display()))?;
            announce(&name)
        })
    };
    let service = ContractService::new(agent.clone(), cache.clone(), awards_tx.clone(), reports_tx.clone())
        .with_outputs(outputs_tx)
        .with_cancels(cancels_tx)
        .with_introductions(peers.clone(), group_link.clone())
        .with_pace(pace.clone());
    let mut server = node
        .serve(membership.clone())
        .service(NODE_ALPN, Compressed(Logged::new("node", service)))
        .service(LSP_ALPN, Compressed(Logged::new("lsp", lsp_host.clone())))
        .service(SHELL_ALPN, Compressed(Logged::new("shell", shell_host.clone())));
    if let Some(host) = &agent_host {
        log.say("hosting agents for the group (taco/agents/1)");
        server = server.service(AGENTS_ALPN, Compressed(Logged::new("agents", AgentService(host.clone()))));
    }
    if let Some(web) = &config.web {
        let cx = crate::web::AttachContext {
            group_dir: &config.group_dir,
            group_key: loaded.group_key.as_ref().map(|k| taco_identity::GroupKey::from_secret_bytes(k.secret_bytes())),
            device: taco_identity::DeviceKey::from_secret_bytes(device_secret),
            membership: membership.clone(),
            me,
            addr: addr.clone(),
            log: &log,
        };
        server = crate::web::attach(server, web, cx)?;
    }
    let _server = server.spawn();
    let wire: Wire = Reconnecting::new(
        Compressed(Logged::new("node", node.transport(NODE_ALPN, config.paths))),
        2,
        Duration::from_millis(100),
    );
    let lsp_wire: Arc<Wire> = Arc::new(Reconnecting::new(
        Compressed(Logged::new("lsp", node.transport(LSP_ALPN, config.paths))),
        2,
        Duration::from_millis(100),
    ));
    let shell_wire: Arc<Wire> = Arc::new(Reconnecting::new(
        Compressed(Logged::new("shell", node.transport(SHELL_ALPN, config.paths))),
        2,
        Duration::from_millis(100),
    ));
    let agents_wire: Arc<Wire> = Arc::new(Reconnecting::new(
        Compressed(Logged::new("agents", node.transport(AGENTS_ALPN, config.paths))),
        2,
        Duration::from_millis(100),
    ));
    let net =
        ContractNet::new(me, agent.clone(), wire, peers.clone(), cache.clone(), awards_tx, Duration::from_secs(3))
            .with_pace(pace.clone());
    {
        // The address is asked for at every hello: the relay may come up after the wait at the start.
        let (node, first) = (node.clone(), addr.clone());
        net.introduce_with(move || node.current_addr(&first), group_link);
    }
    let known_book = peers.clone();
    pace.boost(taco_net::presence::BOOST);
    let _gossip = net.spawn_paced_gossip();
    // "Remove from group": a revocation signed by this device and a new group key, in one step
    // (`GroupState::remove_device`). The server closes the removed device's connections and the
    // watch below spreads the list and the new key (see `membership_watch`).
    let remove: RemoveFn = {
        let membership = membership.clone();
        let live = shared_state.clone();
        let dir = GroupDir::new(config.group_dir.path());
        let key = taco_identity::DeviceKey::from_secret_bytes(device_secret);
        let log = log.clone();
        Arc::new(move |device: &str| {
            let target: DeviceId = device.trim().parse().map_err(|_| format!("`{device}` is not a device id"))?;
            if target == me {
                return Err("this device cannot remove itself; use Leave this group".to_owned());
            }
            let name = membership.snapshot().name_of(&target).unwrap_or_else(|| target.short());
            let held = held_group_secret.map(taco_identity::GroupKey::from_secret_bytes);
            let epoch = membership
                .update(|s| {
                    // A device removed already is named as such even when this one has no key.
                    if s.is_revoked(&target) && s.list().is_ok_and(|l| l.devices.iter().any(|d| d.id == target)) {
                        return Err(taco_identity::IdentityError::Revoked);
                    }
                    let group_key =
                        s.group_key(&key, held.as_ref()).ok_or(taco_identity::IdentityError::NotCurrentKey)?;
                    s.remove_device(&key, &group_key, target, taco_pair::identity::unix_now()).map(|_| s.key_epoch())
                })
                .map_err(|e| match e {
                    taco_identity::IdentityError::Revoked => format!("{name} was removed from the group already"),
                    taco_identity::IdentityError::NotMember => {
                        format!("{} is not a device of this group", target.short())
                    }
                    taco_identity::IdentityError::NotCurrentKey => crate::groupdir::NO_KEY_TO_REMOVE.to_owned(),
                    other => other.to_string(),
                })?;
            let state = membership.snapshot();
            let _ = live.write().unwrap_or_else(|e| e.into_inner()).merge(&state);
            dir.save_state(&state).map_err(|e| format!("the removal was not saved: {e}"))?;
            log.say(format!(
                "removed `{name}` ({}) from the group; the group key was replaced (epoch {epoch})",
                target.short()
            ));
            Ok(name)
        })
    };
    let _membership_watch = membership_watch(&membership, &cache, &pace, &log);
    let _key_watch = key_watch(
        &membership,
        &shared_state,
        GroupDir::new(config.group_dir.path()),
        device_secret,
        held_group_secret,
        &log,
    );
    let (announce_tx, mut announce_rx) = mpsc::unbounded_channel::<AnnounceRequest>();
    let output_now: Arc<Mutex<OutputSink>> = Arc::new(Mutex::new(config.output.clone()));
    let running: Arc<Mutex<BTreeMap<TaskId, RunningTask>>> = Arc::default();
    if let Some(ready) = ready {
        let _ = ready.send(Arc::new(NodeHandles {
            name: config.name.clone(),
            device: me,
            group: group_id.to_string(),
            agent: agent.clone(),
            cache: cache.clone(),
            membership: membership.clone(),
            rename,
            remove,
            peers,
            net: net.clone(),
            lsp_wire,
            lsp_host: lsp_host.clone(),
            shell_wire,
            shell_host: shell_host.clone(),
            agent_host: agent_host.clone(),
            agents_wire,
            running: running.clone(),
            log: log.clone(),
            announce_tx,
            session_remote: config.session_remote.clone(),
            runtime: tokio::runtime::Handle::current(),
            dials: node.dials(),
            network: node.clone(),
            activity: activity.clone(),
        }));
    }

    // Peers: the signed list on the remote (every node publishes its address there) plus
    // peers.txt, which is read every second and wins for a device that is in both.
    let peers_remote_url = config.peers_remote.clone().or_else(|| config.session_remote.clone());
    let remote_peers: Option<Arc<PeerRemote>> = match &peers_remote_url {
        Some(url) => {
            match PeerRemote::new(url, config.session_token.as_deref(), &config.group_dir.peers_git_dir(), &group_id) {
                Ok(r) => Some(Arc::new(r)),
                Err(e) => {
                    log.say(format!("peer list: {e}"));
                    None
                }
            }
        }
        None => None,
    };
    let reload = {
        let log = log.clone();
        let net = net.clone();
        let group_dir = GroupDir::new(config.group_dir.path());
        let live_membership = membership.clone();
        let live_state = shared_state.clone();
        let poll = config.peers_poll;
        let (own_node, first_addr) = (node.clone(), addr.clone());
        tokio::spawn(async move {
            let mut last_known: Vec<PeerAddr> = Vec::new();
            let mut last_own = first_addr.clone();
            let mut from_remote: Vec<PeerAddr> = Vec::new();
            let mut last_poll = None::<std::time::Instant>;
            let mut last_publish = None::<std::time::Instant>;
            // The device list the last publish was encrypted for.
            let mut published_for: Option<Vec<u8>> = None;
            let mut state_file = StateFile::default();
            loop {
                if let Some(remote) = &remote_peers {
                    // The device list as it is now, not as it was at the start: the blob is encrypted to the
                    // devices it admits, so a device removed meanwhile cannot read what is written after.
                    if live_membership.snapshot().to_bytes().ok() != published_for {
                        last_publish = None;
                    }
                    if last_publish.is_none_or(|t| t.elapsed() >= Duration::from_secs(120)) {
                        last_publish = Some(std::time::Instant::now());
                        let state = live_membership.snapshot();
                        published_for = state.to_bytes().ok();
                        let (remote, own) = (remote.clone(), last_own.clone());
                        let result = tokio::task::spawn_blocking(move || {
                            let key = taco_identity::DeviceKey::from_secret_bytes(device_secret);
                            remote.publish(&key, &state, own, unix_secs())
                        })
                        .await;
                        match result {
                            Ok(Ok(())) => log.say("peer list: published this node's address"),
                            Ok(Err(e)) => {
                                log.say(format!("peer list: not published: {e}"));
                                last_publish = Some(std::time::Instant::now() - Duration::from_secs(115));
                            }
                            Err(e) => log.say(format!("peer list: {e}")),
                        }
                    }
                    if last_poll.is_none_or(|t| t.elapsed() >= poll) {
                        last_poll = Some(std::time::Instant::now());
                        let (remote, state) = (remote.clone(), live_membership.snapshot());
                        match tokio::task::spawn_blocking(move || {
                            remote.peers(&taco_identity::DeviceKey::from_secret_bytes(device_secret), &state)
                        })
                        .await
                        {
                            Ok(Ok(list)) => {
                                let list: Vec<PeerAddr> = list.into_iter().filter(|p| p.device != me).collect();
                                if list != from_remote {
                                    log.say(format!("peer list: {} other node(s) on the remote", list.len()));
                                }
                                from_remote = list;
                            }
                            Ok(Err(e)) => {
                                log.say(format!("peer list: {e}"));
                                // A failed read (a dropped ssh connection) is tried again soon.
                                last_poll = Some(std::time::Instant::now() - poll + Duration::from_secs(1));
                            }
                            Err(e) => log.say(format!("peer list: {e}")),
                        }
                    }
                }
                // A device paired by the editor or by hand is written to group.state by someone else.
                if let Some((next, loud)) = state_file.changed(&group_dir) {
                    let merged = live_membership.merge(&next).is_ok()
                        && live_state.write().unwrap_or_else(|e| e.into_inner()).merge(&next).is_ok();
                    if loud || !merged {
                        log.say(if merged {
                            "group.state changed on disk: taken over"
                        } else {
                            "group.state changed on disk but does not belong to this group: ignored"
                        });
                    }
                }
                match group_dir.read_peers() {
                    Ok(file) => net.set_peers(merge_peers(from_remote.clone(), file)),
                    Err(e) => log.say(format!("peers.txt: {e}")),
                }
                // This node's own address: the file that introduces a device that pairs with this one
                // (self.addr) and the record in the peer list follow the relay and the IP addresses
                // as the endpoint learns them, instead of staying as they were at the start.
                let own_now = own_node.current_addr(&last_own);
                if own_now != last_own {
                    match group_dir.write_self_addr(&own_now) {
                        Ok(()) => {
                            log.say(format!("own address changed: {}", peer_line(&own_now)));
                            last_own = own_now;
                            // The new address goes to the peer list at the next turn.
                            last_publish = None;
                        }
                        Err(e) => log.say(format!("self.addr: {e}")),
                    }
                }
                // Where the other nodes were reached, for the next start of this node and for the
                // introduction of a device that pairs with this one (peers.known).
                let current: Vec<PeerAddr> = known_book
                    .all()
                    .into_iter()
                    .filter(|p| p.device != me && live_membership.admits(&p.device))
                    .collect();
                if current != last_known {
                    match group_dir.write_known(&current) {
                        Ok(()) => last_known = current,
                        Err(e) => log.say(format!("peers.known: {e}")),
                    }
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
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
                git_dir: project_git_dir(repo, config.group_dir.session_git_dir()),
                token: config.session_token.clone(),
            };
            let session_log = log.clone();
            Some(SessionHost::start(crypto, cfg, move |line| session_log.say(line))?)
        }
        (Some(_), None) => {
            log.say("session: --session-remote needs --repo");
            None
        }
        _ => None,
    };

    // Awarded tasks run here, in the warm worktree of their project, on their snapshot.
    let executor =
        Executor::with_options(NodeId::new(&config.name), cores, worktrees, config.cancel_grace, sccache_on_path());
    let cancel_loop = {
        let log = log.clone();
        let executor = executor.clone();
        tokio::spawn(async move {
            while let Some(task) = cancels_rx.recv().await {
                log.say(format!("cancel requested for {task}"));
                executor.cancel(task);
            }
        })
    };
    let run_loop = {
        let log = log.clone();
        let running = running.clone();
        let net = net.clone();
        let agent = agent.clone();
        let executor = executor.clone();
        let sink: OutputSink = {
            let current = output_now.clone();
            Arc::new(move |bytes| {
                let sink = lock(&current).clone();
                sink(bytes);
            })
        };
        let reports_tx = reports_tx.clone();
        let name = NodeId::new(&config.name);
        tokio::spawn(async move {
            while let Some(Awarded { task, from }) = awards_rx.recv().await {
                let (net, agent, executor, sink, reports_tx, name) =
                    (net.clone(), agent.clone(), executor.clone(), sink.clone(), reports_tx.clone(), name.clone());
                let (log, running) = (log.clone(), running.clone());
                tokio::spawn(async move {
                    lock(&running).insert(
                        task.id,
                        RunningTask {
                            id: task.id,
                            kind: task.kind,
                            project: task.project.clone(),
                            command: format!("{} {}", task.command.program, task.command.args.join(" ")),
                            from,
                            why_here: why_here_of(&lock(&agent), &task),
                            started: std::time::Instant::now(),
                        },
                    );
                    log.say(format!(
                        "running {} ({}) on {}: {} {}",
                        task.id,
                        task.kind,
                        &task.snapshot.0[..task.snapshot.0.len().min(12)],
                        task.command.program,
                        task.command.args.join(" ")
                    ));
                    let local = from == me;
                    let (chunks_tx, chunks_rx) = mpsc::unbounded_channel::<Vec<u8>>();
                    let forwarder = (!local).then(|| {
                        tokio::spawn(forward_output(
                            net.clone(),
                            executor.clone(),
                            from,
                            task.id,
                            name.clone(),
                            chunks_rx,
                            log.clone(),
                        ))
                    });
                    let task_for_run = task.clone();
                    let report = tokio::task::spawn_blocking(move || {
                        let mut emit = |bytes: &[u8]| {
                            if local {
                                sink(bytes);
                            } else {
                                let _ = chunks_tx.send(bytes.to_vec());
                            }
                        };
                        executor.run(&task_for_run, &mut emit)
                    })
                    .await;
                    // Every chunk is out before the report goes.
                    if let Some(f) = forwarder {
                        let _ = f.await;
                    }
                    let report = report.unwrap_or_else(|e| TaskReport {
                        task: task.id,
                        node: name.clone(),
                        kind: task.kind,
                        elapsed_ms: 0,
                        exit_code: -1,
                        tail: format!("the task thread failed: {e}"),
                        cancelled: false,
                        warm: false,
                        cores: 0,
                    });
                    lock(&agent).finish(&task, report.exit_code == 0);
                    lock(&running).remove(&task.id);
                    log.say(format!(
                        "finished {} with exit code {} in {} ms{}",
                        task.id,
                        report.exit_code,
                        report.elapsed_ms,
                        if report.cancelled { " (cancelled)" } else { "" }
                    ));
                    if local {
                        let _ = reports_tx.send(report);
                    } else if let Err(e) = net.report(&from, report).await {
                        log.say(format!("could not report {} to {}: {e}", task.id, from.short()));
                    }
                });
            }
        })
    };

    let session_handle = session.as_ref().map(SessionHost::handle);
    let cancel_announced = Notify::new();
    let announcing = async {
        let ctx = Announcer {
            config: &config,
            group: group_id.to_string(),
            net: &net,
            executor: &executor,
            session: session_handle,
        };
        let Some(spec) = &config.announce else {
            // No announcement of its own: serve the ones the hosting code asks for, one at a time.
            while let Some(request) = announce_rx.recv().await {
                let AnnounceRequest { spec, events, cancel } = request;
                // A node that runs the task itself writes its output to the shared sink.
                let sink: OutputSink = {
                    let events = events.clone();
                    Arc::new(move |bytes| {
                        let _ = events.send(LaunchEvent::Output(bytes.to_vec()));
                    })
                };
                *lock(&output_now) = sink.clone();
                let placed = {
                    let events = events.clone();
                    move |node: Option<String>, why_here: String| {
                        let _ = events.send(LaunchEvent::Placed { node, why_here });
                    }
                };
                let hooks = Hooks { output: &sink, cancel: &cancel, placed: &placed };
                let started = std::time::Instant::now();
                let active = activity.begin("announced task");
                let finished = ctx.announce(&spec, &mut reports_rx, &mut outputs_rx, &hooks).await;
                drop(active);
                *lock(&output_now) = config.output.clone();
                let _ = events.send(LaunchEvent::Done(report_of(finished, started.elapsed())));
            }
            return std::future::pending::<Option<Finished>>().await;
        };
        let placed = |_: Option<String>, _: String| {};
        let hooks = Hooks { output: &config.output, cancel: &cancel_announced, placed: &placed };
        let finished = ctx.announce(spec, &mut reports_rx, &mut outputs_rx, &hooks).await;
        if !config.exit_when_done {
            std::future::pending::<()>().await;
        }
        finished
    };
    tokio::pin!(announcing);
    tokio::pin!(shutdown);

    let finished = tokio::select! {
        () = &mut shutdown => {
            if config.announce.is_some() {
                log.say("interrupted: cancelling the announced task");
                cancel_announced.notify_one();
                let wait = config.cancel_grace + Duration::from_secs(15);
                tokio::time::timeout(wait, &mut announcing).await.unwrap_or(None)
            } else {
                log.say("shutting down");
                None
            }
        }
        finished = &mut announcing => {
            log.say("announced task has ended");
            finished
        }
    };

    reload.abort();
    lsp_host.stop_all();
    shell_host.stop_all();
    if let Some(host) = &agent_host {
        host.shutdown();
    }
    cancel_loop.abort();
    run_loop.abort();
    if let Some(session) = session {
        // Joins the session thread, which releases the lease.
        let _ = tokio::task::spawn_blocking(move || session.stop()).await;
    }
    node.close().await;
    Ok(finished)
}

/// Puts the chunks of one task's output in order: a number seen before is a repeat (the node sent
/// it again because it never got the acknowledgement) and is dropped. Another node starts at 0.
#[derive(Default)]
struct OutputOrder {
    node: Option<NodeId>,
    next: u64,
}

impl OutputOrder {
    /// Whether the chunk is new and should be shown.
    fn accept(&mut self, chunk: &TaskOutput, log: &Logger) -> bool {
        if self.node.as_ref() != Some(&chunk.node) {
            self.node = Some(chunk.node.clone());
            self.next = 0;
        }
        if chunk.seq < self.next {
            return false;
        }
        if chunk.seq > self.next {
            log.say(format!("output: {} chunk(s) lost before number {}", chunk.seq - self.next, chunk.seq));
        }
        self.next = chunk.seq + 1;
        true
    }
}

/// What to look up to find the snapshot of an announcement.
struct SnapshotRequest {
    snapshot: Option<String>,
    remote: Option<String>,
    token: Option<String>,
    refname: Option<String>,
    group: String,
    repo: PathBuf,
}

/// The commit id to run on and where nodes fetch it from.
fn resolve_snapshot(req: SnapshotRequest) -> Result<(String, Option<SnapshotSource>), String> {
    let source = |refname: Option<String>| req.remote.clone().map(|remote| SnapshotSource { remote, refname });
    match req.snapshot.as_deref() {
        None => {
            let head = git_line(&req.repo, &["rev-parse", "HEAD"]).ok_or("cannot read HEAD of --repo")?;
            Ok((head, source(None)))
        }
        Some("wip") => {
            let remote = req.remote.clone().ok_or("`wip` needs a remote (--remote or --session-remote)")?;
            let branch = git_line(&req.repo, &["rev-parse", "--abbrev-ref", "HEAD"])
                .filter(|b| b != "HEAD")
                .unwrap_or_else(|| "detached".into());
            let refname = format!("refs/taco/{}/wip/{branch}", req.group);
            let tip = remote_ref(&remote, &refname, req.token.as_deref())?
                .ok_or_else(|| format!("{refname} does not exist on the remote: no snapshot has been pushed"))?;
            Ok((tip, source(Some(refname))))
        }
        Some(commit) => Ok((commit.to_owned(), source(req.refname.clone()))),
    }
}

/// What the caller of one announcement wants to see and do: the output, Ctrl+C and the place.
struct Hooks<'a> {
    output: &'a OutputSink,
    cancel: &'a Notify,
    /// Called when a node was chosen, and again when the task was announced again.
    placed: &'a (dyn Fn(Option<String>, String) + Send + Sync),
}

fn node_of(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Awarded(n) => Some(n.0.clone()),
        _ => None,
    }
}

/// The announcing side of one run.
struct Announcer<'a> {
    config: &'a RunConfig,
    group: String,
    net: &'a ContractNet<Wire>,
    executor: &'a Arc<Executor>,
    /// The session of the announcing device, to snapshot the working state for `wip`.
    session: Option<SessionHandle>,
}

impl Announcer<'_> {
    async fn announce(
        &self,
        spec: &Announce,
        reports: &mut mpsc::UnboundedReceiver<TaskReport>,
        outputs: &mut mpsc::UnboundedReceiver<TaskOutput>,
        hooks: &Hooks<'_>,
    ) -> Option<Finished> {
        let (config, net) = (self.config, self.net);
        let log = &config.log;
        let wait = {
            let net = net.clone();
            let expect = spec.expect_members;
            let wait_for = spec.wait;
            tokio::task::spawn_blocking(move || {
                let deadline = std::time::Instant::now() + wait_for;
                // Members heard by gossip are only callable once their address is known as well.
                while (net.members().len() < expect || net.peer_count() + 1 < expect)
                    && std::time::Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(100));
                }
                net.members().len()
            })
        };
        let seen = wait.await.unwrap_or(0);
        log.say(format!("{seen} node(s) in the gossip list"));

        let repo = spec.repo.clone().or_else(|| config.repo.clone()).unwrap_or_else(|| PathBuf::from("."));
        let policy = match std::fs::read_to_string(repo.join(".taco/policy.toml")) {
            Ok(text) => ProjectPolicy::from_toml(&text).unwrap_or_else(|e| {
                log.say(format!("policy.toml ignored: {e}"));
                ProjectPolicy::default()
            }),
            Err(_) => ProjectPolicy::default(),
        };
        if spec.snapshot.as_deref() == Some("wip")
            && let Some(session) = self.session.clone()
        {
            // The working state, unsaved buffers included, goes to the remote as a snapshot first.
            match tokio::task::spawn_blocking(move || session.snapshot_now()).await {
                Ok(Ok(Some(commit))) => log.say(format!("session snapshot {} pushed", &commit[..commit.len().min(12)])),
                Ok(Ok(None)) => log.say("session: nothing changed since the last snapshot"),
                Ok(Err(e)) => log.say(format!("session snapshot failed: {e}")),
                Err(e) => log.say(format!("the session thread failed: {e}")),
            }
        }
        let request = SnapshotRequest {
            snapshot: spec.snapshot.clone(),
            remote: spec.remote.clone().or_else(|| config.session_remote.clone()),
            token: spec.token.clone().or_else(|| config.session_token.clone()),
            refname: spec.snapshot_ref.clone(),
            group: self.group.clone(),
            repo: repo.clone(),
        };
        let resolved = tokio::task::spawn_blocking(move || resolve_snapshot(request)).await;
        let (snapshot, source) = match resolved {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                log.say(format!("cannot determine the snapshot: {e}"));
                return Some(Finished {
                    why_here: format!("no snapshot: {e}\n"),
                    report: None,
                    snapshot: String::new(),
                });
            }
            Err(e) => {
                log.say(format!("the snapshot thread failed: {e}"));
                return None;
            }
        };
        if source.is_none() {
            log.say("warning: no remote for the snapshot; a node must already have it");
        }
        log.say(format!("snapshot {}", &snapshot[..snapshot.len().min(12)]));
        let args: Vec<&str> = spec.args.iter().map(String::as_str).collect();
        let mut command = Command::new(&spec.program, &args);
        command.env = spec.env.clone();
        command.cwd = spec.cwd.clone();
        let mut task = Task::new(now_millis(), &spec.project, &snapshot, spec.kind, command);
        if let Some(source) = source {
            task = task.with_source(source);
        }
        let task_id = task.id;

        let history_path = config.group_dir.history_path();
        let mut history = std::fs::read_to_string(&history_path).map(|t| History::from_text(&t)).unwrap_or_default();
        let scheduler = Arc::new(Mutex::new(Scheduler::new(net.clone(), spec.profile.clone())));
        match history.estimate(&spec.project, spec.kind) {
            Some(e) => {
                log.say(format!(
                    "estimate from {} earlier run(s): {:.0} s warm on the reference machine, cold {:.1}x",
                    e.samples, e.baseline_secs, e.cold_factor
                ));
                let mut s = lock(&scheduler);
                s.hints.baseline_secs = e.baseline_secs;
                s.hints.cold_factor = Some(e.cold_factor);
            }
            None => log.say("no earlier runs of this project: default estimate"),
        }
        if let Some(pin) = &spec.pin {
            lock(&scheduler).pins.add(Pin { project: None, kind: None, node: NodeId::new(pin) });
        }
        let placement = {
            let scheduler = scheduler.clone();
            let task = task.clone();
            tokio::task::spawn_blocking(move || lock(&scheduler).place(&task, &policy, None)).await
        };
        let Ok(placement) = placement else {
            log.say("the scheduler thread failed");
            return None;
        };
        let mut why_here = format!("{}{}\n", placement.why.render(), placement.message());
        log.say("--- why here ---");
        log.say(&why_here);
        (hooks.placed)(node_of(&placement.outcome), why_here.clone());
        if !matches!(placement.outcome, Outcome::Awarded(_)) {
            return Some(Finished { why_here, report: None, snapshot });
        }

        // Output arrives while the task runs. A node that stops answering loses its tasks to the
        // next round. Ctrl+C from the user is passed to the node that runs the task.
        let output = hooks.output;
        let mut cancel_sent = false;
        let mut stream = OutputOrder::default();
        loop {
            tokio::select! {
                Some(chunk) = outputs.recv() => {
                    if chunk.task == task_id && stream.accept(&chunk, log) {
                        output(&chunk.bytes);
                    }
                }
                report = reports.recv() => {
                    let report = report?;
                    if report.task == task_id {
                        // The node sent every chunk before the report, and each chunk was queued
                        // before its call was answered, so what is queued now is all of it.
                        while let Ok(chunk) = outputs.try_recv() {
                            if chunk.task == task_id && stream.accept(&chunk, log) {
                                output(&chunk.bytes);
                            }
                        }
                        lock(&scheduler).finished(task_id);
                        log.say(format!(
                            "{} ran on {}: exit code {} in {} ms{}",
                            report.task,
                            report.node,
                            report.exit_code,
                            report.elapsed_ms,
                            if report.cancelled { " (cancelled)" } else { "" }
                        ));
                        if report.exit_code == 0 && !report.cancelled {
                            history.record(
                                &spec.project,
                                spec.kind,
                                report.warm,
                                report.cores,
                                report.elapsed_ms as f64 / 1000.0,
                            );
                            if let Err(e) = std::fs::write(&history_path, history.to_text()) {
                                log.say(format!("history not saved: {e}"));
                            }
                        }
                        return Some(Finished { why_here, report: Some(report), snapshot });
                    }
                }
                () = hooks.cancel.notified(), if !cancel_sent => {
                    cancel_sent = true;
                    let node = lock(&scheduler).node_of(task_id).cloned();
                    match node {
                        Some(node) if node.0 == config.name => self.executor.cancel(task_id),
                        Some(node) => {
                            log.say(format!("asking {node} to cancel {task_id}"));
                            if let Err(e) = net.cancel(&node, task_id).await {
                                log.say(format!("could not reach {node}: {e}"));
                            }
                        }
                        None => log.say("no node holds the task"),
                    }
                }
                () = tokio::time::sleep(Duration::from_secs(1)) => {
                    let scheduler = scheduler.clone();
                    let again =
                        tokio::task::spawn_blocking(move || lock(&scheduler).reap()).await.unwrap_or_default();
                    for p in again {
                        let text = format!("{}{}\n", p.why.render(), p.message());
                        log.say("--- announced again (a node disappeared) ---");
                        log.say(&text);
                        why_here.push_str("--- announced again (a node disappeared) ---\n");
                        why_here.push_str(&text);
                        (hooks.placed)(node_of(&p.outcome), why_here.clone());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(node: &str, seq: u64) -> TaskOutput {
        TaskOutput { task: TaskId(1), node: NodeId::new(node), seq, bytes: vec![b'x'] }
    }

    #[test]
    fn a_repeated_chunk_is_dropped_and_a_new_node_starts_over() {
        let mut order = OutputOrder::default();
        let log = Logger::silent();
        assert!(order.accept(&chunk("b", 0), &log));
        assert!(order.accept(&chunk("b", 1), &log));
        assert!(!order.accept(&chunk("b", 1), &log), "sent again after a lost acknowledgement");
        assert!(!order.accept(&chunk("b", 0), &log));
        assert!(order.accept(&chunk("b", 2), &log));
        // A gap is shown anyway: later output is worth more than waiting for the lost one.
        assert!(order.accept(&chunk("b", 5), &log));
        // The task was announced again and another node runs it from the start.
        assert!(order.accept(&chunk("c", 0), &log));
        assert!(!order.accept(&chunk("c", 0), &log));
    }

    #[test]
    fn peers_in_the_file_win_over_the_remote_list() {
        let a = taco_identity::DeviceKey::generate().id();
        let b = taco_identity::DeviceKey::generate().id();
        let on_remote = PeerAddr::from_hints(a, &["addr=10.0.0.1:1".into()]);
        let in_file = PeerAddr::from_hints(a, &["addr=10.0.0.2:2".into()]);
        let only_remote = PeerAddr::from_hints(b, &["addr=10.0.0.3:3".into()]);
        let merged = merge_peers(vec![on_remote, only_remote.clone()], vec![in_file.clone()]);
        assert_eq!(merged.len(), 2);
        assert!(merged.contains(&in_file) && merged.contains(&only_remote));
    }
}

/// Stops a task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Follows the device list, however it changed (removed here, written to `group.state` by
/// `taco-node group remove`, merged from another node): what gossip said about a device the group
/// no longer admits is forgotten, so that no task or language server is placed on it and the
/// panel does not list it, and the gossip is quick for a while, so that the hello carries the new
/// list to the other devices within seconds and not at the next idle round.
fn membership_watch(
    membership: &Membership,
    cache: &Arc<GossipCache>,
    pace: &Arc<Pace>,
    log: &crate::log::Logger,
) -> AbortOnDrop {
    let (membership, cache, pace, log) = (membership.clone(), cache.clone(), pace.clone(), log.clone());
    let mut changes = membership.changes();
    AbortOnDrop(tokio::spawn(async move {
        while changes.changed().await.is_ok() {
            for heard in cache.entries() {
                if !membership.admits(&heard.device) {
                    cache.forget(&heard.device);
                    log.say(format!("group: {} is not in the group any more", heard.device.short()));
                }
            }
            pace.boost(taco_net::presence::BOOST);
        }
    }))
}

/// Follows the group key. A state taken over from another device can bring a new key (a rotation):
/// the log says so and whether this device's share opens. When a device of the list is out but no
/// rotation of the chain removed it (the device a losing rotation removed, or a revocation from a node
/// of an earlier version), this device rotates once more, saves the state and lets the hello carry it
/// (`GroupState::follow_up`); other devices may do the same at once, and their rotations meet in a merge.
/// A competing rotation that removed this group's signer and was refused is logged once.
fn key_watch(
    membership: &Membership,
    live: &Arc<std::sync::RwLock<taco_identity::GroupState>>,
    dir: GroupDir,
    device_secret: [u8; 32],
    held_group_secret: Option<[u8; 32]>,
    log: &crate::log::Logger,
) -> AbortOnDrop {
    let (membership, live, log) = (membership.clone(), live.clone(), log.clone());
    let mut changes = membership.changes();
    AbortOnDrop(tokio::spawn(async move {
        let key = taco_identity::DeviceKey::from_secret_bytes(device_secret);
        let held = held_group_secret.map(taco_identity::GroupKey::from_secret_bytes);
        let mut epoch = membership.snapshot().key_epoch();
        let mut conflict: Option<taco_identity::RotationConflict> = None;
        loop {
            let followed = membership.update(|s| s.follow_up(&key, held.as_ref(), unix_secs()));
            match followed {
                Ok(Some(_)) => {
                    let state = membership.snapshot();
                    let _ = live.write().unwrap_or_else(|e| e.into_inner()).merge(&state);
                    match dir.save_state(&state) {
                        Ok(()) => log.say(format!(
                            "group key: replaced again (epoch {}): a device that is out could still hold the \
                             current key",
                            state.key_epoch()
                        )),
                        Err(e) => log.say(format!("group.state: not saved: {e}")),
                    }
                }
                Ok(None) => {}
                Err(e) => log
                    .say(format!("group key: a device that is out could still hold it, and it was not replaced: {e}")),
            }
            let state = membership.snapshot();
            if state.key_epoch() != epoch {
                epoch = state.key_epoch();
                let opens = state.group_key(&key, held.as_ref()).is_some();
                log.say(if opens {
                    format!("group key: a new key was taken over (epoch {epoch}); this device's share opens")
                } else {
                    format!("group key: a new key was taken over (epoch {epoch}); this device has no share of it")
                });
            }
            if state.rotation_conflict() != conflict.as_ref() {
                conflict = state.rotation_conflict().cloned();
                if let Some(c) = &conflict {
                    log.say(format!(
                        "group key: refused a key rotation of epoch {} by {}, which removed {}, the device whose \
                         rotation this device follows; a device that follows the other one has to leave and pair again",
                        c.epoch,
                        c.refused_by.short(),
                        c.kept_by.short()
                    ));
                }
            }
            if changes.changed().await.is_err() {
                break;
            }
        }
    }))
}

/// Watches `group.state` for a copy written by another process (the editor's pairing, `taco-node
/// group remove`). A file that is half written does not parse and is looked at again on the next pass.
#[derive(Default)]
struct StateFile {
    seen: Option<(std::time::SystemTime, u64)>,
}

impl StateFile {
    fn changed(&mut self, dir: &GroupDir) -> Option<(taco_identity::GroupState, bool)> {
        let meta = std::fs::metadata(dir.path().join("group.state")).ok()?;
        let stamp = (meta.modified().ok()?, meta.len());
        if self.seen == Some(stamp) {
            return None;
        }
        let bytes = std::fs::read(dir.path().join("group.state")).ok()?;
        let state = taco_identity::GroupState::from_bytes(&bytes).ok()?;
        let loud = self.seen.is_some();
        self.seen = Some(stamp);
        // The first look is the state this node started with, or a change made right after it.
        Some((state, loud))
    }
}
