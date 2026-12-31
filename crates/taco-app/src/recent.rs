//! The folders opened last, per device: at most [`MAX`], newest first.
//!
//! They live in `state.toml` next to `machine.toml`, not inside it. `machine.toml` is written by
//! hand, and the editor rewrites a settings file without its comments when a command changes a
//! value; a list that changes every time a folder is opened would do that to the owner's file.
//!
//! ```toml
//! recent = ["C:\\work\\one", "C:\\work\\two"]
//! ```

use std::path::{Path, PathBuf};

use toml::{Table, Value};

/// How many folders are kept.
pub const MAX: usize = 10;

/// The state file that belongs to a machine settings file: the same folder.
pub fn state_file(machine: &Path) -> Option<PathBuf> {
    machine.parent().map(|d| d.join("state.toml"))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recents {
    folders: Vec<PathBuf>,
    /// The folders of the active workspace, in order (1 for single-folder, 2+ for multi-folder).
    workspace: Vec<PathBuf>,
}

/// Two spellings of one folder: equal paths, or paths the file system resolves to the same place.
pub fn same_folder(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

impl Recents {
    pub fn new() -> Recents {
        Recents::default()
    }

    /// Reads the text of a state file. Anything that is not a list of paths is ignored, so a
    /// damaged file starts an empty list instead of stopping the editor.
    pub fn from_text(text: &str) -> Recents {
        let table: Table = toml::from_str(text).unwrap_or_default();
        let mut recents = Recents::new();
        let list = table.get("recent").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        // The file lists the newest first, so adding from the end keeps that order.
        for v in list.iter().rev() {
            if let Some(path) = v.as_str().filter(|p| !p.is_empty()) {
                recents.add(PathBuf::from(path));
            }
        }
        let ws = table.get("workspace").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        let ws_paths: Vec<PathBuf> =
            ws.iter().filter_map(|v| v.as_str().filter(|p| !p.is_empty()).map(PathBuf::from)).collect();
        recents.set_workspace(ws_paths);
        recents
    }

    /// The text of the state file.
    pub fn to_text(&self) -> String {
        let mut table = Table::new();
        let list = self.folders.iter().map(|p| Value::String(p.to_string_lossy().into_owned())).collect();
        table.insert("recent".to_owned(), Value::Array(list));
        if !self.workspace.is_empty() {
            let ws = self.workspace.iter().map(|p| Value::String(p.to_string_lossy().into_owned())).collect();
            table.insert("workspace".to_owned(), Value::Array(ws));
        }
        toml::to_string(&table).unwrap_or_default()
    }

    /// Puts `folder` first. An entry for the same folder moves up instead of appearing twice.
    /// Returns whether the list changed.
    pub fn add(&mut self, folder: PathBuf) -> bool {
        if self.folders.first().is_some_and(|f| *f == folder) {
            return false;
        }
        self.folders.retain(|f| !same_folder(f, &folder));
        self.folders.insert(0, folder);
        self.folders.truncate(MAX);
        true
    }

    pub fn remove(&mut self, folder: &Path) -> bool {
        let before = self.folders.len();
        self.folders.retain(|f| !same_folder(f, folder));
        self.folders.len() != before
    }

    /// Drops the folders that are gone. Returns whether the list changed.
    pub fn prune(&mut self) -> bool {
        let before = self.folders.len() + self.workspace.len();
        self.folders.retain(|f| f.is_dir());
        self.workspace.retain(|f| f.is_dir());
        self.folders.len() + self.workspace.len() != before
    }

    pub fn folders(&self) -> &[PathBuf] {
        &self.folders
    }

    /// The folders of the workspace last left open, in order.
    pub fn workspace(&self) -> &[PathBuf] {
        &self.workspace
    }

    /// Replaces the remembered workspace folders (deduplicated, preserving order). Returns whether
    /// the list changed.
    pub fn set_workspace(&mut self, folders: Vec<PathBuf>) -> bool {
        let mut unique: Vec<PathBuf> = Vec::with_capacity(folders.len());
        for f in folders {
            if !unique.iter().any(|u| same_folder(u, &f)) {
                unique.push(f);
            }
        }
        if self.workspace == unique {
            return false;
        }
        self.workspace = unique;
        true
    }

    /// The folder opened last, when it still exists. Only that one: when it is gone the editor
    /// starts empty and shows the list, rather than opening an older folder the person did not leave
    /// open.
    pub fn last_existing(&self) -> Option<&Path> {
        self.folders.first().map(PathBuf::as_path).filter(|f| f.is_dir())
    }

    /// The folders of the last workspace that still exist on disk. Falls back to [`Self::last_existing`]
    /// for older state files that recorded only `recent`.
    pub fn last_workspace_existing(&self) -> Vec<PathBuf> {
        if !self.workspace.is_empty() {
            return self.workspace.iter().filter(|f| f.is_dir()).cloned().collect();
        }
        self.last_existing().map(Path::to_owned).into_iter().collect()
    }

    /// The list stored next to a machine settings file; empty when there is none.
    pub fn load(machine: &Path) -> Recents {
        state_file(machine)
            .and_then(|f| std::fs::read_to_string(f).ok())
            .map(|t| Recents::from_text(&t))
            .unwrap_or_default()
    }

    /// Writes the list next to a machine settings file.
    pub fn save(&self, machine: &Path) -> std::io::Result<()> {
        let Some(file) = state_file(machine) else { return Ok(()) };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        taco_fs::save(&file, self.to_text().as_bytes())
    }
}

/// A folder as the lists show it: the last component.
pub fn display_name(folder: &Path) -> String {
    folder.file_name().map_or_else(|| folder.display().to_string(), |n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn the_newest_folder_comes_first_and_a_repeat_moves_up() {
        let mut r = Recents::new();
        assert!(r.add(p("/a")));
        assert!(r.add(p("/b")));
        assert!(r.add(p("/a")));
        assert_eq!(r.folders(), [p("/a"), p("/b")]);
        assert!(!r.add(p("/a")), "the first entry again changes nothing");
    }

    #[test]
    fn the_list_keeps_the_last_ten() {
        let mut r = Recents::new();
        for i in 0..15 {
            r.add(p(&format!("/dir{i}")));
        }
        assert_eq!(r.folders().len(), MAX);
        assert_eq!(r.folders()[0], p("/dir14"));
        assert_eq!(r.folders()[MAX - 1], p("/dir5"));
    }

    #[test]
    fn the_text_round_trips_in_order() {
        let mut r = Recents::new();
        r.add(p("/one"));
        r.add(p("/two"));
        let text = r.to_text();
        assert_eq!(Recents::from_text(&text), r);
        assert_eq!(Recents::from_text(&text).folders()[0], p("/two"));
    }

    #[test]
    fn a_damaged_file_gives_an_empty_list() {
        assert!(Recents::from_text("recent = [").folders().is_empty());
        assert!(Recents::from_text("recent = 3").folders().is_empty());
        assert_eq!(Recents::from_text("recent = [1, \"/x\", \"\"]").folders(), [p("/x")]);
    }

    #[test]
    fn folders_that_are_gone_are_pruned_and_skipped_at_start() {
        let dir = std::env::temp_dir().join(format!("taco-recent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut r = Recents::new();
        r.add(dir.clone());
        r.add(p("/taco-folder-that-does-not-exist"));
        assert_eq!(r.last_existing(), None, "the newest folder is gone: no older one is opened instead");
        assert!(r.prune());
        assert_eq!(r.folders(), std::slice::from_ref(&dir));
        assert_eq!(r.last_existing(), Some(dir.as_path()));
        assert!(!r.prune());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(r.last_existing(), None);
    }

    #[test]
    fn the_list_is_stored_next_to_the_machine_file() {
        let dir = std::env::temp_dir().join(format!("taco-recent-file-{}", std::process::id()));
        let machine = dir.join("machine.toml");
        assert!(Recents::load(&machine).folders().is_empty(), "no file yet");
        let mut r = Recents::new();
        r.add(p("/kept"));
        r.save(&machine).unwrap();
        assert!(dir.join("state.toml").is_file());
        assert!(!machine.exists(), "machine.toml is left alone");
        assert_eq!(Recents::load(&machine), r);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn two_spellings_of_a_folder_count_once() {
        let dir = std::env::temp_dir().join(format!("taco-recent-same-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let mut r = Recents::new();
        r.add(dir.clone());
        r.add(dir.join("sub").join(".."));
        assert_eq!(r.folders().len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn workspace_folders_round_trip_and_fall_back_to_last_recent() {
        let dir = std::env::temp_dir().join(format!("taco-recent-ws-{}", std::process::id()));
        let a = dir.join("alpha");
        let b = dir.join("beta");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let mut r = Recents::new();
        r.add(a.clone());
        assert_eq!(
            r.last_workspace_existing(),
            std::slice::from_ref(&a),
            "older state without workspace falls back to recent"
        );
        assert!(r.set_workspace(vec![a.clone(), b.clone(), a.clone()]));
        assert_eq!(r.workspace(), [a.clone(), b.clone()]);
        let text = r.to_text();
        let parsed = Recents::from_text(&text);
        assert_eq!(parsed.workspace(), [a.clone(), b.clone()]);
        assert_eq!(parsed.last_workspace_existing(), [a.clone(), b.clone()]);
        std::fs::remove_dir_all(&b).unwrap();
        assert_eq!(parsed.last_workspace_existing(), [a]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
