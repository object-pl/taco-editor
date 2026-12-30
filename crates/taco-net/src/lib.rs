//! The iroh transport: addressing by public key, hole punching, relay as the fallback, the peer
//! directory kept in `refs/taco/<group>/peers`, and the choice of connection path (spec 10).
//!
//! - [`node`]: [`Node`] (an endpoint whose iroh identity is the device key), [`IrohTransport`]
//!   (calling side) and the server that refuses devices outside the group.
//! - [`strategy`] (Strategy): [`Direct`], [`RelayOnly`] and [`Auto`] paths.
//! - [`layers`] (Decorator): [`Compressed`], [`Reconnecting`], [`Logged`].
//! - [`peers`]: the signed peer list for the git ref.
//! - [`workspace`] (Proxy): [`RemoteWorkspace`] and [`WorkspaceService`].
//! - [`messages`] and [`join`]: signed messages and pairing over the transport.
//! - [`contract`]: gossip and Contract Net bidding for `taco-node` (its second `Transport`).
//! - [`lsp`] and [`lsp_proxy`]: a language server on a node, proxied with path rewriting (`taco/lsp/1`).
//! - [`shell`]: an interactive shell on a node (`taco/shell/1`).
//! - [`config`]: relay choice, public relays by default.

pub mod access;
pub mod config;
pub mod contract;
pub mod error;
pub mod join;
pub mod layers;
pub mod lsp;
pub mod lsp_proxy;
pub mod messages;
pub mod mirror;
pub mod node;
pub mod peers;
pub mod presence;
pub mod shell;
pub mod strategy;
pub mod transport;
pub mod workspace;

pub use access::Membership;
pub use config::{NetConfig, RelayChoice};
pub use contract::{
    Awarded, ContractNet, ContractService, GossipCache, GroupLink, Heard, NODE_ALPN, PeerBook, TaskOutput, TaskReport,
};
pub use error::NetError;
pub use layers::{Compressed, Logged, Reconnecting};
pub use lsp::{LSP_ALPN, OpenSpec, RemoteLsp};
pub use mirror::MirrorWorkspace;
pub use node::{IrohTransport, Node, RelayNotReady, ServerBuilder, ServerHandle, set_path_hook};
pub use peers::{PeerAddr, PeerList, PeerRecord, is_encrypted, members_ref, peers_ref};
pub use shell::{RemoteShell, SHELL_ALPN, ShellEvent};
pub use strategy::{Auto, Direct, PathStrategy, Paths, RelayOnly};
pub use transport::{Handler, Loopback, MAX_MESSAGE, Transport};
pub use workspace::{RemoteWorkspace, TreeEntry, WORKSPACE_ALPN, WorkspaceClient, WorkspaceService};
