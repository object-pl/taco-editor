//! A system monospace font rasterized with fontdue.

#[derive(Debug)]
pub struct FontError(pub String);

impl std::fmt::Display for FontError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "font: {}", self.0)
    }
}

impl std::error::Error for FontError {}

/// Families tried in order. The last three are what Android ships.
const PREFERRED: &[&str] = &[
    "Cascadia Code",
    "Cascadia Mono",
    "Consolas",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Noto Sans Mono",
    "Droid Sans Mono",
    "Roboto Mono",
    "Cutive Mono",
];

/// One face at one size in physical pixels, with the cell metrics the view needs.
#[derive(Clone)]
pub struct Font {
    face: fontdue::Font,
    pub size: f32,
    /// Advance of one cell.
    pub advance: f32,
    pub ascent: f32,
    pub line_height: f32,
}

/// A glyph bitmap: coverage per pixel and its placement relative to the pen.
pub struct Raster {
    pub width: usize,
    pub height: usize,
    /// Pixels from the pen to the bitmap's left edge.
    pub left: i32,
    /// Pixels from the baseline up to the bitmap's top edge.
    pub top: i32,
    pub coverage: Vec<u8>,
}

impl Font {
    pub fn system_monospace(size: f32) -> Result<Font, FontError> {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        // fontdb does not scan Android's font folder; Droid Sans Mono and Cutive Mono are there.
        #[cfg(target_os = "android")]
        db.load_fonts_dir("/system/fonts");
        let mut families: Vec<fontdb::Family> = PREFERRED.iter().map(|n| fontdb::Family::Name(n)).collect();
        families.push(fontdb::Family::Monospace);
        let query = fontdb::Query { families: &families, ..fontdb::Query::default() };
        let id = db
            .query(&query)
            .or_else(|| db.faces().find(|f| f.monospaced).map(|f| f.id))
            .ok_or_else(|| FontError("no monospace font among the system fonts".into()))?;
        let face = db
            .with_face_data(id, |data, index| {
                fontdue::Font::from_bytes(data, fontdue::FontSettings { collection_index: index, ..Default::default() })
            })
            .ok_or_else(|| FontError("face data not found".into()))?
            .map_err(|e| FontError(e.to_string()))?;
        Ok(Self::new(face, size))
    }

    fn new(face: fontdue::Font, size: f32) -> Font {
        let advance = face.metrics('M', size).advance_width;
        let (ascent, line_height) = match face.horizontal_line_metrics(size) {
            Some(m) => (m.ascent.round(), (size * 1.5).round().max((m.ascent - m.descent + m.line_gap).ceil())),
            None => (size.round(), (size * 1.5).round()),
        };
        Font { face, size, advance, ascent, line_height }
    }

    /// The same face at `factor` times the size, after a DPI change.
    pub fn scaled(&self, factor: f32) -> Font {
        Self::new(self.face.clone(), self.size * factor)
    }

    pub fn rasterize(&self, c: char) -> Raster {
        let (m, coverage) = self.face.rasterize(c, self.size);
        Raster { width: m.width, height: m.height, left: m.xmin, top: m.ymin + m.height as i32, coverage }
    }
}
