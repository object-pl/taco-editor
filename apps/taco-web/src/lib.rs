//! Taco in the browser (roadmap phase 9, spec 6.4): `taco-app` on the canvas of
//! `taco-platform-web`, as a client of a session that a node holds.
//!
//! The page has no files, no programs and no git. The node holds the working tree, runs the
//! language server and the tasks; the page keeps a copy of the tree in memory
//! ([`taco_net::MirrorWorkspace`]), writes through to the node, and reaches it over iroh through a
//! relay, because a page cannot send UDP. It is a device of the group: it pairs once with the code
//! a node shows, keeps its key in `localStorage`, and every request after that is made by that key.
//!
//! JavaScript is the loader in `web/index.html` and nothing else.

pub mod lsp;
pub mod store;

#[cfg(target_arch = "wasm32")]
mod page;
#[cfg(target_arch = "wasm32")]
mod start;

#[cfg(target_arch = "wasm32")]
pub use start::start;
