use std::path::PathBuf;
use std::time::Duration;

use crate::PlatformError;

/// A program to run in a pseudo-terminal.
#[derive(Clone, Debug, Default)]
pub struct PtySpec {
    pub program: String,
    pub args: Vec<String>,
    /// The working directory; empty means the current one.
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PtyEvent {
    /// Terminal output as the program wrote it, `\r\n` included.
    Output(Vec<u8>),
    /// The last event: the process ended and all its output was delivered.
    Exit(i32),
}

/// A running program. ConPTY on Windows, a Unix PTY elsewhere.
pub trait Pty {
    fn write(&mut self, bytes: &[u8]) -> Result<(), PlatformError>;
    /// The next event, waiting at most `timeout`; `None` on a timeout or after `Exit`.
    fn poll(&mut self, timeout: Duration) -> Option<PtyEvent>;
    fn kill(&mut self) -> Result<(), PlatformError>;
}
