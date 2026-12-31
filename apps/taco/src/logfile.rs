//! The editor's log on the desktop: `taco.log` in the configuration folder (`%APPDATA%\Taco` on
//! Windows), what the `log` macros and a panic say. A release build on Windows has no console, so
//! without a file the messages would go nowhere. The file rotates to `taco.log.1` at 2 MB, like the
//! node's log. The level is `info`; `TACO_LOG=debug` (or `trace`, `warn`, `error`, `off`) changes it.
//! On Android the messages go to logcat instead (`taco_platform_android::init_logger`).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::{LevelFilter, Log, Metadata, Record};

const ROTATE_AT: u64 = 2 * 1024 * 1024;

struct FileLog {
    path: PathBuf,
    file: Mutex<(File, u64)>,
}

impl FileLog {
    fn open(path: &Path) -> std::io::Result<FileLog> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let len = file.metadata().map_or(0, |m| m.len());
        Ok(FileLog { path: path.to_owned(), file: Mutex::new((file, len)) })
    }

    fn write_line(&self, line: &str) {
        let Ok(mut guard) = self.file.lock() else { return };
        let (file, len) = &mut *guard;
        if *len >= ROTATE_AT {
            let mut old = self.path.clone().into_os_string();
            old.push(".1");
            let _ = std::fs::rename(&self.path, PathBuf::from(old));
            if let Ok(fresh) = OpenOptions::new().create(true).append(true).open(&self.path) {
                *file = fresh;
                *len = 0;
            }
        }
        if writeln!(file, "{line}").is_ok() {
            *len += line.len() as u64 + 1;
        }
    }
}

impl Log for FileLog {
    fn enabled(&self, _: &Metadata) -> bool {
        true
    }

    fn log(&self, record: &Record) {
        // Our own crates and their warnings; the chatty dependencies only from `warn` up.
        let ours = record.target().starts_with("taco") || record.target().starts_with("rustaco");
        if !ours && record.level() > log::Level::Warn {
            return;
        }
        self.write_line(&format!("{} {:5} {} {}", utc_now(), record.level(), record.target(), record.args()));
    }

    fn flush(&self) {
        if let Ok(mut g) = self.file.lock() {
            let _ = g.0.flush();
        }
    }
}

/// `2026-12-01T10:45:12Z` for a number of seconds since 1970 (days to civil date: Howard Hinnant's algorithm).
fn utc(secs: u64) -> String {
    let (days, rest) = (secs / 86_400, secs % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest % 3600 / 60, rest % 60)
}

fn utc_now() -> String {
    utc(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

fn level_from_env() -> LevelFilter {
    match std::env::var("TACO_LOG").ok().as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("off") => LevelFilter::Off,
        Some("error") => LevelFilter::Error,
        Some("warn") => LevelFilter::Warn,
        Some("debug") => LevelFilter::Debug,
        Some("trace") => LevelFilter::Trace,
        _ => LevelFilter::Info,
    }
}

/// Starts logging to `<dir>/taco.log` and records panics there. Returns the path when it worked.
pub fn init(dir: &Path) -> Option<PathBuf> {
    let path = dir.join("taco.log");
    let logger = FileLog::open(&path).ok()?;
    let logger: &'static FileLog = Box::leak(Box::new(logger));
    log::set_logger(logger).ok()?;
    log::set_max_level(level_from_env());
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("panic: {info}");
        log::logger().flush();
        previous(info);
    }));
    log::info!("taco {} starts", taco_agents::build_version());
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_become_a_utc_date() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(1_785_581_112), "2026-08-01T10:45:12Z");
        assert_eq!(utc(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn the_file_rotates_at_the_limit_and_keeps_writing() {
        let dir = std::env::temp_dir().join(format!("taco-log-{}", std::process::id()));
        let path = dir.join("taco.log");
        let log = FileLog::open(&path).unwrap();
        log.write_line("first");
        log.file.lock().unwrap().1 = ROTATE_AT;
        log.write_line("after the limit");
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "after the limit");
        assert_eq!(std::fs::read_to_string(dir.join("taco.log.1")).unwrap().trim(), "first");
        let _ = std::fs::remove_dir_all(dir);
    }
}
