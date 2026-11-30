//! The `Platform` trait: the set of services a host system provides to Taco.
//!
//! Windows, input, IME, clipboard, accessibility, file watching and PTY come as one consistent
//! set per platform (pattern: Abstract Factory). The core defines the trait, and
//! `taco-platform-windows`, `-android` and `-web` implement it as adapters (spec 3, 13).
//!
//! Only the clipboard is declared so far. The other services join when the first implementation
//! needs them. Rustaco must receive normalized input events from this layer instead of DOM or
//! winit events (spec 4), so an input event type belongs here once the spike settles its shape.

use std::fmt;

/// The error of a platform service.
#[derive(Debug)]
pub struct PlatformError(pub String);

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PlatformError {}

/// The text clipboard of the host.
pub trait Clipboard {
    fn get_text(&mut self) -> Result<String, PlatformError>;
    fn set_text(&mut self, text: &str) -> Result<(), PlatformError>;
}

/// The services of one host platform. Passed explicitly where needed: there is no global
/// instance (spec 13).
pub trait Platform {
    /// A short name for logs and diagnostics, such as `"windows"`.
    fn name(&self) -> &'static str;

    fn clipboard(&mut self) -> &mut dyn Clipboard;
}
