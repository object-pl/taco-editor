//! The platform ports: the services a host system provides to Taco.
//!
//! The core defines the traits and `taco-platform-desktop`, `-android` and `-web` implement them
//! as adapters (spec 3, 13). Nothing here is global: an `App` receives a [`Context`] with the
//! platform and the window of the moment, and a test passes the [`headless`] implementation.
//!
//! The split follows what changes together:
//!
//! - [`Platform`]: services of the operating system that outlive a window (clipboard, file
//!   watching, PTY, system insets, the soft keyboard's text model).
//! - [`Window`]: one window (size, title, IME request, accessibility updates, redraws).
//! - [`App`]: what the host drives with normalized [`Event`]s. [`UiShell`] is the `App` that
//!   feeds a `taco_ui::Ui`.

mod app;
mod event;
mod fs;
pub mod headless;
mod pty;
mod shell;

pub use app::{App, Context, CursorIcon, ImeClient, ImeTarget, ResizeEdge, Window};
pub use event::{Event, Insets, Lifecycle};
pub use fs::{FileWatcher, FsEvent, FsEventKind};
pub use pty::{Pty, PtyEvent, PtySpec};
pub use shell::{SaveMoment, UiShell};

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

/// The error of a platform service.
#[derive(Debug)]
pub struct PlatformError(pub String);

impl PlatformError {
    /// The service does not exist on this platform (a PTY on Android, for instance).
    pub fn unsupported(service: &str, platform: &str) -> PlatformError {
        PlatformError(format!("{service} is not available on {platform}"))
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PlatformError {}

impl From<std::io::Error> for PlatformError {
    fn from(e: std::io::Error) -> PlatformError {
        PlatformError(e.to_string())
    }
}

/// The text clipboard of the host.
pub trait Clipboard {
    fn get_text(&mut self) -> Result<String, PlatformError>;
    fn set_text(&mut self, text: &str) -> Result<(), PlatformError>;
}

/// How a QR scan with the camera ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QrScan {
    /// The text of the code that was read.
    Code(String),
    /// The person went back without a code.
    Cancelled,
    /// The device has no camera.
    NoCamera,
    /// The person did not allow camera access.
    PermissionDenied,
    /// The camera could not be started or stopped working; the text says why.
    Failed(String),
}

/// The services of one host platform.
pub trait Platform {
    /// A short name for logs and diagnostics, such as `"windows"`.
    fn name(&self) -> &'static str;

    fn clipboard(&mut self) -> &mut dyn Clipboard;

    /// A new watcher. Each call returns an independent one.
    fn file_watcher(&mut self) -> Result<Box<dyn FileWatcher>, PlatformError>;

    /// The user's font size setting of the system as a multiplier (Android: `fontScale`, 1.0 by
    /// default). The host multiplies the display scale by it, so everything the UI draws grows with
    /// the setting; a platform without such a setting leaves it at 1.
    fn text_scale(&mut self) -> f32 {
        1.0
    }

    /// Whether [`Platform::pick_folder`] can show the system's folder dialog.
    fn can_pick_folder(&self) -> bool {
        false
    }

    /// Opens the system's folder dialog, starting in `start` when that is a folder. The dialog
    /// runs apart from the UI thread; the answer arrives on the channel as `Some(folder)`, or
    /// `None` when the person cancelled. An error where there is no such dialog.
    fn pick_folder(&mut self, _start: Option<&Path>) -> Result<Receiver<Option<PathBuf>>, PlatformError> {
        Err(PlatformError::unsupported("the folder dialog", self.name()))
    }

    /// Folders the editor may browse itself when the platform has no folder dialog (Android: the
    /// app's files folder and shared storage). Empty where there is a dialog or nothing to browse.
    fn folder_roots(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Whether [`Platform::spawn_pty`] can start programs. The editor offers a shell on another device
    /// of the group where it cannot (Android, the browser).
    fn has_pty(&self) -> bool {
        true
    }

    /// Starts a program in a pseudo-terminal. An error on platforms that cannot run programs.
    fn spawn_pty(&mut self, spec: &PtySpec) -> Result<Box<dyn Pty>, PlatformError>;

    /// What the system draws over the window (status and navigation bars, a cutout, the soft
    /// keyboard), in logical pixels. The host asks once per frame and sends [`Event::Insets`]
    /// when the answer changes. `scale` is the window's physical pixels per logical pixel.
    fn insets(&mut self, _scale: f32) -> Insets {
        Insets::default()
    }

    /// Whether [`Platform::scan_qr`] can show a camera view (Android).
    fn can_scan_qr(&self) -> bool {
        false
    }

    /// Opens the camera on a screen of its own, asks for the camera permission when it is not
    /// given yet, and looks for a Taco pairing code. The answer arrives on the channel once the
    /// person has scanned a code or gone back; the screen only accepts a pairing code, so a code
    /// of anything else keeps the camera open. An error where there is no camera view.
    fn scan_qr(&mut self) -> Result<Receiver<QrScan>, PlatformError> {
        Err(PlatformError::unsupported("a QR scanner", self.name()))
    }

    /// Called once per loop turn. A platform whose soft keyboard keeps its own copy of the text
    /// (Android) reads it here, applies the difference through `ime` and writes back the caret
    /// and surrounding text after the document moved.
    fn sync_ime(&mut self, _ime: &mut dyn ImeClient) {}
}

impl QrScan {
    /// The scan screen's report as text: `code:<text>`, `cancelled`, `nocamera`, `denied` or
    /// `error:<why>`. Anything else counts as a failure, so that a screen that says something
    /// unexpected is not taken for a cancel.
    pub fn from_report(report: &str) -> QrScan {
        match report {
            "cancelled" => QrScan::Cancelled,
            "nocamera" => QrScan::NoCamera,
            "denied" => QrScan::PermissionDenied,
            other => match (other.strip_prefix("code:"), other.strip_prefix("error:")) {
                (Some(code), _) if !code.trim().is_empty() => QrScan::Code(code.trim().to_owned()),
                (_, Some(why)) => QrScan::Failed(why.trim().to_owned()),
                _ => QrScan::Failed("the scan screen gave an answer that was not understood".into()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scan_screen_reports_map_to_outcomes() {
        assert_eq!(QrScan::from_report("code:taco-pair:1:abc"), QrScan::Code("taco-pair:1:abc".into()));
        assert_eq!(QrScan::from_report("cancelled"), QrScan::Cancelled);
        assert_eq!(QrScan::from_report("nocamera"), QrScan::NoCamera);
        assert_eq!(QrScan::from_report("denied"), QrScan::PermissionDenied);
        assert_eq!(QrScan::from_report("error: camera in use"), QrScan::Failed("camera in use".into()));
        assert!(matches!(QrScan::from_report("code:"), QrScan::Failed(_)));
        assert!(matches!(QrScan::from_report("whatever"), QrScan::Failed(_)));
    }
}
