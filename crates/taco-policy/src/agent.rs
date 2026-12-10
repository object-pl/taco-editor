//! The `[agents]` part of `.taco/policy.toml`: rules that answer an agent's permission request
//! before the user sees it (spec 9). The rules are plain data. Matching a request against the
//! tool kinds and paths of ACP lives in `taco-agents`, which passes strings in.
//!
//! ```toml
//! [agents]
//! default = "ask"
//!
//! [[agents.rules]]
//! action = "allow"
//! kinds = ["read", "search"]
//!
//! [[agents.rules]]
//! action = "deny"
//! paths = [".taco/**", ".env"]
//! ```
//!
//! Among the rules that match, the strictest one wins (deny, then ask, then allow), so the order
//! of the file never turns a deny into an allow.

use serde::{Deserialize, Serialize};

/// What the automatic policy decides about a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Allow,
    Ask,
    Deny,
}

/// One rule. An empty `kinds` matches every kind. An empty `paths` matches every request; a
/// non-empty one matches only when the request touches at least one path and every path matches
/// one of the globs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentRule {
    pub action: Verdict,
    #[serde(default)]
    pub kinds: Vec<String>,
    #[serde(default)]
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentPolicy {
    /// The verdict when no rule matches. Defaults to `ask`.
    #[serde(default = "ask")]
    pub default: Verdict,
    #[serde(default)]
    pub rules: Vec<AgentRule>,
    /// `auto_allow_read_only`: allow a command once without a person when
    /// [`crate::readonly::is_read_only_command`] says it only reads inside the worktree. Only
    /// `machine.toml` switches it on; a project can only switch it off with `false`. See
    /// [`AgentPolicy::with_machine_read_only`].
    #[serde(default)]
    pub auto_allow_read_only: Option<bool>,
}

fn ask() -> Verdict {
    Verdict::Ask
}

impl Default for AgentPolicy {
    fn default() -> Self {
        Self { default: Verdict::Ask, rules: Vec::new(), auto_allow_read_only: None }
    }
}

/// The verdict and the rule that produced it (`None` when the default applied).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub verdict: Verdict,
    pub rule: Option<usize>,
}

impl AgentPolicy {
    /// The policy with `auto_allow_read_only` decided for one machine: on only when `machine`
    /// says `true` and the project does not say `false`. A project's `true` counts for nothing,
    /// because the repository may come from outside; see [`AgentPolicy::ignores_project_read_only`].
    pub fn with_machine_read_only(mut self, machine: Option<bool>) -> Self {
        let on = machine == Some(true) && self.auto_allow_read_only != Some(false);
        self.auto_allow_read_only = Some(on);
        self
    }

    /// Whether the project's own policy asks for `auto_allow_read_only = true`, which only
    /// `machine.toml` may switch on. Read before [`AgentPolicy::with_machine_read_only`].
    pub fn ignores_project_read_only(&self) -> bool {
        self.auto_allow_read_only == Some(true)
    }

    /// Whether read-only commands are allowed without a person (after
    /// [`AgentPolicy::with_machine_read_only`]).
    pub fn allows_read_only_commands(&self) -> bool {
        self.auto_allow_read_only == Some(true)
    }

    /// `paths` are relative to the worktree and use `/`.
    pub fn decide(&self, kind: &str, paths: &[String]) -> Decision {
        let mut best: Option<(Verdict, usize)> = None;
        for (index, rule) in self.rules.iter().enumerate() {
            if rule.matches(kind, paths) && best.is_none_or(|(v, _)| rule.action > v) {
                best = Some((rule.action, index));
            }
        }
        match best {
            Some((verdict, index)) => Decision { verdict, rule: Some(index) },
            None => Decision { verdict: self.default, rule: None },
        }
    }
}

impl AgentRule {
    fn matches(&self, kind: &str, paths: &[String]) -> bool {
        if !self.kinds.is_empty() && !self.kinds.iter().any(|k| k == kind) {
            return false;
        }
        if self.paths.is_empty() {
            return true;
        }
        !paths.is_empty() && paths.iter().all(|p| self.paths.iter().any(|g| glob_matches(g, p)))
    }
}

/// `*` matches within one path segment, `**` across segments, `?` one character that is not `/`.
/// A trailing `/**` also matches the directory itself.
pub fn glob_matches(glob: &str, path: &str) -> bool {
    fn go(g: &[u8], p: &[u8]) -> bool {
        match g.split_first() {
            None => p.is_empty(),
            Some((b'*', rest)) if rest.first() == Some(&b'*') => {
                let rest = &rest[1..];
                // `**/` also matches zero segments.
                let rest_no_slash = rest.strip_prefix(b"/");
                (0..=p.len()).any(|i| go(rest, &p[i..]) || rest_no_slash.is_some_and(|r| go(r, &p[i..])))
            }
            Some((b'*', rest)) => {
                let end = p.iter().position(|&c| c == b'/').unwrap_or(p.len());
                (0..=end).any(|i| go(rest, &p[i..]))
            }
            Some((b'?', rest)) => p.first().is_some_and(|&c| c != b'/') && go(rest, &p[1..]),
            Some((&c, rest)) => p.first() == Some(&c) && go(rest, &p[1..]),
        }
    }
    let direct = go(glob.as_bytes(), path.as_bytes());
    direct || glob.strip_suffix("/**").is_some_and(|dir| dir == path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProjectPolicy;

    fn paths(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn auto_allow_read_only_is_on_only_when_the_machine_says_true_and_the_project_does_not_say_false() {
        let project = |text: &str| ProjectPolicy::from_toml(text).unwrap().agents;
        assert_eq!(project("").auto_allow_read_only, None);
        let on = project("[agents]\nauto_allow_read_only = true\n");
        let off = project("[agents]\nauto_allow_read_only = false\n");
        let unset = project("[agents]\n");
        assert_eq!(on.auto_allow_read_only, Some(true));
        assert!(on.ignores_project_read_only());
        assert!(!off.ignores_project_read_only() && !unset.ignores_project_read_only());
        for (policy, machine, expected) in [
            (&unset, None, false),
            (&unset, Some(true), true),
            (&unset, Some(false), false),
            // The project cannot switch it on: the repository may come from outside.
            (&on, None, false),
            (&on, Some(true), true),
            (&on, Some(false), false),
            (&off, None, false),
            (&off, Some(true), false),
            (&off, Some(false), false),
        ] {
            let merged = policy.clone().with_machine_read_only(machine);
            assert_eq!(
                merged.allows_read_only_commands(),
                expected,
                "{:?} with {machine:?}",
                policy.auto_allow_read_only
            );
        }
        assert!(!AgentPolicy::default().allows_read_only_commands());
    }

    #[test]
    fn globs() {
        assert!(glob_matches("src/**", "src/a/b.rs"));
        assert!(glob_matches("src/**", "src"));
        assert!(glob_matches("*.rs", "main.rs"));
        assert!(!glob_matches("*.rs", "src/main.rs"));
        assert!(glob_matches("**/*.rs", "main.rs"));
        assert!(glob_matches("**/*.rs", "a/b/main.rs"));
        assert!(glob_matches(".env", ".env"));
        assert!(!glob_matches(".env", ".env.local"));
        assert!(glob_matches("a?c", "abc"));
        assert!(!glob_matches("a?c", "a/c"));
        assert!(!glob_matches("src/**", "srcx/a"));
    }

    #[test]
    fn nothing_matching_falls_back_to_the_default() {
        let p = AgentPolicy::default();
        assert_eq!(p.decide("edit", &paths(&["a.rs"])), Decision { verdict: Verdict::Ask, rule: None });
    }

    #[test]
    fn the_strictest_matching_rule_wins_whatever_the_order() {
        let p = ProjectPolicy::from_toml(
            "[agents]\n[[agents.rules]]\naction = \"deny\"\npaths = [\".env\"]\n[[agents.rules]]\naction = \"allow\"\nkinds = [\"read\"]\n",
        )
        .unwrap()
        .agents;
        assert_eq!(p.decide("read", &paths(&["src/a.rs"])).verdict, Verdict::Allow);
        assert_eq!(p.decide("read", &paths(&[".env"])), Decision { verdict: Verdict::Deny, rule: Some(0) });
        // One forbidden path among several is enough.
        assert_eq!(p.decide("read", &paths(&["src/a.rs", ".env"])).verdict, Verdict::Allow);
    }

    #[test]
    fn a_path_rule_needs_all_paths_to_match_and_at_least_one_path() {
        let p = AgentPolicy {
            default: Verdict::Ask,
            rules: vec![AgentRule { action: Verdict::Allow, kinds: vec!["edit".into()], paths: vec!["src/**".into()] }],
            ..Default::default()
        };
        assert_eq!(p.decide("edit", &paths(&["src/a.rs", "src/b/c.rs"])).verdict, Verdict::Allow);
        assert_eq!(p.decide("edit", &paths(&["src/a.rs", "Cargo.toml"])).verdict, Verdict::Ask);
        assert_eq!(p.decide("edit", &[]).verdict, Verdict::Ask);
        assert_eq!(p.decide("execute", &paths(&["src/a.rs"])).verdict, Verdict::Ask);
    }

    #[test]
    fn typos_in_the_agents_section_fail() {
        assert!(ProjectPolicy::from_toml("[agents]\ndefault = \"maybe\"\n").is_err());
        assert!(ProjectPolicy::from_toml("[agents]\n[[agents.rules]]\naction = \"allow\"\npath = [\"x\"]\n").is_err());
        assert!(ProjectPolicy::from_toml("[agents]\n[[agents.rules]]\nkinds = [\"read\"]\n").is_err());
    }
}
