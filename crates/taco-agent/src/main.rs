//! `taco-agent`: ACP on stdin and stdout. Run by the node from `[agents.kinds.<name>]` in
//! `machine.toml`; `--help` lists the options. Nothing but ACP goes to stdout. Diagnostics go to
//! stderr and never hold the API key.

use std::io::Write;
use std::process::ExitCode;

use taco_agent::config::{Config, Parsed};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = match Config::parse(&args, &|name| std::env::var(name).ok()) {
        Ok(Parsed::Run(config)) => config,
        Ok(Parsed::Print(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(why) => {
            eprintln!("taco-agent: {why}");
            return ExitCode::from(2);
        }
    };
    let provider = match taco_agent::provider_for(&config) {
        Ok(p) => p,
        Err(why) => {
            eprintln!("taco-agent: {why}");
            return ExitCode::from(2);
        }
    };
    eprintln!(
        "taco-agent {}: {} model {} at {}",
        taco_agents::build_version(),
        provider.name(),
        config.model,
        config.endpoint
    );
    let _ = std::io::stderr().flush();
    taco_agent::server::serve(config, provider, std::io::stdin(), std::io::stdout());
    ExitCode::SUCCESS
}
