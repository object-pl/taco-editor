//! The Android implementation of `taco_platform::Platform`: winit with `android-activity`
//! and GameActivity with GameTextInput (not NativeActivity, which handles the soft keyboard and
//! IME poorly), touch, soft keyboard, TalkBack through AccessKit (spec 5).
//!
//! Pattern: Adapter. Nothing is implemented yet. The APK build setup is in `spikes/text-area`.
