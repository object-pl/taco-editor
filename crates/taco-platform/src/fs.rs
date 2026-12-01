use std::path::{Path, PathBuf};

use crate::PlatformError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsEventKind {
    Created,
    Modified,
    Removed,
    /// Renamed or moved; the path is the new one when the platform knows it.
    Renamed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsEvent {
    pub kind: FsEventKind,
    pub path: PathBuf,
}

/// Watches directories for changes. Changes are collected with [`FileWatcher::drain`], not
/// delivered by callback (review checklist 8).
pub trait FileWatcher {
    fn watch(&mut self, path: &Path, recursive: bool) -> Result<(), PlatformError>;
    fn unwatch(&mut self, path: &Path) -> Result<(), PlatformError>;
    /// The events since the last call. Never blocks.
    fn drain(&mut self) -> Vec<FsEvent>;
}
