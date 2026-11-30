//! The node daemon. The same binary runs on every machine, and roles (runner, agent host,
//! session holder) come out of bidding, not out of installation (spec 3, 7).
//!
//! Defines `Workspace`, the API of a node for the UI (pattern: Facade). A remote node is a proxy
//! of the same trait (pattern: Proxy, spec 10), which is why it has two implementations.
//!
//! Capabilities, Contract Net bidding (Strategy for scoring, Chain of Responsibility for
//! filters) and task execution are not written yet. The filter phase will drop a node that
//! excludes the kind of work (`taco_exec::WorkKind`) and record why (spec 7.1, 7.2).

use std::io;
use std::path::{Path, PathBuf};

/// A repository checkout the UI works on, local or on another node.
pub trait Workspace {
    /// The entries of a directory, relative to the workspace root.
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>>;

    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;

    fn write(&self, path: &Path, contents: &[u8]) -> io::Result<()>;
}
