//! Hard constraints, project policies (`.taco/policy.toml` on a protected branch) and machine
//! labels. User settings run only inside what the policy allows (spec 7.2, 11.3).
//!
//! Machine exclusions live here too: a machine can be excluded from a `taco_exec::WorkKind`
//! (build, tests, formatting, agents, LSP), for all projects or for one. The exclusion is one
//! link in the bid filter chain, so an excluded machine sends no offer, and the reason it
//! dropped out is reported to the "why here" view (spec 7.1, 7.2). The filter itself is
//! written together with the chain in `taco-node`.
//!
//! Pattern: Chain of Responsibility. Nothing is implemented yet.
