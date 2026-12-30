//! `taco-agent-claude [claude options...]`: ACP on stdio. Every argument is passed on to each `claude` process
//! it starts (`--model`, `--allowedTools`, `--disallowedTools`, `--settings`, ...).
//!
//! - `TACO_CLAUDE_PATH`: the `claude` program (default: `claude` on the PATH).
//! - `TACO_CLAUDE_MODEL`: the model of new sessions (`--model`).
//! - `TACO_CLAUDE_APPROVAL`: `hook` (default) or `mcp`, how permission prompts reach the adapter.
//!
//! `taco-agent-claude hook URL` is not for people: it is the command of the permission hook that the adapter gives
//! to `claude` with `--settings`.

use std::path::PathBuf;

use taco_agent_claude::adapter::{self, Approval, Config};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") => return println!("taco-agent-claude {}", env!("CARGO_PKG_VERSION")),
        Some("hook") if args.len() == 2 => {
            let _ = taco_agent_claude::mcp::run_hook(&args[1], std::io::stdin(), std::io::stdout());
            return;
        }
        Some("--") => {
            args.remove(0);
        }
        _ => {}
    }
    let claude = std::env::var_os("TACO_CLAUDE_PATH").map_or_else(|| PathBuf::from("claude"), PathBuf::from);
    let approval = match std::env::var("TACO_CLAUDE_APPROVAL").as_deref() {
        Ok("mcp") => Approval::Mcp,
        _ => Approval::Hook,
    };
    let hook_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("taco-agent-claude"));
    let config = Config { claude, extra_args: args, approval, hook_exe };
    if let Err(e) = adapter::run(config, std::io::stdin(), std::io::stdout()) {
        eprintln!("taco-agent-claude: {e}");
        std::process::exit(1);
    }
}
