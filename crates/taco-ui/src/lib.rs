//! Taco UI: `object-kit-apps` (elements, layout, entities and actions, widgets, docking, the
//! accessibility tree, the renderer and the Object design tokens) as one crate for the rest of Taco,
//! plus the eight themes of Taco (the named app themes of `@object/themes`, read through the kit).
//!
//! Everything generic lives in the kit, which is public and has its own repository; this crate
//! re-exports it under the old paths (`taco_ui::widgets`, `taco_ui::Cx`, ...). What stays here is
//! what the kit does not know: the list of the eight themes of Taco ([`ThemeExt`]).

pub use object_kit_apps::*;

mod themes;

pub use themes::{DEFAULT_THEME, ThemeExt};
