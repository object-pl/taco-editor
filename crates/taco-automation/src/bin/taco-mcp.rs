//! `taco-mcp`: an MCP server on stdio that drives a running Taco. See `docs/testing.md`.

use std::io::{BufRead, Write};

fn main() {
    let mut server = taco_automation::mcp::McpServer::from_env();
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if let Some(answer) = server.handle(&line)
            && writeln!(out, "{answer}").and_then(|_| out.flush()).is_err()
        {
            break;
        }
    }
}
