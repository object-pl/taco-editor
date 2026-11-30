use std::io;

/// What can go wrong between Taco and an agent process.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("i/o: {0}")]
    Io(#[from] io::Error),
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("agent answered {method} with error {code}: {message}")]
    Rpc { method: String, code: i64, message: String },
    #[error("no answer to {0} in time")]
    Timeout(String),
    #[error("agent speaks protocol version {0}, which this build does not")]
    UnsupportedVersion(u64),
    #[error("agent process ended{}", tail(.0))]
    Exited(String),
    #[error("a prompt is already running")]
    Busy,
    #[error("agent is not running")]
    NotRunning,
    #[error("bad agent name {0:?}: use letters, digits, '.', '_' and '-'")]
    BadName(String),
    #[error("git {args}: {stderr}")]
    Git { args: String, stderr: String },
}

fn tail(stderr: &str) -> String {
    if stderr.is_empty() { String::new() } else { format!(", last stderr: {stderr}") }
}

pub type Result<T> = std::result::Result<T, AgentError>;
