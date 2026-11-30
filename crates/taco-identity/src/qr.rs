//! The module matrix of a QR code, for the UI to draw or for a terminal to print.

use qrcode::{Color, EcLevel, QrCode};

use crate::error::{IdentityError, Result};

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
