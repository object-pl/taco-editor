//! Taco UI: elements, layout (taffy), entities and actions, widgets, the accessibility tree.
//!
//! Built only for the editor's needs (spec 5). The ideas come from GPUI (Apache-2.0), read and
//! not copied: entities and contexts for state, key contexts and actions resolved along the
//! focus path, a scene of batched primitives (in `taco-render`).
//!
//! - [`Cx`] owns entities ([`Entity`]), the text system, the theme and the settings.
//! - A view function builds an [`Element`] tree from entity state every frame; [`Ui`] lays it
//!   out, paints it into a [`taco_render::Scene`], builds the AccessKit tree and routes input.
//! - [`widgets`] has panels, splits, tabs, a virtualized list, a tree, a single-line field,
//!   popups and the Rustaco text area. Every widget sets an [`Access`] node; [`A11yTree`] is the
//!   test helper that asserts on the result.
//!
//! Patterns: Composite (one tree for widgets and accessibility), Chain of Responsibility
//! (actions along the focus path), Builder (elements), Flyweight (styles, in `taco-render`).

#![allow(
    clippy::type_complexity,
    reason = "callbacks are boxed closures; an alias per signature would hide the signatures"
)]

mod a11y;
mod context;
pub mod dock;
mod editor;
mod element;
pub mod fonts;
pub mod icons;
mod input;
mod keymap;
mod layout;
mod paint;
mod theme;
mod ui;
pub mod widgets;

pub use a11y::{A11yNode, A11yTree, Access, TextLine, TextLines, word_starts};
pub use accesskit::{Live, Orientation, Role, Toggled};
pub use context::{Cx, Entity, WindowChrome, WindowRequest};
pub use editor::{DiagnosticSeverity, PointerPhaseKind, RustacoEditor};
pub use element::{Cursor, Element, Id, Side, canvas, div, text};
pub use input::{Button, Keystroke, Modifiers, Pointer, PointerPhase, TextInput, Touch, TouchPhase};
pub use keymap::{Binding, Keymap};
pub use rustaco_input::ime::{ImeState, ImeWindow};
pub use theme::{DEFAULT_THEME, ReaderProfile, Settings, Theme};
pub use ui::Ui;
