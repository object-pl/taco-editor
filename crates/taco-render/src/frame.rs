//! A scene turned into vertices and draw batches, ready for the GPU. No GPU is involved here, so
//! the batching is testable on its own.

use std::ops::Range;

use bytemuck::{Pod, Zeroable};

use crate::atlas::{AtlasFull, GlyphAtlas};
use crate::scene::{Item, Primitive};
use crate::{Color, Rect, Scene};

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct QuadVertex {
    pub position: [f32; 2],
    pub color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct GlyphVertex {
    pub position: [f32; 2],
    /// Position in the atlas in texels.
    pub texel: [f32; 2],
    pub color: [f32; 4],
    /// 0 for a monochrome glyph tinted by `color`, 1 for a colour glyph drawn as it is.
    pub kind: f32,
    pub _pad: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchKind {
    Quads,
    Glyphs,
}

/// A run of vertices drawn with one pipeline and one scissor rectangle.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    pub kind: BatchKind,
    /// Scissor rectangle in physical pixels (x, y, width, height), `None` for the whole target.
    pub clip: Option<[u32; 4]>,
    /// Range in the quad or the glyph vertex list, by `kind`.
    pub vertices: Range<u32>,
}

#[derive(Default)]
pub struct Frame {
    pub quads: Vec<QuadVertex>,
    pub glyphs: Vec<GlyphVertex>,
    pub batches: Vec<Batch>,
}

impl Frame {
    /// Builds the vertices of `scene` for a target of `size` physical pixels at `scale` physical
    /// pixels per logical pixel. Glyphs missing from `atlas` are rasterized into it; when it is
    /// full the caller resets it and builds again.
    pub fn build(scene: &Scene, atlas: &mut GlyphAtlas, scale: f32, size: (u32, u32)) -> Result<Frame, AtlasFull> {
        let mut frame = Frame::default();
        for layer in &scene.layers {
            for item in layer {
                frame.add(item, atlas, scale, size)?;
            }
        }
        Ok(frame)
    }

    fn clip_of(clip: Option<Rect>, scale: f32, size: (u32, u32)) -> Option<Option<[u32; 4]>> {
        let Some(c) = clip else { return Some(None) };
        let x0 = (c.x * scale).round().clamp(0.0, size.0 as f32);
        let y0 = (c.y * scale).round().clamp(0.0, size.1 as f32);
        let x1 = (c.right() * scale).round().clamp(0.0, size.0 as f32);
        let y1 = (c.bottom() * scale).round().clamp(0.0, size.1 as f32);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some(Some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32]))
    }

    fn add(&mut self, item: &Item, atlas: &mut GlyphAtlas, scale: f32, size: (u32, u32)) -> Result<(), AtlasFull> {
        let Some(clip) = Self::clip_of(item.clip, scale, size) else { return Ok(()) };
        match &item.primitive {
            Primitive::Quad { rect, color } => self.push_quad(clip, snap(rect, scale), *color),
            Primitive::Border { rect, color, width } => {
                let r = snap(rect, scale);
                let t = (width * scale).round().max(1.0);
                let (x0, y0, x1, y1) = (r.x, r.y, r.right(), r.bottom());
                let t = t.min(r.w / 2.0).min(r.h / 2.0).max(0.5);
                self.push_quad(clip, Rect::new(x0, y0, r.w, t), *color);
                self.push_quad(clip, Rect::new(x0, y1 - t, r.w, t), *color);
                self.push_quad(clip, Rect::new(x0, y0 + t, t, r.h - 2.0 * t), *color);
                self.push_quad(clip, Rect::new(x1 - t, y0 + t, t, r.h - 2.0 * t), *color);
            }
            Primitive::Image { rect, image } => {
                let r = snap(rect, scale);
                let Some(slot) = atlas.image(image, r.w as u32, r.h as u32)? else { return Ok(()) };
                let (u0, v0) = (slot.x as f32, slot.y as f32);
                let v = |px: f32, py: f32, u: f32, vv: f32| GlyphVertex {
                    position: [px, py],
                    texel: [u, vv],
                    color: [1.0; 4],
                    kind: 1.0,
                    _pad: 0.0,
                };
                let (a, b, cc, d) = (
                    v(r.x, r.y, u0, v0),
                    v(r.right(), r.y, u0 + r.w, v0),
                    v(r.right(), r.bottom(), u0 + r.w, v0 + r.h),
                    v(r.x, r.bottom(), u0, v0 + r.h),
                );
                let start = self.glyphs.len() as u32;
                self.glyphs.extend([a, b, cc, a, cc, d]);
                self.extend_batch(BatchKind::Glyphs, clip, start..start + 6);
            }
            Primitive::Glyphs { font, coords, size: font_size, origin, glyphs, color } => {
                let px = font_size * scale;
                for g in glyphs.iter() {
                    let Some(slot) = atlas.get(font, coords, g.id, px)? else { continue };
                    let x = ((origin.0 + g.x) * scale).round() + slot.left as f32;
                    let y = ((origin.1 + g.y) * scale).round() - slot.top as f32;
                    let (w, h) = (slot.w as f32, slot.h as f32);
                    let (u0, v0) = (slot.x as f32, slot.y as f32);
                    let c = color.to_f32();
                    let kind = if slot.color { 1.0 } else { 0.0 };
                    let v = |px: f32, py: f32, u: f32, vv: f32| GlyphVertex {
                        position: [px, py],
                        texel: [u, vv],
                        color: c,
                        kind,
                        _pad: 0.0,
                    };
                    let (a, b, cc, d) = (
                        v(x, y, u0, v0),
                        v(x + w, y, u0 + w, v0),
                        v(x + w, y + h, u0 + w, v0 + h),
                        v(x, y + h, u0, v0 + h),
                    );
                    let start = self.glyphs.len() as u32;
                    self.glyphs.extend([a, b, cc, a, cc, d]);
                    self.extend_batch(BatchKind::Glyphs, clip, start..start + 6);
                }
            }
        }
        Ok(())
    }

    fn push_quad(&mut self, clip: Option<[u32; 4]>, r: Rect, color: Color) {
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let c = color.to_f32();
        let v = |x: f32, y: f32| QuadVertex { position: [x, y], color: c };
        let (a, b, cc, d) = (v(r.x, r.y), v(r.right(), r.y), v(r.right(), r.bottom()), v(r.x, r.bottom()));
        let start = self.quads.len() as u32;
        self.quads.extend([a, b, cc, a, cc, d]);
        self.extend_batch(BatchKind::Quads, clip, start..start + 6);
    }

    fn extend_batch(&mut self, kind: BatchKind, clip: Option<[u32; 4]>, vertices: Range<u32>) {
        if let Some(last) = self.batches.last_mut()
            && last.kind == kind
            && last.clip == clip
            && last.vertices.end == vertices.start
        {
            last.vertices.end = vertices.end;
            return;
        }
        self.batches.push(Batch { kind, clip, vertices });
    }
}

/// Rounds a logical rectangle to whole physical pixels (at least one pixel in each direction),
/// so borders stay crisp. A line (under 2 logical px across) keeps its rounded thickness wherever
/// it starts: rounding both of its edges would make a 1 px line at 125% one physical pixel thick
/// in one panel and two in the next, depending on where the panel happens to sit.
fn snap(r: &Rect, scale: f32) -> Rect {
    let edges = |start: f32, len: f32| {
        let a = (start * scale).round();
        let b = if len < 2.0 { a + (len * scale).round() } else { ((start + len) * scale).round() };
        (a, b.max(a + 1.0))
    };
    let (x0, x1) = edges(r.x, r.w);
    let (y0, y1) = edges(r.y, r.h);
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TextStyle, TextSystem};

    fn build(scene: &Scene) -> Frame {
        Frame::build(scene, &mut GlyphAtlas::default(), 1.0, (800, 600)).unwrap()
    }

    #[test]
    fn neighbouring_quads_with_one_clip_make_one_batch() {
        let mut s = Scene::new();
        for i in 0..5 {
            s.quad(Rect::new(i as f32 * 10.0, 0.0, 8.0, 8.0), Color::hex(0x123456));
        }
        let f = build(&s);
        assert_eq!(f.batches.len(), 1);
        assert_eq!(f.batches[0].vertices, 0..30);
    }

    #[test]
    fn clip_and_kind_changes_split_batches() {
        let mut t = TextSystem::new();
        let text = t.shape("Tab", &TextStyle::sans(13.0), None);
        let mut s = Scene::new();
        s.quad(Rect::new(0.0, 0.0, 100.0, 20.0), Color::hex(0x0c211d));
        s.text(&text, (4.0, 2.0), Color::hex(0xffffff));
        s.push_clip(Rect::new(0.0, 0.0, 50.0, 20.0));
        s.quad(Rect::new(0.0, 0.0, 100.0, 20.0), Color::hex(0x1e1e1e));
        s.pop_clip();
        let f = build(&s);
        let kinds: Vec<_> = f.batches.iter().map(|b| (b.kind, b.clip)).collect();
        assert_eq!(
            kinds,
            [(BatchKind::Quads, None), (BatchKind::Glyphs, None), (BatchKind::Quads, Some([0, 0, 50, 20]))]
        );
        assert_eq!(f.glyphs.len(), 18);
    }

    #[test]
    fn a_border_is_four_quads_in_one_batch() {
        let mut s = Scene::new();
        s.border(Rect::new(10.0, 10.0, 50.0, 30.0), Color::hex(0xffffff), 1.0);
        let f = build(&s);
        assert_eq!(f.quads.len(), 24);
        assert_eq!(f.batches.len(), 1);
    }

    #[test]
    fn scale_multiplies_pixels_and_clips() {
        let mut s = Scene::new();
        s.push_clip(Rect::new(1.0, 1.0, 10.0, 10.0));
        s.quad(Rect::new(0.0, 0.0, 20.0, 20.0), Color::hex(0xffffff));
        let f = Frame::build(&s, &mut GlyphAtlas::default(), 2.0, (800, 600)).unwrap();
        assert_eq!(f.batches[0].clip, Some([2, 2, 20, 20]));
        assert_eq!(f.quads[2].position, [40.0, 40.0]);
    }

    #[test]
    fn an_image_is_one_textured_quad_at_the_size_it_is_drawn() {
        let image = crate::Image::from_rgba(4, 4, vec![200; 64]).unwrap();
        let mut s = Scene::new();
        s.image(Rect::new(10.0, 10.0, 12.0, 9.0), &image);
        let mut atlas = GlyphAtlas::default();
        let f = Frame::build(&s, &mut atlas, 1.5, (800, 600)).unwrap();
        assert_eq!(f.glyphs.len(), 6);
        // 12 x 9 logical pixels at 1.5 are 18 x 14 physical (13.5 rounds with the edges).
        let (x0, x1) = (f.glyphs[0].position[0], f.glyphs[1].position[0]);
        assert_eq!(x1 - x0, 18.0);
        assert_eq!(f.glyphs[0].kind, 1.0);
        let uploads = atlas.take_uploads();
        assert_eq!(uploads.len(), 1);
        assert_eq!(uploads[0].rgba.len(), (uploads[0].w * uploads[0].h * 4) as usize);
        // The same image at the same size is not uploaded again.
        Frame::build(&s, &mut atlas, 1.5, (800, 600)).unwrap();
        assert!(atlas.take_uploads().is_empty());
    }

    #[test]
    fn a_one_pixel_line_is_one_physical_pixel_at_125_percent_wherever_it_sits() {
        for y in [10.0, 10.2, 10.4, 10.6, 577.3] {
            let r = snap(&Rect::new(0.0, y, 100.0, 1.0), 1.25);
            assert_eq!(r.h, 1.0, "at y = {y}");
        }
        // Wider areas still meet their neighbours: the edge between them is rounded once.
        let (a, b) = (snap(&Rect::new(0.0, 0.0, 10.0, 10.3), 1.25), snap(&Rect::new(0.0, 10.3, 10.0, 10.0), 1.25));
        assert_eq!(a.bottom(), b.y);
    }

    #[test]
    fn a_full_atlas_is_reported() {
        let mut t = TextSystem::new();
        let text = t.shape("ABCDEFGH", &TextStyle::sans(40.0), None);
        let mut s = Scene::new();
        s.text(&text, (0.0, 0.0), Color::hex(0xffffff));
        let mut tiny = GlyphAtlas::new(40);
        assert!(Frame::build(&s, &mut tiny, 1.0, (800, 600)).is_err());
    }
}
