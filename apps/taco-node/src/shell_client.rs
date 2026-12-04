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
                Some(TerminalEvent::Exit(code))
            }
            ShellEvent::Lost(why) => {
                self.ended = true;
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
        Ok(Box::new(Terminal { shell, node: node.to_owned(), ended: false, pending: None }))
    }
}
