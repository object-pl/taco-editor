//! The module matrix of a QR code, for the UI to draw or for a terminal to print, and the reading
//! of a QR code from a greyscale camera frame.

use qrcode::canvas::{Canvas, MaskPattern};
use qrcode::{Color, EcLevel, QrCode, bits, ec};

use crate::error::{IdentityError, Result};
use crate::pairing::PairingOffer;

/// The masks of a QR code: each flips the data modules in a pattern of its own, and the reader is
/// told which one it was.
const MASKS: [MaskPattern; 8] = [
    MaskPattern::Checkerboard,
    MaskPattern::HorizontalLines,
    MaskPattern::VerticalLines,
    MaskPattern::DiagonalLines,
    MaskPattern::LargeCheckerboard,
    MaskPattern::Fields,
    MaskPattern::Diamonds,
    MaskPattern::Meadow,
];

/// Pixels per module at which a new code is checked. The reader can fail at one size and read the
/// next, so each size is checked; the windows of the app and the tray draw six.
const CHECKED_SCALES: [usize; 5] = [2, 3, 4, 5, 6];

/// A square matrix of dark and light modules, without the quiet zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrMatrix {
    width: usize,
    dark: Vec<bool>,
}

impl QrMatrix {
    /// Encodes `data` with error correction level M, in the smallest version that fits, and checks
    /// that the reader of [`scan_luma`] finds the code in every quarter turn.
    ///
    /// The data can hold a patch that looks like one of the three corner squares. The reader then
    /// takes the patch for a corner and reads nothing, in that turn every time. The same data under
    /// another mask has other patches, so a code that fails the check is drawn with the other masks
    /// until one passes. If none does, the one that fails least is returned.
    pub fn encode(data: &[u8]) -> Result<Self> {
        let code =
            QrCode::with_error_correction_level(data, EcLevel::M).map_err(|e| IdentityError::Qr(e.to_string()))?;
        let mut best = Self::from_colors(code.width(), code.to_colors());
        let mut misses = best.misses(data);
        for mask in MASKS {
            if misses == 0 {
                break;
            }
            let other = Self::with_mask(data, mask)?;
            let n = other.misses(data);
            if n < misses {
                (best, misses) = (other, n);
            }
        }
        Ok(best)
    }

    /// Encodes `data` like `QrCode::with_error_correction_level`, with the given mask in place of
    /// the one that the library scores best.
    fn with_mask(data: &[u8], mask: MaskPattern) -> Result<Self> {
        let error = |e: qrcode::types::QrError| IdentityError::Qr(e.to_string());
        let bits = bits::encode_auto(data, EcLevel::M).map_err(error)?;
        let version = bits.version();
        let (words, check) = ec::construct_codewords(&bits.into_bytes(), version, EcLevel::M).map_err(error)?;
        let mut canvas = Canvas::new(version, EcLevel::M);
        canvas.draw_all_functional_patterns();
        canvas.draw_data(&words, &check);
        canvas.apply_mask(mask);
        let colors = canvas.into_colors();
        Ok(Self::from_colors(colors.len().isqrt(), colors))
    }

    fn from_colors(width: usize, colors: Vec<Color>) -> Self {
        Self { width, dark: colors.into_iter().map(|c| c == Color::Dark).collect() }
    }

    /// In how many of the checked pictures (every quarter turn at each of [`CHECKED_SCALES`]) the
    /// reader does not find `data`.
    fn misses(&self, data: &[u8]) -> usize {
        let pictures = CHECKED_SCALES.into_iter().flat_map(|scale| (0..4).map(move |turns| (scale, turns)));
        // A wrong corner can also make the reader panic; that picture is not read either. The panic
        // hook still writes its line to the log.
        let read = |scale, turns| std::panic::catch_unwind(|| self.reads_as(data, scale, turns)).unwrap_or(false);
        pictures.filter(|&(scale, turns)| !read(scale, turns)).count()
    }

    /// Whether the reader finds `data` in this code drawn with `scale` pixels per module and a quiet
    /// zone of four modules, after `turns` quarter turns.
    fn reads_as(&self, data: &[u8], scale: usize, turns: usize) -> bool {
        const QUIET: usize = 4;
        let side = (self.width + 2 * QUIET) * scale;
        let last = side - 1;
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(side, side, |x, y| {
            let (x, y) = match turns {
                0 => (x, y),
                1 => (y, last - x),
                2 => (last - x, last - y),
                _ => (last - y, x),
            };
            // Left of and above the code the subtraction wraps, and outside the matrix is light.
            let (x, y) = ((x / scale).wrapping_sub(QUIET), (y / scale).wrapping_sub(QUIET));
            if self.is_dark(x, y) { 0 } else { 255 }
        });
        image.detect_grids().iter().any(|grid| {
            let mut read = Vec::new();
            grid.decode_to(&mut read).is_ok() && read == data
        })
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
            assert_eq!(scan_luma(w, h, stride, &luma), Scanned::PairingCode(text.clone()), "scale {scale} of {text}");
        }
    }

    /// The code as the library draws it, unchecked.
    fn unchecked(text: &str) -> QrMatrix {
        let code = QrCode::with_error_correction_level(text, EcLevel::M).unwrap();
        QrMatrix::from_colors(code.width(), code.to_colors())
    }

    /// What the reader finds in the code drawn with `scale` pixels per module, after `turns`
    /// clockwise quarter turns of the frame.
    fn scan_turned(m: &QrMatrix, scale: usize, turns: usize) -> Scanned {
        let (side, _, _, mut luma) = frame(m, scale, 0, 255, 0);
        for _ in 0..turns {
            let mut turned = vec![0u8; side * side];
            for y in 0..side {
                for x in 0..side {
                    turned[x * side + (side - 1 - y)] = luma[y * side + x];
                }
            }
            luma = turned;
        }
        scan_luma(side, side, side, &luma)
    }

    /// A made-up offer whose code, as the library draws it, holds a patch that the reader takes for
    /// a corner when the frame is upside down.
    const FALSE_CORNER: &str = "taco-pair:1:82-s_JoGRaStBHC5jj7q9SXfPWMRclJfHUuU4A5VvnRXTdqW8Pu9ZmSQ6Y7IMQAR7ZD2IBotnEG11sZYieFXYADslfEHH8cAKIxoDxTxWdMbhVZ-5VmQxae_gV-EiLp31ZQK";

    #[test]
    fn a_frame_turned_a_quarter_still_scans() {
        let text = offer_text();
        let m = QrMatrix::encode(text.as_bytes()).unwrap();
        for turns in 0..4 {
            assert_eq!(scan_turned(&m, 4, turns), Scanned::PairingCode(text.clone()), "{turns} turns of {text}");
        }
    }

    #[test]
    fn a_code_with_a_false_corner_is_drawn_with_another_mask() {
        let found = Scanned::PairingCode(FALSE_CORNER.to_owned());
        let plain = unchecked(FALSE_CORNER);
        assert_eq!(scan_turned(&plain, 4, 0), found);
        assert_eq!(scan_turned(&plain, 4, 2), Scanned::Nothing, "the offer no longer shows the problem");

        let m = QrMatrix::encode(FALSE_CORNER.as_bytes()).unwrap();
        assert_ne!(m, plain);
        assert_eq!(m.width(), plain.width());
        for scale in CHECKED_SCALES {
            for turns in 0..4 {
                assert_eq!(scan_turned(&m, scale, turns), found, "scale {scale}, {turns} turns");
            }
        }
    }

    #[test]
    fn the_check_sees_what_the_reader_sees() {
        let plain = unchecked(FALSE_CORNER);
        let mut misses = 0;
        for scale in CHECKED_SCALES {
            for turns in 0..4 {
                let scans = scan_turned(&plain, scale, turns) != Scanned::Nothing;
                misses += usize::from(!scans);
                assert_eq!(
                    plain.reads_as(FALSE_CORNER.as_bytes(), scale, turns),
                    scans,
                    "scale {scale}, {turns} turns"
                );
            }
        }
        assert!(misses > 0);
        assert_eq!(plain.misses(FALSE_CORNER.as_bytes()), misses);
        assert_eq!(plain.misses(b"something else"), 4 * CHECKED_SCALES.len());
    }

    #[test]
    fn a_code_that_passes_the_check_stays_as_the_library_draws_it() {
        let plain = unchecked("taco");
        assert_eq!(QrMatrix::encode(b"taco").unwrap(), plain);
        // The library picks one of the eight masks, so one of ours is the same picture.
        assert!(MASKS.into_iter().any(|mask| QrMatrix::with_mask(b"taco", mask).unwrap() == plain));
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
