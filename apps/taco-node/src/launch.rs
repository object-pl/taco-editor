//! The editor's side of a task on the group: [`NodeLauncher`] is the `TaskLauncher` of a running
//! node. It hands the task to the node's announcing loop, which bids for it, awards it and
//! relays the output of the node that runs it. The editor reads the events from the handle.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use taco_node::launch::{LaunchHandle, LaunchSpec, Snapshot, TaskLauncher};
use tokio::sync::Notify;

use crate::runner::{Announce, AnnounceRequest, NodeHandles};

pub struct NodeLauncher {
    handles: Arc<NodeHandles>,
}

impl NodeLauncher {
    pub fn new(handles: Arc<NodeHandles>) -> Self {
        Self { handles }
    }
}

impl TaskLauncher for NodeLauncher {
    fn place(&self) -> String {
        format!("the group, through node {}", self.handles.name)
    }

    fn max_parallel(&self) -> usize {
        1
    }

    fn launch(&self, spec: LaunchSpec) -> io::Result<LaunchHandle> {
        let args: Vec<&str> = spec.command.args.iter().map(String::as_str).collect();
        let mut announce = Announce::new(&spec.command.program, &args, spec.kind, &spec.project);
        announce.pin = spec.pin;
        announce.repo = Some(spec.root);
        announce.remote = spec.remote;
        announce.token = spec.token;
        announce.env = spec.command.env;
        announce.cwd = spec.command.cwd;
        // The bidders are in view long before a person presses a button; a lone device does not
        // wait the half minute of a command line announcement.
        announce.wait = Duration::from_secs(3);
        match spec.snapshot {
            Snapshot::Head => {}
            Snapshot::Commit { id, refname } => {
                announce.snapshot = Some(id);
                announce.snapshot_ref = refname;
            }
        }
        let (events, rx) = std::sync::mpsc::channel();
        let cancel = Arc::new(Notify::new());
        self.handles
            .announce_tx
            .send(AnnounceRequest { spec: announce, events, cancel: cancel.clone() })
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the node has stopped"))?;
        Ok(LaunchHandle::new(rx, Arc::new(move || cancel.notify_one())))
    }
}
