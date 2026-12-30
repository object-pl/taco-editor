//! Embedded `android.webkit.WebView` host through JNI (`docs/agent-present.md` §2).
//!
//! Calls methods on `MainActivity` (which delegates to `WebPanelHost.java`).
//!
//! Per-frame safety (PR #103):
//! - `sync` caches the last physical integer pixel rect and visibility in Rust; unchanged frames
//!   return immediately without attaching JNI or creating any Java objects.
//! - Every JNI call runs inside `env.with_local_frame(...)` so local references never accumulate
//!   on the already-attached `android_main` thread.
//! - `poll` drains a Rust-side event queue populated by `WebPanelHost.reportEvent`, so polling
//!   touches JNI zero times per frame.

use std::sync::Mutex;

use jni::objects::{JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use taco_platform::{PlatformError, WebViewCommand, WebViewEvent, WebViewSync, validate_http_url};
use taco_platform_winit::winit::platform::android::activity::AndroidApp;

static EVENTS: Mutex<Vec<WebViewEvent>> = Mutex::new(Vec::new());

fn error(e: jni::errors::Error) -> PlatformError {
    PlatformError(format!("webview: {e}"))
}

fn on_activity<T>(
    app: &AndroidApp,
    f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<T>,
) -> Result<T, PlatformError> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) }.map_err(error)?;
    let mut env = vm.attach_current_thread().map_err(error)?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as *mut _) };
    let result = env.with_local_frame(16, |env| f(env, &activity));
    if result.is_err() {
        env.exception_clear().ok();
    }
    result.map_err(error)
}

#[derive(Default)]
pub struct AndroidWebView {
    /// Cached `(physical [x, y, w, h], visible)` so unchanged frames perform zero JNI work.
    last_sync: Option<([i32; 4], bool)>,
    /// Whether a WebView instance has been navigated and not yet closed.
    active: bool,
}

impl AndroidWebView {
    pub fn sync(&mut self, app: &AndroidApp, state: WebViewSync) {
        let key = (state.physical_rect(), state.visible);
        if self.last_sync == Some(key) {
            return;
        }
        if !self.active && !key.1 {
            // No active WebView and still hidden: record state without touching JNI.
            self.last_sync = Some(key);
            return;
        }
        self.last_sync = Some(key);
        let [x, y, w, h] = key.0;
        if let Err(e) = on_activity(app, |env, a| {
            env.call_method(
                a,
                "webSync",
                "(IIIIZ)V",
                &[JValue::Int(x), JValue::Int(y), JValue::Int(w), JValue::Int(h), JValue::Bool(u8::from(key.1))],
            )?;
            Ok(())
        }) {
            log::warn!("{e}");
        }
    }

    pub fn command(&mut self, app: &AndroidApp, cmd: WebViewCommand) -> Result<(), PlatformError> {
        match cmd {
            WebViewCommand::Navigate(raw) => {
                let valid = validate_http_url(&raw).map_err(PlatformError)?;
                self.active = true;
                on_activity(app, |env, a| {
                    let jurl = env.new_string(&valid)?;
                    env.call_method(a, "webNavigate", "(Ljava/lang/String;)V", &[JValue::Object(&jurl)])?;
                    Ok(())
                })?;
                if let Some(([x, y, w, h], visible)) = self.last_sync {
                    let _ = on_activity(app, |env, a| {
                        env.call_method(
                            a,
                            "webSync",
                            "(IIIIZ)V",
                            &[
                                JValue::Int(x),
                                JValue::Int(y),
                                JValue::Int(w),
                                JValue::Int(h),
                                JValue::Bool(u8::from(visible)),
                            ],
                        )?;
                        Ok(())
                    });
                }
                Ok(())
            }
            WebViewCommand::Back => {
                if !self.active {
                    return Ok(());
                }
                on_activity(app, |env, a| {
                    env.call_method(a, "webBack", "()V", &[])?;
                    Ok(())
                })
            }
            WebViewCommand::Reload => {
                if !self.active {
                    return Ok(());
                }
                on_activity(app, |env, a| {
                    env.call_method(a, "webReload", "()V", &[])?;
                    Ok(())
                })
            }
            WebViewCommand::Close => {
                self.active = false;
                self.last_sync = None;
                on_activity(app, |env, a| {
                    env.call_method(a, "webClose", "()V", &[])?;
                    Ok(())
                })
            }
        }
    }

    pub fn poll(&mut self) -> Vec<WebViewEvent> {
        let mut guard = EVENTS.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *guard)
    }

    pub fn open_external(&self, app: &AndroidApp, url: &str) -> Result<(), PlatformError> {
        let valid = validate_http_url(url).map_err(PlatformError)?;
        on_activity(app, |env, a| {
            let jurl = env.new_string(&valid)?;
            env.call_method(a, "webOpenExternal", "(Ljava/lang/String;)V", &[JValue::Object(&jurl)])?;
            Ok(())
        })
    }
}

/// Receives events from `WebPanelHost.reportEvent(String kind, String payload)` via JNI.
pub fn report(kind: &str, payload: String) {
    let event = match kind {
        "url" => WebViewEvent::UrlChanged(payload),
        "popup" => WebViewEvent::PopupBlocked(payload),
        "blocked" => WebViewEvent::NavigationBlocked(payload),
        "error" => WebViewEvent::Error(payload),
        _ => return,
    };
    let mut guard = EVENTS.lock().unwrap_or_else(|p| p.into_inner());
    guard.push(event);
}

/// Reads a `jstring` argument safely, returning an empty string when null or unreadable.
pub fn text_of(env: &mut JNIEnv, value: &JString) -> String {
    if value.is_null() {
        return String::new();
    }
    env.get_string(value).map(String::from).unwrap_or_default()
}
