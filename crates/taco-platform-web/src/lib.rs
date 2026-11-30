//! The browser implementation of `taco_platform::Platform` for WASM: canvas, hidden text input
//! for keyboard and IME, clipboard, and an ARIA mirror of the accessibility tree in a hidden
//! DOM tree, because AccessKit has no web adapter (spec 5.1). JS is limited to loading the WASM
//! module, the hidden input and the accessibility mirror (spec 1.5).
//!
//! Pattern: Adapter. This is a skeleton that compiles for `wasm32-unknown-unknown`: the services
//! that need no DOM exist, the rest is listed below.
//!
//! Missing, in the order it would be built:
//!
//! 1. The window: a `<canvas>` with `wgpu` on WebGL2 (`taco-render` enables only the native
//!    backends today and needs a `webgl` feature), a `requestAnimationFrame` loop that drives an
//!    `App`, pointer and wheel events converted to `taco_platform::Event`.
//! 2. The hidden `<input>`/`<textarea>` that receives keyboard and IME text (`compositionstart`,
//!    `compositionupdate`, `compositionend` become `TextInput::Preedit` and `Insert`).
//! 3. The ARIA mirror: `Window::update_accessibility` turns the `accesskit::TreeUpdate` into
//!    hidden DOM elements with `role`, `aria-label`, `aria-selected`, `aria-activedescendant`
//!    and forwards `click` and `focus` back as `Event::Accessibility`.
//! 4. The clipboard events (`copy`, `cut`, `paste`) and `navigator.clipboard`, which is
//!    asynchronous and so needs a queue between the event and `Clipboard::get_text`.

use taco_platform::{Clipboard, FileWatcher, Platform, PlatformError, Pty, PtySpec};

/// A clipboard inside the page: text set by the app, read back by the app. The system clipboard
/// joins when the paste and copy events are wired (item 4 above).
#[derive(Default)]
pub struct PageClipboard(String);

impl Clipboard for PageClipboard {
    fn get_text(&mut self) -> Result<String, PlatformError> {
        Ok(self.0.clone())
    }

    fn set_text(&mut self, text: &str) -> Result<(), PlatformError> {
        self.0 = text.to_owned();
        Ok(())
    }
}

#[derive(Default)]
pub struct WebPlatform {
    clipboard: PageClipboard,
}

impl WebPlatform {
    pub fn new() -> WebPlatform {
        WebPlatform::default()
    }
}

impl Platform for WebPlatform {
    fn name(&self) -> &'static str {
        "web"
    }

    fn clipboard(&mut self) -> &mut dyn Clipboard {
        &mut self.clipboard
    }

    fn file_watcher(&mut self) -> Result<Box<dyn FileWatcher>, PlatformError> {
        // The browser is a client only (spec 2): files live on a node.
        Err(PlatformError::unsupported("a file watcher", "the browser"))
    }

    fn spawn_pty(&mut self, _spec: &PtySpec) -> Result<Box<dyn Pty>, PlatformError> {
        Err(PlatformError::unsupported("a PTY", "the browser"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browser_has_no_pty_and_no_watcher() {
        let mut p = WebPlatform::new();
        assert!(p.spawn_pty(&PtySpec::default()).is_err());
        assert!(p.file_watcher().is_err());
        p.clipboard().set_text("a").unwrap();
        assert_eq!(p.clipboard().get_text().unwrap(), "a");
    }
}
