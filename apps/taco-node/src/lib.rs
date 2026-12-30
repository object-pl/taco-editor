//! The node process (decision D3 of the roadmap: a tray process on Windows, headless elsewhere;
//! both host the [`node::Node`] of this library).
//!
//! - [`groupdir`]: the group directory, one device's keys, group state and peers.
//! - [`session_host`]: the session coordinator on its own thread, ticked a few times a second.
//! - [`worktree`]: warm worktrees, where a task runs on the snapshot it names.
//! - [`executor`]: runs a task in a PTY, streams its output, cancels it, reports.
//! - [`peerlist`]: the signed peer list in `refs/taco/<group>/peers`.
//! - [`node`]: [`node::Node`], the runner on a thread with a status, for the tray and for tests.
//! - [`lsp_host`] and [`lsp_client`]: language servers on this node for other devices, and the
//!   editor's connector to them.
//! - [`agent_service`] and [`agents_client`]: agents hosted on this node for the group (`taco/agents/1`),
//!   and the editor's connector to the hosts on all nodes.
//! - [`shell_host`] and [`shell_client`]: interactive shells on this node for other devices (`taco/shell/1`),
//!   and the editor's connector to the shells on other nodes.
//! - [`group_view`]: the devices of the group as the editor's group panel shows them.
//! - [`web`]: the working tree, pairing and the static bundle for the browser client.
//! - [`log`] and [`cli`]: log destinations and the arguments of `run`.
//! - [`activity`] and [`suspend`]: what keeps the network of an app in the background open, and when it closes.
//! - [`runner`]: the endpoint, gossip, bidding, task execution and the optional announcement.

pub mod activity;
pub mod agent_service;
pub mod agents_client;
pub mod attention;
pub mod cli;
pub mod executor;
pub mod group_view;
pub mod groupdir;
pub mod ipc;
pub mod launch;
pub mod log;
pub mod lsp_client;
pub mod lsp_host;
pub mod node;
pub mod peerlist;
pub mod runner;
pub mod secret_input;
pub mod session_host;
pub mod shell_client;
pub mod shell_host;
pub mod start;
pub mod suspend;
pub mod web;
pub mod worktree;
