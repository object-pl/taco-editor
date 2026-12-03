//! `taco-agent-claude`: an ACP agent in Rust that drives the user's own `claude` CLI in headless mode.
//!
//! A spike (see `docs/claude-adapter-spike.md`). The binary speaks ACP version 1 on stdio, like
//! `@agentclientprotocol/claude-agent-acp`, but needs no Node.js and contains no Anthropic code: it starts the `claude`
//! the user installed and signed in, with documented options, and serves the permission prompts of the CLI as an MCP
//! tool ([`mcp`]) that it turns into ACP permission requests ([`adapter`]).
//!
//! - [`translate`]: lines of `--output-format stream-json` to ACP updates.
//! - [`mcp`]: the `approve` tool behind `--permission-prompt-tool`.
//! - [`adapter`]: sessions, processes, prompts, cancellation, approvals.

pub mod adapter;
pub mod mcp;
pub mod translate;
