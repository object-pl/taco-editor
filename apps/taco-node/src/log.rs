//! Where the node's log lines go: standard error for the headless process, a file with
//! rotation for the tray process, and the last lines in memory for whoever shows them.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// How many recent lines are kept in memory.
const RECENT: usize = 200;

/// The log file is moved to `<name>.1` when it passes this size.
const ROTATE_AT: u64 = 2 * 1024 * 1024;

/// A cheap handle to the node's log. Cloning gives another handle to the same destination.
#[derive(Clone)]
pub struct Logger {
    inner: Arc<Inner>,
}

struct Inner {
    to_stderr: bool,
    file: Option<Mutex<LogFile>>,
    recent: Mutex<VecDeque<String>>,
}

struct LogFile {
    path: PathBuf,
    file: File,
    written: u64,
}

impl Logger {
    /// Lines go to standard error (standard output carries the output of tasks).
    pub fn stderr() -> Self {
        Self { inner: Arc::new(Inner { to_stderr: true, file: None, recent: Mutex::default() }) }
    }

    /// Lines go to `path`, with a time stamp each; nothing is written to the terminal, which
    /// the tray process does not have.
    pub fn file(path: &Path) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        let file = Mutex::new(LogFile { path: path.to_owned(), file, written });
        Ok(Self { inner: Arc::new(Inner { to_stderr: false, file: Some(file), recent: Mutex::default() }) })
    }

    /// Only the in-memory lines; for tests.
    pub fn silent() -> Self {
        Self { inner: Arc::new(Inner { to_stderr: false, file: None, recent: Mutex::default() }) }
    }

    pub fn say(&self, line: impl AsRef<str>) {
        let line = line.as_ref();
        if self.inner.to_stderr {
            eprintln!("{line}");
        }
        if let Some(file) = &self.inner.file {
            let mut f = file.lock().unwrap_or_else(|e| e.into_inner());
            let stamped = format!("{} {line}\n", time_stamp());
            if f.written > ROTATE_AT {
                let old = f.path.with_extension("log.1");
                let _ = std::fs::rename(&f.path, &old);
                if let Ok(new) = OpenOptions::new().create(true).append(true).open(&f.path) {
                    f.file = new;
                    f.written = 0;
                }
            }
            if f.file.write_all(stamped.as_bytes()).is_ok() {
                f.written += stamped.len() as u64;
            }
        }
        let mut recent = self.inner.recent.lock().unwrap_or_else(|e| e.into_inner());
        if recent.len() == RECENT {
            recent.pop_front();
        }
        recent.push_back(line.to_owned());
    }

    /// The most recent lines, oldest first.
    pub fn recent(&self) -> Vec<String> {
        self.inner.recent.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
    }
}

/// `2026-12-01 14:03:22` in UTC, without a date library.
fn time_stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_stamp_is_a_date_and_a_time() {
        let s = time_stamp();
        assert_eq!(s.len(), 19, "{s}");
        assert!(s.starts_with("20"), "{s}");
    }

    #[test]
    fn lines_go_to_the_file_and_the_recent_list_in_order() {
        let dir = std::env::temp_dir().join(format!("taco-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = Logger::file(&dir.join("node.log")).unwrap();
        log.say("first");
        log.say(String::from("second"));
        assert_eq!(log.recent(), vec!["first".to_owned(), "second".to_owned()]);
        let text = std::fs::read_to_string(dir.join("node.log")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].ends_with(" first") && lines[1].ends_with(" second"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_recent_list_is_bounded() {
        let log = Logger::silent();
        for i in 0..(RECENT + 50) {
            log.say(format!("line {i}"));
        }
        let recent = log.recent();
        assert_eq!(recent.len(), RECENT);
        assert_eq!(recent.last().unwrap(), &format!("line {}", RECENT + 49));
    }
}
