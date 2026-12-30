//! The module matrix of a QR code, for the UI to draw or for a terminal to print, and the reading
//! of a QR code from a greyscale camera frame.

use qrcode::{Color, EcLevel, QrCode};

use crate::error::{IdentityError, Result};
use crate::pairing::PairingOffer;

/// A square matrix of dark and light modules, without the quiet zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrMatrix {
    width: usize,
    dark: Vec<bool>,
}

impl QrMatrix {
    /// Encodes `data` with error correction level M, in the smallest version that fits.
    pub fn encode(data: &[u8]) -> Result<Self> {
        let code =
            QrCode::with_error_correction_level(data, EcLevel::M).map_err(|e| IdentityError::Qr(e.to_string()))?;
        let width = code.width();
        let dark = code.to_colors().into_iter().map(|c| c == Color::Dark).collect();
        Ok(Self { width, dark })
    }

    /// Modules per side.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Whether the module at column `x`, row `y` is dark. Outside the matrix is light.
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        x < self.width && y < self.width && self.dark[y * self.width + x]
    }

    /// Text for a terminal: two rows of modules per line in half-block characters, with a quiet
    /// zone of two modules. Most terminals are dark on light text, so a scanner usually needs
    /// `invert = true` (dark modules drawn as blanks).
    pub fn to_terminal(&self, invert: bool) -> String {
        let quiet = 2usize;
        let side = self.width + 2 * quiet;
        let at = |x: usize, y: usize| -> bool {
            if x < quiet || y < quiet || x >= quiet + self.width || y >= quiet + self.width {
                false
            } else {
                self.is_dark(x - quiet, y - quiet)
            }
        };
        let mut out = String::new();
        let mut y = 0;
        while y < side {
            for x in 0..side {
                let (top, bottom) = (at(x, y) != invert, at(x, y + 1) != invert);
                out.push(match (top, bottom) {
                    (true, true) => '\u{2588}',
                    (true, false) => '\u{2580}',
                    (false, true) => '\u{2584}',
                    (false, false) => ' ',
                });
            }
            out.push('\n');
            y += 2;
        }
        out
    }
}

/// What a camera frame held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scanned {
    /// No QR code that could be read.
    Nothing,
    /// A QR code that is not a Taco pairing code (the text is not kept: it may be anything).
    NotAPairingCode,
    /// A pairing code, as text (`taco-pair:1:...`).
    PairingCode(String),
}

/// Looks for QR codes in an 8-bit greyscale frame (`luma[y * stride + x]`, the Y plane of a camera
/// image) and returns the first pairing code. A frame that holds other QR codes only is
/// [`Scanned::NotAPairingCode`], so that the caller can say so and keep looking.
pub fn scan_luma(width: usize, height: usize, stride: usize, luma: &[u8]) -> Scanned {
    if width == 0 || height == 0 || stride < width || luma.len() < stride * (height - 1) + width {
        return Scanned::Nothing;
    }
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| luma[y * stride + x]);
    let mut other = false;
    for grid in image.detect_grids() {
        let Ok((_, text)) = grid.decode() else { continue };
        if PairingOffer::decode(&text).is_ok() {
            return Scanned::PairingCode(text.trim().to_owned());
        }
        other = true;
    }
    if other { Scanned::NotAPairingCode } else { Scanned::Nothing }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing::Pairing;

    #[test]
    fn matrix_has_finder_patterns() {
        let m = QrMatrix::encode(b"taco").unwrap();
        assert!(m.width() >= 21);
        // The top-left finder pattern: dark corner, light ring, dark centre.
        assert!(m.is_dark(0, 0) && m.is_dark(6, 6));
        assert!(!m.is_dark(1, 1) && m.is_dark(3, 3));
        assert!(!m.is_dark(m.width(), 0));
    }

    #[test]
    fn terminal_text_has_one_line_per_two_rows() {
        let m = QrMatrix::encode(b"taco").unwrap();
        let text = m.to_terminal(false);
        assert_eq!(text.lines().count(), (m.width() + 4).div_ceil(2));
    }

    #[test]
    fn oversized_data_is_an_error() {
        assert!(QrMatrix::encode(&vec![0u8; 4000]).is_err());
    }

    /// The matrix as a camera would hand it over: `scale` pixels per module, a quiet zone of four
    /// modules, `dark` and `light` as grey levels and `pad` unused bytes at the end of each row.
    fn frame(m: &QrMatrix, scale: usize, dark: u8, light: u8, pad: usize) -> (usize, usize, usize, Vec<u8>) {
        let side = (m.width() + 8) * scale;
        let stride = side + pad;
        let mut luma = vec![light; stride * side];
        for y in 0..side {
            for x in 0..side {
                let (mx, my) = (x / scale, y / scale);
                if mx >= 4 && my >= 4 && m.is_dark(mx - 4, my - 4) {
                    luma[y * stride + x] = dark;
                }
            }
        }
        (side, side, stride, luma)
    }

    fn offer_text() -> String {
        use crate::keys::DeviceKey;
        let group = crate::recovery::RecoveryKey::generate();
        let device = DeviceKey::generate();
        let hints =
            vec!["relay=https://relay.example".into(), "addr=192.0.2.1:4000".into(), "addr=192.0.2.2:4001".into()];
        Pairing::start(group.id(), device.id(), hints, 1000, 300).offer().encode()
    }

    #[test]
    fn a_pairing_code_survives_encode_and_scan() {
        let text = offer_text();
        let m = QrMatrix::encode(text.as_bytes()).unwrap();
        for (scale, dark, light, pad) in [(6, 0, 255, 0), (4, 0, 255, 13), (3, 40, 210, 0), (2, 0, 255, 5)] {
            let (w, h, stride, luma) = frame(&m, scale, dark, light, pad);
            assert_eq!(scan_luma(w, h, stride, &luma), Scanned::PairingCode(text.clone()), "scale {scale}");
        }
    }

    #[test]
    fn a_frame_turned_a_quarter_still_scans() {
        let text = offer_text();
        let m = QrMatrix::encode(text.as_bytes()).unwrap();
        let (w, h, stride, luma) = frame(&m, 4, 0, 255, 0);
        let mut turned = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                turned[x * h + (h - 1 - y)] = luma[y * stride + x];
            }
        }
        assert_eq!(scan_luma(h, w, h, &turned), Scanned::PairingCode(text));
    }

    #[test]
    fn another_qr_code_is_not_a_pairing_code() {
        let m = QrMatrix::encode(b"https://example.com/not-taco").unwrap();
        let (w, h, stride, luma) = frame(&m, 5, 0, 255, 0);
        assert_eq!(scan_luma(w, h, stride, &luma), Scanned::NotAPairingCode);
        // The prefix alone is not enough: the body has to be an offer.
        let m = QrMatrix::encode(b"taco-pair:1:AAAA").unwrap();
        let (w, h, stride, luma) = frame(&m, 5, 0, 255, 0);
        assert_eq!(scan_luma(w, h, stride, &luma), Scanned::NotAPairingCode);
    }

    #[test]
    fn a_frame_without_a_code_or_with_a_wrong_size_gives_nothing() {
        assert_eq!(scan_luma(64, 48, 64, &vec![128u8; 64 * 48]), Scanned::Nothing);
        assert_eq!(scan_luma(0, 0, 0, &[]), Scanned::Nothing);
        assert_eq!(scan_luma(64, 48, 32, &vec![0u8; 64 * 48]), Scanned::Nothing);
        assert_eq!(scan_luma(64, 48, 64, &[0u8; 10]), Scanned::Nothing);
    }
}
