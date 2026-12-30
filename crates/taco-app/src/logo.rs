//! The mark in the corner of the top bar and on the window: the Rustaco taco (`assets/icons/rustaco.png`, from
//! the Rustaco repository, MIT).

use taco_render::Image;

/// The PNG as it is bundled.
pub const LOGO_PNG: &[u8] = include_bytes!("../../../assets/icons/rustaco.png");

/// The decoded mark; `None` only if the bundled file were damaged.
pub fn logo() -> Option<Image> {
    Image::from_png(LOGO_PNG).ok()
}

/// The mark for the corner of the top bar: decoded once and scaled to `MARK_W` by `MARK_H`
/// logical pixels at twice that resolution, so the GPU samples it down instead of 480 px wide.
pub fn corner_mark() -> Option<Image> {
    static MARK: std::sync::OnceLock<Option<Image>> = std::sync::OnceLock::new();
    MARK.get_or_init(|| {
        let image = logo()?;
        let (w, h) = ((MARK_W * 2.0) as u32, (MARK_H * 2.0) as u32);
        Image::from_rgba(w, h, image.resized(w, h)).ok()
    })
    .clone()
}

/// The size of the corner mark in logical pixels, 4:3 like the image.
pub const MARK_W: f32 = 24.0;
pub const MARK_H: f32 = 18.0;

/// The mark as a square RGBA bitmap of `side` pixels for the window and taskbar icon: the 4:3
/// image fills the width and sits in the middle of transparent rows.
pub fn icon_rgba(side: u32) -> Option<Vec<u8>> {
    let image = logo()?;
    let h = (side * image.height() / image.width()).max(1);
    let pixels = image.resized(side, h);
    let top = ((side - h) / 2) as usize;
    let mut out = vec![0u8; side as usize * side as usize * 4];
    out[top * side as usize * 4..][..pixels.len()].copy_from_slice(&pixels);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_mark_decodes_at_480_by_360() {
        let image = logo().expect("decodes");
        assert_eq!((image.width(), image.height()), (480, 360));
    }

    #[test]
    fn the_corner_mark_is_scaled_to_twice_its_logical_size() {
        let mark = corner_mark().expect("a mark");
        assert_eq!((mark.width(), mark.height()), (48, 36));
    }

    #[test]
    fn the_window_icon_is_a_square_with_the_mark_in_the_middle() {
        let rgba = icon_rgba(64).expect("an icon");
        assert_eq!(rgba.len(), 64 * 64 * 4);
        let alpha = |x: usize, y: usize| rgba[(y * 64 + x) * 4 + 3];
        assert_eq!(alpha(0, 0), 0, "the corner is transparent");
        assert!((0..64).any(|x| alpha(x, 32) > 200), "the middle row has the mark");
    }
}
