//! The port between the editor and a shell that runs on another node: the editor asks a
//! [`ShellConnector`] for a terminal on a named node and then reads its output and writes what the
//! person types, as it would on a local PTY. The implementation over iroh is
//! `taco_node_runner::shell_client::NodeShellConnector`; a test implements the traits with a
//! scripted terminal in the same process.

use std::io;
use std::time::Duration;

/// What a remote terminal tells the editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalEvent {
    /// Terminal output as the shell wrote it, escape sequences included.
    Output(Vec<u8>),
    /// The shell ended, or the link to the node was lost (`-1`, with a line in the output).
    Exit(i32),
}

/// A shell on another node.
pub trait RemoteTerminal: Send {
    /// Sends what the person typed (keys, pasted text, Ctrl+C as the byte 3).
    fn write(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Tells the node the terminal now has `rows` by `cols` cells.
    fn resize(&mut self, rows: u16, cols: u16) -> io::Result<()>;
    /// The next event, waiting at most `timeout`; `None` on a timeout.
    fn poll(&mut self, timeout: Duration) -> Option<TerminalEvent>;
    /// Ends the shell.
    fn kill(&mut self) -> io::Result<()>;
    /// The folder the shell started in and the program the node started, for the status line.
    fn started(&self) -> String;
}

pub trait ShellConnector: Send + Sync {
    /// Opens a shell on `node` of `rows` by `cols` cells for `project` (its worktree on the node
    /// when there is one, else the home folder). Blocks until the node has answered; a node that
    /// refuses gives its reason as the error. Call it from a thread of its own.
    fn open(&self, node: &str, project: &str, rows: u16, cols: u16) -> io::Result<Box<dyn RemoteTerminal>>;
}
