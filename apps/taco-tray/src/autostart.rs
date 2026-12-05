//! Starting the tray at login: the per-user `Run` registry key on Windows, an XDG autostart entry
//! (`~/.config/autostart/taco-tray.desktop`) on Linux. Opt-in from the menu, off by default. The store
//! is a trait with three implementations, the registry, the desktop entry and a memory store for
//! tests, so the command line logic and the menu toggle are tested everywhere.

use std::path::Path;

/// Where the command that starts the program at login is kept.
pub trait AutostartStore {
    fn get(&self) -> Option<String>;
    fn set(&mut self, command: &str) -> Result<(), String>;
    fn remove(&mut self) -> Result<(), String>;
}

/// The command line for the `Run` value: the program in quotes, then its arguments, each in
/// quotes when it holds a space or a quote.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn command_line(exe: &Path, args: &[String]) -> String {
    let mut out = quote(&exe.to_string_lossy());
    for a in args {
        out.push(' ');
        out.push_str(&quote(a));
    }
    out
}

#[cfg_attr(not(windows), allow(dead_code))]
fn quote(text: &str) -> String {
    if !text.is_empty() && !text.contains([' ', '\t', '"']) && !text.ends_with('\\') {
        return text.to_owned();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in text.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            c => {
                out.push_str(&"\\".repeat(backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

/// Whether login start is on for this program: the stored command is the one that would be
/// stored now (a moved program is not "on" until it is switched on again).
pub fn is_on(store: &dyn AutostartStore, wanted: &str) -> bool {
    store.get().as_deref() == Some(wanted)
}

/// Turns login start on or off; returns the new state.
pub fn set(store: &mut dyn AutostartStore, wanted: &str, on: bool) -> Result<bool, String> {
    if on {
        store.set(wanted)?;
    } else {
        store.remove()?;
    }
    Ok(on)
}

/// The `Exec` value of a desktop entry for `exe` and `args`: each word in double quotes when it holds
/// anything the Desktop Entry specification treats as special. Inside quotes `"`, `` ` ``, `$` and `\`
/// take a backslash, and as the value is a string of the file too, every backslash is doubled again;
/// a `%` is written `%%` so that it is not read as a field code.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn desktop_exec(exe: &Path, args: &[String]) -> String {
    let mut out = exec_word(&exe.to_string_lossy());
    for a in args {
        out.push(' ');
        out.push_str(&exec_word(a));
    }
    out
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn exec_word(word: &str) -> String {
    const SPECIAL: &[char] =
        &[' ', '\t', '\n', '"', '\'', '\\', '>', '<', '~', '|', '&', ';', '$', '*', '?', '#', '(', ')', '`', '%'];
    if !word.is_empty() && !word.contains(SPECIAL) {
        return word.to_owned();
    }
    let mut out = String::from("\"");
    for c in word.chars() {
        match c {
            '\\' => out.push_str("\\\\\\\\"),
            '"' | '`' | '$' => {
                out.push_str("\\\\");
                out.push(c);
            }
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
/// The desktop entry that starts the program at login.
pub fn desktop_entry(exec: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Taco node\nComment=The node of this device's Taco group, with its tray icon\nExec={exec}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    )
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
/// The autostart entry of the freedesktop.org specification: `taco-tray.desktop` in the autostart
/// folder of the user. The command is its `Exec` line.
pub struct DesktopEntry {
    path: std::path::PathBuf,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl DesktopEntry {
    pub const FILE: &'static str = "taco-tray.desktop";

    pub fn at(path: std::path::PathBuf) -> DesktopEntry {
        DesktopEntry { path }
    }

    /// `$XDG_CONFIG_HOME/autostart/taco-tray.desktop`, or `~/.config/autostart/taco-tray.desktop`.
    pub fn in_config_home() -> DesktopEntry {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| std::path::PathBuf::from(".config"));
        DesktopEntry::at(base.join("autostart").join(Self::FILE))
    }
}

impl AutostartStore for DesktopEntry {
    fn get(&self) -> Option<String> {
        let text = std::fs::read_to_string(&self.path).ok()?;
        text.lines().find_map(|l| l.strip_prefix("Exec=")).map(str::to_owned)
    }

    fn set(&mut self, command: &str) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        std::fs::write(&self.path, desktop_entry(command))
            .map_err(|e| format!("cannot write {}: {e}", self.path.display()))
    }

    fn remove(&mut self) -> Result<(), String> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("cannot remove {}: {e}", self.path.display())),
        }
    }
}

/// Keeps the command in memory; the third implementation of the store, for the tests.
#[cfg(test)]
#[derive(Default)]
pub struct MemoryStore(pub Option<String>);

#[cfg(test)]
impl AutostartStore for MemoryStore {
    fn get(&self) -> Option<String> {
        self.0.clone()
    }

    fn set(&mut self, command: &str) -> Result<(), String> {
        self.0 = Some(command.to_owned());
        Ok(())
    }

    fn remove(&mut self) -> Result<(), String> {
        self.0 = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_with_spaces_is_quoted_and_plain_arguments_are_not() {
        let line = command_line(
            Path::new("C:\\Program Files\\Taco\\taco-tray.exe"),
            &["run".into(), "--group-dir".into(), "C:\\Users\\a b\\Taco\\node".into()],
        );
        assert_eq!(line, "\"C:\\Program Files\\Taco\\taco-tray.exe\" run --group-dir \"C:\\Users\\a b\\Taco\\node\"");
    }

    #[test]
    fn quotes_and_trailing_backslashes_are_escaped_as_windows_expects() {
        assert_eq!(quote("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote("C:\\dir with space\\"), "\"C:\\dir with space\\\\\"");
        assert_eq!(quote(""), "\"\"");
    }

    #[test]
    fn the_toggle_writes_and_removes_and_a_moved_program_is_not_on() {
        let mut store = MemoryStore::default();
        let here = command_line(Path::new("C:\\a\\taco-tray.exe"), &[]);
        assert!(!is_on(&store, &here), "off by default");
        assert_eq!(set(&mut store, &here, true), Ok(true));
        assert!(is_on(&store, &here));
        let moved = command_line(Path::new("C:\\b\\taco-tray.exe"), &[]);
        assert!(!is_on(&store, &moved));
        assert_eq!(set(&mut store, &here, false), Ok(false));
        assert!(store.get().is_none());
    }

    #[test]
    fn a_desktop_exec_line_quotes_what_the_specification_reserves() {
        let line = desktop_exec(
            Path::new("/opt/Taco Editor/taco-tray"),
            &["run".into(), "--group-dir".into(), "/home/a b/.config/taco/node".into(), "50%".into(), "a\"b\\c".into()],
        );
        // A quote becomes two backslashes and the quote, a backslash four backslashes.
        assert_eq!(
            line,
            "\"/opt/Taco Editor/taco-tray\" run --group-dir \"/home/a b/.config/taco/node\" \"50%%\" \"a\\\\\"b\\\\\\\\c\""
        );
        assert_eq!(desktop_exec(Path::new("/usr/bin/taco-tray"), &[]), "/usr/bin/taco-tray");
    }

    #[test]
    fn the_desktop_entry_is_written_read_back_and_removed() {
        let dir = std::env::temp_dir().join(format!("taco-tray-autostart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = DesktopEntry::at(dir.join("autostart").join(DesktopEntry::FILE));
        let here = desktop_exec(Path::new("/opt/taco/taco-tray"), &[]);
        assert!(!is_on(&store, &here), "off by default");
        assert_eq!(set(&mut store, &here, true), Ok(true));
        assert!(is_on(&store, &here));
        let text = std::fs::read_to_string(dir.join("autostart").join(DesktopEntry::FILE)).unwrap();
        assert!(
            text.starts_with(
                "[Desktop Entry]
"
            ) && text.contains(
                "
Exec=/opt/taco/taco-tray
"
            ),
            "{text}"
        );
        assert!(!is_on(&store, &desktop_exec(Path::new("/elsewhere/taco-tray"), &[])), "a moved program is not on");
        assert_eq!(set(&mut store, &here, false), Ok(false));
        assert_eq!(set(&mut store, &here, false), Ok(false), "removing twice is fine");
        assert!(store.get().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
