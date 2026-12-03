//! Taco's own coding agent: a process that speaks ACP (version 1) on stdio and drives a model
//! through the API of an OpenAI-compatible server or of Anthropic's Messages API.
//!
//! It plugs into `[agents.kinds.taco]` of `machine.toml` like any other agent, and runs on the node,
//! in the worktree the node made for it. See `docs/agents.md` for the configuration and
//! `ROADMAP.md` (decision D7, phase 12) for the design.
//!
//! - [`config`]: the command line and the environment.
//! - [`provider`]: the [`Provider`] trait, the neutral history and the streaming HTTP exchange.
//! - [`openai`], [`anthropic`]: the two providers.
//! - [`tools`]: read, list, search, edit, create, run; edits and commands ask first.
//! - [`context`]: keeping the history inside the model's window.
//! - [`session`]: the loop of model requests and tool calls.
//! - [`server`]: ACP on a pair of streams.
//! - [`fake_server`]: a scripted server for the tests, for both wire formats.

pub mod anthropic;
pub mod config;
pub mod context;
pub mod fake_server;
pub mod openai;
pub mod provider;
pub mod server;
pub mod session;
pub mod tools;

use std::sync::Arc;

pub use config::{Config, ProviderKind};
pub use provider::Provider;

/// The provider the configuration names.
pub fn provider_for(config: &Config) -> Result<Arc<dyn Provider>, String> {
    Ok(match config.provider {
        ProviderKind::OpenAi => Arc::new(openai::OpenAi::new(config)),
        ProviderKind::Anthropic => Arc::new(anthropic::Anthropic::new(config)?),
    })
}
