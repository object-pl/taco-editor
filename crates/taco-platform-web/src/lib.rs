//! The browser implementation of `taco_platform::Platform` for WASM: canvas, hidden text input
//! for keyboard and IME, clipboard, and an ARIA mirror of the accessibility tree in a hidden
//! DOM tree, because AccessKit has no web adapter (spec 5.1). JS is limited to loading the WASM
//! module (spec 1.5); the input element and the mirror are DOM elements this crate makes itself.
//!
//! Pattern: Adapter. The pure parts are [`aria`] (the tree update into DOM operations) and
//! [`keys`] (the fields of a `keydown` into a keystroke); both are tested natively. `dom` (only on
//! `wasm32`) is the host: the canvas drawn with `wgpu` on WebGPU or WebGL2, a
//! `requestAnimationFrame` loop that runs an `App`, pointer, touch and wheel events, the hidden
//! `<textarea>` that receives keyboard and IME text (`compositionstart`, `compositionupdate` and
//! `compositionend` become `TextInput::Preedit` and `Insert`), the clipboard events, and the
//! mirror in the DOM.
//!
//! Not here: files, file watching and programs. The browser is a client of a node session
//! (spec 6.4), so its workspace is a remote one and a PTY is an error.

pub mod aria;
pub mod keys;
pub mod webview;

#[cfg(target_arch = "wasm32")]
mod dom;

#[cfg(target_arch = "wasm32")]
pub use dom::{WebHandle, WebOptions, start};

use taco_platform::{
    Clipboard, FileWatcher, Platform, PlatformError, Pty, PtySpec, WebViewCommand, WebViewEvent, WebViewSync,
};

/// A clipboard inside the page: the text the app copied and the text of the last paste event.
/// The page moves text between it and the system clipboard when the browser's copy, cut and
/// paste events fire (a page may not read the system clipboard at any other time).
#[derive(Default)]
pub struct PageClipboard {
    text: String,
    /// The app wrote after the page last handed the text to the system.
    dirty: bool,
}

impl PageClipboard {
    /// The text and whether the app wrote it since the last call, clearing the mark.
    pub fn take_dirty(&mut self) -> Option<String> {
        std::mem::take(&mut self.dirty).then(|| self.text.clone())
    }

    /// Text from the system clipboard (a paste event); the app reads it next.
    pub fn load(&mut self, text: String) {
        self.text = text;
        self.dirty = false;
    }
}

impl Clipboard for PageClipboard {
    fn get_text(&mut self) -> Result<String, PlatformError> {
        Ok(self.text.clone())
    }

    fn set_text(&mut self, text: &str) -> Result<(), PlatformError> {
        self.text = text.to_owned();
        self.dirty = true;
        Ok(())
    }
}

#[derive(Default)]
pub struct WebPlatform {
    clipboard: PageClipboard,
    #[cfg(target_arch = "wasm32")]
    webview: webview::IframeHost,
}

impl WebPlatform {
    pub fn new() -> WebPlatform {
        WebPlatform::default()
    }

    /// The page's own clipboard, for the host's copy and paste handlers.
    pub fn page_clipboard(&mut self) -> &mut PageClipboard {
        &mut self.clipboard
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

    fn has_webview(&self) -> bool {
        cfg!(target_arch = "wasm32")
    }

    fn webview_sync(&mut self, _state: WebViewSync) {
        #[cfg(target_arch = "wasm32")]
        self.webview.sync(_state);
    }

    fn webview_command(&mut self, _cmd: WebViewCommand) -> Result<(), PlatformError> {
        #[cfg(target_arch = "wasm32")]
        {
            self.webview.command(_cmd)
        }
        #[cfg(not(target_arch = "wasm32"))]
        Err(PlatformError::unsupported("an embedded web view", "the browser"))
    }

    fn webview_poll(&mut self) -> Vec<WebViewEvent> {
        #[cfg(target_arch = "wasm32")]
        {
            self.webview.poll()
        }
        #[cfg(not(target_arch = "wasm32"))]
        Vec::new()
    }

    fn open_external_url(&mut self, _url: &str) -> Result<(), PlatformError> {
        #[cfg(target_arch = "wasm32")]
        {
            webview::open_external(_url)
        }
        #[cfg(not(target_arch = "wasm32"))]
        Err(PlatformError::unsupported("opening a browser tab", "the browser"))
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

    #[test]
    fn the_page_hands_copied_text_to_the_system_once() {
        let mut p = WebPlatform::new();
        assert_eq!(p.page_clipboard().take_dirty(), None);
        p.clipboard().set_text("copied").unwrap();
        assert_eq!(p.page_clipboard().take_dirty().as_deref(), Some("copied"));
        assert_eq!(p.page_clipboard().take_dirty(), None);
        p.page_clipboard().load("pasted".into());
        assert_eq!(p.clipboard().get_text().unwrap(), "pasted");
        assert_eq!(p.page_clipboard().take_dirty(), None);
    }
}
