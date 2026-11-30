/// A colour with straight (not premultiplied) alpha, as sRGB bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Color = Color { r: 0, g: 0, b: 0, a: 0 };

    /// From `0xRRGGBB`, opaque.
    pub const fn hex(rgb: u32) -> Color {
        Color { r: (rgb >> 16) as u8, g: (rgb >> 8) as u8, b: rgb as u8, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }

    pub const fn with_alpha(self, a: u8) -> Color {
        Color { a, ..self }
    }

    /// Channels as floats in 0..=1, for vertex data.
    pub fn to_f32(self) -> [f32; 4] {
        [self.r as f32 / 255.0, self.g as f32 / 255.0, self.b as f32 / 255.0, self.a as f32 / 255.0]
    }

    /// Source-over blend of `self` on an opaque `under`.
    pub fn over(self, under: Color) -> Color {
        let a = self.a as f32 / 255.0;
        let mix = |top: u8, bottom: u8| (top as f32 * a + bottom as f32 * (1.0 - a)).round() as u8;
        Color { r: mix(self.r, under.r), g: mix(self.g, under.g), b: mix(self.b, under.b), a: 255 }
    }

    /// `t` of the way from `self` to `other` (0 gives `self`, 1 gives `other`), alpha included.
    pub fn mix(self, other: Color, t: f32) -> Color {
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8;
        Color { r: m(self.r, other.r), g: m(self.g, other.g), b: m(self.b, other.b), a: m(self.a, other.a) }
    }

    /// The colour with its alpha multiplied by `factor` (0 to 1).
    pub fn faded(self, factor: f32) -> Color {
        Color { a: (self.a as f32 * factor.clamp(0.0, 1.0)).round() as u8, ..self }
    }

    /// Relative luminance of the opaque colour (WCAG 2).
    pub fn luminance(self) -> f32 {
        let lin = |c: u8| {
            let c = c as f32 / 255.0;
            if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    /// WCAG contrast ratio of two opaque colours, from 1 to 21.
    pub fn contrast(self, other: Color) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        let (hi, lo) = if a > b { (a, b) } else { (b, a) };
        (hi + 0.05) / (lo + 0.05)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_of_black_and_white_is_21() {
        let r = Color::hex(0xffffff).contrast(Color::hex(0));
        assert!((r - 21.0).abs() < 0.01, "{r}");
    }

    #[test]
    fn over_blends_by_alpha() {
        let c = Color::rgba(255, 255, 255, 128).over(Color::hex(0));
        assert!((c.r as i32 - 128).abs() <= 1);
    }
}
