//! The editor application: workspaces, panels, the command palette and the agents panel.
//!
//! The session coordinator here is the Mediator between panels, workspaces and services
//! (spec 3, 13). It talks to workspaces only through `taco_node::Workspace`, so a remote node and
//! a local one look the same. An inactive workspace keeps only a status stream in the UI, without
//! file models or LSP (spec 5, memory budget).
//!
//! Nothing is implemented yet.
