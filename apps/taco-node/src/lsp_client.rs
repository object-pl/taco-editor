//! The editor's side of a language server on a node: [`NodeLspConnector`] is the
//! `taco_node::lsp::LspConnector` of a running node. It names the node (or asks the group by
//! bidding for [`WorkKind::Lsp`]), opens the server there through `taco_net::RemoteLsp` and
//! hands the editor the two ends of the stream.

use std::io;
use std::path::Path;
use std::sync::Arc;

use taco_exec::{Command, SnapshotSource, Task, WorkKind};
use taco_net::PeerAddr;
use taco_net::lsp::{OpenSpec, RemoteLsp};
use taco_net::lsp_proxy::file_uri;
use taco_node::bid::{Announcement, Bid};
use taco_node::caps::NodeState;
use taco_node::lsp::{LspConnector, LspStream, LspTarget, NodeChoice};
use taco_node::sched::Scheduler;
use taco_node::score::BiddingProfile;
use taco_node::transport::{Transport as NodeTransport, TransportError};
use taco_policy::{NodeId, ProjectPolicy};

use crate::activity::Guarded;
use crate::runner::NodeHandles;

/// Announces like the real transport and awards nothing: opening the server on the node is the
/// award. It lets the scheduler's scoring, filter chain and "why here" record decide the node.
pub(crate) struct BidOnly<T>(pub(crate) T);

impl<T: NodeTransport> NodeTransport for BidOnly<T> {
    fn members(&self) -> Vec<NodeState> {
        self.0.members()
    }

    fn announce(&self, ann: &Announcement) -> Vec<(NodeId, Bid)> {
        self.0.announce(ann)
    }

    fn award(&self, _node: &NodeId, _task: &Task) -> Result<(), TransportError> {
        Ok(())
    }
}

pub struct NodeLspConnector {
    handles: Arc<NodeHandles>,
}

impl NodeLspConnector {
    pub fn new(handles: Arc<NodeHandles>) -> Self {
        Self { handles }
    }

    /// The nodes to try, best first, with the reason when there are none.
    fn candidates(&self, target: &LspTarget, project: &str, snapshot: &str) -> io::Result<Vec<(NodeId, PeerAddr)>> {
        let h = &self.handles;
        let address = |node: &NodeId| -> Option<PeerAddr> { h.peers.get(&h.cache.device_of(node)?) };
        match &target.choice {
            NodeChoice::Named(name) => {
                let node = NodeId::new(name);
                if node.0 == h.name {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "this device is the node: run the server here",
                    ));
                }
                match address(&node) {
                    Some(peer) => Ok(vec![(node, peer)]),
                    None => {
                        let known: Vec<String> =
                            h.cache.members().into_iter().map(|s| s.id.0).filter(|n| n != &h.name).collect();
                        Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("no node named `{name}` answers in the group (online: {})", known.join(", ")),
                        ))
                    }
                }
            }
            NodeChoice::Auto => {
                let task =
                    Task::new(now_millis(), project, snapshot, WorkKind::Lsp, Command::new(&target.program, &[]));
                let mut scheduler = Scheduler::new(BidOnly(h.net.clone()), BiddingProfile::standard());
                // The scheduler blocks on the network: this runs on the editor's connect thread.
                let placement = scheduler.place(&task, &ProjectPolicy::default(), None);
                let mut out = Vec::new();
                for record in &placement.why.offers {
                    let node = &record.offer.node;
                    if node.0 == h.name {
                        if out.is_empty() {
                            return Err(io::Error::new(
                                io::ErrorKind::Unsupported,
                                "this device is the best place for the server: run it here",
                            ));
                        }
                        continue;
                    }
                    if let Some(peer) = address(node) {
                        out.push((node.clone(), peer));
                    }
                }
                if out.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("no node offered to run the language server: {}", placement.why.render().trim()),
                    ));
                }
                Ok(out)
            }
        }
    }
}

fn now_millis() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// The commit the client's project is at, if the project folder is the top of a git checkout
/// (a folder inside some other repository is not a checkout of its own).
fn head_of(root: &Path) -> Option<String> {
    let git = |args: &[&str]| {
        let out = taco_exec::quiet(std::process::Command::new("git").arg("-C").arg(root).args(args)).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    if !git(&["rev-parse", "--show-prefix"])?.is_empty() {
        return None;
    }
    git(&["rev-parse", "HEAD"])
}

impl LspConnector for NodeLspConnector {
    fn connect(&self, target: &LspTarget) -> io::Result<LspStream> {
        let h = &self.handles;
        let root = &target.root;
        let project = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "project".into());
        let snapshot = head_of(root);
        let source = h.session_remote.clone().map(|remote| SnapshotSource { remote, refname: None });
        let spec = OpenSpec {
            project: project.clone(),
            program: target.program.clone(),
            args: target.args.clone(),
            client_uri: file_uri(root),
            client_path: root.to_string_lossy().into_owned(),
            source: snapshot.as_ref().and(source),
            snapshot: snapshot.clone(),
        };
        let candidates = self.candidates(target, &project, snapshot.as_deref().unwrap_or("0000000"))?;
        let mut failures = Vec::new();
        for (node, peer) in candidates {
            match RemoteLsp::open(h.runtime.clone(), h.lsp_wire.clone(), peer, spec.clone()) {
                Ok(opened) => {
                    h.log.say(format!(
                        "lsp: {} for {project} on {node}{} (node root {})",
                        target.program,
                        if opened.resumed { ", reused" } else { "" },
                        opened.node_root
                    ));
                    let active = Arc::new(h.activity.begin("language server session"));
                    return Ok(LspStream {
                        reader: Box::new(Guarded::new(opened.reader, active.clone())),
                        writer: Box::new(Guarded::new(opened.writer, active)),
                        node: node.0,
                    });
                }
                Err(e) => failures.push(format!("{node}: {e}")),
            }
        }
        Err(io::Error::other(failures.join("; ")))
    }
}
