//! Starting the tray at login: the per-user `Run` registry key on Windows. Opt-in from the menu,
//! off by default. The store is a trait with two implementations, the registry and a memory
//! store for tests, so the command line logic and the menu's toggle are tested everywhere.

use std::path::Path;

/// Where the command that starts the program at login is kept.
pub trait AutostartStore {
    fn get(&self) -> Option<String>;
    fn set(&mut self, command: &str) -> Result<(), String>;
    fn remove(&mut self) -> Result<(), String>;
}

/// The command line for the `Run` value: the program in quotes, then its arguments, each in
/// quotes when it holds a space or a quote.
pub fn command_line(exe: &Path, args: &[String]) -> String {
    let mut out = quote(&exe.to_string_lossy());
    for a in args {
        out.push(' ');
        out.push_str(&quote(a));
    }
    out
}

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

/// Keeps the command in memory; the second implementation of the store, for the tests.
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
}
