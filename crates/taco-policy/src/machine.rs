//! What the filters know about a machine: its labels, rules and exclusions, and the facts a
//! node reports about itself (system, toolchains, power).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use taco_exec::{Os, Toolchain, WorkKind};

use crate::project::PolicyError;

/// The identity of a node in the group (its device key, spelled as text).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeId(pub String);

impl NodeId {
    pub fn new(s: &str) -> Self {
        NodeId(s.to_owned())
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PowerState {
    Mains,
    Battery,
}

/// "This machine does not take work of this kind", for every project or for one (spec 7.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exclusion {
    pub kind: WorkKind,
    /// `None` is all projects.
    #[serde(default)]
    pub project: Option<String>,
}

/// Rules the owner sets on a machine.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineRules {
    /// "Only on mains power": no offers while on battery.
    #[serde(default)]
    pub only_on_mains: bool,
    /// "Do not wake": no offers from a machine that is asleep.
    #[serde(default)]
    pub do_not_wake: bool,
}

/// The language servers this machine runs for other devices (`[lsp]` in `machine.toml`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LspSettings {
    /// Program names clients may start, resolved on the `PATH` of this machine. Empty means
    /// the default: `rust-analyzer` only.
    #[serde(default)]
    pub programs: Vec<String>,
}

/// The shells other devices open on this machine (`[shell]` in `machine.toml`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellSettings {
    /// The program of the shell. Empty means the shell of the user: `$SHELL`, else `sh` (PowerShell on
    /// Windows). A device never names a program.
    #[serde(default)]
    pub program: Option<String>,
}

/// One agent a device may start on this machine: the program and its arguments, as the owner
/// wrote them. A device names the kind and never sends a program or an argument.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentKindSettings {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// The agents this machine hosts for the group (`[agents]` in `machine.toml`). Hosting is on when
/// at least one repository and one kind are listed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSettings {
    /// Where the worktrees of agents go; a folder next to the group directory when empty.
    #[serde(default)]
    pub worktrees: Option<String>,
    /// Repositories agents may work in: name to the path of a checkout on this machine.
    #[serde(default)]
    pub repos: BTreeMap<String, String>,
    #[serde(default)]
    pub kinds: BTreeMap<String, AgentKindSettings>,
    /// Whether the sessions of one repository build into one Cargo target directory,
    /// `<worktrees>/.cargo-target/<repo>`, passed to the agent as `CARGO_TARGET_DIR`. On when
    /// unset; `false` leaves each worktree its own `target`.
    #[serde(default)]
    pub shared_cargo_target: Option<bool>,
    /// Whether the node allows once, without a person, a command that only reads inside the
    /// worktree (`crate::readonly`). Off when unset; the project's `[agents]` policy may switch it
    /// on or off as well, and a `false` on either side wins.
    #[serde(default)]
    pub auto_allow_read_only: Option<bool>,
}

/// The name of this device in the group (`[device]` in `machine.toml`). Unset means the name the
/// system gives it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceSettings {
    #[serde(default)]
    pub name: Option<String>,
}

/// Settings the owner gives a machine, read from a TOML file.
///
/// ```toml
/// labels = ["firmowa"]
/// [rules]
/// only_on_mains = true
/// [[exclude]]
/// kind = "build"
/// project = "taco"   # leave out for all projects
/// [lsp]
/// programs = ["rust-analyzer"]   # language servers clients may start here
/// [agents.repos]
/// demo = "/home/me/demo"      # repositories agents may work in
/// [shell]
/// program = "zsh"              # what other devices get as a shell here (default: $SHELL)
/// [agents.kinds.claude]
/// program = "node"             # what a device may start by name
/// args = ["/opt/acp/claude-agent-acp.js"]
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineSettings {
    #[serde(default)]
    pub labels: BTreeSet<String>,
    #[serde(default)]
    pub rules: MachineRules,
    #[serde(default, rename = "exclude")]
    pub exclusions: Vec<Exclusion>,
    #[serde(default)]
    pub lsp: LspSettings,
    #[serde(default)]
    pub agents: AgentSettings,
    #[serde(default)]
    pub shell: ShellSettings,
    #[serde(default)]
    pub device: DeviceSettings,
}

impl MachineSettings {
    pub fn from_toml(text: &str) -> Result<Self, PolicyError> {
        toml::from_str(text).map_err(|e| PolicyError(e.to_string()))
    }

    /// The text of a `machine.toml` with `[device] name` set to `name`; the rest stays as it was.
    /// Comments inside an earlier `[device]` table are not kept.
    pub fn with_device_name(text: &str, name: &str) -> String {
        let mut kept: Vec<&str> = Vec::new();
        let mut in_device = false;
        for line in text.lines() {
            let head = line.trim();
            if head.starts_with('[') {
                in_device = head == "[device]";
            }
            if !in_device {
                kept.push(line);
            }
        }
        while kept.last().is_some_and(|l| l.trim().is_empty()) {
            kept.pop();
        }
        let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
        let mut out = kept.join("\n");
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!("[device]\nname = \"{escaped}\"\n"));
        out
    }
}

/// A candidate for a task: the facts the filters look at. A node builds it from its
/// capabilities and its settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    pub id: NodeId,
    pub os: Option<Os>,
    pub toolchains: Vec<Toolchain>,
    pub power: PowerState,
    /// The machine is asleep and would have to be woken.
    pub asleep: bool,
    pub labels: BTreeSet<String>,
    pub rules: MachineRules,
    pub exclusions: Vec<Exclusion>,
}

impl Machine {
    pub fn new(id: &str) -> Self {
        Machine {
            id: NodeId::new(id),
            os: None,
            toolchains: Vec::new(),
            power: PowerState::Mains,
            asleep: false,
            labels: BTreeSet::new(),
            rules: MachineRules::default(),
            exclusions: Vec::new(),
        }
    }

    pub fn with_settings(mut self, s: &MachineSettings) -> Self {
        self.labels = s.labels.clone();
        self.rules = s.rules.clone();
        self.exclusions = s.exclusions.clone();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_device_name_is_set_in_a_file_and_the_rest_stays() {
        let text = "labels = [\"office\"]\n# keep\n[device]\nname = \"old\"\n[rules]\nonly_on_mains = true\n";
        let out = MachineSettings::with_device_name(text, "Fake \"Tab\"");
        let s = MachineSettings::from_toml(&out).unwrap();
        assert_eq!(s.device.name.as_deref(), Some("Fake \"Tab\""));
        assert!(s.rules.only_on_mains);
        assert!(out.contains("# keep"));
        assert_eq!(out.matches("[device]").count(), 1);
        let fresh = MachineSettings::with_device_name("", "x");
        assert_eq!(MachineSettings::from_toml(&fresh).unwrap().device.name.as_deref(), Some("x"));
        let again = MachineSettings::with_device_name(&out, "y");
        assert_eq!(MachineSettings::from_toml(&again).unwrap().device.name.as_deref(), Some("y"));
    }

    #[test]
    fn settings_parse_labels_rules_and_both_kinds_of_exclusion() {
        let s = MachineSettings::from_toml(
            r#"
labels = ["firmowa", "na baterii"]
[rules]
only_on_mains = true
[[exclude]]
kind = "build"
[[exclude]]
kind = "agent"
project = "taco"
"#,
        )
        .unwrap();
        assert!(s.labels.contains("firmowa"));
        assert!(s.rules.only_on_mains && !s.rules.do_not_wake);
        assert_eq!(s.exclusions[0], Exclusion { kind: WorkKind::Build, project: None });
        assert_eq!(s.exclusions[1].project.as_deref(), Some("taco"));
    }

    #[test]
    fn a_typo_in_settings_is_an_error_and_not_ignored() {
        assert!(MachineSettings::from_toml("[rules]\nonly_on_main = true\n").is_err());
        assert!(MachineSettings::from_toml("[[exclude]]\nkind = \"deploy\"\n").is_err());
    }

    #[test]
    fn agents_are_listed_by_kind_and_repository() {
        let m = MachineSettings::from_toml(
            "[agents.repos]\ndemo = \"/srv/demo\"\n[agents.kinds.claude]\nprogram = \"node\"\nargs = [\"acp.js\"]\n",
        )
        .unwrap();
        assert_eq!(m.agents.repos["demo"], "/srv/demo");
        assert_eq!(m.agents.kinds["claude"].args, ["acp.js"]);
        assert!(m.agents.kinds["claude"].env.is_empty());
        assert!(MachineSettings::default().agents.kinds.is_empty());
        assert!(MachineSettings::from_toml("[agents.kinds.x]\nprogam = \"typo\"\n").is_err());
        assert_eq!(m.agents.shared_cargo_target, None);
        let off = MachineSettings::from_toml("[agents]\nshared_cargo_target = false\n").unwrap();
        assert_eq!(off.agents.shared_cargo_target, Some(false));
        assert_eq!(m.agents.auto_allow_read_only, None);
        let read_only = MachineSettings::from_toml("[agents]\nauto_allow_read_only = true\n").unwrap();
        assert_eq!(read_only.agents.auto_allow_read_only, Some(true));
    }
}
