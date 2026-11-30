//! The task model, PTY (ConPTY on Windows), output streams, and test events parsed from
//! structured output (cargo test JSON, JUnit). A task runs on an immutable snapshot, so it is
//! idempotent and can be announced again when its node disappears (spec 7.3, 8).
//!
//! Pattern: Command. Only the kinds of work are defined so far.

/// The kinds of work a node can do (spec 7.3). One enum is shared by the task model, the bid
/// filters in `taco-node` and the machine and project exclusions in `taco-policy`, so a rule
/// that names a kind and a task that has one cannot drift apart.
///
/// An exclusion applies to all projects or to one project and is checked in the filter phase of
/// a bid: an excluded machine sends no offer, pinning a task to a machine that excludes its kind
/// is rejected with a message, and the "why here" view shows the exclusion as the reason a node
/// dropped out (spec 7.1, 7.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WorkKind {
    Build,
    Test,
    Format,
    Agent,
    Lsp,
}
