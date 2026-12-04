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

use std::sync::Arc;

use taco_agents::AgentsConnector;
use taco_app::HostPaths;
use taco_node::launch::{LaunchHandle, LaunchSpec, TaskLauncher};
use taco_node::lsp::{LspConnector, LspStream, LspTarget};
use taco_node_runner::node::Node;

/// The node of this app and the connectors that reach the group through it. Every connector
/// keeps the node alive: dropping the last `Arc` stops it.
struct Link {
    _node: Arc<Node>,
}

struct Lsp {
    _link: Link,
    connector: Arc<dyn LspConnector>,
}

impl LspConnector for Lsp {
    fn connect(&self, target: &LspTarget) -> std::io::Result<LspStream> {
        self.connector.connect(target)
    }
}

struct Agents {
    _link: Link,
    connector: Arc<dyn AgentsConnector>,
}

impl AgentsConnector for Agents {
    fn nodes(&self) -> Vec<String> {
        self.connector.nodes()
    }

    fn call(&self, node: &str, request: &taco_agents::AgentRequest) -> Result<taco_agents::AgentResponse, String> {
        self.connector.call(node, request)
    }

    fn place(&self, repo: &str) -> Result<String, String> {
        self.connector.place(repo)
    }
}

struct Shell {
    _link: Link,
    connector: Arc<dyn taco_node::shell::ShellConnector>,
}

impl taco_node::shell::ShellConnector for Shell {
    fn open(
        &self,
        node: &str,
        project: &str,
        rows: u16,
        cols: u16,
    ) -> std::io::Result<Box<dyn taco_node::shell::RemoteTerminal>> {
        self.connector.open(node, project, rows, cols)
    }
}

struct Group {
    _link: Link,
    connector: Arc<dyn taco_node::group::GroupConnector>,
}

impl taco_node::group::GroupConnector for Group {
    fn view(&self) -> taco_node::group::GroupView {
        self.connector.view()
    }
}

struct Tasks {
    _link: Link,
    launcher: Arc<dyn TaskLauncher>,
}

impl TaskLauncher for Tasks {
    fn place(&self) -> String {
        self.launcher.place()
    }

    fn needs_snapshot(&self) -> bool {
        self.launcher.needs_snapshot()
    }

    fn launch(&self, spec: LaunchSpec) -> std::io::Result<LaunchHandle> {
        self.launcher.launch(spec)
    }
}

/// What a device with a node of its own reaches the group with.
pub struct GroupLink {
    pub lsp: Arc<dyn LspConnector>,
    pub agents: Arc<dyn AgentsConnector>,
    /// Runs tasks on the group.
    pub tasks: Arc<dyn TaskLauncher>,
    /// The devices of the group, for the group panel.
    pub group: Arc<dyn taco_node::group::GroupConnector>,
    /// Shells on the other nodes.
    pub shell: Arc<dyn taco_node::shell::ShellConnector>,
    /// The group directory of the node: the device key and the signed device list the editor signs
    /// its decisions with, when it has no identity folder of its own.
    pub identity: std::path::PathBuf,
}

/// Starts the node of this app and returns its connectors, if there is a group to join.
pub fn connect(host: &HostPaths) -> Option<GroupLink> {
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
    let mut config = RunConfig::new(GroupDir::new(&dir), &device_name());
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
        Ok(node) => {
            let lsp = node.lsp_connector();
            let agents = node.agents_connector();
            let launcher = node.launcher();
            let group = node.group_connector();
            let shell = node.shell_connector();
            let node = Arc::new(node);
            Some(GroupLink {
                identity: dir,
                lsp: Arc::new(Lsp { _link: Link { _node: node.clone() }, connector: lsp }),
                agents: Arc::new(Agents { _link: Link { _node: node.clone() }, connector: agents }),
                tasks: Arc::new(Tasks { _link: Link { _node: node.clone() }, launcher }),
                group: Arc::new(Group { _link: Link { _node: node.clone() }, connector: group }),
                shell: Arc::new(Shell { _link: Link { _node: node }, connector: shell }),
            })
        }
        Err(e) => {
            log::error!("the node of this app did not start: {e}");
            None
        }
    }
}

/// The name of this device in the group's bids:
/// `tablet` on Android and the computer's name elsewhere.
fn device_name() -> String {
    if cfg!(target_os = "android") {
        return "tablet".to_owned();
    }
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
        .map_or_else(|| "device".to_owned(), |n| n.to_lowercase())
}
