//! The browser implementation of `taco_platform::Platform` for WASM: canvas, hidden text input
//! for keyboard and IME, clipboard, and an ARIA mirror of the accessibility tree in a hidden
//! DOM tree, because AccessKit has no web adapter (spec 5.1). JS is limited to loading the WASM
//! module, the hidden input and the accessibility mirror (spec 1.5).
//!
//! Pattern: Adapter. Nothing is implemented yet.
