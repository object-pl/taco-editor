//! The Agent Client Protocol adapter (version 1, with a layer that allows moving to version 2)
//! and the approvals inbox. A request is handled by the automatic policy first and then by the
//! user, and only devices of the session owner's group can approve (spec 9).
//!
//! Patterns: Adapter, Observer. Nothing is implemented yet.
