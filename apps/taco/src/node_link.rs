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

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use taco_agents::{AgentRequest, AgentResponse, AgentsConnector};
use taco_app::HostPaths;
use taco_node::group::{GroupConnector, GroupView};
use taco_node::launch::{LaunchHandle, LaunchSpec, TaskLauncher};
use taco_node::lsp::{LspConnector, LspStream, LspTarget};
use taco_node::shell::{RemoteTerminal, ShellConnector};
use taco_node_runner::node::Node;

/// How often the app looks for a group that appeared after the start (pairing writes it).
const WATCH: Duration = Duration::from_secs(1);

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
}

struct Started {
    node: Node,
    lsp: Arc<dyn LspConnector>,
    agents: Arc<dyn AgentsConnector>,
    tasks: Arc<dyn TaskLauncher>,
    group: Arc<dyn GroupConnector>,
    shell: Arc<dyn ShellConnector>,
}

impl Lazy {
    fn new(host: &HostPaths) -> Arc<Lazy> {
        let lazy = Arc::new(Lazy { host: host.clone(), started: Mutex::new(None), lifecycle: Mutex::new(()) });
        lazy.try_start();
        let weak = Arc::downgrade(&lazy);
        std::thread::spawn(move || {
            while let Some(lazy) = weak.upgrade() {
                lazy.try_start();
                drop(lazy);
                std::thread::sleep(WATCH);
            }
        });
        lazy
    }

    fn try_start(&self) {
        let _lifecycle = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if self.started.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return;
        }
        // Starting takes a moment and the window asks the connectors while it draws: not under the lock.
        let Some(node) = start_node(&self.host) else { return };
        log::info!("the node of this app runs");
        *self.started.lock().unwrap_or_else(|e| e.into_inner()) = Some(Started {
            lsp: node.lsp_connector(),
            agents: node.agents_connector(),
            tasks: node.launcher(),
            group: node.group_connector(),
            shell: node.shell_connector(),
            node,
        });
    }

    /// Stops the node of this app and removes the membership files of its folder. The connectors
    /// answer "not in a group" from then on, and no node starts again: there is no `group.state`.
    fn leave(&self) -> Result<(), String> {
        let _lifecycle = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        let node = self.started.lock().unwrap_or_else(|e| e.into_inner()).take().map(|s| s.node);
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
        self.started.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(f)
    }
}

const NO_GROUP: &str = "this device is not in a group yet";

/// One of the connectors; the node is kept alive by the `Arc` of `Lazy`.
struct Handle(Arc<Lazy>);

impl LspConnector for Handle {
    fn connect(&self, target: &LspTarget) -> io::Result<LspStream> {
        self.0
            .with(|s| s.lsp.connect(target))
            .unwrap_or_else(|| Err(io::Error::new(io::ErrorKind::NotConnected, NO_GROUP)))
    }
}

impl AgentsConnector for Handle {
    fn nodes(&self) -> Vec<String> {
        self.0.with(|s| s.agents.nodes()).unwrap_or_default()
    }

    fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        self.0.with(|s| s.agents.call(node, request)).unwrap_or_else(|| Err(NO_GROUP.to_owned()))
    }

    fn place(&self, repo: &str) -> Result<String, String> {
        self.0.with(|s| s.agents.place(repo)).unwrap_or_else(|| Err(NO_GROUP.to_owned()))
    }
}

impl ShellConnector for Handle {
    fn open(&self, node: &str, project: &str, rows: u16, cols: u16) -> io::Result<Box<dyn RemoteTerminal>> {
        self.0.with(|s| s.shell.open(node, project, rows, cols)).unwrap_or_else(|| Err(io::Error::other(NO_GROUP)))
    }
}

impl GroupConnector for Handle {
    fn view(&self) -> GroupView {
        self.0.with(|s| s.group.view()).unwrap_or_default()
    }

    fn leave(&self) -> Result<(), String> {
        self.0.leave()
    }

    fn set_foreground(&self, foreground: bool) {
        self.0.with(|s| s.group.set_foreground(foreground));
    }

    fn rename(&self, name: &str) -> Result<(), String> {
        self.0.with(|s| s.group.rename(name)).unwrap_or_else(|| Err(NO_GROUP.to_owned()))
    }
}

impl TaskLauncher for Handle {
    fn place(&self) -> String {
        self.0.with(|s| s.tasks.place()).unwrap_or_else(|| "the group".to_owned())
    }

    fn needs_snapshot(&self) -> bool {
        self.0.with(|s| s.tasks.needs_snapshot()).unwrap_or(true)
    }

    fn launch(&self, spec: LaunchSpec) -> io::Result<LaunchHandle> {
        self.0.with(|s| s.tasks.launch(spec)).unwrap_or_else(|| Err(io::Error::other(NO_GROUP)))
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
    // The home network is enough unless a relay is chosen: the file `relay` in the node's folder, else
    // `network.relay` of the settings (`public`, `none` or the URL of a relay of your own).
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
    config.relay = chosen.unwrap_or(RelayChoice::None);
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
