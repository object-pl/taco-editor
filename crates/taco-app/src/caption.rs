//! The glyphs of the window buttons (minimize, maximize, restore, close) of a window without a
//! system title bar, drawn as Windows 11 draws its own: 10 px (logical) wide and high, lines one
//! device pixel thick, in the ink.
//!
//! Where the system has Segoe Fluent Icons (Windows 11) or Segoe MDL2 Assets (Windows 10), the
//! glyph is the font's, which is what the system buttons use. Elsewhere the shapes are drawn with
//! quads one device pixel thick.

use taco_render::{Color, Family, Rect, Scene, TextStyle, TextSystem};
use taco_ui::{Element, canvas};

use crate::icons::Icon;

/// Width and height of the glyph in logical pixels.
pub const GLYPH: f32 = 10.0;

fn code(kind: Icon) -> char {
    match kind {
        Icon::Minimize => '\u{e921}',
        Icon::Maximize => '\u{e922}',
        Icon::Restore => '\u{e923}',
        _ => '\u{e8bb}',
    }
}

fn style(family: &str) -> TextStyle {
    TextStyle { family: Family::Named(family.into()), ..TextStyle::sans(GLYPH) }.line_height(GLYPH)
}

/// The icon font of the system, when it has one: shaping with it must not fall back to the font
/// that shaping with a family that does not exist falls back to.
fn system_font(text: &mut TextSystem) -> Option<&'static str> {
    let probe = |text: &mut TextSystem, family: &str| text.shape("\u{e921}", &style(family), None).font_ids();
    let missing = probe(text, "No Such Family 1c4f");
    ["Segoe Fluent Icons", "Segoe MDL2 Assets"].into_iter().find(|f| probe(text, f) != missing)
}

/// A square element of the glyph size that draws the caption glyph of `kind`.
pub fn caption_glyph(kind: Icon, color: Color) -> Element {
    canvas(move |rect, scene, cx| {
        let origin = (rect.x + ((rect.w - GLYPH) / 2.0).floor(), rect.y + ((rect.h - GLYPH) / 2.0).floor());
        if let Some(family) = system_font(&mut cx.text) {
            let mut buf = [0u8; 4];
            let shaped = cx.text.shape(code(kind).encode_utf8(&mut buf), &style(family), None);
            scene.text(&shaped, origin, color);
        } else {
            draw_lines(scene, kind, origin, color, 1.0 / cx.scale.max(1.0));
        }
    })
    .size(GLYPH, GLYPH)
    .no_shrink()
}

/// The shapes with quads `line` logical px thick (one device pixel).
fn draw_lines(scene: &mut Scene, kind: Icon, (x, y): (f32, f32), color: Color, line: f32) {
    let q = |scene: &mut Scene, dx: f32, dy: f32, w: f32, h: f32| scene.quad(Rect::new(x + dx, y + dy, w, h), color);
    let frame = |scene: &mut Scene, dx: f32, dy: f32, size: f32| {
        q(scene, dx, dy, size, line);
        q(scene, dx, dy + size - line, size, line);
        q(scene, dx, dy, line, size);
        q(scene, dx + size - line, dy, line, size);
    };
    match kind {
        Icon::Minimize => q(scene, 0.0, GLYPH / 2.0, GLYPH, line),
        Icon::Maximize => frame(scene, 0.0, 0.0, GLYPH),
        Icon::Restore => {
            // The front square at the bottom left, the back one showing above and to the right.
            frame(scene, 0.0, 2.0, 8.0);
            q(scene, 2.0, 0.0, 8.0, line);
            q(scene, GLYPH - line, 0.0, line, 8.0);
            q(scene, 2.0, 0.0, line, 2.0);
            q(scene, 8.0, 8.0 - line, 2.0, line);
        }
        _ => {
            // The cross: a diagonal of single device pixels in each direction.
            let steps = (GLYPH / line).round() as usize;
            for i in 0..steps {
                let d = i as f32 * line;
                q(scene, d, d, line, line);
                q(scene, GLYPH - line - d, d, line, line);
            }
        }
    }
}
