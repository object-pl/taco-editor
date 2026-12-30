//! Scanning a pairing code with the camera. The camera screen is the Java activity
//! `pl.taco.editor.ScanActivity` (Camera2 preview, the runtime permission); this module starts it
//! and takes its answers back. The reading of the QR code is Rust (`taco_identity::scan_luma`).
//!
//! Two native methods of the activity end here, exported by the app's library (`apps/taco`):
//!
//! - `scan(byte[] luma, int width, int height, int rowStride)`: [`decode`], called for the frames
//!   of the preview on a thread of the activity;
//! - `report(String)`: [`report`], called once when the activity ends.

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};

use jni::JavaVM;
use jni::objects::{JObject, JString, JValue};
use taco_identity::Scanned;
use taco_platform::{PlatformError, QrScan};
use taco_platform_winit::winit::platform::android::activity::AndroidApp;

/// The class name of the camera screen, as `Intent.setClassName` takes it.
const ACTIVITY: &str = "pl.taco.editor.ScanActivity";

/// Whoever waits for the answer of the open scan.
static OPEN: Mutex<Option<Sender<QrScan>>> = Mutex::new(None);

fn error(e: jni::errors::Error) -> PlatformError {
    PlatformError(format!("camera: {e}"))
}

/// Starts the camera screen. The answer arrives on the channel.
pub fn start(app: &AndroidApp) -> Result<Receiver<QrScan>, PlatformError> {
    let (tx, rx) = channel();
    {
        let mut open = OPEN.lock().unwrap_or_else(|p| p.into_inner());
        if open.as_ref().is_some() {
            return Err(PlatformError("the camera screen is open already".into()));
        }
        *open = Some(tx);
    }
    let started = launch(app);
    if let Err(e) = started {
        OPEN.lock().unwrap_or_else(|p| p.into_inner()).take();
        return Err(e);
    }
    Ok(rx)
}

fn launch(app: &AndroidApp) -> Result<(), PlatformError> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) }.map_err(error)?;
    let mut env = vm.attach_current_thread().map_err(error)?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as *mut _) };
    let result = (|| {
        let package = env.call_method(&activity, "getPackageName", "()Ljava/lang/String;", &[])?.l()?;
        let class = env.new_string(ACTIVITY)?;
        let intent = env.new_object("android/content/Intent", "()V", &[])?;
        env.call_method(
            &intent,
            "setClassName",
            "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
            &[JValue::Object(&package), JValue::Object(&class)],
        )?;
        env.call_method(&activity, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
        Ok(())
    })();
    if result.is_err() {
        env.exception_clear().ok();
    }
    result.map_err(error)
}

/// The activity's answer, as text (see [`QrScan::from_report`]). Ignored when no scan is waiting.
pub fn report(text: &str) {
    let sender = OPEN.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(tx) = sender {
        let _ = tx.send(QrScan::from_report(text));
    }
}

/// Looks for a pairing code in a frame: `None` when there is no QR code, `Some("")` when there is
/// one that is not a pairing code, the code otherwise. A panic in the decoder counts as no code.
pub fn decode(luma: &[u8], width: usize, height: usize, stride: usize) -> Option<String> {
    let scanned = std::panic::catch_unwind(|| taco_identity::scan_luma(width, height, stride, luma));
    match scanned {
        Ok(Scanned::PairingCode(code)) => Some(code),
        Ok(Scanned::NotAPairingCode) => Some(String::new()),
        Ok(Scanned::Nothing) | Err(_) => None,
    }
}

/// The text of a `jstring` argument, empty when it is null or unreadable.
pub fn text_of(env: &mut jni::JNIEnv, value: &JString) -> String {
    if value.is_null() {
        return String::new();
    }
    env.get_string(value).map(String::from).unwrap_or_default()
}
