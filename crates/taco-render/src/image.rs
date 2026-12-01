//! Bitmap images: RGBA pixels with a stable identity, decoded from PNG, and the resampling that
//! gives the atlas a copy at the size it is drawn, so an image is pixel exact at any scale.

use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// An RGBA8 bitmap with straight (not premultiplied) alpha. Cloning shares the pixels.
#[derive(Clone)]
pub struct Image {
    id: u64,
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
}

/// An image that could not be made.
#[derive(Debug)]
pub struct ImageError(pub String);

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ImageError {}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Image({}x{})", self.width, self.height)
    }
}

impl Image {
    /// An image from `width * height * 4` bytes of RGBA.
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Image, ImageError> {
        if width == 0 || height == 0 || rgba.len() != width as usize * height as usize * 4 {
            return Err(ImageError(format!("{} bytes do not make a {width}x{height} RGBA image", rgba.len())));
        }
        let mut h = DefaultHasher::new();
        (width, height).hash(&mut h);
        rgba.hash(&mut h);
        Ok(Image { id: h.finish(), width, height, rgba: rgba.into() })
    }

    /// Decodes a PNG of any colour type and depth into RGBA8.
    pub fn from_png(bytes: &[u8]) -> Result<Image, ImageError> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
        let mut reader = decoder.read_info().map_err(|e| ImageError(e.to_string()))?;
        let mut buf = vec![0; reader.output_buffer_size().ok_or_else(|| ImageError("the PNG is too large".into()))?];
        let info = reader.next_frame(&mut buf).map_err(|e| ImageError(e.to_string()))?;
        buf.truncate(info.buffer_size());
        let rgba = match info.color_type {
            png::ColorType::Rgba => buf,
            png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            png::ColorType::GrayscaleAlpha => {
                buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()
            }
            png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::Indexed => return Err(ImageError("the PNG palette was not expanded".into())),
        };
        Image::from_rgba(info.width, info.height, rgba)
    }

    /// Identifies the pixels: equal images have equal ids.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// The image resampled to `w` by `h` pixels: a box filter when it shrinks, bilinear when it
    /// grows, both on premultiplied colour so transparent edges do not bleed. Straight RGBA out.
    pub fn resized(&self, w: u32, h: u32) -> Vec<u8> {
        let (sw, sh) = (self.width as usize, self.height as usize);
        let (w, h) = (w.max(1) as usize, h.max(1) as usize);
        let premultiplied = |x: usize, y: usize| -> [f32; 4] {
            let i = (y.min(sh - 1) * sw + x.min(sw - 1)) * 4;
            let a = f32::from(self.rgba[i + 3]) / 255.0;
            [f32::from(self.rgba[i]) * a, f32::from(self.rgba[i + 1]) * a, f32::from(self.rgba[i + 2]) * a, a * 255.0]
        };
        let mut out = Vec::with_capacity(w * h * 4);
        let (fx, fy) = (sw as f32 / w as f32, sh as f32 / h as f32);
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0.0f32; 4];
                if fx <= 1.0 && fy <= 1.0 {
                    // Bilinear between the four source pixels around the centre of the target.
                    let (cx, cy) = ((x as f32 + 0.5) * fx - 0.5, (y as f32 + 0.5) * fy - 0.5);
                    let (x0, y0) = (cx.floor().max(0.0), cy.floor().max(0.0));
                    let (tx, ty) = ((cx - x0).clamp(0.0, 1.0), (cy - y0).clamp(0.0, 1.0));
                    let (x0, y0) = (x0 as usize, y0 as usize);
                    for (dx, dy, wgt) in [
                        (0, 0, (1.0 - tx) * (1.0 - ty)),
                        (1, 0, tx * (1.0 - ty)),
                        (0, 1, (1.0 - tx) * ty),
                        (1, 1, tx * ty),
                    ] {
                        let p = premultiplied(x0 + dx, y0 + dy);
                        for c in 0..4 {
                            acc[c] += p[c] * wgt;
                        }
                    }
                } else {
                    // Box filter: every source pixel under the target pixel, by its overlap.
                    let (x0, x1) = (x as f32 * fx, (x as f32 + 1.0) * fx);
                    let (y0, y1) = (y as f32 * fy, (y as f32 + 1.0) * fy);
                    let mut total = 0.0;
                    for sy in y0.floor() as usize..(y1.ceil() as usize).min(sh) {
                        let wy = (y1.min(sy as f32 + 1.0) - y0.max(sy as f32)).max(0.0);
                        for sx in x0.floor() as usize..(x1.ceil() as usize).min(sw) {
                            let wgt = wy * (x1.min(sx as f32 + 1.0) - x0.max(sx as f32)).max(0.0);
                            let p = premultiplied(sx, sy);
                            for c in 0..4 {
                                acc[c] += p[c] * wgt;
                            }
                            total += wgt;
                        }
                    }
                    if total > 0.0 {
                        for v in &mut acc {
                            *v /= total;
                        }
                    }
                }
                let a = acc[3] / 255.0;
                let straight = |v: f32| if a > 0.0 { (v / a).round().clamp(0.0, 255.0) as u8 } else { 0 };
                out.extend([
                    straight(acc[0]),
                    straight(acc[1]),
                    straight(acc[2]),
                    acc[3].round().clamp(0.0, 255.0) as u8,
                ]);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_buffer_is_refused_and_equal_pixels_share_an_id() {
        assert!(Image::from_rgba(2, 2, vec![0; 15]).is_err());
        let a = Image::from_rgba(1, 1, vec![1, 2, 3, 4]).unwrap();
        let b = Image::from_rgba(1, 1, vec![1, 2, 3, 4]).unwrap();
        let c = Image::from_rgba(1, 1, vec![1, 2, 3, 5]).unwrap();
        assert_eq!(a.id(), b.id());
        assert_ne!(a.id(), c.id());
    }

    #[test]
    fn shrinking_averages_and_transparent_pixels_do_not_darken_the_colour() {
        // Left pixel opaque white, right pixel fully transparent black.
        let img = Image::from_rgba(2, 1, vec![255, 255, 255, 255, 0, 0, 0, 0]).unwrap();
        assert_eq!(img.resized(1, 1), [255, 255, 255, 128]);
        assert_eq!(img.resized(2, 1), img.rgba());
    }

    #[test]
    fn growing_interpolates_between_pixels() {
        let img = Image::from_rgba(2, 1, vec![0, 0, 0, 255, 200, 200, 200, 255]).unwrap();
        let big = img.resized(4, 1);
        assert_eq!(big.len(), 16);
        assert!(big[0] < big[4] && big[4] < big[8] && big[8] < big[12], "{big:?}");
    }

    #[test]
    fn a_png_decodes_to_rgba() {
        let mut bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut bytes, 2, 1);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&[1, 2, 3, 4, 5, 6]).unwrap();
        }
        let img = Image::from_png(&bytes).unwrap();
        assert_eq!((img.width(), img.height()), (2, 1));
        assert_eq!(img.rgba(), [1, 2, 3, 255, 4, 5, 6, 255]);
    }
}
