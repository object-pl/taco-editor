//! The node process (decision D3 of the roadmap: a tray process in alpha, headless for now).
//!
//! - [`groupdir`]: the group directory, one device's keys, group state and peers.
//! - [`session_host`]: the session coordinator on its own thread, ticked a few times a second.
//! - [`worktree`]: warm worktrees, where a task runs on the snapshot it names.
//! - [`executor`]: runs a task in a PTY, streams its output, cancels it, reports.
//! - [`peerlist`]: the signed peer list in `refs/taco/<group>/peers`.
//! - [`runner`]: the endpoint, gossip, bidding, task execution and the optional announcement.

pub mod executor;
pub mod groupdir;
pub mod peerlist;
pub mod runner;
pub mod session_host;
pub mod worktree;
