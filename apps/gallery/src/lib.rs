//! The gallery app: all `taco-ui` widgets in an editor-like layout, on Windows and on Android.
//!
//! `Gallery` is the view and its state, with no windowing in it, so tests drive it with
//! synthetic events. `runner` is the winit host: the same code runs from `src/main.rs` on
//! desktop and from `android_main` on Android (GameActivity).

#[cfg(target_os = "android")]
mod android_ime;
mod files;
mod gallery;
mod runner;

pub use gallery::{AppState, Gallery, ids};
pub use runner::run;

use taco_ui::widgets::default_keymap;
use taco_ui::{Cx, Keymap, Theme, Ui};

/// The widget bindings plus the app's own.
pub fn keymap() -> Keymap {
    let mut k = default_keymap();
    k.bind("ctrl-alt-h", "app::high_contrast", Some("App"));
    k.bind("ctrl-alt-m", "app::reduced_motion", Some("App"));
    k
}

/// A UI with the gallery in it, `touch` for larger rows and controls.
pub fn new_gallery(touch: bool) -> (Ui, Gallery) {
    let mut cx = Cx::new(Theme::dark().with_touch(touch));
    let gallery = Gallery::new(&mut cx);
    (Ui::new(cx, keymap(), "Taco gallery"), gallery)
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    runner::run_android(app);
}
