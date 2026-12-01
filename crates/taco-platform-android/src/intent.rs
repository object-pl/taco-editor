//! String extras of the intent that started the activity, through JNI: `am start --es name value`
//! on the command line, or the extras of another app's intent.

use jni::objects::{JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use taco_platform_winit::winit::platform::android::activity::AndroidApp;

fn read(env: &mut JNIEnv, activity: &JObject, name: &str) -> Result<Option<String>, jni::errors::Error> {
    let intent = env.call_method(activity, "getIntent", "()Landroid/content/Intent;", &[])?.l()?;
    if intent.is_null() {
        return Ok(None);
    }
    let key = env.new_string(name)?;
    let value = env
        .call_method(&intent, "getStringExtra", "(Ljava/lang/String;)Ljava/lang/String;", &[JValue::Object(&key)])?
        .l()?;
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(String::from(env.get_string(&JString::from(value))?)))
}

/// The string extra `name` of the activity's intent.
pub fn string_extra(app: &AndroidApp, name: &str) -> Option<String> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) }.ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as *mut _) };
    let result = read(&mut env, &activity, name);
    if result.is_err() {
        env.exception_clear().ok();
    }
    result.ok().flatten()
}
