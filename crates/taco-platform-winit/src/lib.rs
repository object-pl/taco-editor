//! What the native platforms share: the winit host and the `notify` file watcher.
//!
//! `taco-platform-desktop` and `taco-platform-android` both run an [`taco_platform::App`] in a
//! winit event loop with a wgpu surface and an AccessKit adapter (UI Automation on Windows,
//! the Android adapter on Android). They differ in the services behind
//! [`taco_platform::Platform`] (clipboard, insets, soft keyboard, PTY), which each passes to
//! [`run`]. Environment variable for checking a build without a person at the keyboard:
//! `TACO_EXIT_AFTER=n` exits after `n` frames.

mod convert;
mod corner;
mod host;
mod watcher;

pub use host::{Options, UserEvent, WindowIcon, event_loop, run, run_with_window};
pub use watcher::NotifyWatcher;
pub use winit;
