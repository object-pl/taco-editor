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
pub mod webview;

pub use app::{App, Context, CursorIcon, ImeClient, ImeTarget, ResizeEdge, Window};
pub use event::{Event, Insets, Lifecycle};
pub use fs::{FileWatcher, FsEvent, FsEventKind};
pub use pty::{Pty, PtyEvent, PtySpec};
pub use shell::{SaveMoment, UiShell};
pub use webview::{
    DisplayUrl, WebViewCommand, WebViewEvent, WebViewSync, split_display_url, validate_http_url, web_iframe_url,
};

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

    /// Whether the active network costs money by the byte (a mobile connection, a hotspot) as far as the system can
    /// tell. The editor then leaves automatic update checks and downloads alone. `false` when the system does not say.
    fn network_is_metered(&mut self) -> bool {
        false
    }

    /// Whether [`Platform::install_package`] can hand an app package to the system's installer (Android).
    fn can_install_packages(&self) -> bool {
        false
    }

    /// Whether the person has allowed this app to install packages (on Android the setting "Install unknown apps").
    /// `true` where the question does not exist.
    fn install_permitted(&mut self) -> bool {
        true
    }

    /// Opens the system screen where the person allows this app to install packages. An error where there is none.
    fn open_install_settings(&mut self) -> Result<(), PlatformError> {
        Err(PlatformError::unsupported("the install permission screen", self.name()))
    }

    /// Hands the package file at `file` to the system's installer. The system shows its own confirmation, which is the
    /// person's consent. The channel carries what the system reports, in order: `Confirming` when its dialog is up, then
    /// `Cancelled` or `Failed` if the person declines or it refuses. A successful installation replaces the running app,
    /// so it is never reported. An error where there is no installer to call.
    fn install_package(&mut self, _file: &Path) -> Result<Receiver<InstallOutcome>, PlatformError> {
        Err(PlatformError::unsupported("installing packages", self.name()))
    }

    /// Called once per loop turn. A platform whose soft keyboard keeps its own copy of the text
    /// (Android) reads it here, applies the difference through `ime` and writes back the caret
    /// and surrounding text after the document moved.
    fn sync_ime(&mut self, _ime: &mut dyn ImeClient) {}

    /// Whether this platform can host an embedded webview inside `Panel::Web`.
    /// When `false`, the Web panel falls back to offering "Open in external browser" only.
    fn has_webview(&self) -> bool {
        false
    }

    /// Synchronizes the embedded webview's geometry and visibility with the laid-out Web panel.
    /// Called every frame; adapters should skip native/JNI work when the rect and visibility are
    /// unchanged.
    fn webview_sync(&mut self, _state: WebViewSync) {}

    /// Sends a navigation or lifecycle command to the embedded webview.
    fn webview_command(&mut self, _cmd: WebViewCommand) -> Result<(), PlatformError> {
        Err(PlatformError::unsupported("an embedded web view", self.name()))
    }

    /// Drains events reported by the embedded webview (navigation URL changes, blocked popups,
    /// blocked schemes, errors).
    fn webview_poll(&mut self) -> Vec<WebViewEvent> {
        Vec::new()
    }

    /// Opens a validated `http://` or `https://` URL in the user's external browser.
    fn open_external_url(&mut self, _url: &str) -> Result<(), PlatformError> {
        Err(PlatformError::unsupported("opening an external browser", self.name()))
    }

    /// Whether [`Platform::trash`] can move files and folders to the system trash / recycle bin.
    fn has_trash(&self) -> bool {
        false
    }

    /// Moves `path` (file or folder) to the system trash / recycle bin.
    fn trash(&mut self, _path: &Path) -> Result<(), PlatformError> {
        Err(PlatformError::unsupported("the system trash", self.name()))
    }

    /// Opens a local file with the operating system's default application.
    fn open_with_system_app(&mut self, _path: &Path) -> Result<(), PlatformError> {
        Err(PlatformError::unsupported("opening files with a system app", self.name()))
    }
}

/// What the system's package installer said to a package that was handed to it ([`Platform::install_package`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    /// The system shows its confirmation; the person decides there.
    Confirming,
    /// The person has not allowed this app to install packages. The permission screen was opened.
    NeedsPermission,
    /// The person declined in the system's dialog.
    Cancelled,
    /// The system refused the package; the text says why.
    Failed(String),
}

impl InstallOutcome {
    /// The installer glue's report as text: `confirming`, `permission`, `cancelled` or `error:<why>`. Anything else
    /// counts as a failure.
    pub fn from_report(report: &str) -> InstallOutcome {
        match report {
            "confirming" => InstallOutcome::Confirming,
            "permission" => InstallOutcome::NeedsPermission,
            "cancelled" => InstallOutcome::Cancelled,
            other => match other.strip_prefix("error:") {
                Some(why) => InstallOutcome::Failed(why.trim().to_owned()),
                None => InstallOutcome::Failed("the installer gave an answer that was not understood".into()),
            },
        }
    }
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

/// Where the reports of a platform's package installer go: one waiting channel at a time. A platform keeps one in a
/// `static`, [`InstallReports::open`] when it hands a package over and [`InstallReports::report`] from the callback of the
/// system. `Confirming` leaves the channel open for the person's answer; any other report ends it.
pub struct InstallReports {
    open: std::sync::Mutex<Option<std::sync::mpsc::Sender<InstallOutcome>>>,
}

impl InstallReports {
    pub const fn new() -> InstallReports {
        InstallReports { open: std::sync::Mutex::new(None) }
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Option<std::sync::mpsc::Sender<InstallOutcome>>> {
        self.open.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A new channel for the reports of the package that is handed over now; an earlier one is dropped.
    pub fn open(&self) -> Receiver<InstallOutcome> {
        let (tx, rx) = std::sync::mpsc::channel();
        *self.slot() = Some(tx);
        rx
    }

    /// Ends the channel without a report (the package could not be handed over).
    pub fn close(&self) {
        self.slot().take();
    }

    /// Passes a report of the system (`InstallOutcome::from_report`) on. Ignored when nobody waits.
    pub fn report(&self, text: &str) {
        let outcome = InstallOutcome::from_report(text);
        let last = outcome != InstallOutcome::Confirming;
        let mut slot = self.slot();
        if let Some(tx) = slot.as_ref() {
            let _ = tx.send(outcome);
        }
        if last {
            slot.take();
        }
    }
}

impl Default for InstallReports {
    fn default() -> InstallReports {
        InstallReports::new()
    }
}

#[cfg(test)]
mod install_tests {
    use super::*;

    #[test]
    fn confirming_keeps_the_channel_open_and_the_last_report_ends_it() {
        let reports = InstallReports::new();
        let rx = reports.open();
        reports.report("confirming");
        assert_eq!(rx.try_recv(), Ok(InstallOutcome::Confirming));
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)), "still waiting for the person");
        reports.report("cancelled");
        assert_eq!(rx.try_recv(), Ok(InstallOutcome::Cancelled));
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)), "the attempt is over");
    }

    #[test]
    fn a_report_that_nobody_waits_for_is_ignored_and_a_new_attempt_replaces_the_old() {
        let reports = InstallReports::new();
        reports.report("cancelled");
        let first = reports.open();
        let second = reports.open();
        reports.report("error: signatures differ");
        assert!(matches!(first.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
        assert_eq!(second.try_recv(), Ok(InstallOutcome::Failed("signatures differ".into())));
        let third = reports.open();
        reports.close();
        assert!(matches!(third.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
    }

    #[test]
    fn the_installer_reports_map_to_outcomes() {
        assert_eq!(InstallOutcome::from_report("confirming"), InstallOutcome::Confirming);
        assert_eq!(InstallOutcome::from_report("permission"), InstallOutcome::NeedsPermission);
        assert_eq!(InstallOutcome::from_report("cancelled"), InstallOutcome::Cancelled);
        assert_eq!(
            InstallOutcome::from_report("error: signatures differ"),
            InstallOutcome::Failed("signatures differ".into())
        );
        assert!(matches!(InstallOutcome::from_report("whatever"), InstallOutcome::Failed(_)));
    }
}
