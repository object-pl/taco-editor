//! The native method of `pl.taco.editor.UpdateReceiver`. It lives in the app's library for the reason `android_scan`
//! does: the JVM looks it up by name in the library that the class loads. The work is in
//! `taco_platform_android::update`.

use jni::JNIEnv;
use jni::objects::{JClass, JString};

/// `static native void report(String answer)`: what the system's package installer said about the update
/// (`InstallOutcome::from_report`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_pl_taco_editor_UpdateReceiver_report<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    answer: JString<'l>,
) {
    let text = taco_platform_android::update::text_of(&mut env, &answer);
    taco_platform_android::update::report(&text);
}
