//! What a node knows about itself and announces by gossip (spec 7): capabilities that change
//! rarely, and state that changes often (load, power, warm caches).

use std::collections::BTreeSet;
use std::fs;
use std::process::Command;

use serde::{Deserialize, Serialize};
use taco_exec::{Os, SnapshotId, Toolchain, WorkKind};
use taco_policy::{MachineSettings, NodeId, PowerState};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FormFactor {
    Desktop,
    Laptop,
    Server,
    Tablet,
}

impl std::fmt::Display for FormFactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            FormFactor::Desktop => "desktop",
            FormFactor::Laptop => "laptop",
            FormFactor::Server => "server",
            FormFactor::Tablet => "tablet",
        })
    }
}

impl FormFactor {
    pub fn is_stationary(self) -> bool {
        matches!(self, FormFactor::Desktop | FormFactor::Server)
    }
}

/// Capabilities of a machine (spec 7): system, architecture, cores, memory, toolchains,
/// power, labels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    pub os: Option<Os>,
    pub arch: String,
    pub cores: u32,
    pub memory_mb: Option<u64>,
    pub toolchains: Vec<Toolchain>,
    pub power: PowerState,
    pub form_factor: FormFactor,
    pub labels: BTreeSet<String>,
}

/// The reading of the power source. A trait because the way to read it differs per system
/// and a test needs to fake it.
pub trait PowerProbe {
    fn power(&self) -> PowerState;
}

/// Reads `/sys/class/power_supply` on Linux. Elsewhere it reports mains power: a Windows
/// and Android probe is still to be written, and a machine that is wrongly taken for mains-
/// powered can still be protected with a label or an exclusion.
pub struct SystemPower;

impl PowerProbe for SystemPower {
    fn power(&self) -> PowerState {
        let Ok(entries) = fs::read_dir("/sys/class/power_supply") else {
            return PowerState::Mains;
        };
        for e in entries.flatten() {
            let status = fs::read_to_string(e.path().join("status")).unwrap_or_default();
            if status.trim() == "Discharging" {
                return PowerState::Battery;
            }
        }
        PowerState::Mains
    }
}

/// Toolchains found on this machine: `rustc` with its version and each rustup toolchain by
/// its channel name (`stable`, `nightly`, `1.85`), so that both `1.85` and `stable` in a
/// `rust-toolchain.toml` can be matched.
pub fn probe_toolchains() -> Vec<Toolchain> {
    let mut out = Vec::new();
    if let Some(v) = run_text("rustc", &["--version"])
        && let Some(ver) = v.split_whitespace().nth(1)
    {
        out.push(Toolchain::new("rust", Some(ver)));
    }
    if let Some(list) = run_text("rustup", &["toolchain", "list"]) {
        for line in list.lines() {
            let name = line.split_whitespace().next().unwrap_or("");
            // `stable-x86_64-unknown-linux-gnu` -> `stable`; `1.85.0-x86_64-pc-windows-msvc`.
            let channel = name.split("-x86_64").next().unwrap_or(name);
            let channel = channel.split("-aarch64").next().unwrap_or(channel);
            if !channel.is_empty() {
                let t = Toolchain::new("rust", Some(channel));
                if !out.contains(&t) {
                    out.push(t);
                }
            }
        }
    }
    out
}

fn run_text(program: &str, args: &[&str]) -> Option<String> {
    let out = taco_exec::quiet(Command::new(program).args(args)).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The label a node announces while the owner has paused it.
pub const PAUSED_LABEL: &str = "paused";

/// The label a node announces while it is in the background: the app of a tablet that is not on the
/// screen, a desktop node none of whose editor windows is in the front. Gossip carries it, so the
/// other devices show the node as idle at once and not when its silence has lasted long enough.
pub const BACKGROUND_LABEL: &str = "background";

/// Current group protocol version announced in `Capabilities::labels` so gossip keeps wire
/// compatibility with older nodes (nodes without a `proto:` label are treated as version 1).
pub const GROUP_PROTOCOL_VERSION: u32 = 2;

const PROTOCOL_PREFIX: &str = "proto:";
const BUILD_VERSION_PREFIX: &str = "ver:";

/// Label carrying this node's protocol version in gossip.
pub fn protocol_label(version: u32) -> String {
    format!("{PROTOCOL_PREFIX}{version}")
}

/// Label carrying this node's build version in gossip.
pub fn build_version_label(version: &str) -> String {
    format!("{BUILD_VERSION_PREFIX}{version}")
}

/// The label a node announces for a work kind it excludes for every project. The exclusions travel
/// in the labels, which gossip already carries, so the gossip format stays as it was and an older
/// node in the group is still understood.
pub fn excluded_label(kind: WorkKind) -> String {
    format!("no:{kind}")
}

/// The settings of a machine with the labels its gossip carries: its own, and the exclusions that hold
/// for every project.
pub fn with_announced_exclusions(settings: &MachineSettings) -> MachineSettings {
    let mut out = settings.clone();
    for e in settings.exclusions.iter().filter(|e| e.project.is_none()) {
        out.labels.insert(excluded_label(e.kind));
    }
    out
}

impl Capabilities {
    /// Whether the node announced that it takes no work of `kind`.
    pub fn excludes(&self, kind: WorkKind) -> bool {
        self.labels.contains(&excluded_label(kind))
    }

    /// Whether the node announced that the owner paused it.
    pub fn paused(&self) -> bool {
        self.labels.contains(PAUSED_LABEL)
    }

    /// Whether the node announced that it is in the background.
    pub fn background(&self) -> bool {
        self.labels.contains(BACKGROUND_LABEL)
    }

    /// Protocol version announced by this node, defaulting to `1` for older nodes that do not send
    /// a `proto:<n>` label.
    pub fn protocol_version(&self) -> u32 {
        self.labels
            .iter()
            .find_map(|l| l.strip_prefix(PROTOCOL_PREFIX).and_then(|v| v.parse::<u32>().ok()))
            .unwrap_or(1)
    }

    /// Build version announced by this node, if present.
    pub fn build_version(&self) -> Option<&str> {
        self.labels.iter().find_map(|l| l.strip_prefix(BUILD_VERSION_PREFIX)).filter(|s| !s.is_empty())
    }
}

impl Capabilities {
    /// Gathers the capabilities of this machine. The labels come from the owner's settings;
    /// the form factor is the owner's statement too, since a machine cannot tell a laptop
    /// that is always docked from a desktop.
    pub fn gather_local(settings: &MachineSettings, form_factor: FormFactor, power: &dyn PowerProbe) -> Self {
        let mut sys = sysinfo::System::new();
        sys.refresh_memory();
        let memory_mb = Some(sys.total_memory() / (1024 * 1024)).filter(|m| *m > 0);
        Capabilities {
            os: Os::current(),
            arch: std::env::consts::ARCH.to_owned(),
            cores: std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
            memory_mb,
            toolchains: probe_toolchains(),
            power: power.power(),
            form_factor,
            labels: settings.labels.clone(),
        }
    }
}

/// What a node announces by gossip: capabilities plus the state that changes during the day.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeState {
    pub id: NodeId,
    pub caps: Capabilities,
    /// Tasks running now.
    pub running: u32,
    /// The node is asleep and would have to be woken.
    pub asleep: bool,
    /// Projects with a warm `target/` on this node.
    pub warm_projects: BTreeSet<String>,
    /// Snapshots already in the node's object store.
    pub snapshots: BTreeSet<SnapshotId>,
    /// The share of the last day the node was reachable, 0.0 to 1.0.
    pub availability: f64,
}

impl NodeState {
    /// A node with the given capabilities and nothing else known yet.
    pub fn new(id: &str, caps: Capabilities) -> Self {
        NodeState {
            id: NodeId::new(id),
            caps,
            running: 0,
            asleep: false,
            warm_projects: BTreeSet::new(),
            snapshots: BTreeSet::new(),
            availability: 1.0,
        }
    }

    /// Share of the cores busy, 0.0 to 1.0.
    pub fn load(&self) -> f64 {
        (f64::from(self.running) / f64::from(self.caps.cores.max(1))).min(1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(PowerState);
    impl PowerProbe for Fixed {
        fn power(&self) -> PowerState {
            self.0
        }
    }

    #[test]
    fn local_capabilities_describe_this_machine() {
        let settings = MachineSettings::from_toml("labels = [\"firmowa\"]\n").unwrap();
        let c = Capabilities::gather_local(&settings, FormFactor::Laptop, &Fixed(PowerState::Battery));
        assert_eq!(c.os, Os::current());
        assert_eq!(c.arch, std::env::consts::ARCH);
        assert!(c.cores >= 1);
        assert!(c.memory_mb.is_some_and(|m| m > 64), "{:?}", c.memory_mb);
        assert_eq!(c.power, PowerState::Battery);
        assert!(c.labels.contains("firmowa"));
        assert_eq!(c.form_factor, FormFactor::Laptop);
        // The test itself runs under cargo, so rustc exists.
        assert!(c.toolchains.iter().any(|t| t.name == "rust"), "{:?}", c.toolchains);
    }

    #[test]
    fn exclusions_for_every_project_and_a_pause_travel_in_the_labels() {
        let settings = MachineSettings::from_toml(
            "labels = [\"firmowa\"]
[[exclude]]
kind = \"build\"
[[exclude]]
kind = \"test\"
project = \"demo\"
",
        )
        .unwrap();
        let announced = with_announced_exclusions(&settings);
        let mut c = Capabilities::gather_local(&announced, FormFactor::Laptop, &Fixed(PowerState::Mains));
        assert!(c.excludes(WorkKind::Build));
        // An exclusion for one project is not an exclusion of the kind.
        assert!(!c.excludes(WorkKind::Test));
        assert!(c.labels.contains("firmowa") && !c.paused());
        c.labels.insert(PAUSED_LABEL.to_owned());
        assert!(c.paused());
    }

    #[test]
    fn load_is_the_share_of_busy_cores() {
        let settings = MachineSettings::default();
        let mut caps = Capabilities::gather_local(&settings, FormFactor::Desktop, &Fixed(PowerState::Mains));
        caps.cores = 4;
        let mut s = NodeState::new("a", caps);
        assert_eq!(s.load(), 0.0);
        s.running = 1;
        assert_eq!(s.load(), 0.25);
        s.running = 9;
        assert_eq!(s.load(), 1.0);
    }

    #[test]
    fn protocol_and_build_version_travel_in_labels_with_v1_default() {
        let mut c =
            Capabilities::gather_local(&MachineSettings::default(), FormFactor::Desktop, &Fixed(PowerState::Mains));
        assert_eq!(c.protocol_version(), 1);
        assert_eq!(c.build_version(), None);
        c.labels.insert(protocol_label(GROUP_PROTOCOL_VERSION));
        c.labels.insert(build_version_label("0.2.0"));
        assert_eq!(c.protocol_version(), GROUP_PROTOCOL_VERSION);
        assert_eq!(c.build_version(), Some("0.2.0"));
    }
}
