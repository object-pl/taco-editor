//! The editor's connection to its group: language servers and agents on the other nodes.
//!
//! The app hosts a node of its own (`taco_node_runner::node::Node`) when the app's configuration
//! folder has a group directory in `node/` (`device.key`, `group.state` and `peers.txt`, made
//! with `taco-node` on another device and copied here). The node excludes every kind of work, so
//! the device never takes a task: it is in the group to gossip, to hear the bids of the others and
//! to reach their language servers and agents. The editor gets the node's `LspConnector` and
//! `AgentsConnector`; `lsp.rust = "node:auto"` (the default on Android once there is a connection)
//! picks a node by bidding, and the agents panel lists the agents of every node that hosts any.
//!
//! This is on for every system that has the `node/` folder, and it is the way of the tablet and of
//! a desktop that is not the owner of a tray node. A desktop without the folder returns no
//! connection: it runs rust-analyzer itself, and its own node is the tray process, which owns the
//! device key.
//!
//! On Android the node closes its network while the app is in the background and builds it again when the
//! app returns (`taco_node_runner::suspend`): the relay link of the endpoint cannot be suspended without
//! closing the endpoint. Closing is stopping the node, and returning is starting a new one from the same
//! folder, with the same device key and the same relay settings. The connectors below always go to the node
//! that runs now, so nothing keeps a handle of the closed one; what an action opened on it (a shell, a
//! language server) ends with an error that says the network was closed for the background.

use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use taco_agents::{AgentRequest, AgentResponse, AgentsConnector};
use taco_app::HostPaths;
use taco_node::group::{GroupConnector, GroupView};
use taco_node::launch::{LaunchHandle, LaunchSpec, TaskLauncher};
use taco_node::lsp::{LspConnector, LspStream, LspTarget};
use taco_node::shell::{RemoteTerminal, ShellConnector};
use taco_node_runner::node::Node;
use taco_node_runner::suspend::{SuspendPolicy, Suspender, Verdict};

/// How often the app looks for a group that appeared after the start (pairing writes it), and whether the
/// network is to be closed.
const WATCH: Duration = Duration::from_secs(1);

/// How long an action that needs the node waits for it to come up again after the app returned to the front.
const RESUME_WAIT: Duration = Duration::from_secs(20);

const BACKGROUND_NOTE: &str = "The network is closed while the app is in the background.";
const RESUMING_NOTE: &str = "Connecting to the group...";

/// The node of this app and the connectors it gives. The node starts when the folder `node/` has a
/// group in it, at the start of the app or later, when pairing has written one; a thread looks every
/// second. Until then every connector answers that there is no group yet. The node lives as long as
/// one connector does.
struct Lazy {
    host: HostPaths,
    started: Mutex<Option<Started>>,
    /// Held while the node starts and while the device leaves its group, so that the watcher never
    /// starts a node between the stop and the removal of the files.
    lifecycle: Mutex<()>,
    /// Where the app is (front or background), what it says needs the network, and the rule.
    suspender: Suspender,
    /// The network was closed for the background and the node is not running: the group panel shows
    /// what it showed last. `None` while the node runs or was never started.
    closed: Mutex<Option<GroupView>>,
    /// Wakes the watcher when the app comes back, so that the node is built again at once.
    wake: (Mutex<bool>, Condvar),
    /// The line about what holds the network open was written for this wait already.
    said_waiting: Mutex<bool>,
}

struct Started {
    node: Node,
    lsp: Arc<dyn LspConnector>,
    agents: Arc<dyn AgentsConnector>,
    tasks: Arc<dyn TaskLauncher>,
    group: Arc<dyn GroupConnector>,
    shell: Arc<dyn ShellConnector>,
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Lazy {
    fn new(host: &HostPaths) -> Arc<Lazy> {
        let lazy = Arc::new(Lazy {
            host: host.clone(),
            started: Mutex::new(None),
            lifecycle: Mutex::new(()),
            suspender: Suspender::new(SuspendPolicy::platform_default()),
            closed: Mutex::new(None),
            wake: (Mutex::new(false), Condvar::new()),
            said_waiting: Mutex::new(false),
        });
        lazy.try_start();
        let weak = Arc::downgrade(&lazy);
        std::thread::spawn(move || {
            while let Some(lazy) = weak.upgrade() {
                lazy.try_start();
                lazy.try_close();
                // Woken at once when the app comes back; otherwise the next look is in a second.
                let (flag, signal) = &lazy.wake;
                let mut woken = locked(flag);
                if !*woken {
                    woken = signal.wait_timeout(woken, WATCH).unwrap_or_else(|e| e.into_inner()).0;
                }
                *woken = false;
                drop(woken);
                drop(lazy);
            }
        });
        lazy
    }

    fn try_start(&self) {
        let _lifecycle = locked(&self.lifecycle);
        if locked(&self.started).is_some() {
            return;
        }
        // The network stays closed while the app is in the background; it is built again when the app returns.
        if locked(&self.closed).is_some() && self.in_background().is_some() {
            return;
        }
        // Starting takes a moment and the window asks the connectors while it draws: not under the lock.
        let Some(node) = start_node(&self.host) else { return };
        log::info!("the node of this app runs");
        // A node that starts while the app is in the background (a group joined there) is told so.
        let group = node.group_connector();
        if self.in_background().is_some() {
            group.set_foreground(false);
        }
        *locked(&self.closed) = None;
        *locked(&self.said_waiting) = false;
        *locked(&self.started) = Some(Started {
            lsp: node.lsp_connector(),
            agents: node.agents_connector(),
            tasks: node.launcher(),
            group,
            shell: node.shell_connector(),
            node,
        });
    }

    fn in_background(&self) -> Option<Duration> {
        self.suspender.in_background()
    }

    /// The app went to the background or came back. The node is told; a closed network is built again at
    /// once (the watcher is woken), and the time in the background starts or ends.
    fn set_foreground(&self, foreground: bool) {
        self.suspender.set_foreground(foreground);
        *locked(&self.said_waiting) = false;
        self.with(|s| s.group.set_foreground(foreground));
        if foreground {
            let (flag, signal) = &self.wake;
            *locked(flag) = true;
            signal.notify_all();
        }
    }

    /// Closes the network of the node when the app has been in the background long enough and nothing is
    /// going on (or the wait has run out): the peers are told, the node stops, and `try_start` builds it
    /// again when the app returns.
    fn try_close(&self) {
        let Some(elapsed) = self.in_background() else { return };
        let _lifecycle = locked(&self.lifecycle);
        let (verdict, busy) = self.with(|s| self.suspender.look(Some(&s.node))).unwrap_or((Verdict::Stay, None));
        match verdict {
            Verdict::Stay => return,
            Verdict::Wait => {
                if !std::mem::replace(&mut *locked(&self.said_waiting), true) {
                    log::info!(
                        "the app is in the background; the network stays open while {}",
                        busy.unwrap_or_default()
                    );
                }
                return;
            }
            Verdict::Close => {}
            Verdict::CloseAnyway => log::warn!(
                "the app has been in the background for {} min: the network is closed although {} is still \
                 going on, and it ends with an error",
                elapsed.as_secs() / 60,
                busy.unwrap_or_default()
            ),
        }
        let Some(started) = locked(&self.started).take() else { return };
        // The panel keeps what it showed until the app returns.
        let mut view = started.group.view();
        view.notes.push(BACKGROUND_NOTE.to_owned());
        for device in view.devices.iter_mut().filter(|d| !d.this) {
            device.connecting = false;
            device.failure = None;
        }
        *locked(&self.closed) = Some(view);
        let Started { node, .. } = started;
        match node.close_for_background() {
            Ok(()) => log::info!("the network is closed for the background (the device key stays)"),
            Err(e) => log::error!("closing the network for the background: {e}"),
        }
    }

    /// What the group panel shows while the node is not running: the last view, with a note, and
    /// the other devices as connecting once the app is back in front.
    fn closed_view(&self) -> Option<GroupView> {
        let mut view = locked(&self.closed).clone()?;
        if self.in_background().is_none() {
            view.notes.retain(|n| n != BACKGROUND_NOTE);
            view.notes.push(RESUMING_NOTE.to_owned());
            for device in view.devices.iter_mut().filter(|d| !d.this) {
                device.connecting = true;
                device.online = false;
                device.idle = false;
            }
        }
        Some(view)
    }

    /// Waits for the node after the app came back (for an action on a thread of its own), or says why there is none.
    fn wait_for_node(&self) -> Result<(), String> {
        let deadline = Instant::now() + RESUME_WAIT;
        loop {
            if locked(&self.started).is_some() {
                return Ok(());
            }
            if locked(&self.closed).is_none() {
                return Err(NO_GROUP.to_owned());
            }
            if self.in_background().is_some() {
                return Err(BACKGROUND_NOTE.to_owned());
            }
            if Instant::now() >= deadline {
                return Err("the group did not come back in time".to_owned());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Like [`with`](Self::with) for an action that blocks anyway: it waits for the node while the
    /// network is built again, and says why when it cannot.
    fn with_wait<T>(&self, f: impl FnOnce(&Started) -> T) -> Result<T, String> {
        self.wait_for_node()?;
        self.with(f).ok_or_else(|| NO_GROUP.to_owned())
    }

    /// Stops the node of this app and removes the membership files of its folder. The connectors
    /// answer "not in a group" from then on, and no node starts again: there is no `group.state`.
    fn leave(&self) -> Result<(), String> {
        let _lifecycle = locked(&self.lifecycle);
        let node = locked(&self.started).take().map(|s| s.node);
        *locked(&self.closed) = None;
        let dir = self.host.machine.as_ref().and_then(|m| m.parent()).map(|p| p.join("node"));
        let Some(dir) = dir else { return Err("this device has no folder for its group".to_owned()) };
        let result = taco_node_runner::node::leave_group(&dir, node);
        match &result {
            Ok(()) => log::info!("this device left its group (the device key stays)"),
            Err(e) => log::error!("leaving the group failed: {e}"),
        }
        result
    }

    fn with<T>(&self, f: impl FnOnce(&Started) -> T) -> Option<T> {
        locked(&self.started).as_ref().map(f)
    }
}

const NO_GROUP: &str = "this device is not in a group yet";

fn not_connected(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, why)
}

/// One of the connectors; the node is kept alive by the `Arc` of `Lazy`.
struct Handle(Arc<Lazy>);

impl LspConnector for Handle {
    fn connect(&self, target: &LspTarget) -> io::Result<LspStream> {
        self.0.with_wait(|s| s.lsp.connect(target)).map_err(not_connected)?
    }
}

impl AgentsConnector for Handle {
    fn nodes(&self) -> Vec<String> {
        self.0.with(|s| s.agents.nodes()).unwrap_or_default()
    }

    fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        self.0.with_wait(|s| s.agents.call(node, request))?
    }

    fn place(&self, repo: &str) -> Result<String, String> {
        self.0.with_wait(|s| s.agents.place(repo))?
    }
}

impl ShellConnector for Handle {
    fn open(&self, node: &str, project: &str, rows: u16, cols: u16) -> io::Result<Box<dyn RemoteTerminal>> {
        self.0.with_wait(|s| s.shell.open(node, project, rows, cols)).map_err(not_connected)?
    }
}

impl GroupConnector for Handle {
    fn view(&self) -> GroupView {
        self.0.with(|s| s.group.view()).or_else(|| self.0.closed_view()).unwrap_or_default()
    }

    fn leave(&self) -> Result<(), String> {
        self.0.leave()
    }

    fn set_foreground(&self, foreground: bool) {
        self.0.set_foreground(foreground);
    }

    fn set_busy(&self, reason: Option<String>) {
        self.0.suspender.set_external(reason);
    }

    fn rename(&self, name: &str) -> Result<(), String> {
        self.0.with(|s| s.group.rename(name)).unwrap_or_else(|| Err(NO_GROUP.to_owned()))
    }

    fn remove(&self, lists: &[u8]) -> Result<Vec<String>, String> {
        self.0.with(|s| s.group.remove(lists)).unwrap_or_else(|| Err(NO_GROUP.to_owned()))
    }
}

impl TaskLauncher for Handle {
    fn place(&self) -> String {
        self.0.with(|s| s.tasks.place()).unwrap_or_else(|| "the group".to_owned())
    }

    fn needs_snapshot(&self) -> bool {
        self.0.with(|s| s.tasks.needs_snapshot()).unwrap_or(true)
    }

    fn max_parallel(&self) -> usize {
        self.0.with(|s| s.tasks.max_parallel()).unwrap_or(1)
    }

    /// Called on the window's thread: it does not wait for the network to come up, it says so.
    fn launch(&self, spec: LaunchSpec) -> io::Result<LaunchHandle> {
        match self.0.with(|s| s.tasks.launch(spec)) {
            Some(result) => result,
            None if self.0.in_background().is_some() => Err(not_connected(BACKGROUND_NOTE.to_owned())),
            None if self.0.resuming() => {
                Err(not_connected("Connecting to the group: try again in a moment".to_owned()))
            }
            None => Err(io::Error::other(NO_GROUP)),
        }
    }
}

impl Lazy {
    /// The network was closed and the app is back in front: the node is being built again.
    fn resuming(&self) -> bool {
        locked(&self.closed).is_some() && self.in_background().is_none()
    }
}

/// What a device with a node of its own reaches the group with.
pub struct GroupLink {
    pub lsp: Arc<dyn LspConnector>,
    pub agents: Arc<dyn AgentsConnector>,
    /// Runs tasks on the group.
    pub tasks: Arc<dyn TaskLauncher>,
    /// The devices of the group, for the group panel.
    pub group: Arc<dyn GroupConnector>,
    /// Shells on the other nodes.
    pub shell: Arc<dyn ShellConnector>,
}

/// The connectors of this app. The node behind them starts as soon as there is a group to join.
pub fn connect(host: &HostPaths) -> GroupLink {
    let lazy = Lazy::new(host);
    GroupLink {
        lsp: Arc::new(Handle(lazy.clone())),
        agents: Arc::new(Handle(lazy.clone())),
        tasks: Arc::new(Handle(lazy.clone())),
        group: Arc::new(Handle(lazy.clone())),
        shell: Arc::new(Handle(lazy)),
    }
}

/// Starts the node of this app if its folder has a group.
static FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn start_node(host: &HostPaths) -> Option<Node> {
    use taco_net::RelayChoice;
    use taco_node::caps::FormFactor;
    use taco_node_runner::groupdir::GroupDir;
    use taco_node_runner::log::Logger;
    use taco_node_runner::runner::RunConfig;
    use taco_policy::MachineSettings;

    let dir = host.machine.as_ref()?.parent()?.join("node");
    if !dir.join("device.key").is_file() || !dir.join("group.state").is_file() {
        return None;
    }
    // A name the owner chose (`[device] name` of the node's machine.toml) wins over the system's.
    let own = std::fs::read_to_string(dir.join("machine.toml")).ok().and_then(|t| MachineSettings::from_toml(&t).ok());
    taco_pair::naming::set_chosen(own.and_then(|m| m.device.name));
    let mut config = RunConfig::new(GroupDir::new(&dir), &taco_pair::naming::device_name());
    config.form_factor = if cfg!(target_os = "android") { FormFactor::Tablet } else { FormFactor::Laptop };
    // Nothing runs here for the others: no tasks, no agents, no language servers, no shells.
    config.machine = MachineSettings::from_toml(
        "[[exclude]]\nkind = \"build\"\n[[exclude]]\nkind = \"test\"\n[[exclude]]\nkind = \"format\"\n\
         [[exclude]]\nkind = \"agent\"\n[[exclude]]\nkind = \"lsp\"\n",
    )
    .ok()?;
    // The settings of the group (`group.toml`) and of this machine (`machine.toml`), the machine's winning.
    let read =
        |p: &Option<std::path::PathBuf>| p.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let settings = taco_app::settings::Settings::from_texts(&read(&host.group), &read(&host.machine));
    // The relay: the file `relay` in the node's folder, else `network.relay` of the settings (`public`,
    // `public-nearest`, `none` or the URL of a relay of your own). Without either the public relay is used:
    // a tablet that is not on the home network reaches the other devices only through a relay.
    let chosen = match config.group_dir.relay_setting() {
        Ok(Some(choice)) => Some(choice),
        Ok(None) => settings.network_relay.as_deref().and_then(|text| match RelayChoice::parse(text) {
            Ok(choice) => Some(choice),
            Err(e) => {
                log::error!("network.relay: {e}");
                None
            }
        }),
        Err(e) => {
            log::error!("{}: {e}", dir.display());
            None
        }
    };
    config.relay = chosen.unwrap_or_default();
    // The peer list on the session remote, when the settings name one: the repository is where the devices
    // find each other, so a tablet needs no address typed in.
    if let Some(remote) = settings.session_remote.clone() {
        config.session_token = settings.session_token();
        config.peers_remote = Some(remote);
    }
    match Logger::file(&dir.join("node.log")) {
        Ok(log) => config.log = log,
        Err(e) => log::error!("{}: {e}", dir.display()),
    }
    config.output = Arc::new(|_| {});
    match Node::start(config) {
        Ok(node) => Some(node),
        Err(e) => {
            // The app looks again every second: say it once.
            if !FAILED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                log::error!("the node of this app did not start: {e}");
            }
            None
        }
    }
}
