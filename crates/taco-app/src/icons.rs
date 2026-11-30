//! Thin line icons for the activity rail, drawn from 1 px quads. The design system uses thin
//! outline icons; the fonts in use have none, and a bundled icon font would add a licence to
//! track, so the few icons the shell needs are geometry.

use taco_render::{Color, Rect, Scene};
use taco_ui::{Element, canvas};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Files,
    Search,
    Terminal,
    Problems,
}

/// A 16 by 16 element that draws `kind` in `color`.
pub fn icon(kind: Icon, color: Color) -> Element {
    canvas(move |rect, scene, _| draw(scene, rect, kind, color)).size(16.0, 16.0)
}

fn dot(scene: &mut Scene, x: f32, y: f32, c: Color) {
    scene.quad(Rect::new(x.round(), y.round(), 1.0, 1.0), c);
}

/// A 1 px line by stepping along the longer axis.
fn line(scene: &mut Scene, (x0, y0): (f32, f32), (x1, y1): (f32, f32), c: Color) {
    let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1.0) as usize;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        dot(scene, x0 + (x1 - x0) * t, y0 + (y1 - y0) * t, c);
    }
}

fn circle(scene: &mut Scene, (cx, cy): (f32, f32), r: f32, c: Color) {
    let n = (r * 8.0) as usize;
    for i in 0..n {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        dot(scene, cx + r * a.cos(), cy + r * a.sin(), c);
    }
}

fn draw(scene: &mut Scene, r: Rect, kind: Icon, c: Color) {
    let (x, y) = (r.x, r.y);
    match kind {
        Icon::Files => {
            scene.border(Rect::new(x + 3.0, y + 1.0, 10.0, 14.0), c, 1.0);
            for (dy, w) in [(5.0, 6.0), (8.0, 6.0), (11.0, 4.0)] {
                scene.quad(Rect::new(x + 5.0, y + dy, w, 1.0), c);
            }
        }
        Icon::Search => {
            circle(scene, (x + 6.5, y + 6.5), 4.5, c);
            line(scene, (x + 10.0, y + 10.0), (x + 14.0, y + 14.0), c);
        }
        Icon::Terminal => {
            scene.border(Rect::new(x + 1.0, y + 2.0, 14.0, 12.0), c, 1.0);
            line(scene, (x + 4.0, y + 5.0), (x + 7.0, y + 8.0), c);
            line(scene, (x + 7.0, y + 8.0), (x + 4.0, y + 11.0), c);
            scene.quad(Rect::new(x + 9.0, y + 11.0, 4.0, 1.0), c);
        }
        Icon::Problems => {
            circle(scene, (x + 8.0, y + 8.0), 6.5, c);
            scene.quad(Rect::new(x + 7.5, y + 4.0, 1.0, 5.0), c);
            scene.quad(Rect::new(x + 7.5, y + 10.5, 1.0, 1.0), c);
        }
    }
}
