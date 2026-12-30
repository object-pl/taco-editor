//! The node as a library: [`Node`] hosts the runtime of `run` on a thread of its own and
//! offers what a tray (or a test) needs from outside: a status, a switch to pause the intake of
//! tasks, the connector for language servers, and a way to stop it. The headless binary and
//! the tray both use it; neither knows anything about the other.

use std::sync::Arc;
use std::thread::JoinHandle;

use taco_node::launch::TaskLauncher;
use taco_node::lsp::LspConnector;

use crate::launch::NodeLauncher;

use crate::lsp_client::NodeLspConnector;
use crate::lsp_host::LspSessionInfo;
use crate::runner::{NodeHandles, RunConfig, RunningTask, run_with};

/// A peer that answered gossip lately.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerStatus {
    pub name: String,
    pub form_factor: String,
    pub running: u32,
}

/// A task running here, as the menu shows it.
#[derive(Clone, Debug)]
pub struct TaskStatus {
    pub kind: String,
    pub project: String,
    pub command: String,
    pub why_here: String,
    pub seconds: u64,
}

/// Everything the tray shows, read at one moment.
#[derive(Clone, Debug)]
pub struct NodeStatus {
    pub name: String,
    pub device: String,
    pub group: String,
    pub paused: bool,
    /// Peers whose address this node has, answering or not.
    pub peers_known: usize,
    pub peers_online: Vec<PeerStatus>,
    pub running: Vec<TaskStatus>,
    pub warm_projects: Vec<String>,
    pub language_servers: Vec<LspSessionInfo>,
}

/// How long the news "this device went to the background" may take before the network closes anyway.
const CLOSE_ANNOUNCE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// How long closing the network may take: iroh waits for the peers to acknowledge the closed connections (3 s at most).
const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

pub struct Node {
    handles: Arc<NodeHandles>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<JoinHandle<std::io::Result<()>>>,
}

impl Node {
    /// Starts the node on its own runtime and thread and returns once it is listening. The
    /// error is whatever stopped `run` before that (a missing group directory, a busy port).
    pub fn start(config: RunConfig) -> std::io::Result<Node> {
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::Builder::new().name("taco-node".into()).spawn(move || {
            let result = runtime
                .block_on(run_with(
                    config,
                    async {
                        let _ = stop_rx.await;
                    },
                    Some(ready_tx),
                ))
                .map(|_| ());
            // A task still running in a blocking thread must not keep the process from ending.
            runtime.shutdown_timeout(std::time::Duration::from_secs(5));
            result
        })?;
        match ready_rx.blocking_recv() {
            Ok(handles) => Ok(Node { handles, stop: Some(stop_tx), thread: Some(thread) }),
            Err(_) => match thread.join() {
                Ok(Err(e)) => Err(e),
                Ok(Ok(())) => Err(std::io::Error::other("the node ended before it was ready")),
                Err(_) => Err(std::io::Error::other("the node thread panicked")),
            },
        }
    }

    pub fn handles(&self) -> &Arc<NodeHandles> {
        &self.handles
    }

    pub fn name(&self) -> &str {
        &self.handles.name
    }

    pub fn paused(&self) -> bool {
        self.handles.agent.lock().unwrap_or_else(|e| e.into_inner()).paused
    }

    /// A paused node declines every announcement and finishes what it runs.
    pub fn set_paused(&self, paused: bool) {
        {
            let mut agent = self.handles.agent.lock().unwrap_or_else(|e| e.into_inner());
            agent.paused = paused;
            // Gossip carries the pause, so the other devices and the group panel see it.
            if paused {
                agent.state.caps.labels.insert(taco_node::caps::PAUSED_LABEL.to_owned());
            } else {
                agent.state.caps.labels.remove(taco_node::caps::PAUSED_LABEL);
            }
        }
        // One message to the peers that are connected, so that they show the pause within seconds
        // and not at the next idle round.
        self.handles.net.announce_state(false);
        self.handles.log.say(if paused { "paused: no new tasks" } else { "resumed: taking tasks again" });
    }

    pub fn status(&self) -> NodeStatus {
        let h = &self.handles;
        let (warm, paused, own) = {
            let agent = h.agent.lock().unwrap_or_else(|e| e.into_inner());
            (agent.state.warm_projects.iter().cloned().collect(), agent.paused, agent.state.id.clone())
        };
        // The names are the group's: the signed record each device made for itself, else its gossip name.
        let group = h.membership.snapshot();
        let mut online: Vec<PeerStatus> = h
            .cache
            .entries()
            .into_iter()
            .filter(|e| e.online && e.state.id != own)
            .map(|e| PeerStatus {
                name: group.name_of(&e.device).unwrap_or(e.state.id.0),
                form_factor: e.state.caps.form_factor.to_string(),
                running: e.state.running,
            })
            .collect();
        online.sort_by(|a, b| a.name.cmp(&b.name));
        let mut running: Vec<RunningTask> =
            h.running.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        running.sort_by_key(|t| t.started);
        NodeStatus {
            name: group.name_of(&h.device).unwrap_or_else(|| h.name.clone()),
            device: h.device.short(),
            group: h.group.chars().take(8).collect(),
            paused,
            peers_known: h.peers.all().iter().filter(|p| p.device != h.device).count(),
            peers_online: online,
            running: running
                .into_iter()
                .map(|t| TaskStatus {
                    kind: t.kind.to_string(),
                    project: t.project,
                    command: t.command,
                    why_here: t.why_here,
                    seconds: t.started.elapsed().as_secs(),
                })
                .collect(),
            warm_projects: warm,
            language_servers: h.lsp_host.sessions(),
        }
    }

    /// The editor's way to a shell on another node of the group.
    pub fn shell_connector(&self) -> Arc<dyn taco_node::shell::ShellConnector> {
        Arc::new(crate::shell_client::NodeShellConnector::new(self.handles.clone()))
    }

    /// The editor's way to what the group looks like: its devices, what each takes and runs.
    pub fn group_connector(&self) -> Arc<dyn taco_node::group::GroupConnector> {
        Arc::new(crate::group_view::NodeGroupConnector::new(self.handles.clone()))
    }

    /// The editor's way to the agents of the group: hosts on this node and on others.
    pub fn agents_connector(&self) -> Arc<dyn taco_agents::AgentsConnector> {
        Arc::new(crate::agents_client::NodeAgentsConnector::new(self.handles.clone()))
    }

    /// The editor's way to a language server on another node.
    pub fn lsp_connector(&self) -> Arc<dyn LspConnector> {
        Arc::new(NodeLspConnector::new(self.handles.clone()))
    }

    /// The editor's way to run tasks on the group: announced through this node, bid for, run on
    /// the chosen node, the output streamed back.
    pub fn launcher(&self) -> Arc<dyn TaskLauncher> {
        Arc::new(NodeLauncher::new(self.handles.clone()))
    }

    /// What is going on for a person on this node, in words, `None` when nothing is: a task that runs
    /// here, a shell or a language server in use (here or opened on another node), a task announced
    /// here, an agent call. The network of an app in the background stays open while it lasts
    /// (`crate::suspend`).
    pub fn busy(&self) -> Option<String> {
        let h = &self.handles;
        let mut what = Vec::new();
        let running = h.running.lock().unwrap_or_else(|e| e.into_inner()).len();
        if running > 0 {
            what.push(format!("{running} task(s) running here"));
        }
        let shells = h.shell_host.count();
        if shells > 0 {
            what.push(format!("{shells} shell(s) hosted here"));
        }
        let servers = h.lsp_host.sessions().iter().filter(|s| s.attached).count();
        if servers > 0 {
            what.push(format!("{servers} language server(s) in use here"));
        }
        what.extend(h.activity.describe());
        (!what.is_empty()).then(|| what.join(", "))
    }

    /// Closes the network of the node because its app is in the background, and stops the node.
    /// The peers are told first (`background` goes out in the state to the devices that are
    /// connected), then every connection is closed with the reason `background`, so that they show
    /// this device as idle ("away") at once and not as offline after their timeouts, and then the
    /// endpoint closes, which ends the relay link. A new node with the same device key brings the
    /// device back (`Node::start`). Whatever was still going on ends with an error that says the network was
    /// closed for the background.
    pub fn close_for_background(self) -> std::io::Result<()> {
        let h = self.handles.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let task = h.clone();
        h.runtime.spawn(async move {
            // The label is what peers that are not connected read from the last state they heard.
            {
                let mut agent = task.agent.lock().unwrap_or_else(|e| e.into_inner());
                agent.state.caps.labels.insert(taco_node::caps::BACKGROUND_LABEL.to_owned());
            }
            let told = task.net.announce_state(false);
            let _ = tokio::time::timeout(CLOSE_ANNOUNCE_WAIT, told).await;
            task.network.close_for_background().await;
            let _ = done_tx.send(());
        });
        // The close frames are waited for by iroh; a node that is stuck does not hold the app.
        if done_rx.recv_timeout(CLOSE_WAIT).is_err() {
            h.log.say("closing the network took too long: the node is stopped anyway");
        } else {
            h.log.say("the app is in the background: the network is closed, the peers were told");
        }
        self.stop()
    }

    /// Whether the node's thread has ended (it failed or was stopped).
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Waits until the node ends by itself.
    pub fn wait(mut self) -> std::io::Result<()> {
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(r)) => r,
            Some(Err(_)) => Err(std::io::Error::other("the node thread panicked")),
            None => Ok(()),
        }
    }

    /// Stops the node: tasks are left to end, language servers are killed, the session lease
    /// is released.
    pub fn stop(mut self) -> std::io::Result<()> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> std::io::Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(r)) => r,
            Some(Err(_)) => Err(std::io::Error::other("the node thread panicked")),
            None => Ok(()),
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// What a host does when the editor asks this device to leave its group: stops the node it runs
/// (a node that ends with an error has stopped all the same) and removes the files that make the
/// device a member. The device key stays (`taco_pair::identity::GroupDir::leave`). The host starts
/// no node afterwards: without `group.state` there is none to start.
pub fn leave_group(group_dir: &std::path::Path, node: Option<Node>) -> Result<(), String> {
    if let Some(node) = node {
        let _ = node.stop();
    }
    taco_pair::identity::GroupDir::new(group_dir).leave().map_err(|e| e.to_string())
}
