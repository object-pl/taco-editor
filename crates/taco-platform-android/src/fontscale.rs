//! The font size the user chose in the system settings (Settings, Display, Font size): the
//! `fontScale` of the activity's `Configuration`, 1.0 by default, up to 2.0 on a tablet that asks
//! for the largest.

use jni::JavaVM;
use jni::objects::JObject;
use taco_platform_winit::winit::platform::android::activity::AndroidApp;

type Result<T> = std::result::Result<T, jni::errors::Error>;

/// Called on every frame. `android_main` is already attached to the VM, so the attach guard never
/// detaches and the local references would pile up until the table overflows and ART aborts the
/// app (seen after about nine hours at 120 Hz); the local frame frees them on return.
pub fn read(app: &AndroidApp) -> Result<f32> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _)? };
    let mut env = vm.attach_current_thread()?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as *mut _) };
    env.with_local_frame(8, |env| {
        let resources = env.call_method(&activity, "getResources", "()Landroid/content/res/Resources;", &[])?.l()?;
        let config =
            env.call_method(&resources, "getConfiguration", "()Landroid/content/res/Configuration;", &[])?.l()?;
        env.get_field(&config, "fontScale", "F")?.f()
    })
}

/// The scale to use: what the system says, kept to a range the layout survives.
pub fn clamp(scale: f32) -> f32 {
    if scale.is_finite() { scale.clamp(0.85, 2.0) } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use super::clamp;

    #[test]
    fn the_scale_stays_in_a_range_the_layout_survives() {
        assert_eq!(clamp(1.0), 1.0);
        assert_eq!(clamp(0.5), 0.85);
        assert_eq!(clamp(3.0), 2.0);
        assert_eq!(clamp(f32::NAN), 1.0);
    }
}
