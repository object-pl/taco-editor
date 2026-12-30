//! Installing an update through the system's package installer. The Java side is `UpdateInstaller` (the
//! `PackageInstaller` session, the permission screen, the metered check) and `UpdateReceiver` (the answers of the
//! installer); the activity has four methods that this module calls through JNI:
//!
//! - `updateCanInstall()`: the person has allowed Taco to install packages;
//! - `updateOpenSettings()`: opens that setting for Taco;
//! - `updateMetered()`: the active network is metered;
//! - `updateInstall(String path)`: hands the APK to the installer, on a thread of the Java side.
//!
//! The answers come back as text through the native method `UpdateReceiver.report`, exported by the app's library
//! (`apps/taco/src/android_update.rs`), to [`report`]; the text is `InstallOutcome::from_report`. The editor has
//! downloaded the file and checked its SHA-256 against the signed feed before it gets here.

use std::path::Path;
use std::sync::mpsc::Receiver;

use jni::objects::{JObject, JValue};
use jni::{JNIEnv, JavaVM};
use taco_platform::{InstallOutcome, InstallReports, PlatformError};
use taco_platform_winit::winit::platform::android::activity::AndroidApp;

/// Whoever waits for what the installer says about the package that was handed over.
static REPORTS: InstallReports = InstallReports::new();

fn error(e: jni::errors::Error) -> PlatformError {
    PlatformError(format!("update: {e}"))
}

/// Runs `f` with the activity, on the current thread attached to the VM. A Java exception is cleared and becomes an error.
fn on_activity<T>(
    app: &AndroidApp,
    f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<T>,
) -> Result<T, PlatformError> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) }.map_err(error)?;
    let mut env = vm.attach_current_thread().map_err(error)?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as *mut _) };
    let result = f(&mut env, &activity);
    if result.is_err() {
        env.exception_clear().ok();
    }
    result.map_err(error)
}

/// Whether the person has allowed Taco to install packages. When the system cannot be asked the answer is yes: the
/// install then fails with the system's own message, which is better than a dialog that has no cause.
pub fn permitted(app: &AndroidApp) -> bool {
    on_activity(app, |env, a| env.call_method(a, "updateCanInstall", "()Z", &[])?.z()).unwrap_or_else(|e| {
        log::warn!("{e}");
        true
    })
}

/// Opens the system's "Install unknown apps" screen for Taco.
pub fn open_settings(app: &AndroidApp) -> Result<(), PlatformError> {
    on_activity(app, |env, a| env.call_method(a, "updateOpenSettings", "()V", &[]).map(|_| ()))
}

/// Whether the active network is metered. `false` when the system cannot be asked.
pub fn metered(app: &AndroidApp) -> bool {
    on_activity(app, |env, a| env.call_method(a, "updateMetered", "()Z", &[])?.z()).unwrap_or_else(|e| {
        log::warn!("{e}");
        false
    })
}

/// Hands the APK at `file` to the installer. What the system says arrives on the channel: `Confirming` when its
/// dialog is up, then `Cancelled` or `Failed`; `NeedsPermission` when the permission is missing.
pub fn install(app: &AndroidApp, file: &Path) -> Result<Receiver<InstallOutcome>, PlatformError> {
    let Some(path) = file.to_str() else {
        return Err(PlatformError(format!("update: {} is not a path the system can be given", file.display())));
    };
    let rx = REPORTS.open();
    let started = on_activity(app, |env, a| {
        let path = env.new_string(path)?;
        env.call_method(a, "updateInstall", "(Ljava/lang/String;)V", &[JValue::Object(&path)]).map(|_| ())
    });
    if let Err(e) = started {
        REPORTS.close();
        return Err(e);
    }
    Ok(rx)
}

/// What `UpdateReceiver` or `UpdateInstaller` reports, as text (`InstallOutcome::from_report`). `Confirming` keeps the
/// channel open for the person's answer in the system's dialog; any other answer ends it, which the editor reads
/// as the end of the attempt. Ignored when nobody waits (the app was restarted in between).
pub fn report(text: &str) {
    REPORTS.report(text);
}

/// The text of a `jstring` argument, empty when it is null or unreadable.
pub fn text_of(env: &mut JNIEnv, value: &jni::objects::JString) -> String {
    if value.is_null() {
        return String::new();
    }
    env.get_string(value).map(String::from).unwrap_or_default()
}
