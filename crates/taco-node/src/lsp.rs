//! The port between the editor and a language server that runs on a node (spec 7.3, roadmap
//! phase 7): the editor asks a [`LspConnector`] for a stream and speaks the protocol on it
//! as it would on the stdio of a local process.
//!
//! The implementation over iroh is `taco_node_runner::lsp_client::NodeLspConnector`; a test
//! implements the trait with a scripted server in the same process.

use std::io::{self, Read, Write};
use std::path::PathBuf;

/// Which node to use: the setting `lsp.rust = "node:<name>"` or `"node:auto"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeChoice {
    /// The node chosen by bidding for [`taco_exec::WorkKind::Lsp`].
    Auto,
    Named(String),
}

impl NodeChoice {
    /// `node:auto` and `node:<name>`; anything else is not a node setting.
    pub fn parse(setting: &str) -> Option<Self> {
        let name = setting.strip_prefix("node:")?.trim();
        match name {
            "" => None,
            "auto" => Some(Self::Auto),
            name => Some(Self::Named(name.to_owned())),
        }
    }
}

/// What the editor wants a server for.
#[derive(Clone, Debug)]
pub struct LspTarget {
    pub choice: NodeChoice,
    /// The server's program as the node knows it (`rust-analyzer`).
    pub program: String,
    pub args: Vec<String>,
    /// The workspace root on this device.
    pub root: PathBuf,
}

/// A connected server: the bytes it writes and the bytes it is sent, framed as the protocol
/// says (`Content-Length` headers), and the node that runs it.
pub struct LspStream {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    pub node: String,
}

pub trait LspConnector: Send + Sync {
    /// Finds the node (by name or by bidding) and opens the server on it. Blocking: call it
    /// from a thread of its own.
    fn connect(&self, target: &LspTarget) -> io::Result<LspStream>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_node_setting_names_a_node_or_asks_for_bidding() {
        assert_eq!(NodeChoice::parse("node:auto"), Some(NodeChoice::Auto));
        assert_eq!(NodeChoice::parse("node:desk"), Some(NodeChoice::Named("desk".into())));
        assert_eq!(NodeChoice::parse("node:"), None);
        assert_eq!(NodeChoice::parse("rust-analyzer"), None);
        assert_eq!(NodeChoice::parse("off"), None);
    }
}
