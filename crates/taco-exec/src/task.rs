//! The task model (spec 7.3, 8): a command on an immutable snapshot, with requirements.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// The kinds of work a node can do (spec 7.3). One enum is shared by the task model, the bid
/// filters in `taco-node` and the machine and project exclusions in `taco-policy`, so a rule
/// that names a kind and a task that has one cannot drift apart.
///
/// An exclusion applies to all projects or to one project and is checked in the filter phase of
/// a bid: an excluded machine sends no offer, pinning a task to a machine that excludes its kind
/// is rejected with a message, and the "why here" view shows the exclusion as the reason a node
/// dropped out (spec 7.1, 7.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum WorkKind {
    Build,
    Test,
    Format,
    Agent,
    Lsp,
    /// An interactive shell that another device of the group opens on this machine.
    Shell,
}

impl WorkKind {
    /// Every kind, in the order the group panel lists them.
    pub const ALL: [WorkKind; 6] = [Self::Build, Self::Test, Self::Format, Self::Agent, Self::Lsp, Self::Shell];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Test => "test",
            Self::Format => "format",
            Self::Agent => "agent",
            Self::Lsp => "lsp",
            Self::Shell => "shell",
        }
    }

    /// Short tasks are bid for on every request; long-running services are placed once
    /// (spec 7.3).
    pub fn is_short(self) -> bool {
        matches!(self, Self::Build | Self::Test | Self::Format)
    }
}

impl fmt::Display for WorkKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for WorkKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "build" => Ok(Self::Build),
            "test" => Ok(Self::Test),
            "format" => Ok(Self::Format),
            "agent" => Ok(Self::Agent),
            "lsp" => Ok(Self::Lsp),
            "shell" => Ok(Self::Shell),
            other => Err(format!("unknown work kind `{other}`")),
        }
    }
}

/// The id of an immutable snapshot (a git object id, spec 6.1).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SnapshotId(pub String);

impl fmt::Display for SnapshotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TaskId(pub u64);

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "task-{}", self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    Linux,
    Windows,
    Macos,
    Android,
}

impl Os {
    /// The system this binary runs on, or `None` for one the model does not list.
    pub fn current() -> Option<Os> {
        if cfg!(target_os = "android") {
            Some(Os::Android)
        } else if cfg!(target_os = "linux") {
            Some(Os::Linux)
        } else if cfg!(target_os = "windows") {
            Some(Os::Windows)
        } else if cfg!(target_os = "macos") {
            Some(Os::Macos)
        } else {
            None
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Os::Linux => "linux",
            Os::Windows => "windows",
            Os::Macos => "macos",
            Os::Android => "android",
        }
    }
}

impl fmt::Display for Os {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A tool in a version or channel, e.g. `rust` `1.85` or `rust` `stable`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Toolchain {
    pub name: String,
    pub version: Option<String>,
}

impl Toolchain {
    pub fn new(name: &str, version: Option<&str>) -> Self {
        Toolchain { name: name.to_owned(), version: version.map(str::to_owned) }
    }

    /// Whether `self`, a toolchain installed on a machine, satisfies `required`. Names are
    /// equal; a required version matches an equal one or a prefix that ends at a dot
    /// (`1.85` is satisfied by `1.85.1`). A requirement without a version is satisfied by any.
    pub fn satisfies(&self, required: &Toolchain) -> bool {
        if self.name != required.name {
            return false;
        }
        match (&self.version, &required.version) {
            (_, None) => true,
            (None, Some(_)) => false,
            (Some(have), Some(want)) => {
                have == want || have.strip_prefix(want.as_str()).is_some_and(|rest| rest.starts_with('.'))
            }
        }
    }
}

impl fmt::Display for Toolchain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.version {
            Some(v) => write!(f, "{} {}", self.name, v),
            None => f.write_str(&self.name),
        }
    }
}

/// What a machine must have to run a task.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirements {
    pub os: Option<Os>,
    pub toolchains: Vec<Toolchain>,
    /// Labels the machine must carry.
    pub labels: BTreeSet<String>,
}

/// The program and its arguments, run in `cwd` (relative to the worktree root).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: Vec<(String, String)>,
}

impl Command {
    pub fn new(program: &str, args: &[&str]) -> Self {
        Command {
            program: program.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: String::new(),
            env: Vec::new(),
        }
    }
}

/// A file the task declares as a result, relative to the worktree root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactSpec {
    pub path: String,
}

/// Where a node fetches the snapshot of a task from: a git remote that holds it (the session
/// remote of the project) and, when the snapshot is the tip of a ref such as
/// `refs/taco/<group>/wip/<branch>`, that ref. A node may map the project to a remote of its own
/// (a path or a host name that is valid on that machine); the announcer's value is the default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotSource {
    pub remote: String,
    pub refname: Option<String>,
}

/// A command on an immutable snapshot. The snapshot never changes, so running the task twice
/// gives the same result and a task whose node vanished can be announced again (spec 7.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    /// The project (repository) the task belongs to, for per-project rules and warm caches.
    pub project: String,
    pub snapshot: SnapshotId,
    pub kind: WorkKind,
    pub command: Command,
    pub requirements: Requirements,
    pub artifacts: Vec<ArtifactSpec>,
    /// Where to fetch the snapshot from; `None` when every node is expected to have it.
    pub source: Option<SnapshotSource>,
}

impl Task {
    pub fn new(id: u64, project: &str, snapshot: &str, kind: WorkKind, command: Command) -> Self {
        Task {
            id: TaskId(id),
            project: project.to_owned(),
            snapshot: SnapshotId(snapshot.to_owned()),
            kind,
            command,
            requirements: Requirements::default(),
            artifacts: Vec::new(),
            source: None,
        }
    }

    pub fn with_source(mut self, source: SnapshotSource) -> Self {
        self.source = Some(source);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolchain_version_matching() {
        let have = Toolchain::new("rust", Some("1.85.1"));
        assert!(have.satisfies(&Toolchain::new("rust", Some("1.85"))));
        assert!(have.satisfies(&Toolchain::new("rust", Some("1.85.1"))));
        assert!(have.satisfies(&Toolchain::new("rust", None)));
        assert!(!have.satisfies(&Toolchain::new("rust", Some("1.8"))));
        assert!(!have.satisfies(&Toolchain::new("rust", Some("1.86"))));
        assert!(!have.satisfies(&Toolchain::new("node", None)));
        assert!(!Toolchain::new("rust", None).satisfies(&Toolchain::new("rust", Some("1.85"))));
    }

    #[test]
    fn work_kind_round_trips_through_text() {
        for k in WorkKind::ALL {
            assert_eq!(k.as_str().parse::<WorkKind>(), Ok(k));
        }
        assert!("deploy".parse::<WorkKind>().is_err());
        assert!(WorkKind::Test.is_short() && !WorkKind::Lsp.is_short());
    }
}
