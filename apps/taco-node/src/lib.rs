//! The node process (decision D3 of the roadmap: a tray process in alpha, headless for now).
//!
//! - [`groupdir`]: the group directory, one device's keys, group state and peers.
//! - [`session_host`]: the session coordinator on its own thread, ticked a few times a second.
//! - [`runner`]: the endpoint, gossip, bidding, task execution and the optional announcement.

pub mod groupdir;
pub mod runner;
pub mod session_host;
