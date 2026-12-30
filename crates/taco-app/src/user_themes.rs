//! Themes a person writes: one JSON file each in the `themes` folder next to `machine.toml`
//! (`%APPDATA%\Taco\themes` on Windows, `~/.config/taco/themes` on Linux, the configuration folder of the
//! app on Android; `TACO_CONFIG_DIR` moves the whole folder).
//!
//! A file is one palette in the format of `@object/themes` (`app-palettes.schema.json`):
//!
//! ```json
//! { "id": "night-owl", "name": "Night Owl", "base": "dark",
//!   "tokens": { "paper": "#101820", "text-dark": "#e6edf3", "color-accent": "#7fb4f0" } }
//! ```
//!
//! A role the file leaves out is the one of Light or Dark, by `base`. The theme appears next to the
//! built-in ones in "Theme: Choose theme", and `theme = "night-owl"` in `machine.toml` selects it. A file
//! that cannot be read, or whose id is already a built-in theme's or another file's, is left out and
//! named in one line; a file whose colours miss the contrast checks of the kit is shown and named in
//! one line. Nothing here panics on bad input.
//!
//! The folder is looked at about once a second ([`UserThemes::poll`]): a file that was added, edited or
//! removed is read again and the theme on screen is restyled, so a theme can be tuned with the editor
//! open next to it.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use taco_ui::{Theme, ThemeExt};

/// Seconds between two looks at the folder.
const POLL_EVERY: f64 = 1.0;

/// The folder of the theme files, next to `machine.toml`.
pub fn themes_dir(machine: &Path) -> Option<PathBuf> {
    machine.parent().map(|d| d.join("themes"))
}

/// An id a theme file may have: lowercase letters, digits and hyphens.
pub fn is_theme_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && !id.starts_with('-')
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// What was read from the folder.
#[derive(Default)]
pub struct Loaded {
    /// The themes that can be chosen, in the order of the file names.
    pub themes: Vec<Theme>,
    /// The file each theme came from, by id.
    pub files: Vec<(&'static str, String)>,
    /// One line for each file that is broken or has contrast warnings, each starting with the file name.
    pub problems: Vec<String>,
    /// The files that could not be read or parsed. A theme that came from one of them before is kept.
    pub failed: Vec<String>,
}

/// Reads every `*.json` of a folder. A folder that does not exist holds no themes and no problems.
pub fn load(dir: &Path) -> Loaded {
    let mut loaded = Loaded::default();
    let Ok(entries) = std::fs::read_dir(dir) else { return loaded };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")) && p.is_file())
        .collect();
    files.sort();
    for path in files {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let text = match std::fs::read(&path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) => {
                loaded.problems.push(format!("Theme file {name}: {e}"));
                loaded.failed.push(name);
                continue;
            }
        };
        // A text editor may put a byte order mark in front.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        match <Theme as ThemeExt>::from_json(text) {
            Err(e) => {
                loaded.problems.push(format!("Theme file {name}: {e}"));
                loaded.failed.push(name);
            }
            Ok(read) => {
                let id = read.theme.id;
                if <Theme as ThemeExt>::by_id(id).is_some() || id == "high-contrast" {
                    loaded
                        .problems
                        .push(format!("Theme file {name}: the id {id} belongs to a built-in theme; left out"));
                } else if let Some((_, other)) = loaded.files.iter().find(|(known, _)| *known == id) {
                    loaded
                        .problems
                        .push(format!("Theme file {name}: the id {id} is already used by {other}; left out"));
                } else {
                    if let Some(first) = read.warnings.first() {
                        let more = read.warnings.len() - 1;
                        let tail = if more > 0 { format!(" and {more} more") } else { String::new() };
                        loaded.problems.push(format!("Theme file {name}: {first}{tail}"));
                    }
                    loaded.files.push((id, name));
                    loaded.themes.push(read.theme);
                }
            }
        }
    }
    loaded
}

/// The theme files of this device and what the app knows about them.
#[derive(Default)]
pub struct UserThemes {
    dir: Option<PathBuf>,
    pub loaded: Loaded,
    /// Name, size and time of change of each file the last read saw: when it differs, read again.
    stamp: Vec<(String, u64, Option<SystemTime>)>,
    next_poll: f64,
}

impl UserThemes {
    pub fn new(machine: Option<&Path>) -> UserThemes {
        UserThemes { dir: machine.and_then(themes_dir), ..UserThemes::default() }
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    fn stamp(&self) -> Vec<(String, u64, Option<SystemTime>)> {
        let Some(dir) = &self.dir else { return Vec::new() };
        let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
        let mut stamp: Vec<_> = entries
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("json")))
            .map(|e| {
                let meta = e.metadata().ok();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    meta.as_ref().map_or(0, |m| m.len()),
                    meta.and_then(|m| m.modified().ok()),
                )
            })
            .collect();
        stamp.sort();
        stamp
    }

    /// Reads the folder now. Returns the lines that are new since the last read.
    pub fn reload(&mut self) -> Vec<String> {
        let Some(dir) = self.dir.clone() else { return Vec::new() };
        self.stamp = self.stamp();
        let before = std::mem::take(&mut self.loaded);
        self.loaded = load(&dir);
        // A file that is broken for the moment (a typo while the person edits it) keeps its last good theme
        // on screen instead of dropping the app back to Dark.
        for (id, file) in &before.files {
            if self.loaded.failed.contains(file)
                && let Some(theme) = before.themes.iter().find(|t| t.id == *id)
                && !self.loaded.files.iter().any(|(known, _)| known == id)
            {
                self.loaded.files.push((*id, file.clone()));
                self.loaded.themes.push(theme.clone());
            }
        }
        self.loaded.problems.iter().filter(|p| !before.problems.contains(p)).cloned().collect()
    }

    /// True when the folder differs from the last read, at most once in [`POLL_EVERY`] seconds.
    pub fn changed(&mut self, now: f64) -> bool {
        if self.dir.is_none() || now < self.next_poll {
            return false;
        }
        self.next_poll = now + POLL_EVERY;
        self.stamp() != self.stamp
    }

    /// When to look again.
    pub fn next_poll(&self) -> Option<f64> {
        self.dir.as_ref().map(|_| self.next_poll)
    }

    /// The theme with this id, when a file made it.
    pub fn get(&self, id: &str) -> Option<&Theme> {
        self.loaded.themes.iter().find(|t| t.id == id)
    }

    /// The name of the file that holds the theme.
    pub fn file_of(&self, id: &str) -> Option<&str> {
        self.loaded.files.iter().find(|(known, _)| *known == id).map(|(_, f)| f.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn new(tag: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("taco-themes-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.0.join(name), text).unwrap();
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const GOOD: &str =
        r##"{ "id": "night-owl", "name": "Night Owl", "base": "dark", "tokens": { "color-accent": "#7fb4f0" } }"##;

    #[test]
    fn the_folder_sits_next_to_machine_toml() {
        assert_eq!(
            themes_dir(Path::new("/home/me/.config/taco/machine.toml")),
            Some(PathBuf::from("/home/me/.config/taco/themes"))
        );
    }

    #[test]
    fn a_missing_folder_is_no_themes_and_no_problems() {
        let l = load(Path::new("/no/such/folder/for/taco"));
        assert!(l.themes.is_empty() && l.problems.is_empty());
    }

    #[test]
    fn a_good_file_is_a_theme_and_other_files_are_ignored() {
        let d = Dir::new("good");
        d.write("night-owl.json", GOOD);
        d.write("notes.txt", "not a theme");
        let l = load(&d.0);
        assert!(l.problems.is_empty(), "{:?}", l.problems);
        assert_eq!(l.themes.len(), 1);
        assert_eq!((l.themes[0].id, l.themes[0].name), ("night-owl", "Night Owl"));
        assert_eq!(l.files, [("night-owl", "night-owl.json".to_owned())]);
    }

    #[test]
    fn a_broken_file_is_one_line_with_its_name_and_the_others_still_load() {
        let d = Dir::new("broken");
        d.write("a-bad.json", "{ not json");
        d.write("b-empty.json", "");
        d.write("c-nobase.json", r#"{ "id": "x" }"#);
        d.write("d-good.json", GOOD);
        let l = load(&d.0);
        assert_eq!(l.themes.len(), 1);
        assert_eq!(l.problems.len(), 3, "{:?}", l.problems);
        for (line, name) in l.problems.iter().zip(["a-bad.json", "b-empty.json", "c-nobase.json"]) {
            assert!(line.starts_with(&format!("Theme file {name}: ")), "{line}");
            assert!(!line.contains('\n'));
        }
    }

    #[test]
    fn a_file_with_a_built_in_or_a_repeated_id_is_left_out() {
        let d = Dir::new("ids");
        d.write("a.json", r#"{ "id": "ember", "base": "dark" }"#);
        d.write("b.json", r#"{ "id": "high-contrast", "base": "dark" }"#);
        d.write("c.json", GOOD);
        d.write("d.json", GOOD);
        let l = load(&d.0);
        assert_eq!(l.themes.len(), 1);
        assert_eq!(l.problems.len(), 3, "{:?}", l.problems);
        assert!(l.problems[2].contains("already used by c.json"), "{:?}", l.problems);
    }

    #[test]
    fn low_contrast_gives_a_theme_and_one_line_of_warnings() {
        let d = Dir::new("dim");
        d.write(
            "dim.json",
            r##"{ "id": "dim", "base": "dark", "tokens": { "text-dark": "#262626", "paper-text-muted": "#272727" } }"##,
        );
        let l = load(&d.0);
        assert_eq!(l.themes.len(), 1, "the theme is shown");
        assert_eq!(l.problems.len(), 1);
        assert!(l.problems[0].starts_with("Theme file dim.json: dim: "), "{:?}", l.problems);
        assert!(l.problems[0].contains(" more"), "{:?}", l.problems);
    }

    #[test]
    fn a_byte_order_mark_is_accepted() {
        let d = Dir::new("bom");
        d.write("bom.json", &format!("\u{feff}{GOOD}"));
        assert_eq!(load(&d.0).themes.len(), 1);
    }

    #[test]
    fn the_folder_is_read_again_when_a_file_changes_appears_or_goes() {
        let d = Dir::new("poll");
        let machine = d.0.join("machine.toml");
        let themes = d.0.join("themes");
        std::fs::create_dir_all(&themes).unwrap();
        let mut u = UserThemes::new(Some(&machine));
        assert!(u.reload().is_empty());
        let mut now = 10.0;
        assert!(!u.changed(now), "nothing changed");
        std::fs::write(themes.join("a.json"), GOOD).unwrap();
        assert!(!u.changed(now + 0.2), "not looked at twice in a second");
        now += 1.1;
        assert!(u.changed(now));
        assert!(u.reload().is_empty());
        assert!(u.get("night-owl").is_some());
        assert_eq!(u.file_of("night-owl"), Some("a.json"));
        now += 1.1;
        assert!(!u.changed(now));
        std::fs::write(themes.join("a.json"), format!("{GOOD} ")).unwrap();
        now += 1.1;
        assert!(u.changed(now), "an edit is seen by its size or time of change");
        std::fs::write(themes.join("b.json"), "oops").unwrap();
        let fresh = u.reload();
        assert_eq!(fresh.len(), 1, "{fresh:?}");
        assert!(u.reload().is_empty(), "the same problem is not new twice");
        std::fs::remove_file(themes.join("a.json")).unwrap();
        now += 1.1;
        assert!(u.changed(now));
        u.reload();
        assert!(u.get("night-owl").is_none());
    }

    #[test]
    fn a_file_that_breaks_while_it_is_edited_keeps_its_last_good_theme() {
        let d = Dir::new("keep");
        let machine = d.0.join("machine.toml");
        let themes = d.0.join("themes");
        std::fs::create_dir_all(&themes).unwrap();
        std::fs::write(themes.join("a.json"), GOOD).unwrap();
        let mut u = UserThemes::new(Some(&machine));
        u.reload();
        assert!(u.get("night-owl").is_some());
        std::fs::write(themes.join("a.json"), "{ \"id\": \"night-owl\", ").unwrap();
        let fresh = u.reload();
        assert_eq!(fresh.len(), 1, "{fresh:?}");
        assert!(fresh[0].starts_with("Theme file a.json: "), "{fresh:?}");
        assert!(u.get("night-owl").is_some(), "the last good theme stays");
        assert_eq!(u.file_of("night-owl"), Some("a.json"));
        std::fs::remove_file(themes.join("a.json")).unwrap();
        u.reload();
        assert!(u.get("night-owl").is_none(), "a removed file takes its theme away");
    }

    #[test]
    fn theme_ids_are_lowercase_words() {
        assert!(is_theme_id("night-owl") && is_theme_id("a1"));
        assert!(!is_theme_id("") && !is_theme_id("Night") && !is_theme_id("-x") && !is_theme_id("a b"));
    }
}
