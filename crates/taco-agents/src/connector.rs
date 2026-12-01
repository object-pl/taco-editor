//! The port between the editor and the agents of the group: [`AgentsConnector`] reaches the
//! hosts on the nodes. The implementation over iroh is `NodeAgentsConnector` in
//! `apps/taco-node`; [`InProcess`] is the second one, for tests and for a device that hosts
//! its own agents. The editor knows only this trait.

use std::sync::Arc;

use crate::host::AgentHost;
use crate::wire::{AgentRequest, AgentResponse};

pub trait AgentsConnector: Send + Sync {
    /// The nodes that host agents and answer now, by name.
    fn nodes(&self) -> Vec<String>;

    /// Sends a request to a node and waits for the answer. Blocking: call it from a thread of
    /// its own. An answer of `AgentResponse::Error` is a refusal of the node, `Err` means the
    /// node could not be reached.
    fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String>;

    /// Chooses the node for a new agent in `repo`: by bidding for `WorkKind::Agent` and the
    /// filter chain where the group has a network, the first host that offers the repository
    /// in process.
    fn place(&self, repo: &str) -> Result<String, String>;
}

/// Hosts in this process, reached without a network.
#[derive(Clone, Default)]
pub struct InProcess {
    hosts: Vec<Arc<AgentHost>>,
}

impl InProcess {
    pub fn new(hosts: Vec<Arc<AgentHost>>) -> Self {
        Self { hosts }
    }

    fn host(&self, node: &str) -> Option<&Arc<AgentHost>> {
        self.hosts.iter().find(|h| h.node() == node)
    }
}

impl AgentsConnector for InProcess {
    fn nodes(&self) -> Vec<String> {
        self.hosts.iter().map(|h| h.node().to_owned()).collect()
    }

    fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        let host = self.host(node).ok_or_else(|| format!("no node named `{node}` answers"))?;
        Ok(host.handle(request.clone()))
    }

    fn place(&self, repo: &str) -> Result<String, String> {
        for host in &self.hosts {
            if let AgentResponse::Info(info) = host.handle(AgentRequest::Info)
                && (repo.is_empty() || info.repos.iter().any(|r| r == repo))
            {
                return Ok(info.node);
            }
        }
        Err(format!("no node offers the repository `{repo}`"))
    }
}
