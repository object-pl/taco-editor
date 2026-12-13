//! Taco UI: `object-kit-apps` (elements, layout, entities and actions, widgets, docking, the
//! accessibility tree, the renderer and the Object design tokens) as one crate for the rest of Taco,
//! plus the eight themes of Taco (the named app themes of `@object/themes`, read through the kit).
//!
//! Everything generic lives in the kit, which is public and has its own repository; this crate
//! re-exports it under the old paths (`taco_ui::widgets`, `taco_ui::Cx`, ...). What stays here is
//! what the kit does not know: the list of the eight themes of Taco ([`ThemeExt`]) and [`letters`].

pub use object_kit_apps::*;

mod themes;

pub use themes::{DEFAULT_THEME, ThemeExt};

/// Words of a secret (the recovery code) drawn one character to a run of text. The kit copies the
/// text of each run into the frame and keeps the shaped text in a cache keyed by a copy of it, and
/// neither copy is overwritten when it is dropped. With one character to a run, neither holds a
/// word: the cache holds single letters, without their order. A space ends a word; a line breaks
/// between words.
pub fn letters(s: &str, style: render::TextStyle, color: render::Color) -> Element {
    let mut out = div().row().wrap_children().items_center();
    let mut word = div().row().no_shrink();
    let mut one = [0u8; 4];
    for c in s.chars() {
        if c == ' ' {
            out = out.child(word.child(text(" ", style.clone(), color)));
            word = div().row().no_shrink();
        } else {
            word = word.child(text(c.encode_utf8(&mut one), style.clone(), color));
        }
    }
    out.child(word)
}
