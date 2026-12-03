//! Icons and fonts live in `taco-ui`; this module keeps the old paths working.

use taco_ui::Cx;

pub use taco_ui::icons::{Icon, PHOSPHOR_THIN, SIZE, SIZE_SMALL, icon, icon_sized};

/// Makes the bundled fonts (icons, wordmark and, off the web, IBM Plex) known to the text
/// system. Call once, before the first frame.
pub fn register(cx: &mut Cx) {
    taco_ui::fonts::register(cx);
}
