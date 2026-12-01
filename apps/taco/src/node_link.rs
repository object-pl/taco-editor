//! The editor's connection to its group, for a device that cannot run a language server itself.
//!
//! On Android the app hosts a node of its own (`taco_node_runner::node::Node`) when the app's
//! configuration folder has a group directory in `node/` (`device.key`, `group.state` and
//! `peers.txt`, made with `taco-node` on another device and copied here). The node excludes
//! every kind of work, so the tablet never takes a task: it is in the group to gossip, to hear
//! the bids of the others and to reach their language servers. The editor gets the node's
//! `LspConnector`, and `lsp.rust = "node:auto"` (the default on Android once there is a
//! connection) picks a node by bidding.
//!
//! Other systems return no connection: a desktop runs rust-analyzer itself, and its node is the
//! tray process, which owns the device key.

use std::sync::Arc;

use taco_app::HostPaths;
use taco_node::lsp::LspConnector;
#[cfg(target_os = "android")]
use taco_node::lsp::{LspStream, LspTarget};
#[cfg(target_os = "android")]
use taco_node_runner::node::Node;

/// The node of this app and the connector that reaches the group through it. The connector
/// keeps the node alive: dropping the `Node` stops it.
#[cfg(target_os = "android")]
struct OwnedNode {
    _node: Node,
    connector: Arc<dyn LspConnector>,
}

#[cfg(target_os = "android")]
impl LspConnector for OwnedNode {
    fn connect(&self, target: &LspTarget) -> std::io::Result<LspStream> {
        self.connector.connect(target)
    }
}

/// Starts the node of this app and returns its connector, if there is a group to join.
#[cfg(target_os = "android")]
pub fn connect(host: &HostPaths) -> Option<Arc<dyn LspConnector>> {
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
    let mut config = RunConfig::new(GroupDir::new(&dir), "tablet");
    config.form_factor = FormFactor::Tablet;
    // Nothing runs here for the others: no tasks, no agents, no language servers.
    config.machine = MachineSettings::from_toml(
        "[[exclude]]\nkind = \"build\"\n[[exclude]]\nkind = \"test\"\n[[exclude]]\nkind = \"format\"\n\
         [[exclude]]\nkind = \"agent\"\n[[exclude]]\nkind = \"lsp\"\n",
    )
    .ok()?;
    // The home network is enough unless the group directory asks for the public relays.
    config.relay = if dir.join("relay").is_file() { RelayChoice::Public } else { RelayChoice::None };
    match Logger::file(&dir.join("node.log")) {
        Ok(log) => config.log = log,
        Err(e) => log::error!("{}: {e}", dir.display()),
    }
    config.output = Arc::new(|_| {});
    match Node::start(config) {
        Ok(node) => {
            let connector = node.lsp_connector();
            Some(Arc::new(OwnedNode { _node: node, connector }))
        }
        Err(e) => {
            log::error!("the node of this app did not start: {e}");
            None
        }
    }
}

#[cfg(not(target_os = "android"))]
pub fn connect(_host: &HostPaths) -> Option<Arc<dyn LspConnector>> {
    None
}
