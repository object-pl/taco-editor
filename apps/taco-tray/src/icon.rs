//! The tray icon: the Rustaco mark (`assets/icons/rustaco.png`, MIT, same owner) fitted into a
//! transparent square of the size the notification area uses.

/// The PNG, embedded.
const MARK: &[u8] = include_bytes!("../../../assets/icons/rustaco.png");

/// Edge of the square icon in pixels (the notification area shows 16 to 32 at 100 to 200 %).
#[cfg_attr(not(windows), allow(dead_code))]
pub const SIZE: u32 = 32;

pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// The mark as `SIZE` x `SIZE` RGBA, scaled with a box filter and centred.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn tray_icon() -> Result<Rgba, String> {
    fit(MARK, SIZE)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
/// The mark as `size` x `size` RGBA, for a tray that takes several sizes.
pub fn tray_icon_at(size: u32) -> Result<Rgba, String> {
    fit(MARK, size)
}

fn fit(png_bytes: &[u8], size: u32) -> Result<Rgba, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("the image is too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let (w, h) = (info.width as usize, info.height as usize);
    let channels = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        png::ColorType::Indexed => return Err("indexed image was not expanded".into()),
    };
    let rgba = |x: usize, y: usize| -> [f32; 4] {
        let i = (y * w + x) * channels;
        let p = &buf[i..i + channels];
        match channels {
            4 => [f32::from(p[0]), f32::from(p[1]), f32::from(p[2]), f32::from(p[3])],
            3 => [f32::from(p[0]), f32::from(p[1]), f32::from(p[2]), 255.0],
            2 => [f32::from(p[0]), f32::from(p[0]), f32::from(p[0]), f32::from(p[1])],
            _ => [f32::from(p[0]), f32::from(p[0]), f32::from(p[0]), 255.0],
        }
    };
    let size = size as usize;
    // The image fits the square by its longer side.
    let scale = w.max(h) as f32 / size as f32;
    let (out_w, out_h) = (((w as f32 / scale).round() as usize).max(1), ((h as f32 / scale).round() as usize).max(1));
    let (off_x, off_y) = ((size - out_w) / 2, (size - out_h) / 2);
    let mut pixels = vec![0u8; size * size * 4];
    for oy in 0..out_h {
        for ox in 0..out_w {
            let (x0, x1) = ((ox as f32 * scale) as usize, (((ox + 1) as f32 * scale).ceil() as usize).min(w));
            let (y0, y1) = ((oy as f32 * scale) as usize, (((oy + 1) as f32 * scale).ceil() as usize).min(h));
            let (mut sum, mut alpha, mut n) = ([0.0f32; 3], 0.0f32, 0.0f32);
            for y in y0..y1.max(y0 + 1) {
                for x in x0..x1.max(x0 + 1) {
                    let p = rgba(x.min(w - 1), y.min(h - 1));
                    // Colour weighted by alpha, so transparent pixels do not darken the edge.
                    for c in 0..3 {
                        sum[c] += p[c] * p[3];
                    }
                    alpha += p[3];
                    n += 1.0;
                }
            }
            let at = ((oy + off_y) * size + ox + off_x) * 4;
            if alpha > 0.0 {
                for c in 0..3 {
                    pixels[at + c] = (sum[c] / alpha).round().clamp(0.0, 255.0) as u8;
                }
                pixels[at + 3] = (alpha / n).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Ok(Rgba { width: size as u32, height: size as u32, pixels })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_mark_becomes_a_square_with_visible_pixels_and_transparent_rows() {
        let icon = tray_icon().unwrap();
        assert_eq!((icon.width, icon.height), (SIZE, SIZE));
        assert_eq!(icon.pixels.len(), (SIZE * SIZE * 4) as usize);
        let visible = icon.pixels.chunks(4).filter(|p| p[3] > 128).count();
        assert!(visible > 200, "{visible} visible pixels");
        // 480 x 360 fitted by its width leaves transparent rows above and below.
        assert!(icon.pixels[..(SIZE * 4) as usize].chunks(4).all(|p| p[3] == 0), "the top row is empty");
    }
}
