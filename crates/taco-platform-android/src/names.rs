//! The names the system has for this device, through JNI: `Settings.Global` `device_name` (Settings,
//! About tablet, Device name), `Settings.Secure` `bluetooth_name`, `Build.MANUFACTURER` and
//! `Build.MODEL`. The choice among them is `taco_pair::naming`.

use jni::objects::{JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use taco_pair::naming::StaticNames;
use taco_platform_winit::winit::platform::android::activity::AndroidApp;

type Result<T> = std::result::Result<T, jni::errors::Error>;

fn text(env: &mut JNIEnv, value: JObject) -> Result<Option<String>> {
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(String::from(env.get_string(&JString::from(value))?)).filter(|s| !s.trim().is_empty()))
}

/// `Settings.<class>.getString(resolver, key)`.
fn setting(env: &mut JNIEnv, resolver: &JObject, class: &str, key: &str) -> Result<Option<String>> {
    let key = env.new_string(key)?;
    let value = env
        .call_static_method(
            class,
            "getString",
            "(Landroid/content/ContentResolver;Ljava/lang/String;)Ljava/lang/String;",
            &[JValue::Object(resolver), JValue::Object(&key)],
        )?
        .l()?;
    text(env, value)
}

fn build_field(env: &mut JNIEnv, field: &str) -> Result<Option<String>> {
    let value = env.get_static_field("android/os/Build", field, "Ljava/lang/String;")?.l()?;
    text(env, value)
}

/// Runs one lookup; an exception (a setting the app may not read) is cleared and counts as missing.
fn quietly(env: &mut JNIEnv, read: impl FnOnce(&mut JNIEnv) -> Result<Option<String>>) -> Option<String> {
    let result = read(env);
    if result.is_err() {
        env.exception_clear().ok();
    }
    result.ok().flatten()
}

/// Reads the names once. Anything that cannot be read is left out.
pub fn read(app: &AndroidApp) -> StaticNames {
    let Ok(vm) = (unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) }) else { return StaticNames::default() };
    let Ok(mut env) = vm.attach_current_thread() else { return StaticNames::default() };
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as *mut _) };
    let resolver = env
        .call_method(&activity, "getContentResolver", "()Landroid/content/ContentResolver;", &[])
        .and_then(|v| v.l())
        .ok();
    if resolver.is_none() {
        env.exception_clear().ok();
    }
    let mut names = StaticNames::default();
    if let Some(resolver) = &resolver {
        names.device_name =
            quietly(&mut env, |e| setting(e, resolver, "android/provider/Settings$Global", "device_name"));
        names.bluetooth_name =
            quietly(&mut env, |e| setting(e, resolver, "android/provider/Settings$Secure", "bluetooth_name"));
    }
    names.manufacturer = quietly(&mut env, |e| build_field(e, "MANUFACTURER"));
    names.model = quietly(&mut env, |e| build_field(e, "MODEL"));
    names
}

/// `Settings.Secure.ANDROID_ID`: 64 bits the system keeps for this app signing key and this user
/// across reinstalls and clearing the app's data; a factory reset changes it. It is read here and
/// only ever leaves the device as a keyed hash (`taco_pair::machine`).
pub fn android_id(app: &AndroidApp) -> Option<String> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) }.ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as *mut _) };
    let resolver = match env.call_method(&activity, "getContentResolver", "()Landroid/content/ContentResolver;", &[]) {
        Ok(v) => v.l().ok()?,
        Err(_) => {
            env.exception_clear().ok();
            return None;
        }
    };
    quietly(&mut env, |e| setting(e, &resolver, "android/provider/Settings$Secure", "android_id"))
}
