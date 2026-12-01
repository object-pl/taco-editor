//! Icons of the activity rail: glyphs of Phosphor Icons, thin weight (`ph-thin`, the icon set of
//! the design system; MIT, see `assets/fonts`). They are drawn as text, so the renderer
//! antialiases them as vector shapes at any scale, which 1 px quads could not do at the
//! fractional scales of a Windows desktop.

use taco_render::{Color, Family, TextStyle};
use taco_ui::{Cx, Element, canvas};

/// The font file, registered with the text system when the application starts.
pub const PHOSPHOR_THIN: &[u8] = include_bytes!("../../../assets/fonts/Phosphor-Thin.ttf");

const FAMILY: &str = "Phosphor-Thin";

/// Logical size of an icon; Phosphor glyphs fill an em square.
const SIZE: f32 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Files,
    Search,
    Terminal,
    Problems,
    Minimize,
    Maximize,
    Restore,
    Close,
}

impl Icon {
    /// The private-use code point of the `ph-thin` glyph.
    fn glyph(self) -> char {
        match self {
            // ph-files
            Icon::Files => '\u{e710}',
            // ph-magnifying-glass
            Icon::Search => '\u{e30c}',
            // ph-terminal-window
            Icon::Terminal => '\u{eae8}',
            // ph-warning-circle
            Icon::Problems => '\u{e4e2}',
            // ph-minus
            Icon::Minimize => '\u{e32a}',
            // ph-square
            Icon::Maximize => '\u{e45e}',
            // ph-copy: two sheets, the usual sign of a window that can be restored
            Icon::Restore => '\u{e1ca}',
            // ph-x
            Icon::Close => '\u{e4f6}',
        }
    }
}

/// Makes the icon font known to the text system. Call once, before the first frame.
pub fn register(cx: &mut Cx) {
    cx.text.register_font(PHOSPHOR_THIN.to_vec());
}

fn style() -> TextStyle {
    TextStyle { family: Family::Named(FAMILY.into()), ..TextStyle::sans(SIZE) }.line_height(SIZE)
}

/// A square element that draws `kind` in `color`.
pub fn icon(kind: Icon, color: Color) -> Element {
    canvas(move |rect, scene, cx| {
        let mut buf = [0u8; 4];
        let shaped = cx.text.shape(kind.glyph().encode_utf8(&mut buf), &style(), None);
        // Centre the glyph's advance in the element; the font puts the em square on the line.
        scene.text(&shaped, (rect.x + (rect.w - shaped.width) / 2.0, rect.y + (rect.h - SIZE) / 2.0), color);
    })
    .size(SIZE, SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use taco_render::TextSystem;

    #[test]
    fn the_icon_font_registers_and_every_icon_has_a_glyph_of_one_em() {
        let mut text = TextSystem::new();
        assert!(text.register_font(PHOSPHOR_THIN.to_vec()) >= 1);
        for kind in [
            Icon::Files,
            Icon::Search,
            Icon::Terminal,
            Icon::Problems,
            Icon::Minimize,
            Icon::Maximize,
            Icon::Restore,
            Icon::Close,
        ] {
            let mut buf = [0u8; 4];
            let shaped = text.shape(kind.glyph().encode_utf8(&mut buf), &style(), None);
            // A missing glyph would fall back to another font with another advance.
            assert!((shaped.width - SIZE).abs() < 0.5, "{kind:?} is {} wide", shaped.width);
        }
    }
}
