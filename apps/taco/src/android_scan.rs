//! The native methods of `pl.taco.editor.ScanActivity`. They live in the app's library because the
//! JVM looks them up by name in the library that the activity loads, and a library only exports the
//! symbols of its own crate reliably. The work is in `taco_platform_android::scan`.

use jni::JNIEnv;
use jni::objects::{JByteArray, JClass, JString};
use jni::sys::{jint, jstring};

/// `static native String scan(byte[] luma, int width, int height, int rowStride)`: null when the
/// frame holds no QR code, an empty string when it holds one that is not a pairing code, the
/// pairing code otherwise.
#[unsafe(no_mangle)]
pub extern "system" fn Java_pl_taco_editor_ScanActivity_scan<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    luma: JByteArray<'l>,
    width: jint,
    height: jint,
    stride: jint,
) -> jstring {
    let Ok(bytes) = env.convert_byte_array(&luma) else { return std::ptr::null_mut() };
    let (width, height, stride) = (width.max(0) as usize, height.max(0) as usize, stride.max(0) as usize);
    match taco_platform_android::scan::decode(&bytes, width, height, stride) {
        Some(text) => env.new_string(text).map(JString::into_raw).unwrap_or(std::ptr::null_mut()),
        None => std::ptr::null_mut(),
    }
}

/// `static native void report(String answer)`: the end of the scan screen (`QrScan::from_report`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_pl_taco_editor_ScanActivity_report<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    answer: JString<'l>,
) {
    let text = taco_platform_android::scan::text_of(&mut env, &answer);
    taco_platform_android::scan::report(&text);
}
