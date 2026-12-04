//! Pairing a device on the local network. The exchange lives in the `taco-pair` crate, which the
//! tray of the node uses as well; this module adds the picture of the QR code for the dialog.

use taco_render::Image;

pub use taco_pair::pair::*;

/// A QR code as an image: `SCALE` pixels per module and a quiet zone of four modules.
pub fn qr_image(matrix: &taco_identity::QrMatrix) -> Option<Image> {
    const SCALE: usize = 6;
    const QUIET: usize = 4;
    let side = (matrix.width() + 2 * QUIET) * SCALE;
    let mut rgba = vec![255u8; side * side * 4];
    for y in 0..matrix.width() {
        for x in 0..matrix.width() {
            if !matrix.is_dark(x, y) {
                continue;
            }
            for dy in 0..SCALE {
                for dx in 0..SCALE {
                    let (px, py) = ((x + QUIET) * SCALE + dx, (y + QUIET) * SCALE + dy);
                    let at = (py * side + px) * 4;
                    rgba[at..at + 3].fill(0);
                }
            }
        }
    }
    Image::from_rgba(side as u32, side as u32, rgba).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_qr_image_is_square_with_a_quiet_zone() {
        let m = taco_identity::QrMatrix::encode(b"taco").unwrap();
        let image = qr_image(&m).unwrap();
        assert_eq!(image.width(), image.height());
        assert_eq!(image.width() as usize, (m.width() + 8) * 6);
    }
}
