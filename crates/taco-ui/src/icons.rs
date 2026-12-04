//! Icons: glyphs of Phosphor Icons, thin weight (`ph-thin`, the icon set of the design system;
//! MIT, see `assets/fonts`). They are drawn as text, so the renderer antialiases them as vector
//! shapes at any scale, which 1 px quads could not do at the fractional scales of a Windows
//! desktop.
//!
//! Sizes: 16 px by default (rail, panel header buttons), 12 px in small controls (the icon
//! before a panel title, tab close buttons, carets).

use taco_render::{Color, Family, TextStyle};

use crate::context::Cx;
use crate::element::{Element, canvas};

/// The font file, registered with the text system when the application starts.
pub const PHOSPHOR_THIN: &[u8] = include_bytes!("../../../assets/fonts/Phosphor-Thin.ttf");

const FAMILY: &str = "Phosphor-Thin";

/// Logical size of an icon; Phosphor glyphs fill an em square.
pub const SIZE: f32 = 16.0;
/// Logical size of an icon in a small control.
pub const SIZE_SMALL: f32 = 12.0;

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
    /// Three dots: the "..." menu of a panel.
    Dots,
    CaretRight,
    CaretDown,
    Check,
    Tasks,
    Tests,
    Agents,
    Changes,
    References,
    Settings,
    Code,
    /// The group of devices.
    Group,
    Desktop,
    Laptop,
    Tablet,
    Server,
    /// A device that answers.
    Online,
    /// A device that does not answer.
    Offline,
    /// A paused node.
    Paused,
    /// A kind of work a device refuses.
    Refused,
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
            // ph-dots-three
            Icon::Dots => '\u{e1fe}',
            // ph-caret-right
            Icon::CaretRight => '\u{e13a}',
            // ph-caret-down
            Icon::CaretDown => '\u{e136}',
            // ph-check
            Icon::Check => '\u{e182}',
            // ph-list-checks
            Icon::Tasks => '\u{eadc}',
            // ph-flask
            Icon::Tests => '\u{e79e}',
            // ph-robot
            Icon::Agents => '\u{e762}',
            // ph-git-diff
            Icon::Changes => '\u{e27c}',
            // ph-link
            Icon::References => '\u{e2e2}',
            // ph-gear
            Icon::Settings => '\u{e270}',
            // ph-code
            Icon::Code => '\u{e1bc}',
            // ph-users-three
            Icon::Group => '\u{e68e}',
            // ph-desktop
            Icon::Desktop => '\u{e560}',
            // ph-laptop
            Icon::Laptop => '\u{e586}',
            // ph-device-tablet
            Icon::Tablet => '\u{e1e6}',
            // ph-hard-drives
            Icon::Server => '\u{e2a0}',
            // ph-wifi-high
            Icon::Online => '\u{e4ea}',
            // ph-wifi-slash
            Icon::Offline => '\u{e4f2}',
            // ph-pause-circle
            Icon::Paused => '\u{e3a0}',
            // ph-prohibit
            Icon::Refused => '\u{e3de}',
        }
    }

    /// Every icon, for tests.
    pub const ALL: [Icon; 28] = [
        Icon::Files,
        Icon::Search,
        Icon::Terminal,
        Icon::Problems,
        Icon::Minimize,
        Icon::Maximize,
        Icon::Restore,
        Icon::Close,
        Icon::Dots,
        Icon::CaretRight,
        Icon::CaretDown,
        Icon::Check,
        Icon::Tasks,
        Icon::Tests,
        Icon::Agents,
        Icon::Changes,
        Icon::References,
        Icon::Settings,
        Icon::Code,
        Icon::Group,
        Icon::Desktop,
        Icon::Laptop,
        Icon::Tablet,
        Icon::Server,
        Icon::Online,
        Icon::Offline,
        Icon::Paused,
        Icon::Refused,
    ];
}

/// Makes the icon font known to the text system. [`crate::fonts::register`] does this and more.
pub(crate) fn register(cx: &mut Cx) {
    cx.text.register_font(PHOSPHOR_THIN.to_vec());
}

fn style(size: f32) -> TextStyle {
    TextStyle { family: Family::Named(FAMILY.into()), ..TextStyle::sans(size) }.line_height(size)
}

/// A square element of the default size (16 px) that draws `kind` in `color`.
pub fn icon(kind: Icon, color: Color) -> Element {
    icon_sized(kind, color, SIZE)
}

/// A square element of `size` px that draws `kind` in `color`.
pub fn icon_sized(kind: Icon, color: Color, size: f32) -> Element {
    canvas(move |rect, scene, cx| {
        let mut buf = [0u8; 4];
        let shaped = cx.text.shape(kind.glyph().encode_utf8(&mut buf), &style(size), None);
        // Centre the glyph's advance in the element; the font puts the em square on the line.
        scene.text(&shaped, (rect.x + (rect.w - shaped.width) / 2.0, rect.y + (rect.h - size) / 2.0), color);
    })
    .size(size, size)
    .no_shrink()
}

#[cfg(test)]
mod tests {
    use super::*;
    use taco_render::TextSystem;

    #[test]
    fn the_icon_font_registers_and_every_icon_has_a_glyph_of_one_em() {
        let mut text = TextSystem::new();
        assert!(text.register_font(PHOSPHOR_THIN.to_vec()) >= 1);
        for size in [SIZE, SIZE_SMALL] {
            for kind in Icon::ALL {
                let mut buf = [0u8; 4];
                let shaped = text.shape(kind.glyph().encode_utf8(&mut buf), &style(size), None);
                // A missing glyph would fall back to another font with another advance.
                assert!((shaped.width - size).abs() < 0.5, "{kind:?} at {size} is {} wide", shaped.width);
            }
        }
    }

    #[test]
    fn icons_are_16_px_by_default_and_12_in_small_controls() {
        assert_eq!((SIZE, SIZE_SMALL), (16.0, 12.0));
    }
}
