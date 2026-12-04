//! The gallery app: all `taco-ui` widgets in an editor-like layout, on Windows and on Android.
//!
//! `Gallery` is the view and its state, with no windowing in it, so tests drive it with
//! synthetic events. `new_app` wraps it in the `taco-platform` shell, and the platform crates run
//! that: `taco-platform-windows` from `src/main.rs`, `taco-platform-android` from `android_main`
//! (GameActivity).

mod files;
mod gallery;

pub use gallery::{AppState, Gallery, ids};

use taco_platform::UiShell;
use taco_ui::widgets::default_keymap;
use taco_ui::{Cx, Keymap, Theme, ThemeExt, Ui};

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

/// The gallery as an app for a platform host.
pub fn new_app(touch: bool) -> UiShell {
    let (ui, mut gallery) = new_gallery(touch);
    let finder = gallery.editor_finder();
    // A real app asks the session for a snapshot on `Paused` here.
    let on_lifecycle = |l: taco_platform::Lifecycle| log::info!("lifecycle: {l:?}");
    UiShell::new(ui, move |cx| gallery.view(cx)).with_editor_finder(finder).with_lifecycle_hook(on_lifecycle)
}

/// Runs the gallery on the desktop until the window closes.
#[cfg(not(target_os = "android"))]
pub fn run() {
    let options = taco_platform_winit::Options { title: "Taco gallery".to_owned(), ..Default::default() };
    if let Err(e) = taco_platform_windows::run(new_app(false), options) {
        eprintln!("{e}");
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: taco_platform_android::AndroidApp) {
    let options = taco_platform_winit::Options { title: "Taco gallery".to_owned(), ..Default::default() };
    if let Err(e) = taco_platform_android::run(app, new_app(true), options) {
        log::error!("{e}");
    }
}
