//! The status stream of a workspace: a short log of what happened in it, with a version that
//! goes up on every entry. This is all the UI keeps of a workspace that is not active (spec 5,
//! memory budget); a view compares versions to know when to show it again.

use std::collections::VecDeque;

/// Entries kept; older ones are dropped.
pub const KEPT: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusEntry {
    /// Position in the stream, counting from 1 across drops.
    pub seq: u64,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct StatusStream {
    entries: VecDeque<StatusEntry>,
    version: u64,
}

impl StatusStream {
    pub fn push(&mut self, text: impl Into<String>) {
        self.version += 1;
        self.entries.push_back(StatusEntry { seq: self.version, text: text.into() });
        if self.entries.len() > KEPT {
            self.entries.pop_front();
        }
    }

    /// How many entries were ever pushed.
    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn last(&self) -> Option<&str> {
        self.entries.back().map(|e| e.text.as_str())
    }

    pub fn entries(&self) -> impl Iterator<Item = &StatusEntry> {
        self.entries.iter()
    }

    /// Entries after `version`, for a reader that saw that version last.
    pub fn since(&self, version: u64) -> impl Iterator<Item = &StatusEntry> {
        self.entries.iter().filter(move |e| e.seq > version)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stream_is_capped_and_versioned() {
        let mut s = StatusStream::default();
        for i in 0..(KEPT + 5) {
            s.push(format!("event {i}"));
        }
        assert_eq!(s.len(), KEPT);
        assert_eq!(s.version(), (KEPT + 5) as u64);
        assert_eq!(s.last(), Some(format!("event {}", KEPT + 4).as_str()));
        assert_eq!(s.since((KEPT + 3) as u64).count(), 2);
    }
}
