use std::sync::Arc;

use parley::FontData;

use crate::{Color, Image, Rect, ShapedGlyph, ShapedText};

/// One thing to draw. Coordinates are logical pixels.
#[derive(Clone)]
pub enum Primitive {
    Quad {
        rect: Rect,
        color: Color,
    },
    /// An outline drawn inside `rect`, `width` pixels thick.
    Border {
        rect: Rect,
        color: Color,
        width: f32,
    },
    /// A filled rectangle with a radius at each corner: top left, top right, bottom right, bottom left.
    RoundedQuad {
        rect: Rect,
        color: Color,
        radii: [f32; 4],
    },
    /// An outline `width` pixels thick that follows the rounded corners of `rect`.
    RoundedBorder {
        rect: Rect,
        color: Color,
        width: f32,
        radii: [f32; 4],
    },
    /// The four corners of `rect` outside the curve of `radii`, in `color`: what is left of a corner
    /// square when the rounded shape is taken out of it. Painted over content that squares the corner.
    CornerMask {
        rect: Rect,
        color: Color,
        radii: [f32; 4],
    },
    /// A bitmap stretched over `rect`, drawn with its own colours. The atlas holds a copy at the
    /// size it is drawn at.
    Image {
        rect: Rect,
        image: Image,
    },
    /// Glyphs of one font and size; glyph positions are relative to `origin`, the top left of
    /// the text box.
    Glyphs {
        font: FontData,
        coords: Arc<[i16]>,
        size: f32,
        origin: (f32, f32),
        glyphs: Arc<[ShapedGlyph]>,
        color: Color,
    },
}

/// Whether any corner is rounded.
fn has_radius(radii: [f32; 4]) -> bool {
    radii.iter().any(|r| *r > 0.0)
}

#[derive(Clone)]
pub(crate) struct Item {
    pub primitive: Primitive,
    pub clip: Option<Rect>,
}

/// Primitives in paint order, in layers. A later layer paints over an earlier one regardless of
/// the order the primitives were added in (popups go in a layer of their own), and a clip
/// rectangle limits what the primitives after `push_clip` show.
#[derive(Clone, Default)]
pub struct Scene {
    pub(crate) layers: Vec<Vec<Item>>,
    clips: Vec<Rect>,
    /// Layers the scene is writing into, innermost last. Empty means layer 0.
    open: Vec<usize>,
    /// The clip stacks of the layers below the open one.
    saved_clips: Vec<Vec<Rect>>,
}

impl Scene {
    pub fn new() -> Scene {
        Scene::default()
    }

    pub fn clear(&mut self) {
        self.layers.clear();
        self.clips.clear();
        self.open.clear();
        self.saved_clips.clear();
    }

    fn push(&mut self, primitive: Primitive) {
        let layer = self.open.last().copied().unwrap_or(0);
        if self.layers.len() <= layer {
            self.layers.resize_with(layer + 1, Vec::new);
        }
        let clip = self.clips.last().copied();
        if clip.is_some_and(|c| c.is_empty()) {
            return;
        }
        self.layers[layer].push(Item { primitive, clip });
    }

    pub fn quad(&mut self, rect: Rect, color: Color) {
        if !rect.is_empty() && color.a > 0 {
            self.push(Primitive::Quad { rect, color });
        }
    }

    pub fn border(&mut self, rect: Rect, color: Color, width: f32) {
        if !rect.is_empty() && color.a > 0 && width > 0.0 {
            self.push(Primitive::Border { rect, color, width });
        }
    }

    /// A filled rectangle with a radius for each corner (top left, top right, bottom right, bottom
    /// left; 0 is square). All radii 0 is a plain [`Scene::quad`], which costs nothing extra.
    pub fn rounded_quad(&mut self, rect: Rect, color: Color, radii: [f32; 4]) {
        if !has_radius(radii) {
            return self.quad(rect, color);
        }
        if !rect.is_empty() && color.a > 0 {
            self.push(Primitive::RoundedQuad { rect, color, radii });
        }
    }

    /// An outline inside `rect` that follows the rounded corners; all radii 0 is [`Scene::border`].
    pub fn rounded_border(&mut self, rect: Rect, color: Color, width: f32, radii: [f32; 4]) {
        if !has_radius(radii) {
            return self.border(rect, color, width);
        }
        if !rect.is_empty() && color.a > 0 && width > 0.0 {
            self.push(Primitive::RoundedBorder { rect, color, width, radii });
        }
    }

    /// Paints the part of each rounded corner of `rect` that lies outside the curve in `color`.
    pub fn corner_mask(&mut self, rect: Rect, color: Color, radii: [f32; 4]) {
        if has_radius(radii) && !rect.is_empty() && color.a > 0 {
            self.push(Primitive::CornerMask { rect, color, radii });
        }
    }

    /// Draws `image` over `rect`.
    pub fn image(&mut self, rect: Rect, image: &Image) {
        if !rect.is_empty() {
            self.push(Primitive::Image { rect, image: image.clone() });
        }
    }

    /// Draws shaped text with the top left of its layout box at `origin`.
    pub fn text(&mut self, text: &ShapedText, origin: (f32, f32), color: Color) {
        for run in &text.runs {
            self.push(Primitive::Glyphs {
                font: run.font.clone(),
                coords: run.coords.clone(),
                size: run.size,
                origin,
                glyphs: run.glyphs.clone(),
                color,
            });
        }
    }

    /// Limits what is drawn until the matching [`Scene::pop_clip`] to `rect` (and the clip
    /// that was active before).
    pub fn push_clip(&mut self, rect: Rect) {
        let clip = match self.clips.last() {
            Some(outer) => outer.intersect(&rect),
            None => rect,
        };
        self.clips.push(clip);
    }

    pub fn pop_clip(&mut self) {
        self.clips.pop();
    }

    /// Starts writing into the next layer above the current one. Clips of the outer layer do
    /// not apply inside it.
    pub fn push_layer(&mut self) {
        let next = self.open.last().map_or(1, |l| l + 1);
        self.open.push(next);
        self.saved_clips.push(std::mem::take(&mut self.clips));
    }

    pub fn pop_layer(&mut self) {
        self.open.pop();
        self.clips = self.saved_clips.pop().unwrap_or_default();
    }

    pub fn is_empty(&self) -> bool {
        self.layers.iter().all(|l| l.is_empty())
    }

    pub fn primitive_count(&self) -> usize {
        self.layers.iter().map(Vec::len).sum()
    }

    /// The primitives of every layer in paint order, for tests and tools.
    pub fn primitives(&self) -> impl Iterator<Item = &Primitive> {
        self.layers.iter().flatten().map(|i| &i.primitive)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_paint_after_each_other_whatever_the_insertion_order() {
        let mut s = Scene::new();
        s.quad(Rect::new(0.0, 0.0, 1.0, 1.0), Color::hex(0xff0000));
        s.push_layer();
        s.quad(Rect::new(0.0, 0.0, 2.0, 2.0), Color::hex(0x00ff00));
        s.pop_layer();
        s.quad(Rect::new(0.0, 0.0, 3.0, 3.0), Color::hex(0x0000ff));
        let widths: Vec<f32> = s
            .primitives()
            .map(|p| match p {
                Primitive::Quad { rect, .. } => rect.w,
                _ => 0.0,
            })
            .collect();
        assert_eq!(widths, [1.0, 3.0, 2.0]);
    }

    #[test]
    fn a_fully_clipped_primitive_is_dropped() {
        let mut s = Scene::new();
        s.push_clip(Rect::new(0.0, 0.0, 10.0, 10.0));
        s.push_clip(Rect::new(50.0, 50.0, 10.0, 10.0));
        s.quad(Rect::new(0.0, 0.0, 5.0, 5.0), Color::hex(0xffffff));
        assert!(s.is_empty());
    }
}
