//! The editor's side of a shell on another node: [`NodeShellConnector`] is the
//! `taco_node::shell::ShellConnector` of a running node. It finds the address of the node by its
//! name in the gossip cache and the peer list, opens the shell through `taco_net::RemoteShell`
//! and hands the editor the terminal.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use taco_net::shell::{OpenSpec, RemoteShell, ShellEvent};
use taco_node::shell::{RemoteTerminal, ShellConnector, TerminalEvent};
use taco_policy::NodeId;

use crate::runner::NodeHandles;

pub struct NodeShellConnector {
    handles: Arc<NodeHandles>,
}

impl NodeShellConnector {
    pub fn new(handles: Arc<NodeHandles>) -> Self {
        Self { handles }
    }
}

/// A remote shell as the editor's terminal reads it.
struct Terminal {
    shell: RemoteShell,
    node: String,
    ended: bool,
    /// The event that follows the one just returned (a lost link is a line and then the end).
    pending: Option<TerminalEvent>,
    /// Counts as activity until the terminal ends: the network stays open for it.
    active: Option<crate::activity::ActiveGuard>,
    /// Set when the network of this node was closed for the background; says why the link is gone.
    closed_for_background: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl RemoteTerminal for Terminal {
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.shell.write(bytes)
    }

    fn resize(&mut self, rows: u16, cols: u16) -> io::Result<()> {
        self.shell.resize(rows, cols)
    }

    fn poll(&mut self, timeout: Duration) -> Option<TerminalEvent> {
        if let Some(next) = self.pending.take() {
            return Some(next);
        }
        if self.ended {
            return None;
        }
        match self.shell.poll(timeout)? {
            ShellEvent::Output(bytes) => Some(TerminalEvent::Output(bytes)),
            ShellEvent::Exit(code) => {
                self.ended = true;
                self.active = None;
                Some(TerminalEvent::Exit(code))
            }
            ShellEvent::Lost(why) => {
                self.ended = true;
                self.active = None;
                let why = if self.closed_for_background.load(std::sync::atomic::Ordering::SeqCst) {
                    "the network was closed while the app was in the background".to_owned()
                } else {
                    why
                };
                // The line goes into the terminal so that the person reads why it stopped.
                let line = format!("\r\n[the link to {} was lost: {why}]\r\n", self.node);
                self.pending = Some(TerminalEvent::Exit(-1));
                Some(TerminalEvent::Output(line.into_bytes()))
            }
        }
    }

    fn kill(&mut self) -> io::Result<()> {
        // Dropping the shell closes it on the node.
        self.ended = true;
        self.active = None;
        Ok(())
    }

    fn started(&self) -> String {
        format!("{} on {}", self.shell.shell, self.node)
    }
}

impl ShellConnector for NodeShellConnector {
    fn open(&self, node: &str, project: &str, rows: u16, cols: u16) -> io::Result<Box<dyn RemoteTerminal>> {
        let h = &self.handles;
        if node == h.name {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "this device is the node: use the local terminal"));
        }
        let peer = h.cache.device_of(&NodeId::new(node)).and_then(|device| h.peers.get(&device)).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("no node named `{node}` answers in the group"))
        })?;
        let spec = OpenSpec { project: project.to_owned(), rows, cols };
        let shell = RemoteShell::open(h.runtime.clone(), h.shell_wire.clone(), peer, spec)?;
        h.log.say(format!("shell: opened on {node} ({}, in {})", shell.shell, shell.cwd));
        Ok(Box::new(Terminal {
            shell,
            node: node.to_owned(),
            ended: false,
            pending: None,
            active: Some(h.activity.begin("remote shell")),
            closed_for_background: h.network.closed_for_background_flag(),
        }))
    }
}
