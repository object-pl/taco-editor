//! The node daemon. The same binary runs on every machine, and roles (runner, agent host,
//! session holder) come out of bidding, not out of installation (spec 3, 7).
//!
//! Defines `Workspace`, the API of a node for the UI (pattern: Facade). A remote node is a proxy
//! of the same trait (pattern: Proxy, spec 10), which is why it has two implementations.
//!
//! Capabilities ([`caps`]), Contract Net bidding (Strategy for scoring in [`score`], Chain of
//! Responsibility for filters in `taco-policy`), the announcer ([`sched`]) and task execution
//! ([`bid::execute`]). The filter phase drops a node that excludes the kind of work
//! (`taco_exec::WorkKind`) and records why (spec 7.1, 7.2). Gossip and bids go through the
//! [`transport::Transport`] trait: [`transport::InProcessHub`] for tests and `taco_net::ContractNet` over iroh.

pub mod bid;
pub mod caps;
pub mod group;
pub mod history;
pub mod launch;
pub mod lsp;
pub mod sched;
pub mod score;
pub mod shell;
pub mod transport;

use std::io;
use std::path::{Path, PathBuf};

/// A repository checkout the UI works on, local or on another node.
pub trait Workspace {
    /// The entries of a directory, relative to the workspace root.
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>>;

    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;

    fn write(&self, path: &Path, contents: &[u8]) -> io::Result<()>;

    /// Whether `path` is a directory. The default says a path is one when it can be listed;
    /// an implementation that knows better (a local disk) overrides it.
    fn is_dir(&self, path: &Path) -> bool {
        self.list(path).is_ok()
    }
}
