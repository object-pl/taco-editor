//! The editor's side of agents on nodes: [`NodeAgentsConnector`] is the
//! `taco_agents::AgentsConnector` of a running node. It lists the nodes that offer the service,
//! sends a request to one of them (this node's own host is called directly) and places a new
//! agent by bidding for [`WorkKind::Agent`], so the scheduler's scoring, the filter chain and the
//! "why here" record choose the node, or takes the node the user pinned.

use std::sync::Arc;

use taco_agents::{AgentRequest, AgentResponse, AgentsConnector, wire};
use taco_exec::{Command, Task, WorkKind};
use taco_net::Transport;
use taco_node::sched::Scheduler;
use taco_node::score::BiddingProfile;
use taco_policy::{NodeId, ProjectPolicy};

use crate::agent_service::AGENTS_LABEL;
use crate::lsp_client::BidOnly;
use crate::runner::NodeHandles;

pub struct NodeAgentsConnector {
    handles: Arc<NodeHandles>,
}

impl NodeAgentsConnector {
    pub fn new(handles: Arc<NodeHandles>) -> Self {
        Self { handles }
    }
}

fn now_millis() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl AgentsConnector for NodeAgentsConnector {
    fn nodes(&self) -> Vec<String> {
        let h = &self.handles;
        let mut out = Vec::new();
        if h.agent_host.is_some() {
            out.push(h.name.clone());
        }
        let mut others: Vec<String> = h
            .cache
            .members()
            .into_iter()
            .filter(|s| s.id.0 != h.name && s.caps.labels.contains(AGENTS_LABEL))
            .map(|s| s.id.0)
            .collect();
        others.sort();
        out.extend(others);
        out
    }

    fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        let h = &self.handles;
        if node == h.name {
            let host = h.agent_host.as_ref().ok_or("this node hosts no agents")?;
            return Ok(host.handle(request.clone()));
        }
        let id = NodeId::new(node);
        let device = h.cache.device_of(&id).ok_or_else(|| format!("no node named `{node}` answers in the group"))?;
        let remote_proto =
            h.cache.entries().into_iter().find(|e| e.device == device).map_or(1, |e| e.state.caps.protocol_version());
        let peer = h.peers.get(&device).ok_or_else(|| format!("the address of `{node}` is not known"))?;
        let bytes = wire::encode_request(request).map_err(|e| e.to_string())?;
        let _active = h.activity.begin("agent call");
        let wire_out = h.agents_wire.clone();
        let read_only = matches!(
            request,
            AgentRequest::Info
                | AgentRequest::List
                | AgentRequest::Approvals
                | AgentRequest::Activity { .. }
                | AgentRequest::ActivityLog { .. }
                | AgentRequest::PresentSync { .. }
        );
        let answer = h
            .runtime
            .block_on(async move {
                if read_only {
                    tokio::time::timeout(std::time::Duration::from_secs(3), wire_out.call(&peer, bytes))
                        .await
                        .map_err(|_| "timed out waiting for node".to_owned())?
                        .map_err(|e| e.to_string())
                } else {
                    wire_out.call(&peer, bytes).await.map_err(|e| e.to_string())
                }
            })
            .map_err(|e| format!("{node}: {e}"))?;
        translate_remote_answer(node, remote_proto, &answer)
    }

    fn place(&self, repo: &str) -> Result<String, String> {
        let h = &self.handles;
        let task = Task::new(now_millis(), repo, "0000000", WorkKind::Agent, Command::new("agent", &[]));
        let mut scheduler = Scheduler::new(BidOnly(h.net.clone()), BiddingProfile::standard());
        // The scheduler blocks on the network: this runs on the panel's worker thread.
        let placement = scheduler.place(&task, &ProjectPolicy::default(), None);
        let mut refused = Vec::new();
        for record in &placement.why.offers {
            let node = &record.offer.node;
            match self.call(&node.0, &AgentRequest::Info) {
                Ok(AgentResponse::Info(info)) if repo.is_empty() || info.repos.iter().any(|r| r == repo) => {
                    h.log.say(format!("agents: `{repo}` placed on {node} ({})", placement.why.render().trim()));
                    return Ok(node.0.clone());
                }
                Ok(AgentResponse::Info(_)) => refused.push(format!("{node} does not offer `{repo}`")),
                _ => refused.push(format!("{node} hosts no agents")),
            }
        }
        Err(if refused.is_empty() {
            format!("no node offered to host the agent: {}", placement.why.render().trim())
        } else {
            refused.join("; ")
        })
    }
}

/// Decodes an agent service response from remote device `node`, translating wire decode failures
/// into a clear version-mismatch message naming the device.
pub fn translate_remote_answer(node: &str, remote_proto: u32, answer: &[u8]) -> Result<AgentResponse, String> {
    let version_err = || {
        if remote_proto > wire::AGENTS_PROTOCOL_VERSION {
            format!("device {node} runs a newer Taco (update Taco on this device)")
        } else {
            format!("device {node} runs an older Taco (update Taco on {node})")
        }
    };
    match wire::decode_response(answer) {
        Ok(AgentResponse::Error(msg)) if wire::is_decode_error(&msg) => Ok(AgentResponse::Error(version_err())),
        Ok(resp) => Ok(resp),
        Err(_) => Err(version_err()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_decode_errors_become_clear_older_taco_messages() {
        let older_err =
            wire::encode_response(&AgentResponse::Error("request: Hit the end of buffer, expected more data".into()))
                .unwrap();
        let got = translate_remote_answer("beta", 1, &older_err).unwrap();
        assert_eq!(got, AgentResponse::Error("device beta runs an older Taco (update Taco on beta)".into()));

        let undecodable = translate_remote_answer("beta", 1, &[0xff, 0xff, 0xff]).unwrap_err();
        assert!(undecodable.contains("device beta runs an older Taco"), "{undecodable}");

        let newer_err = wire::encode_response(&AgentResponse::Error(
            "request: Found a serde_enum variant that was not valid".into(),
        ))
        .unwrap();
        let got = translate_remote_answer("gamma", wire::AGENTS_PROTOCOL_VERSION + 1, &newer_err).unwrap();
        assert_eq!(got, AgentResponse::Error("device gamma runs a newer Taco (update Taco on this device)".into()));

        // Normal application errors pass through unchanged.
        let normal = wire::encode_response(&AgentResponse::Error("no agent named `x` on this node".into())).unwrap();
        assert_eq!(
            translate_remote_answer("beta", 1, &normal).unwrap(),
            AgentResponse::Error("no agent named `x` on this node".into())
        );
    }
}
