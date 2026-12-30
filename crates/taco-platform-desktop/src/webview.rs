//! Embedded webview and external browser launcher for desktop platforms (`docs/agent-present.md` §2).
//!
//! - **Windows**: `wry` (WebView2) hosted as a child of the winit window, with an ephemeral temp
//!   profile directory deleted on close/drop, incognito enabled, autoplay disabled, no IPC handler,
//!   no initialization script, strict `http(s)` navigation allowlist, and blocked popups.
//! - **Linux**: WebKitGTK is LGPL-2.1, so the `wry` webview is behind the optional `linux-webview`
//!   feature (OFF by default). Without it, `has_webview()` returns `false` and Taco behaves like
//!   `agents.open_pages = "never"` (external browser via `xdg-open`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use taco_platform::{PlatformError, validate_http_url};
use taco_platform_winit::winit::window::Window;

/// Shared slot filled by `taco_platform_winit::run_with_window` once the native window exists.
pub type WindowSlot = Rc<RefCell<Option<Arc<Window>>>>;

/// Opens a strictly validated `http://` or `https://` URL in the user's system browser.
pub fn open_external(url: &str) -> Result<(), PlatformError> {
    let valid = validate_http_url(url).map_err(PlatformError)?;
    open_external_validated(&valid)
}

#[cfg(windows)]
fn open_external_validated(url: &str) -> Result<(), PlatformError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |s: &str| -> Vec<u16> { OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect() };
    let verb = wide("open");
    let target = wide(url);
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (rc as isize) <= 32 {
        return Err(PlatformError(format!("ShellExecuteW failed with code {}", rc as isize)));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn open_external_validated(url: &str) -> Result<(), PlatformError> {
    // `url` is already validated to start with `http://` or `https://`, so it can never be parsed as a flag.
    std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| PlatformError(format!("xdg-open: {e}")))?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn open_external_validated(url: &str) -> Result<(), PlatformError> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| PlatformError(format!("open: {e}")))?;
        return Ok(());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = url;
        Err(PlatformError::unsupported("opening an external browser", "desktop"))
    }
}

// ---------------------------------------------------------------------------------------------
// Native child webview: Windows (WebView2 via wry) and optional Linux (WebKitGTK via `linux-webview`).

#[cfg(any(windows, all(target_os = "linux", feature = "linux-webview")))]
mod native {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use taco_platform::{PlatformError, WebViewCommand, WebViewEvent, WebViewSync, validate_http_url};
    use wry::dpi::{PhysicalPosition, PhysicalSize};
    use wry::{NewWindowResponse, Rect as WryRect, WebContext, WebView, WebViewBuilder};

    use super::WindowSlot;

    pub struct DesktopWebView {
        window: WindowSlot,
        webview: Option<WebView>,
        _context: Option<WebContext>,
        profile_dir: Option<PathBuf>,
        events: Arc<Mutex<Vec<WebViewEvent>>>,
        last_sync: Option<([i32; 4], bool)>,
    }

    impl DesktopWebView {
        pub fn new(window: WindowSlot) -> Self {
            Self {
                window,
                webview: None,
                _context: None,
                profile_dir: None,
                events: Arc::new(Mutex::new(Vec::new())),
                last_sync: None,
            }
        }

        pub fn available(&self) -> bool {
            true
        }

        pub fn sync(&mut self, state: WebViewSync) {
            let key = (state.physical_rect(), state.visible);
            if self.last_sync == Some(key) {
                return;
            }
            self.last_sync = Some(key);
            let Some(wv) = &self.webview else { return };
            let [x, y, w, h] = key.0;
            if w > 0 && h > 0 {
                let bounds = WryRect {
                    position: PhysicalPosition::new(x, y).into(),
                    size: PhysicalSize::new(w as u32, h as u32).into(),
                };
                if let Err(e) = wv.set_bounds(bounds) {
                    log::warn!("webview set_bounds: {e}");
                }
            }
            if let Err(e) = wv.set_visible(key.1 && w > 0 && h > 0) {
                log::warn!("webview set_visible: {e}");
            }
        }

        pub fn command(&mut self, cmd: WebViewCommand) -> Result<(), PlatformError> {
            match cmd {
                WebViewCommand::Navigate(raw) => {
                    let valid = validate_http_url(&raw).map_err(PlatformError)?;
                    if let Some(wv) = &self.webview {
                        wv.load_url(&valid).map_err(|e| PlatformError(format!("webview load_url: {e}")))?;
                    } else {
                        self.create(&valid)?;
                    }
                    Ok(())
                }
                WebViewCommand::Back => {
                    if let Some(wv) = &self.webview {
                        let _ = wv.evaluate_script("window.history.back()");
                    }
                    Ok(())
                }
                WebViewCommand::Reload => {
                    if let Some(wv) = &self.webview {
                        wv.reload().map_err(|e| PlatformError(format!("webview reload: {e}")))?;
                    }
                    Ok(())
                }
                WebViewCommand::Close => {
                    self.close();
                    Ok(())
                }
            }
        }

        pub fn poll(&mut self) -> Vec<WebViewEvent> {
            let mut guard = self.events.lock().unwrap_or_else(|p| p.into_inner());
            std::mem::take(&mut *guard)
        }

        fn create(&mut self, url: &str) -> Result<(), PlatformError> {
            let parent = self
                .window
                .borrow()
                .clone()
                .ok_or_else(|| PlatformError("window is not ready for embedded webview".into()))?;

            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "taco-webview-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::create_dir_all(&dir);
            let mut context = WebContext::new(Some(dir.clone()));

            let nav_events = self.events.clone();
            let popup_events = self.events.clone();
            let (bounds, visible) = match self.last_sync {
                Some(([x, y, w, h], vis)) if w > 0 && h > 0 => (
                    WryRect {
                        position: PhysicalPosition::new(x, y).into(),
                        size: PhysicalSize::new(w as u32, h as u32).into(),
                    },
                    vis,
                ),
                _ => (
                    WryRect { position: PhysicalPosition::new(0, 0).into(), size: PhysicalSize::new(1, 1).into() },
                    false,
                ),
            };

            let webview = WebViewBuilder::new_with_web_context(&mut context)
                .with_url(url)
                .with_bounds(bounds)
                .with_visible(visible)
                .with_incognito(true)
                .with_autoplay(false)
                .with_navigation_handler(move |target| match validate_http_url(&target) {
                    Ok(valid) => {
                        if let Ok(mut q) = nav_events.lock() {
                            q.push(WebViewEvent::UrlChanged(valid));
                        }
                        true
                    }
                    Err(_) => {
                        if let Ok(mut q) = nav_events.lock() {
                            q.push(WebViewEvent::NavigationBlocked(target));
                        }
                        false
                    }
                })
                .with_new_window_req_handler(move |target, _features| {
                    if let Ok(mut q) = popup_events.lock() {
                        q.push(WebViewEvent::PopupBlocked(target));
                    }
                    NewWindowResponse::Deny
                })
                .build_as_child(&*parent)
                .map_err(|e| PlatformError(format!("create embedded webview: {e}")))?;

            self.webview = Some(webview);
            self._context = Some(context);
            self.profile_dir = Some(dir);
            Ok(())
        }

        pub fn close(&mut self) {
            // Drop the webview and its WebContext before removing the ephemeral profile directory.
            self.webview = None;
            self._context = None;
            self.last_sync = None;
            if let Some(dir) = self.profile_dir.take() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    impl Drop for DesktopWebView {
        fn drop(&mut self) {
            self.close();
        }
    }
}

#[cfg(not(any(windows, all(target_os = "linux", feature = "linux-webview"))))]
mod native {
    use taco_platform::{PlatformError, WebViewCommand, WebViewEvent, WebViewSync};

    use super::WindowSlot;

    pub struct DesktopWebView;

    impl DesktopWebView {
        pub fn new(_window: WindowSlot) -> Self {
            Self
        }

        pub fn available(&self) -> bool {
            false
        }

        pub fn sync(&mut self, _state: WebViewSync) {}

        pub fn command(&mut self, _cmd: WebViewCommand) -> Result<(), PlatformError> {
            Err(PlatformError::unsupported("an embedded web view", "linux (without linux-webview feature)"))
        }

        pub fn poll(&mut self) -> Vec<WebViewEvent> {
            Vec::new()
        }
    }
}

pub use native::DesktopWebView;
