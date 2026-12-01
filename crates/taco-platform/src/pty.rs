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
    /// The terminal's size in cells; 0 means the platform's default (24 rows by 80 columns).
    pub rows: u16,
    pub cols: u16,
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
    /// Tells the program the terminal now has `rows` by `cols` cells.
    fn resize(&mut self, rows: u16, cols: u16) -> Result<(), PlatformError>;
    fn kill(&mut self) -> Result<(), PlatformError>;
}
