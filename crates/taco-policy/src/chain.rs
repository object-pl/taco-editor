//! The filter chain of the bidding (spec 7.1): which machines may make an offer at all.
//! Scoring comes after it and never sees a machine the chain rejected.

use serde::{Deserialize, Serialize};
use taco_exec::Task;

use crate::machine::{Machine, NodeId, PowerState};
use crate::project::ProjectPolicy;

/// A task as the filters see it: the task and the pin the user set, if any.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub task: &'a Task,
    pub pin: Option<&'a NodeId>,
}

/// Why a machine dropped out: the filter that rejected it and the reason in words. The
/// reason is what the "why here" view shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejection {
    pub filter: String,
    pub reason: String,
}

/// One link of the chain. `Ok(())` passes the candidate to the next link; `Err(reason)` ends
/// the chain.
pub trait Filter: Send + Sync {
    fn name(&self) -> &'static str;
    fn check(&self, request: &Request<'_>, machine: &Machine) -> Result<(), String>;
}

pub struct FilterChain {
    links: Vec<Box<dyn Filter>>,
}

impl FilterChain {
    pub fn new(links: Vec<Box<dyn Filter>>) -> Self {
        FilterChain { links }
    }

    /// The chain of the spec, in its order: project policy, labels, pin, required system and
    /// toolchain, work-kind exclusions, machine rules.
    pub fn standard(policy: ProjectPolicy) -> Self {
        FilterChain::new(vec![
            Box::new(PolicyFilter { policy }),
            Box::new(LabelFilter),
            Box::new(PinFilter),
            Box::new(RequirementsFilter),
            Box::new(ExclusionFilter),
            Box::new(MachineRulesFilter),
        ])
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.links.iter().map(|l| l.name()).collect()
    }

    /// Runs the machine through the chain and stops at the first rejection.
    pub fn evaluate(&self, request: &Request<'_>, machine: &Machine) -> Result<(), Rejection> {
        for link in &self.links {
            link.check(request, machine).map_err(|reason| Rejection { filter: link.name().to_owned(), reason })?;
        }
        Ok(())
    }

    /// Like [`evaluate`](Self::evaluate) but ignoring one link by name. Used to ask why a pinned
    /// machine cannot take a task: the pin link itself is not the answer there.
    pub fn evaluate_without(&self, skip: &str, request: &Request<'_>, machine: &Machine) -> Result<(), Rejection> {
        for link in self.links.iter().filter(|l| l.name() != skip) {
            link.check(request, machine).map_err(|reason| Rejection { filter: link.name().to_owned(), reason })?;
        }
        Ok(())
    }
}

fn quoted(labels: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    labels.into_iter().map(|l| format!("`{}`", l.as_ref())).collect::<Vec<_>>().join(", ")
}

/// The hard rules of the project's `.taco/policy.toml`.
pub struct PolicyFilter {
    pub policy: ProjectPolicy,
}

impl Filter for PolicyFilter {
    fn name(&self) -> &'static str {
        "project policy"
    }

    fn check(&self, request: &Request<'_>, m: &Machine) -> Result<(), String> {
        let rules = &self.policy.execution;
        let missing: Vec<_> = rules.require_labels.difference(&m.labels).collect();
        if !missing.is_empty() {
            return Err(format!("project policy requires the label {} and the machine lacks it", quoted(missing)));
        }
        let forbidden: Vec<_> = rules.forbid_labels.intersection(&m.labels).collect();
        if !forbidden.is_empty() {
            return Err(format!("project policy forbids machines labelled {}", quoted(forbidden)));
        }
        if let Some(allowed) = &rules.allowed_kinds
            && !allowed.contains(&request.task.kind)
        {
            return Err(format!("project policy does not allow {} tasks to run on other machines", request.task.kind));
        }
        Ok(())
    }
}

/// Labels the task itself asks for.
pub struct LabelFilter;

impl Filter for LabelFilter {
    fn name(&self) -> &'static str {
        "labels"
    }

    fn check(&self, request: &Request<'_>, m: &Machine) -> Result<(), String> {
        let missing: Vec<_> = request.task.requirements.labels.difference(&m.labels).collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!("the task needs the label {} and the machine lacks it", quoted(missing)))
        }
    }
}

/// A pinned task goes to the pinned machine and nowhere else.
pub struct PinFilter;

impl Filter for PinFilter {
    fn name(&self) -> &'static str {
        "pin"
    }

    fn check(&self, request: &Request<'_>, m: &Machine) -> Result<(), String> {
        match request.pin {
            Some(pinned) if *pinned != m.id => Err(format!("the task is pinned to {pinned}")),
            _ => Ok(()),
        }
    }
}

/// The required system and toolchains.
pub struct RequirementsFilter;

impl Filter for RequirementsFilter {
    fn name(&self) -> &'static str {
        "system and toolchain"
    }

    fn check(&self, request: &Request<'_>, m: &Machine) -> Result<(), String> {
        let req = &request.task.requirements;
        if let Some(os) = req.os
            && m.os != Some(os)
        {
            let have = m.os.map_or("an unlisted system".to_owned(), |o| o.to_string());
            return Err(format!("the task needs {os} and the machine runs {have}"));
        }
        for want in &req.toolchains {
            if !m.toolchains.iter().any(|have| have.satisfies(want)) {
                return Err(format!("the task needs the toolchain {want}, not installed"));
            }
        }
        Ok(())
    }
}

/// "This machine takes no builds", for all projects or for one (spec 7.2).
pub struct ExclusionFilter;

impl Filter for ExclusionFilter {
    fn name(&self) -> &'static str {
        "work-kind exclusion"
    }

    fn check(&self, request: &Request<'_>, m: &Machine) -> Result<(), String> {
        let task = request.task;
        for e in &m.exclusions {
            if e.kind != task.kind {
                continue;
            }
            match &e.project {
                None => {
                    return Err(format!("the machine is excluded from {} for all projects", e.kind));
                }
                Some(p) if *p == task.project => {
                    return Err(format!("the machine is excluded from {} for the project {p}", e.kind));
                }
                Some(_) => {}
            }
        }
        Ok(())
    }
}

/// The owner's rules: "only on mains power", "do not wake".
pub struct MachineRulesFilter;

impl Filter for MachineRulesFilter {
    fn name(&self) -> &'static str {
        "machine rules"
    }

    fn check(&self, _request: &Request<'_>, m: &Machine) -> Result<(), String> {
        if m.rules.only_on_mains && m.power == PowerState::Battery {
            return Err("the machine takes work only on mains power and runs on battery".into());
        }
        if m.rules.do_not_wake && m.asleep {
            return Err("the machine is asleep and its rules say not to wake it".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use taco_exec::{Command, Os, Toolchain, WorkKind};

    use super::*;
    use crate::machine::{Exclusion, MachineRules};

    fn task(kind: WorkKind) -> Task {
        Task::new(1, "taco", "snap", kind, Command::new("cargo", &["build"]))
    }

    fn check(f: &dyn Filter, t: &Task, pin: Option<&NodeId>, m: &Machine) -> Result<(), String> {
        f.check(&Request { task: t, pin }, m)
    }

    fn policy(toml: &str) -> PolicyFilter {
        PolicyFilter { policy: ProjectPolicy::from_toml(toml).unwrap() }
    }

    #[test]
    fn policy_requires_the_company_label() {
        let f = policy("[execution]\nrequire_labels = [\"firmowa\"]\n");
        let t = task(WorkKind::Build);
        let mut m = Machine::new("desk");
        let err = check(&f, &t, None, &m).unwrap_err();
        assert!(err.contains("`firmowa`"), "{err}");
        m.labels.insert("firmowa".into());
        assert_eq!(check(&f, &t, None, &m), Ok(()));
    }

    #[test]
    fn policy_forbids_private_machines_and_limits_kinds() {
        let f = policy("[execution]\nforbid_labels = [\"prywatna\"]\nallowed_kinds = [\"build\", \"test\"]\n");
        let mut m = Machine::new("home");
        m.labels.insert("prywatna".into());
        assert!(check(&f, &task(WorkKind::Build), None, &m).unwrap_err().contains("`prywatna`"));
        m.labels.clear();
        assert_eq!(check(&f, &task(WorkKind::Build), None, &m), Ok(()));
        let err = check(&f, &task(WorkKind::Agent), None, &m).unwrap_err();
        assert!(err.contains("agent"), "{err}");
    }

    #[test]
    fn empty_policy_passes_everything() {
        let f = PolicyFilter { policy: ProjectPolicy::default() };
        assert_eq!(check(&f, &task(WorkKind::Lsp), None, &Machine::new("x")), Ok(()));
    }

    #[test]
    fn label_filter_checks_the_labels_the_task_asks_for() {
        let mut t = task(WorkKind::Build);
        t.requirements.labels.insert("gpu".into());
        let mut m = Machine::new("a");
        assert!(check(&LabelFilter, &t, None, &m).unwrap_err().contains("`gpu`"));
        m.labels.insert("gpu".into());
        assert_eq!(check(&LabelFilter, &t, None, &m), Ok(()));
        assert_eq!(check(&LabelFilter, &task(WorkKind::Build), None, &Machine::new("b")), Ok(()));
    }

    #[test]
    fn pin_passes_only_the_pinned_machine() {
        let t = task(WorkKind::Build);
        let pin = NodeId::new("desk");
        assert_eq!(check(&PinFilter, &t, Some(&pin), &Machine::new("desk")), Ok(()));
        let err = check(&PinFilter, &t, Some(&pin), &Machine::new("laptop")).unwrap_err();
        assert_eq!(err, "the task is pinned to desk");
        assert_eq!(check(&PinFilter, &t, None, &Machine::new("laptop")), Ok(()));
    }

    #[test]
    fn requirements_check_system_and_toolchain() {
        let mut t = task(WorkKind::Build);
        t.requirements.os = Some(Os::Linux);
        t.requirements.toolchains.push(Toolchain::new("rust", Some("1.85")));
        let mut m = Machine::new("a");
        m.os = Some(Os::Windows);
        assert!(check(&RequirementsFilter, &t, None, &m).unwrap_err().contains("needs linux"));
        m.os = Some(Os::Linux);
        let err = check(&RequirementsFilter, &t, None, &m).unwrap_err();
        assert!(err.contains("rust 1.85"), "{err}");
        m.toolchains.push(Toolchain::new("rust", Some("1.84.0")));
        assert!(check(&RequirementsFilter, &t, None, &m).is_err());
        m.toolchains.push(Toolchain::new("rust", Some("1.85.1")));
        assert_eq!(check(&RequirementsFilter, &t, None, &m), Ok(()));
    }

    #[test]
    fn exclusion_for_all_projects_and_for_one() {
        let mut m = Machine::new("laptop");
        m.exclusions.push(Exclusion { kind: WorkKind::Build, project: None });
        m.exclusions.push(Exclusion { kind: WorkKind::Test, project: Some("taco".into()) });

        let err = check(&ExclusionFilter, &task(WorkKind::Build), None, &m).unwrap_err();
        assert_eq!(err, "the machine is excluded from build for all projects");

        let err = check(&ExclusionFilter, &task(WorkKind::Test), None, &m).unwrap_err();
        assert_eq!(err, "the machine is excluded from test for the project taco");

        let mut other = task(WorkKind::Test);
        other.project = "other".into();
        assert_eq!(check(&ExclusionFilter, &other, None, &m), Ok(()));
        assert_eq!(check(&ExclusionFilter, &task(WorkKind::Format), None, &m), Ok(()));
    }

    #[test]
    fn machine_rules_mains_and_do_not_wake() {
        let t = task(WorkKind::Build);
        let mut m = Machine::new("a");
        m.rules = MachineRules { only_on_mains: true, do_not_wake: true };
        assert_eq!(check(&MachineRulesFilter, &t, None, &m), Ok(()));
        m.power = PowerState::Battery;
        assert!(check(&MachineRulesFilter, &t, None, &m).unwrap_err().contains("mains"));
        m.power = PowerState::Mains;
        m.asleep = true;
        assert!(check(&MachineRulesFilter, &t, None, &m).unwrap_err().contains("not to wake"));
        m.rules = MachineRules::default();
        m.power = PowerState::Battery;
        assert_eq!(check(&MachineRulesFilter, &t, None, &m), Ok(()), "no rules, no rejection");
    }

    #[test]
    fn the_chain_runs_in_spec_order_and_stops_at_the_first_rejection() {
        let chain =
            FilterChain::standard(ProjectPolicy::from_toml("[execution]\nrequire_labels = [\"firmowa\"]\n").unwrap());
        assert_eq!(
            chain.names(),
            ["project policy", "labels", "pin", "system and toolchain", "work-kind exclusion", "machine rules"]
        );
        let t = task(WorkKind::Build);
        let req = Request { task: &t, pin: None };

        // Fails the policy and the exclusion; policy comes first and is the one reported.
        let mut m = Machine::new("a");
        m.exclusions.push(Exclusion { kind: WorkKind::Build, project: None });
        let r = chain.evaluate(&req, &m).unwrap_err();
        assert_eq!(r.filter, "project policy");

        m.labels.insert("firmowa".into());
        let r = chain.evaluate(&req, &m).unwrap_err();
        assert_eq!(r.filter, "work-kind exclusion");

        m.exclusions.clear();
        assert_eq!(chain.evaluate(&req, &m), Ok(()));
    }

    #[test]
    fn a_pin_cannot_get_past_the_policy() {
        let chain =
            FilterChain::standard(ProjectPolicy::from_toml("[execution]\nrequire_labels = [\"firmowa\"]\n").unwrap());
        let t = task(WorkKind::Build);
        let pin = NodeId::new("home");
        let req = Request { task: &t, pin: Some(&pin) };
        // The pinned machine lacks the label: asking why, without the pin link, names the policy.
        let r = chain.evaluate_without("pin", &req, &Machine::new("home")).unwrap_err();
        assert_eq!(r.filter, "project policy");
    }
}
