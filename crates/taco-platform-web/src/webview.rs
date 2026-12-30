//! Sandboxed `<iframe>` host for `Panel::Web` on the browser build (`docs/agent-present.md` §2).
//!
//! Uses `sandbox="allow-scripts allow-same-origin allow-presentation"` and
//! `referrerpolicy="no-referrer"`, with no `postMessage` listener and no autoplay permission.
//! YouTube watch/short/youtu.be URLs are converted to `/embed/<id>?autoplay=0` via
//! [`taco_platform::web_iframe_url`] only on the web build.

#[cfg(target_arch = "wasm32")]
mod dom_iframe {
    use taco_platform::{PlatformError, WebViewCommand, WebViewEvent, WebViewSync, validate_http_url, web_iframe_url};
    use wasm_bindgen::JsCast;
    use web_sys::HtmlIFrameElement;

    #[derive(Default)]
    pub struct IframeHost {
        iframe: Option<HtmlIFrameElement>,
        current_src: Option<String>,
        last_sync: Option<([i32; 4], bool)>,
        events: Vec<WebViewEvent>,
    }

    impl IframeHost {
        pub fn sync(&mut self, state: WebViewSync) {
            let key = (state.logical_rect(), state.visible);
            if self.last_sync == Some(key) {
                return;
            }
            self.last_sync = Some(key);
            let Some(iframe) = &self.iframe else { return };
            apply_style(iframe, key.0, key.1);
        }

        pub fn command(&mut self, cmd: WebViewCommand) -> Result<(), PlatformError> {
            match cmd {
                WebViewCommand::Navigate(raw) => {
                    let Some(src) = web_iframe_url(&raw) else {
                        self.events.push(WebViewEvent::NavigationBlocked(raw));
                        return Err(PlatformError("only http:// and https:// URLs are allowed".into()));
                    };
                    let last = self.last_sync;
                    let iframe = self.ensure_iframe()?;
                    iframe.set_src(&src);
                    if let Some((rect, visible)) = last {
                        apply_style(iframe, rect, visible);
                    }
                    self.current_src = Some(src);
                    Ok(())
                }
                WebViewCommand::Reload => {
                    if let (Some(iframe), Some(src)) = (&self.iframe, &self.current_src) {
                        iframe.set_src(src);
                    }
                    Ok(())
                }
                WebViewCommand::Back => {
                    // Cross-origin sandboxing prevents reading or stepping iframe history from the host page.
                    Ok(())
                }
                WebViewCommand::Close => {
                    self.close();
                    Ok(())
                }
            }
        }

        pub fn poll(&mut self) -> Vec<WebViewEvent> {
            std::mem::take(&mut self.events)
        }

        pub fn close(&mut self) {
            if let Some(iframe) = self.iframe.take() {
                iframe.set_src("about:blank");
                iframe.remove();
            }
            self.current_src = None;
            self.last_sync = None;
        }

        fn ensure_iframe(&mut self) -> Result<&HtmlIFrameElement, PlatformError> {
            if self.iframe.is_none() {
                let window = web_sys::window().ok_or_else(|| PlatformError("no browser window".into()))?;
                let document = window.document().ok_or_else(|| PlatformError("no document".into()))?;
                let body = document.body().ok_or_else(|| PlatformError("no document body".into()))?;
                let iframe: HtmlIFrameElement = document
                    .create_element("iframe")
                    .map_err(|e| PlatformError(format!("create iframe: {e:?}")))?
                    .dyn_into()
                    .map_err(|_| PlatformError("element is not an iframe".into()))?;
                for (k, v) in [
                    ("data-taco", "web-panel"),
                    ("sandbox", "allow-scripts allow-same-origin allow-presentation"),
                    ("referrerpolicy", "no-referrer"),
                    ("allow", "fullscreen"),
                    ("title", "Embedded web page"),
                ] {
                    let _ = iframe.set_attribute(k, v);
                }
                let style = iframe.style();
                for (k, v) in [
                    ("position", "fixed"),
                    ("border", "0"),
                    ("margin", "0"),
                    ("padding", "0"),
                    ("background", "transparent"),
                    ("z-index", "5"),
                    ("visibility", "hidden"),
                    ("pointer-events", "none"),
                ] {
                    let _ = style.set_property(k, v);
                }
                let _ = body.append_child(&iframe);
                self.iframe = Some(iframe);
            }
            Ok(self.iframe.as_ref().expect("created above"))
        }
    }

    impl Drop for IframeHost {
        fn drop(&mut self) {
            self.close();
        }
    }

    fn apply_style(iframe: &HtmlIFrameElement, rect: [i32; 4], visible: bool) {
        let style = iframe.style();
        let _ = style.set_property("left", &format!("{}px", rect[0]));
        let _ = style.set_property("top", &format!("{}px", rect[1]));
        let _ = style.set_property("width", &format!("{}px", rect[2].max(0)));
        let _ = style.set_property("height", &format!("{}px", rect[3].max(0)));
        if visible && rect[2] > 0 && rect[3] > 0 {
            let _ = style.set_property("visibility", "visible");
            let _ = style.set_property("pointer-events", "auto");
        } else {
            let _ = style.set_property("visibility", "hidden");
            let _ = style.set_property("pointer-events", "none");
        }
    }

    pub fn open_external(url: &str) -> Result<(), PlatformError> {
        let valid = validate_http_url(url).map_err(PlatformError)?;
        let window = web_sys::window().ok_or_else(|| PlatformError("no browser window".into()))?;
        window
            .open_with_url_and_target_and_features(&valid, "_blank", "noopener,noreferrer")
            .map_err(|e| PlatformError(format!("open tab: {e:?}")))?;
        Ok(())
    }
}

#[cfg(target_arch = "wasm32")]
pub use dom_iframe::{IframeHost, open_external};
