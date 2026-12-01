//! [`FileWatcher`] on the `notify` crate: ReadDirectoryChangesW on Windows, inotify on Android
//! and Linux. Events are queued on a channel and collected with `drain`.

use std::path::Path;
use std::sync::mpsc::{Receiver, channel};

use notify::event::{ModifyKind, RenameMode};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use taco_platform::{FileWatcher, FsEvent, FsEventKind, PlatformError};

pub struct NotifyWatcher {
    watcher: RecommendedWatcher,
    events: Receiver<notify::Result<notify::Event>>,
}

impl NotifyWatcher {
    pub fn new() -> Result<NotifyWatcher, PlatformError> {
        let (tx, events) = channel();
        let watcher = notify::recommended_watcher(tx).map_err(to_error)?;
        Ok(NotifyWatcher { watcher, events })
    }
}

fn to_error(e: notify::Error) -> PlatformError {
    PlatformError(e.to_string())
}

/// The kind of event a `notify` event is, `None` for those that change nothing on disk.
fn kind_of(kind: &EventKind) -> Option<FsEventKind> {
    match kind {
        EventKind::Create(_) => Some(FsEventKind::Created),
        EventKind::Remove(_) => Some(FsEventKind::Removed),
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => Some(FsEventKind::Removed),
        EventKind::Modify(ModifyKind::Name(_)) => Some(FsEventKind::Renamed),
        EventKind::Modify(_) => Some(FsEventKind::Modified),
        EventKind::Any | EventKind::Other => Some(FsEventKind::Modified),
        EventKind::Access(_) => None,
    }
}

impl FileWatcher for NotifyWatcher {
    fn watch(&mut self, path: &Path, recursive: bool) -> Result<(), PlatformError> {
        let mode = if recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
        self.watcher.watch(path, mode).map_err(to_error)
    }

    fn unwatch(&mut self, path: &Path) -> Result<(), PlatformError> {
        self.watcher.unwatch(path).map_err(to_error)
    }

    fn drain(&mut self) -> Vec<FsEvent> {
        let mut out = Vec::new();
        while let Ok(result) = self.events.try_recv() {
            let Ok(event) = result else { continue };
            let Some(kind) = kind_of(&event.kind) else { continue };
            // A rename with both paths is one event whose last path is the new name.
            let paths = match (kind, event.paths.len()) {
                (FsEventKind::Renamed, n) if n > 1 => event.paths[n - 1..].to_vec(),
                _ => event.paths,
            };
            out.extend(paths.into_iter().map(|path| FsEvent { kind, path }));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn wait_for(watcher: &mut NotifyWatcher, mut done: impl FnMut(&[FsEvent]) -> bool) -> Vec<FsEvent> {
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            seen.extend(watcher.drain());
            if done(&seen) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        seen
    }

    #[test]
    fn a_new_and_a_changed_file_are_reported() {
        let dir = std::env::temp_dir().join(format!("taco-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut watcher = NotifyWatcher::new().unwrap();
        watcher.watch(&dir, true).unwrap();

        let file = dir.join("a.txt");
        std::fs::write(&file, "one").unwrap();
        let seen = wait_for(&mut watcher, |e| e.iter().any(|e| e.path.ends_with("a.txt")));
        assert!(seen.iter().any(|e| e.path.ends_with("a.txt")), "no event for the new file: {seen:?}");

        std::fs::remove_file(&file).unwrap();
        let seen = wait_for(&mut watcher, |e| e.iter().any(|e| e.kind == FsEventKind::Removed));
        assert!(seen.iter().any(|e| e.kind == FsEventKind::Removed), "no removal event: {seen:?}");

        watcher.unwatch(&dir).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }
}
