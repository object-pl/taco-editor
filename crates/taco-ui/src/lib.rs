//! Widgets, layout (taffy), text (cosmic-text or parley), the scene and the accessibility tree.
//!
//! Built only for the editor needs. Rustaco is embedded as one element. Every widget emits
//! an accessibility node, and every action is reachable from the keyboard (spec 5, 5.1).
//! Patterns: Composite (widget tree, accessibility tree), Flyweight (glyph atlas, styles).
//!
//! Nothing is implemented yet. The first code here will come out of `spikes/text-area`.
