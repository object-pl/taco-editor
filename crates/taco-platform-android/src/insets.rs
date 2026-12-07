//! Window insets through JNI: what the system draws over the activity window (status bar,
//! navigation bar, display cutout) and the soft keyboard, in logical pixels.
//!
//! GameActivity reports a content rectangle, but on Android 15 and later the window is
//! edge-to-edge and that rectangle does not shrink for the bars. `View.getRootWindowInsets`
//! has the real numbers: `getInsets(systemBars | displayCutout)` for the bars and
//! `getInsets(ime)` for the keyboard (API 30), `getSystemWindowInset*` before that.

use jni::objects::{JObject, JValue};
use jni::{JNIEnv, JavaVM};
use taco_platform::Insets;
use taco_platform_winit::winit::platform::android::activity::AndroidApp;

type Result<T> = std::result::Result<T, jni::errors::Error>;

/// left, top, right, bottom in physical pixels.
type Rect = [i32; 4];

fn rect_of(env: &mut JNIEnv, insets: &JObject) -> Result<Rect> {
    let mut get = |name: &str| env.get_field(insets, name, "I")?.i();
    Ok([get("left")?, get("top")?, get("right")?, get("bottom")?])
}

/// Called on every frame, so the local references live in a frame of their own (see
/// `fontscale::read`).
fn read_physical(app: &AndroidApp) -> Result<(Rect, Rect)> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _)? };
    let mut env = vm.attach_current_thread()?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as *mut _) };
    env.with_local_frame(16, |env| physical(env, &activity))
}

fn physical(env: &mut JNIEnv, activity: &JObject) -> Result<(Rect, Rect)> {
    let window = env.call_method(activity, "getWindow", "()Landroid/view/Window;", &[])?.l()?;
    let decor = env.call_method(&window, "getDecorView", "()Landroid/view/View;", &[])?.l()?;
    let root = env.call_method(&decor, "getRootWindowInsets", "()Landroid/view/WindowInsets;", &[])?.l()?;
    if root.is_null() {
        // The view is not attached yet.
        return Ok(([0; 4], [0; 4]));
    }
    let sdk = env.get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?.i()?;
    if sdk < 30 {
        let mut side = |name: &str| env.call_method(&root, name, "()I", &[])?.i();
        let bars = [
            side("getSystemWindowInsetLeft")?,
            side("getSystemWindowInsetTop")?,
            side("getSystemWindowInsetRight")?,
            side("getSystemWindowInsetBottom")?,
        ];
        return Ok((bars, [0; 4]));
    }
    let types = env.find_class("android/view/WindowInsets$Type")?;
    let mut mask = |name: &str| env.call_static_method(&types, name, "()I", &[])?.i();
    let bars_mask = mask("systemBars")? | mask("displayCutout")?;
    let ime_mask = mask("ime")?;
    let mut insets = |mask: i32| -> Result<Rect> {
        let o = env.call_method(&root, "getInsets", "(I)Landroid/graphics/Insets;", &[JValue::Int(mask)])?.l()?;
        rect_of(env, &o)
    };
    Ok((insets(bars_mask)?, insets(ime_mask)?))
}

/// The space to leave free, in logical pixels: the bars, and at the bottom the keyboard when it
/// is higher than the navigation bar.
pub fn read(app: &AndroidApp, scale: f32) -> Result<Insets> {
    let (bars, ime) = read_physical(app)?;
    Ok(combine(bars, ime, scale))
}

fn combine(bars: Rect, ime: Rect, scale: f32) -> Insets {
    let s = scale.max(0.1);
    Insets {
        left: bars[0] as f32 / s,
        top: bars[1] as f32 / s,
        right: bars[2] as f32 / s,
        bottom: bars[3].max(ime[3]) as f32 / s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keyboard_replaces_the_navigation_bar_at_the_bottom() {
        let i = combine([0, 72, 0, 48], [0, 0, 0, 600], 2.0);
        assert_eq!(i, Insets { left: 0.0, top: 36.0, right: 0.0, bottom: 300.0 });
        let i = combine([0, 72, 0, 48], [0, 0, 0, 0], 2.0);
        assert_eq!(i.bottom, 24.0);
    }
}
