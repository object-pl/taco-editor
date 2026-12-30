//! Native callback for `pl.taco.editor.WebPanelHost.reportEvent`. Lives in `apps/taco` so the
//! JVM resolves it inside `libtaco_editor.so`, matching `android_scan.rs` and `android_update.rs`.

use jni::JNIEnv;
use jni::objects::{JClass, JString};

/// `static native void reportEvent(String kind, String payload)`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_pl_taco_editor_WebPanelHost_reportEvent<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    kind: JString<'l>,
    payload: JString<'l>,
) {
    let kind = taco_platform_android::webview::text_of(&mut env, &kind);
    let payload = taco_platform_android::webview::text_of(&mut env, &payload);
    taco_platform_android::webview::report(&kind, payload);
}
