//! `taco-agent-claude [claude options...]`: ACP on stdio. Every argument is passed on to each `claude` process
//! it starts (`--model`, `--allowedTools`, `--disallowedTools`, `--settings`, ...). `TACO_CLAUDE_PATH` names
//! the `claude` program (default: `claude` on the PATH); `TACO_CLAUDE_MODEL` is the model of new sessions.

use std::path::PathBuf;

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--version") {
        println!("taco-agent-claude {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.first().is_some_and(|a| a == "--") {
        args.remove(0);
    }
    let claude = std::env::var_os("TACO_CLAUDE_PATH").map_or_else(|| PathBuf::from("claude"), PathBuf::from);
    let config = taco_agent_claude::adapter::Config { claude, extra_args: args };
    if let Err(e) = taco_agent_claude::adapter::run(config, std::io::stdin(), std::io::stdout()) {
        eprintln!("taco-agent-claude: {e}");
        std::process::exit(1);
    }
}
