//! The task model, PTY (ConPTY on Windows), output streams, and test events parsed from
//! structured output (cargo test JSON, JUnit). A task runs on an immutable snapshot, so it is
//! idempotent and can be announced again when its node disappears (spec 7.3, 8).
//!
//! Pattern: Command. A [`Task`] is a command on a snapshot id with requirements; [`pty`] runs
//! it, [`testevents`] and [`diagnostics`] turn its output into structured events, [`artifacts`]
//! collects the files the task declared, and [`run`] ties them together.

pub mod artifacts;
pub mod diagnostics;
pub mod env;
pub mod pty;
pub mod quiet;
pub mod run;
pub mod stream;
pub mod task;
pub mod testevents;

pub use quiet::quiet;
pub use task::{
    ArtifactSpec, Command, Os, Requirements, SnapshotId, SnapshotSource, Task, TaskId, Toolchain, WorkKind,
};
