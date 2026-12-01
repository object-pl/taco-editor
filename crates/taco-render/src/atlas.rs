//! The glyph atlas: one RGBA bitmap per glyph, font and size (Flyweight), shelf-packed into one
//! texture. Glyphs are rasterized by swash on first use. Monochrome glyphs are stored white with
//! their coverage as alpha and tinted by the text colour in the shader; colour glyphs (emoji)
//! are stored as they are.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use parley::FontData;

use crate::Image;
use swash::FontRef;
use swash::scale::image::Content;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::Vector;

/// Edge of the atlas texture. 2048 is the smallest maximum texture size of WebGL2 and GLES 3.
pub const ATLAS_SIZE: u32 = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    pub font: u64,
    pub index: u32,
    pub coords: u64,
    pub glyph: u32,
    /// Size in physical pixels times four.
    pub size: u32,
}

impl GlyphKey {
    pub fn new(font: &FontData, coords: &[i16], glyph: u32, physical_px: f32) -> GlyphKey {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        coords.hash(&mut h);
        GlyphKey {
            font: font.data.id(),
            index: font.index,
            coords: h.finish(),
            glyph,
            size: (physical_px * 4.0).round() as u32,
        }
    }
}

/// Where a glyph is in the atlas and where it sits relative to its pen position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    /// Pixels from the pen to the bitmap's left edge.
    pub left: i32,
    /// Pixels from the baseline up to the bitmap's top edge.
    pub top: i32,
    pub color: bool,
}

/// The atlas has no room for another glyph. The caller resets it and draws the frame again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasFull;

/// New bitmap data to copy into the texture.
pub struct Upload {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

pub struct GlyphAtlas {
    size: u32,
    slots: HashMap<GlyphKey, Option<Slot>>,
    /// Images at the sizes they were drawn at: identity, width, height in physical pixels.
    images: HashMap<(u64, u32, u32), Slot>,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
    uploads: Vec<Upload>,
    scaler: ScaleContext,
    /// Incremented by every reset, so a texture can tell it must be cleared.
    pub generation: u32,
}

impl Default for GlyphAtlas {
    fn default() -> Self {
        GlyphAtlas::new(ATLAS_SIZE)
    }
}

impl GlyphAtlas {
    pub fn new(size: u32) -> GlyphAtlas {
        GlyphAtlas {
            size,
            slots: HashMap::new(),
            images: HashMap::new(),
            cursor_x: 0,
            cursor_y: 0,
            row_height: 0,
            uploads: Vec::new(),
            scaler: ScaleContext::new(),
            generation: 0,
        }
    }

    pub fn size(&self) -> u32 {
        self.size
    }

    /// Number of distinct glyphs held.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Forgets every glyph.
    pub fn reset(&mut self) {
        self.slots.clear();
        self.images.clear();
        self.uploads.clear();
        self.cursor_x = 0;
        self.cursor_y = 0;
        self.row_height = 0;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Bitmaps added since the last call.
    pub fn take_uploads(&mut self) -> Vec<Upload> {
        std::mem::take(&mut self.uploads)
    }

    /// The slot of a glyph, rasterizing it at `physical_px` pixels if it is new. `Ok(None)` for
    /// glyphs with no outline (a space).
    pub fn get(
        &mut self,
        font: &FontData,
        coords: &[i16],
        glyph: u32,
        physical_px: f32,
    ) -> Result<Option<Slot>, AtlasFull> {
        let key = GlyphKey::new(font, coords, glyph, physical_px);
        if let Some(slot) = self.slots.get(&key) {
            return Ok(*slot);
        }
        let Some((w, h, left, top, color, rgba)) = self.rasterize(font, coords, glyph, physical_px) else {
            self.slots.insert(key, None);
            return Ok(None);
        };
        if w == 0 || h == 0 {
            self.slots.insert(key, None);
            return Ok(None);
        }
        if w + 2 > self.size || h + 2 > self.size {
            self.slots.insert(key, None);
            return Ok(None);
        }
        let (x, y) = self.place(w, h)?;
        let slot = Slot { x, y, w, h, left, top, color };
        self.uploads.push(Upload { x, y, w, h, rgba });
        self.slots.insert(key, Some(slot));
        Ok(Some(slot))
    }

    /// Finds room for a `w` by `h` bitmap on the current shelf or the next.
    fn place(&mut self, w: u32, h: u32) -> Result<(u32, u32), AtlasFull> {
        if self.cursor_x + w + 1 > self.size {
            self.cursor_x = 0;
            self.cursor_y += self.row_height + 1;
            self.row_height = 0;
        }
        if self.cursor_y + h + 1 > self.size {
            return Err(AtlasFull);
        }
        let at = (self.cursor_x, self.cursor_y);
        self.cursor_x += w + 1;
        self.row_height = self.row_height.max(h);
        Ok(at)
    }

    /// The slot of `image` resampled to `w` by `h` physical pixels, made on first use. `Ok(None)`
    /// when it is larger than the atlas.
    pub fn image(&mut self, image: &Image, w: u32, h: u32) -> Result<Option<Slot>, AtlasFull> {
        let key = (image.id(), w, h);
        if let Some(slot) = self.images.get(&key) {
            return Ok(Some(*slot));
        }
        if w + 2 > self.size || h + 2 > self.size {
            return Ok(None);
        }
        let (x, y) = self.place(w, h)?;
        let slot = Slot { x, y, w, h, left: 0, top: 0, color: true };
        self.uploads.push(Upload { x, y, w, h, rgba: image.resized(w, h) });
        self.images.insert(key, slot);
        Ok(Some(slot))
    }

    fn rasterize(
        &mut self,
        font: &FontData,
        coords: &[i16],
        glyph: u32,
        px: f32,
    ) -> Option<(u32, u32, i32, i32, bool, Vec<u8>)> {
        let font_ref = FontRef::from_index(font.data.data(), font.index as usize)?;
        let mut scaler = self.scaler.builder(font_ref).size(px).hint(false).normalized_coords(coords.iter()).build();
        let image = Render::new(&[Source::ColorOutline(0), Source::ColorBitmap(StrikeWith::BestFit), Source::Outline])
            .offset(Vector::new(0.0, 0.0))
            .render(&mut scaler, u16::try_from(glyph).ok()?)?;
        let (w, h) = (image.placement.width, image.placement.height);
        let rgba = match image.content {
            Content::Mask => image.data.iter().flat_map(|&a| [255, 255, 255, a]).collect(),
            Content::Color => image.data.clone(),
            Content::SubpixelMask => image.data.as_chunks::<4>().0.iter().flat_map(|p| [255, 255, 255, p[3]]).collect(),
        };
        Some((w, h, image.placement.left, image.placement.top, image.content == Content::Color, rgba))
    }
}
