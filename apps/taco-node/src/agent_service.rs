//! Agents on this node for the devices of the group (service `taco/agents/1`, see
//! `taco_agents::wire`). The node builds an [`AgentHost`] from `[agents]` in `machine.toml`
//! (repositories and agent kinds by name) and answers the requests of admitted devices with it.
//! The host works with blocking git and process calls, so each request runs on a blocking thread.

use std::path::Path;
use std::sync::Arc;

use taco_agents::{AgentHost, HostConfig};
use taco_identity::{DeviceId, GroupState};
use taco_net::{Handler, NetError};
use taco_policy::MachineSettings;

/// The label a node that hosts agents adds to its capabilities, so that other devices know
/// whom to ask without trying every node.
pub const AGENTS_LABEL: &str = "agents";

pub struct AgentService(pub Arc<AgentHost>);

impl Handler for AgentService {
    async fn handle(&self, _from: DeviceId, request: Vec<u8>) -> taco_net::error::Result<Vec<u8>> {
        let host = self.0.clone();
        tokio::task::spawn_blocking(move || host.handle_bytes(&request))
            .await
            .map_err(|e| NetError::Remote(format!("the agent host stopped: {e}")))
    }
}

/// The host configuration of this machine, or `None` when `[agents]` lists no repository or no
/// kind (the node then hosts nothing and does not offer the service's label).
pub fn host_config(
    node: &str,
    machine: &MachineSettings,
    work_dir: &Path,
    group: Arc<dyn Fn() -> GroupState + Send + Sync>,
) -> Option<HostConfig> {
    let settings = &machine.agents;
    if settings.repos.is_empty() || settings.kinds.is_empty() {
        return None;
    }
    let worktrees = settings.worktrees.as_deref().map_or_else(|| work_dir.join("agents"), std::path::PathBuf::from);
    let mut config = HostConfig::new(node, worktrees, group);
    config.shared_cargo_target = settings.shared_cargo_target.unwrap_or(true);
    config.auto_allow_read_only = settings.auto_allow_read_only;
    for (name, path) in &settings.repos {
        config = config.repo(name, path);
    }
    for (name, kind) in &settings.kinds {
        let args: Vec<&str> = kind.args.iter().map(String::as_str).collect();
        let mut command = taco_exec::Command::new(&kind.program, &args);
        command.env = kind.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        config = config.kind(name, command);
    }
    Some(config)
}

/// Whether `[agents]` of the machine settings makes this node a host.
pub fn hosts_agents(machine: &MachineSettings) -> bool {
    !machine.agents.repos.is_empty() && !machine.agents.kinds.is_empty()
}
