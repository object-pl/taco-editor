//! Text shaping and layout through parley (HarfRust shaping, fontique font fallback).
//!
//! Decision D1 of the roadmap: parley. It is what the Linebender UI stack builds on, it finds
//! system fonts on Windows (DirectWrite), Android (`/system/etc/fonts.xml`) and Linux
//! (fontconfig) and falls back per script, emoji included.

use std::collections::HashMap;
use std::sync::Arc;

use parley::fontique::Blob;
use parley::layout::PositionedLayoutItem;
use parley::{
    Affinity, Alignment, AlignmentOptions, Cursor, FontContext, FontData, FontFamily, FontStyle, FontWeight, Layout,
    LayoutContext, LineHeight, StyleProperty,
};

use crate::Rect;

/// A family stack by role. The names after the first are tried when a font is not installed,
/// and the generic name at the end lets the system pick.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    /// IBM Plex Sans if installed, else a system sans.
    Sans,
    /// IBM Plex Mono if installed, else a system monospace.
    Mono,
    /// A CSS style font-family list.
    Named(Arc<str>),
}

impl Family {
    fn css(&self) -> &str {
        match self {
            Family::Sans => "IBM Plex Sans, Segoe UI, Roboto, Noto Sans, Helvetica Neue, DejaVu Sans, sans-serif",
            Family::Mono => {
                "IBM Plex Mono, Cascadia Mono, Consolas, Roboto Mono, Droid Sans Mono, Noto Sans Mono, DejaVu Sans Mono, monospace"
            }
            Family::Named(s) => s,
        }
    }
}

/// What text looks like. Sizes are logical pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    pub family: Family,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    /// Line height in pixels; the font's own when `None`.
    pub line_height: Option<f32>,
}

impl TextStyle {
    pub fn sans(size: f32) -> TextStyle {
        TextStyle { family: Family::Sans, size, weight: 400, italic: false, line_height: None }
    }

    pub fn mono(size: f32) -> TextStyle {
        TextStyle { family: Family::Mono, size, weight: 400, italic: false, line_height: None }
    }

    pub fn weight(mut self, weight: u16) -> TextStyle {
        self.weight = weight;
        self
    }

    pub fn italic(mut self) -> TextStyle {
        self.italic = true;
        self
    }

    pub fn line_height(mut self, px: f32) -> TextStyle {
        self.line_height = Some(px);
        self
    }

    fn key(&self) -> StyleKey {
        StyleKey {
            family: self.family.clone(),
            size: self.size.to_bits(),
            weight: self.weight,
            italic: self.italic,
            line_height: self.line_height.map(f32::to_bits),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct StyleKey {
    family: Family,
    size: u32,
    weight: u16,
    italic: bool,
    line_height: Option<u32>,
}

/// A positioned glyph, relative to the top left of the text box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapedGlyph {
    pub id: u32,
    pub x: f32,
    pub y: f32,
}

/// Glyphs of one font at one size.
#[derive(Clone)]
pub struct ShapedRun {
    pub font: FontData,
    /// Normalized variation coordinates of the font instance.
    pub coords: Arc<[i16]>,
    pub size: f32,
    pub glyphs: Arc<[ShapedGlyph]>,
}

/// The result of shaping: what to draw and how big it is. Also answers where a caret goes and
/// which byte a point hits.
pub struct ShapedText {
    layout: Layout<()>,
    pub width: f32,
    pub height: f32,
    pub runs: Vec<ShapedRun>,
    text_len: usize,
}

impl ShapedText {
    /// Nothing shaped: zero size, no glyphs.
    pub fn empty() -> ShapedText {
        ShapedText { layout: Layout::default(), width: 0.0, height: 0.0, runs: Vec::new(), text_len: 0 }
    }

    /// The caret rectangle at a byte index of the text (width 1.5 px).
    pub fn caret_rect(&self, byte_index: usize) -> Rect {
        let idx = byte_index.min(self.text_len);
        let cursor = Cursor::from_byte_index(&self.layout, idx, Affinity::Downstream);
        let g = cursor.geometry(&self.layout, 1.5);
        Rect::new(g.x0 as f32, g.y0 as f32, (g.x1 - g.x0) as f32, (g.y1 - g.y0) as f32)
    }

    /// The byte index nearest to a point in the text box.
    pub fn index_at(&self, x: f32, y: f32) -> usize {
        Cursor::from_point(&self.layout, x, y).index().min(self.text_len)
    }

    pub fn line_count(&self) -> usize {
        self.layout.len()
    }

    /// Number of glyphs over all runs (zero for an empty or blank string).
    pub fn glyph_count(&self) -> usize {
        self.runs.iter().map(|r| r.glyphs.len()).sum()
    }

    /// Font family names the runs ended up using, for tests and diagnostics.
    pub fn font_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.runs.iter().map(|r| r.font.data.id()).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }
}

#[derive(Hash, PartialEq, Eq)]
struct CacheKey {
    text: String,
    style: StyleKey,
    max_width: Option<u32>,
}

/// Fonts, scratch space and a cache of shaped strings. One per application, owned by whoever
/// owns the UI.
pub struct TextSystem {
    fonts: FontContext,
    layouts: LayoutContext<()>,
    cache: HashMap<CacheKey, Arc<ShapedText>>,
}

impl Default for TextSystem {
    fn default() -> Self {
        TextSystem::new()
    }
}

impl TextSystem {
    const CACHE_LIMIT: usize = 4096;

    /// Discovers the system fonts.
    pub fn new() -> TextSystem {
        TextSystem { fonts: FontContext::new(), layouts: LayoutContext::new(), cache: HashMap::new() }
    }

    /// Adds fonts from the bytes of a font file (or a collection); returns how many families
    /// were added.
    pub fn register_font(&mut self, data: Vec<u8>) -> usize {
        let registered = self.fonts.collection.register_fonts(Blob::from(data), None);
        self.cache.clear();
        registered.len()
    }

    /// Registers every `.ttf`, `.otf` and `.ttc` file in a folder.
    pub fn register_dir(&mut self, dir: &std::path::Path) -> usize {
        let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
        let mut n = 0;
        for e in entries.flatten() {
            let path = e.path();
            let ext = path.extension().and_then(|s| s.to_str()).map(str::to_ascii_lowercase);
            if matches!(ext.as_deref(), Some("ttf" | "otf" | "ttc"))
                && let Ok(bytes) = std::fs::read(&path)
            {
                n += self.register_font(bytes);
            }
        }
        n
    }

    /// Shapes `text` and breaks it into lines no wider than `max_width` (one line when `None`).
    /// Lines are separated at `\n`.
    pub fn shape(&mut self, text: &str, style: &TextStyle, max_width: Option<f32>) -> Arc<ShapedText> {
        let key = CacheKey { text: text.to_owned(), style: style.key(), max_width: max_width.map(f32::to_bits) };
        if let Some(hit) = self.cache.get(&key) {
            return hit.clone();
        }
        if self.cache.len() >= Self::CACHE_LIMIT {
            self.cache.clear();
        }
        let shaped = Arc::new(self.shape_uncached(text, style, max_width));
        self.cache.insert(key, shaped.clone());
        shaped
    }

    fn shape_uncached(&mut self, text: &str, style: &TextStyle, max_width: Option<f32>) -> ShapedText {
        let mut builder = self.layouts.ranged_builder(&mut self.fonts, text, 1.0, true);
        builder.push_default(StyleProperty::FontFamily(FontFamily::Source(style.family.css().into())));
        builder.push_default(StyleProperty::FontSize(style.size));
        builder.push_default(StyleProperty::FontWeight(FontWeight::new(style.weight as f32)));
        if style.italic {
            builder.push_default(StyleProperty::FontStyle(FontStyle::Italic));
        }
        if let Some(px) = style.line_height {
            builder.push_default(StyleProperty::LineHeight(LineHeight::Absolute(px)));
        }
        let mut layout: Layout<()> = builder.build(text);
        layout.break_all_lines(max_width);
        layout.set_alignment(Alignment::Start, AlignmentOptions::default());

        let mut runs = Vec::new();
        for line in layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(run) = item else { continue };
                let glyphs: Vec<ShapedGlyph> =
                    run.positioned_glyphs().map(|g| ShapedGlyph { id: g.id, x: g.x, y: g.y }).collect();
                if glyphs.is_empty() {
                    continue;
                }
                let r = run.run();
                runs.push(ShapedRun {
                    font: r.font().clone(),
                    coords: r.normalized_coords().iter().map(|c| c.to_bits()).collect::<Vec<i16>>().into(),
                    size: r.font_size(),
                    glyphs: glyphs.into(),
                });
            }
        }
        ShapedText { width: layout.full_width(), height: layout.height(), runs, layout, text_len: text.len() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_latin_text_into_glyphs_with_a_width() {
        let mut t = TextSystem::new();
        let s = t.shape("Explorer", &TextStyle::sans(13.0), None);
        assert_eq!(s.glyph_count(), 8);
        assert!(s.width > 20.0 && s.height > 8.0, "{} x {}", s.width, s.height);
    }

    #[test]
    fn wrapping_makes_more_lines_when_narrow() {
        let mut t = TextSystem::new();
        let st = TextStyle::sans(13.0);
        let wide = t.shape("one two three four five six seven", &st, None);
        let narrow = t.shape("one two three four five six seven", &st, Some(60.0));
        assert_eq!(wide.line_count(), 1);
        assert!(narrow.line_count() > 1);
    }

    #[test]
    fn cache_returns_the_same_shape() {
        let mut t = TextSystem::new();
        let a = t.shape("x", &TextStyle::mono(12.0), None);
        let b = t.shape("x", &TextStyle::mono(12.0), None);
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn caret_and_hit_test_agree() {
        let mut t = TextSystem::new();
        let s = t.shape("abcdef", &TextStyle::mono(14.0), None);
        let c = s.caret_rect(3);
        assert!(c.x > 0.0);
        assert_eq!(s.index_at(c.x + 0.5, 4.0), 3);
    }

    #[test]
    fn emoji_and_cjk_get_glyphs_from_fallback_fonts() {
        let mut t = TextSystem::new();
        let s = t.shape("a \u{1F600} \u{4E2D}\u{6587}", &TextStyle::sans(14.0), None);
        // Every char gets a glyph, none is the notdef box (glyph 0) in a font that has no coverage.
        assert!(s.glyph_count() >= 6, "{}", s.glyph_count());
        assert!(s.runs.iter().flat_map(|r| r.glyphs.iter()).all(|g| g.id != 0), "a missing glyph (notdef)");
    }
}
