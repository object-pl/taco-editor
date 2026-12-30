//! "New Taco window": finds the editor that belongs to this tray and starts it.
//!
//! The installer puts the tray at `<root>/stable/taco-tray(.exe)` and the editor at
//! `<root>/packages/taco-editor/<version>/taco(.exe)`, with the current version in
//! `<root>/state.json`. A development build has both next to each other in the target folder.
//! `TACO_EDITOR` overrides the lookup.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const EDITOR: &str = if cfg!(windows) { "taco.exe" } else { "taco" };

/// The editor to start for a tray at `tray_exe`, if one is there.
pub fn find(tray_exe: &Path) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("TACO_EDITOR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let dir = tray_exe.parent()?;
    if dir.file_name().is_some_and(|n| n == "stable")
        && let Some(root) = dir.parent()
        && let Some(path) = installed(root)
    {
        return Some(path);
    }
    let sibling = dir.join(EDITOR);
    sibling.is_file().then_some(sibling)
}

/// The current editor of an installation root, from its `state.json`.
fn installed(root: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(root.join("state.json")).ok()?;
    let state: serde_json::Value = serde_json::from_str(&text).ok()?;
    let version = state.pointer("/packages/taco-editor/current/version")?.as_str()?;
    if version.is_empty() || version.contains(['/', '\\']) || version.contains("..") {
        return None;
    }
    let path = root.join("packages").join("taco-editor").join(version).join(EDITOR);
    path.is_file().then_some(path)
}

/// Starts a new editor window, detached from the tray.
pub fn start(tray_exe: &Path) -> Result<(), String> {
    let editor = find(tray_exe).ok_or_else(|| "the Taco editor is not installed next to this tray".to_owned())?;
    let mut command = Command::new(&editor);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(DETACHED_PROCESS);
    }
    command.spawn().map(|_| ()).map_err(|e| format!("{}: {e}", editor.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("taco-tray-editor-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_installed_tray_starts_the_current_editor_package() {
        let root = temp("installed");
        let tray = root.join("stable").join("taco-tray");
        std::fs::create_dir_all(tray.parent().unwrap()).unwrap();
        let editor = root.join("packages/taco-editor/1.2.3").join(EDITOR);
        std::fs::create_dir_all(editor.parent().unwrap()).unwrap();
        std::fs::write(&editor, "").unwrap();
        std::fs::write(root.join("state.json"), r#"{"packages":{"taco-editor":{"current":{"version":"1.2.3"}}}}"#)
            .unwrap();
        assert_eq!(find(&tray), Some(editor));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_version_that_leaves_the_packages_folder_is_ignored() {
        let root = temp("escape");
        let tray = root.join("stable").join("taco-tray");
        std::fs::create_dir_all(tray.parent().unwrap()).unwrap();
        std::fs::write(root.join("state.json"), r#"{"packages":{"taco-editor":{"current":{"version":"../../x"}}}}"#)
            .unwrap();
        assert_eq!(installed(&root), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_development_build_starts_the_editor_next_to_the_tray() {
        let dir = temp("dev");
        let tray = dir.join("taco-tray");
        let editor = dir.join(EDITOR);
        std::fs::write(&editor, "").unwrap();
        assert_eq!(find(&tray), Some(editor));
        assert_eq!(find(&temp("none").join("taco-tray")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
