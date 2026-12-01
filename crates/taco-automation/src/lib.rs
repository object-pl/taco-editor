//! The automation endpoint of Taco: tests and agents drive a running editor through its
//! accessibility tree.
//!
//! - [`protocol`]: JSON lines over TCP, a token on every request.
//! - [`Server`]: listens on the loopback interface only, queues requests for the host.
//! - [`host::Hosted`] (feature `host`): wraps the editor's `UiShell` and answers on the UI thread.
//! - [`Client`]: a blocking client, the transport of the remote test driver.
//! - [`mcp`]: the same operations as tools of a stdio MCP server (`taco-mcp`).
//!
//! Off by default: the editor starts the endpoint only when `TACO_AUTOMATION=127.0.0.1:port` is
//! set (or the launcher passes the address) and the program was built with the `automation`
//! feature. See `docs/testing.md`.

pub mod client;
pub mod mcp;
pub mod protocol;
pub mod server;

#[cfg(feature = "host")]
pub mod reader;

#[cfg(feature = "host")]
pub mod host;

pub use client::{Client, ClientError};
pub use protocol::{ActionKind, Request, Response, Target, Traversal, TreeSnapshot, Unit};
pub use server::{BindError, Config, Job, Server, random_token};
