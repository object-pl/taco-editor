//! Hard constraints, project policies (`.taco/policy.toml` on a protected branch) and machine
//! labels. User settings run only inside what the policy allows (spec 7.2, 11.3).
//!
//! Machine exclusions live here too: a machine can be excluded from a `taco_exec::WorkKind`
//! (build, tests, formatting, agents, LSP), for all projects or for one. The exclusion is one
//! link in the bid filter chain, so an excluded machine sends no offer, and the reason it
//! dropped out is reported to the "why here" view (spec 7.1, 7.2).
//!
//! Pattern: Chain of Responsibility ([`FilterChain`]). Every [`Filter`] either passes the
//! candidate on or rejects it with a reason, and the first rejection ends the chain. The
//! order is the order of the spec: project policy, labels, pin, system and toolchain,
//! exclusions, machine rules. Policy comes first, so nothing a user sets can reach a machine the
//! policy forbids (review checklist, item 9).

pub mod agent;
pub mod chain;
pub mod machine;
pub mod project;
pub mod readonly;

pub use agent::{AgentPolicy, AgentRule, Decision, Verdict};
pub use chain::{
    ExclusionFilter, Filter, FilterChain, LabelFilter, MachineRulesFilter, PinFilter, PolicyFilter, Rejection, Request,
    RequirementsFilter,
};
pub use machine::{
    AgentKindSettings, AgentSettings, Exclusion, Machine, MachineRules, MachineSettings, NodeId, PowerState,
    ShellSettings,
};
pub use project::{ExecutionPolicy, PolicyError, ProjectPolicy};
pub use readonly::is_read_only_command;
