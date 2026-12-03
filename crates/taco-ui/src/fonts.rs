//! The fonts the interface is drawn in, bundled so that the look does not depend on what the
//! machine has installed: IBM Plex Sans and Mono (SIL OFL 1.1) for the text, Major Mono Display
//! (SIL OFL 1.1) for the wordmark, Phosphor Thin (MIT) for the icons. The browser build loads
//! the Plex files as separate downloads instead (`scripts/build-web.sh`) and bundles only the
//! icons and the wordmark.

use crate::context::Cx;

/// The wordmark in the top bar.
pub const MAJOR_MONO_DISPLAY: &[u8] = include_bytes!("../../../assets/fonts/MajorMonoDisplay-Regular.ttf");

/// The family name of [`MAJOR_MONO_DISPLAY`].
pub const MARK_FAMILY: &str = "Major Mono Display";

#[cfg(not(target_arch = "wasm32"))]
const PLEX: [&[u8]; 6] = [
    include_bytes!("../../../assets/fonts/IBMPlexSans-Variable.ttf"),
    include_bytes!("../../../assets/fonts/IBMPlexMono-Regular.ttf"),
    include_bytes!("../../../assets/fonts/IBMPlexMono-Medium.ttf"),
    include_bytes!("../../../assets/fonts/IBMPlexMono-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/IBMPlexMono-Bold.ttf"),
    include_bytes!("../../../assets/fonts/IBMPlexMono-Italic.ttf"),
];

/// Makes the bundled fonts known to the text system. Call once, before the first frame.
pub fn register(cx: &mut Cx) {
    crate::icons::register(cx);
    cx.text.register_font(MAJOR_MONO_DISPLAY.to_vec());
    #[cfg(not(target_arch = "wasm32"))]
    for data in PLEX {
        cx.text.register_font(data.to_vec());
    }
}
