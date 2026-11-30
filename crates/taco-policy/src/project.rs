//! `.taco/policy.toml`: the hard rules of a project (spec 11.3). The file lives on a protected
//! branch and changes through review like code.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use taco_exec::WorkKind;

use crate::agent::AgentPolicy;

#[derive(Debug, PartialEq, Eq)]
pub struct PolicyError(pub String);

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid policy: {}", self.0)
    }
}

impl std::error::Error for PolicyError {}

/// The hard rules. An unknown key is an error, not ignored: a misspelled rule that silently
/// allows everything would be worse than a policy that does not load.
///
/// ```toml
/// [execution]
/// require_labels = ["firmowa"]
/// forbid_labels = ["prywatna"]
/// allowed_kinds = ["build", "test", "format"]
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectPolicy {
    #[serde(default)]
    pub execution: ExecutionPolicy,
    /// Automatic answers to agents' permission requests (spec 9). A policy file without the
    /// section means "ask about everything". Older builds reject the new section as an unknown key.
    #[serde(default)]
    pub agents: AgentPolicy,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionPolicy {
    /// A machine must carry all of these labels to run the project's work.
    #[serde(default)]
    pub require_labels: BTreeSet<String>,
    /// A machine carrying any of these never runs the project's work.
    #[serde(default)]
    pub forbid_labels: BTreeSet<String>,
    /// When present, only these kinds of work run on other machines.
    #[serde(default)]
    pub allowed_kinds: Option<BTreeSet<WorkKind>>,
}

impl ProjectPolicy {
    pub fn from_toml(text: &str) -> Result<Self, PolicyError> {
        toml::from_str(text).map_err(|e| PolicyError(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_company_rule_parses() {
        let p = ProjectPolicy::from_toml("[execution]\nrequire_labels = [\"firmowa\"]\n").unwrap();
        assert!(p.execution.require_labels.contains("firmowa"));
        assert!(p.execution.allowed_kinds.is_none());
    }

    #[test]
    fn an_empty_file_is_a_policy_that_allows_everything() {
        assert_eq!(ProjectPolicy::from_toml("").unwrap(), ProjectPolicy::default());
    }

    #[test]
    fn allowed_kinds_parse_and_unknown_things_fail() {
        let p = ProjectPolicy::from_toml("[execution]\nallowed_kinds = [\"build\", \"test\"]\n").unwrap();
        assert_eq!(p.execution.allowed_kinds, Some([WorkKind::Build, WorkKind::Test].into_iter().collect()));
        assert!(ProjectPolicy::from_toml("[execution]\nrequire_label = [\"x\"]\n").is_err());
        assert!(ProjectPolicy::from_toml("[execution]\nallowed_kinds = [\"deploy\"]\n").is_err());
        assert!(ProjectPolicy::from_toml("[exec]\n").is_err());
        assert!(ProjectPolicy::from_toml("= broken").is_err());
    }
}
