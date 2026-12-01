//! The mark in the top bar and on the window: the Rustaco taco (`assets/icons/rustaco.png`, from
//! the Rustaco repository, MIT).

use taco_render::Image;

/// The PNG as it is bundled.
pub const LOGO_PNG: &[u8] = include_bytes!("../../../assets/icons/rustaco.png");

/// The decoded mark; `None` only if the bundled file were damaged.
pub fn logo() -> Option<Image> {
    Image::from_png(LOGO_PNG).ok()
}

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
    fn the_window_icon_is_a_square_with_the_mark_in_the_middle() {
        let rgba = icon_rgba(64).expect("an icon");
        assert_eq!(rgba.len(), 64 * 64 * 4);
        let alpha = |x: usize, y: usize| rgba[(y * 64 + x) * 4 + 3];
        assert_eq!(alpha(0, 0), 0, "the corner is transparent");
        assert!((0..64).any(|x| alpha(x, 32) > 200), "the middle row has the mark");
    }
}
