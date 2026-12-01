//! The clipboard through JNI: `ClipboardManager.setPrimaryClip` and `getPrimaryClip`.

use jni::objects::{JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use taco_platform::{Clipboard, PlatformError};
use taco_platform_winit::winit::platform::android::activity::AndroidApp;

pub struct AndroidClipboard {
    app: AndroidApp,
}

impl AndroidClipboard {
    pub fn new(app: &AndroidApp) -> AndroidClipboard {
        AndroidClipboard { app: app.clone() }
    }
}

fn error(e: jni::errors::Error) -> PlatformError {
    PlatformError(format!("clipboard: {e}"))
}

/// The `ClipboardManager` of the activity.
fn manager<'a>(env: &mut JNIEnv<'a>, activity: &JObject) -> Result<JObject<'a>, jni::errors::Error> {
    let name = env.new_string("clipboard")?;
    env.call_method(activity, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[JValue::Object(&name)])?
        .l()
}

impl Clipboard for AndroidClipboard {
    fn get_text(&mut self) -> Result<String, PlatformError> {
        let vm = unsafe { JavaVM::from_raw(self.app.vm_as_ptr() as *mut _) }.map_err(error)?;
        let mut env = vm.attach_current_thread().map_err(error)?;
        let activity = unsafe { JObject::from_raw(self.app.activity_as_ptr() as *mut _) };
        let result = (|| {
            let cm = manager(&mut env, &activity)?;
            let clip = env.call_method(&cm, "getPrimaryClip", "()Landroid/content/ClipData;", &[])?.l()?;
            if clip.is_null() || env.call_method(&clip, "getItemCount", "()I", &[])?.i()? == 0 {
                return Ok(String::new());
            }
            let item =
                env.call_method(&clip, "getItemAt", "(I)Landroid/content/ClipData$Item;", &[JValue::Int(0)])?.l()?;
            let text = env
                .call_method(
                    &item,
                    "coerceToText",
                    "(Landroid/content/Context;)Ljava/lang/CharSequence;",
                    &[JValue::Object(&activity)],
                )?
                .l()?;
            if text.is_null() {
                return Ok(String::new());
            }
            let s = env.call_method(&text, "toString", "()Ljava/lang/String;", &[])?.l()?;
            Ok(String::from(env.get_string(&JString::from(s))?))
        })();
        if result.is_err() {
            env.exception_clear().ok();
        }
        result.map_err(error)
    }

    fn set_text(&mut self, text: &str) -> Result<(), PlatformError> {
        let vm = unsafe { JavaVM::from_raw(self.app.vm_as_ptr() as *mut _) }.map_err(error)?;
        let mut env = vm.attach_current_thread().map_err(error)?;
        let activity = unsafe { JObject::from_raw(self.app.activity_as_ptr() as *mut _) };
        let result = (|| {
            let cm = manager(&mut env, &activity)?;
            let label = env.new_string("taco")?;
            let value = env.new_string(text)?;
            let clip = env
                .call_static_method(
                    "android/content/ClipData",
                    "newPlainText",
                    "(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;",
                    &[JValue::Object(&label), JValue::Object(&value)],
                )?
                .l()?;
            env.call_method(&cm, "setPrimaryClip", "(Landroid/content/ClipData;)V", &[JValue::Object(&clip)])?;
            Ok(())
        })();
        if result.is_err() {
            env.exception_clear().ok();
        }
        result.map_err(error)
    }
}
