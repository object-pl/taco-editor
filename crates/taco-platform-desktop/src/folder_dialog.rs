//! File: Open folder... on the desktop: the system's folder dialog through `rfd`, one code path
//! for Windows and Linux.
//!
//! On Windows `rfd` shows the common item dialog. On Linux it asks the XDG desktop portal over
//! D-Bus (feature `xdg-portal`, no GTK) and falls back to `zenity` when the portal does not answer.
//! Where neither exists (a bare X session, a container, a minimal window manager) there is no dialog:
//! `available` says so and the editor browses folders itself in the palette, starting at the
//! folders this module names in `fallback_roots`. `TACO_FOLDER_DIALOG=browse` forces that browser.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::Receiver;

use taco_platform::PlatformError;

/// Whether the system has a folder dialog; decided once, because the editor asks every frame.
pub fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        if std::env::var_os("TACO_FOLDER_DIALOG").is_some_and(|v| v == "browse") {
            return false;
        }
        system_dialog()
    })
}

#[cfg(windows)]
fn system_dialog() -> bool {
    true
}

#[cfg(target_os = "linux")]
fn system_dialog() -> bool {
    portal_running() || on_path("zenity")
}

#[cfg(not(any(windows, target_os = "linux")))]
fn system_dialog() -> bool {
    false
}

/// The folders the editor's own browser offers when there is no dialog: the home folder and the
/// root. Empty where the dialog exists.
pub fn fallback_roots() -> Vec<PathBuf> {
    if available() {
        return Vec::new();
    }
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
        && home.is_dir()
    {
        roots.push(home);
    }
    let top = if cfg!(windows) { PathBuf::from("C:\\") } else { PathBuf::from("/") };
    if top.is_dir() {
        roots.push(top);
    }
    roots
}

/// Opens the dialog on a thread of its own and returns the channel with its answer. The dialog
/// waits for the person, so the window keeps drawing meanwhile.
#[cfg(any(windows, target_os = "linux"))]
pub fn pick(start: Option<&Path>) -> Result<Receiver<Option<PathBuf>>, PlatformError> {
    let (tx, rx) = std::sync::mpsc::channel();
    let start = start.filter(|s| s.is_dir()).map(Path::to_owned);
    std::thread::Builder::new().name("folder-dialog".into()).spawn(move || {
        let mut dialog = rfd::FileDialog::new().set_title("Open folder");
        if let Some(start) = start {
            dialog = dialog.set_directory(start);
        }
        let _ = tx.send(dialog.pick_folder());
    })?;
    Ok(rx)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn pick(_start: Option<&Path>) -> Result<Receiver<Option<PathBuf>>, PlatformError> {
    Err(PlatformError::unsupported("the folder dialog", "desktop"))
}

/// A portal can answer: there is a session bus and the portal's service is installed (the bus
/// starts it on the first call).
#[cfg(target_os = "linux")]
fn portal_running() -> bool {
    let bus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
        || std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|d| Path::new(&d).join("bus").exists());
    if !bus {
        return false;
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    let dirs = data_dirs.split(':').filter(|d| !d.is_empty()).chain(["/usr/share", "/usr/local/share"]);
    dirs.map(|d| Path::new(d).join("dbus-1/services/org.freedesktop.portal.Desktop.service")).any(|f| f.exists())
}

#[cfg(target_os = "linux")]
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fallback_roots_are_folders() {
        for root in fallback_roots() {
            assert!(root.is_dir(), "{} is not a folder", root.display());
        }
    }
}
