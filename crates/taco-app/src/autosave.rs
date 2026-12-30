//! Auto save: a changed file is written about a second after the last edit, at once when the
//! editor or the window loses the focus, and before the window closes (`auto_save` setting, on
//! by default; Ctrl+S saves at once either way).
//!
//! What it does not touch:
//!
//! - a buffer in conflict (the file changed on disk while the buffer had edits) is never
//!   written; it stays marked until the person saves it twice or reloads it;
//! - a buffer that is not a file of the workspace (the settings buffers, the comparison copies)
//!   is left to Ctrl+S: a half-typed settings file would otherwise be applied at every pause;
//! - a buffer that was already modified when the app first saw it (the unsaved work a session
//!   brought from another device) waits for its next edit.
//!
//! One save is cheap on purpose. It says nothing in the status stream (the dot on the tab goes
//! away), tells the session that the file was saved without asking for a snapshot more than
//! once in [`SNAPSHOT_EVERY`] seconds, and the file watcher's echo of our own write is
//! recognized by its content (`Buffer::disk`), so it neither reloads the buffer nor marks a
//! conflict when the person has typed on in the meantime.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use taco_ui::Cx;

use crate::app::{App, BufferKind, PROJECT_SETTINGS};

/// Seconds after the last edit before the file is written.
pub(crate) const DELAY: f64 = 1.0;
/// At most one explicit session snapshot per this many seconds of auto saves.
pub(crate) const SNAPSHOT_EVERY: f64 = 30.0;

/// A hash of a file's text, to tell whether the disk holds what the app last read or wrote.
pub(crate) fn text_hash(text: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Verdict {
    /// Nothing to write.
    Idle,
    /// Edited recently: look again at this time (seconds on the UI clock).
    WaitUntil(f64),
    /// Quiet for [`DELAY`]: write it.
    Due,
}

struct Track {
    /// The document version seen last.
    seen: u64,
    /// When that version was first seen.
    since: f64,
    /// The version has edits that are not on disk and that this app made.
    pending: bool,
    /// The version a write was tried for. A failed write is not repeated until the next edit.
    attempted: Option<u64>,
}

/// Which buffers have edits waiting and for how long. It knows nothing about files; the app
/// gives it versions and the clock.
#[derive(Default)]
pub(crate) struct AutoSave {
    tracks: HashMap<String, Track>,
    /// The editor had the keyboard focus at the last look.
    pub(crate) editor_focused: bool,
}

impl AutoSave {
    /// Looks at a buffer: `version` is the document's, `saved` the version on disk
    /// (`u64::MAX` for text that was never written).
    pub(crate) fn observe(&mut self, id: &str, version: u64, saved: u64, now: f64) -> Verdict {
        let t = self.tracks.entry(id.to_owned()).or_insert_with(|| Track {
            seen: version,
            since: now,
            // Modified when first seen: a restored buffer (never written) waits for an edit, any
            // other modified buffer was edited in this app.
            pending: version != saved && saved != u64::MAX,
            attempted: None,
        });
        if t.seen != version {
            t.seen = version;
            t.since = now;
            t.pending = version != saved;
        } else if version == saved {
            t.pending = false;
        }
        if !t.pending || t.attempted == Some(version) {
            return Verdict::Idle;
        }
        let at = t.since + DELAY;
        if now >= at { Verdict::Due } else { Verdict::WaitUntil(at) }
    }

    /// Whether `id` has edits that a flush (focus lost, closing) should write.
    pub(crate) fn pending(&self, id: &str) -> bool {
        self.tracks.get(id).is_some_and(|t| t.pending && t.attempted != Some(t.seen))
    }

    /// A write was tried for `version`, whatever came of it.
    pub(crate) fn attempted(&mut self, id: &str, version: u64) {
        if let Some(t) = self.tracks.get_mut(id) {
            t.attempted = Some(version);
        }
    }

    pub(crate) fn forget(&mut self, id: &str) {
        self.tracks.remove(id);
    }

    pub(crate) fn reset(&mut self) {
        self.tracks.clear();
    }
}

/// What a buffer looks like to the auto saver.
struct Candidate {
    id: String,
    version: u64,
    saved: u64,
    conflict: bool,
    changed_by_agent: bool,
}

impl App {
    /// The buffers auto save may write: files of the workspace, not the settings file of the
    /// project.
    fn autosave_candidates(&self, cx: &Cx) -> Vec<Candidate> {
        let Some(live) = self.live() else { return Vec::new() };
        live.buffers
            .iter()
            .filter(|b| b.kind == BufferKind::File && b.id != PROJECT_SETTINGS)
            .map(|b| Candidate {
                id: b.id.clone(),
                version: cx.read(&b.editor, |e| e.doc.model().version()),
                saved: b.saved,
                conflict: b.conflict,
                changed_by_agent: b.changed_by_agent.is_some(),
            })
            .collect()
    }

    /// Every frame: writes the buffers that were quiet for a second, and everything that is
    /// waiting when the focus left the editor.
    pub(crate) fn auto_save_tick(&mut self, cx: &mut Cx) {
        if !self.settings.auto_save {
            self.autosave.reset();
            self.autosave.editor_focused = false;
            return;
        }
        let now = cx.now();
        let focused = self.active_editor_element(cx).is_some_and(|element| cx.is_focused(element));
        let left_editor = self.autosave.editor_focused && !focused;
        self.autosave.editor_focused = focused;
        let mut due = Vec::new();
        let mut wake: Option<f64> = None;
        for c in self.autosave_candidates(cx) {
            if c.conflict || c.changed_by_agent {
                if c.changed_by_agent
                    && c.version == c.saved
                    && let Some(b) = self.buffer_mut(&c.id)
                {
                    b.changed_by_agent = None;
                }
                self.autosave.forget(&c.id);
                continue;
            }
            match self.autosave.observe(&c.id, c.version, c.saved, now) {
                Verdict::Due => due.push(c.id),
                Verdict::WaitUntil(at) => {
                    wake = Some(wake.map_or(at, |w: f64| w.min(at)));
                    if left_editor {
                        due.push(c.id);
                    }
                }
                Verdict::Idle => {}
            }
        }
        for id in due {
            self.auto_save_buffer(cx, &id);
        }
        if let Some(at) = wake {
            cx.request_frame_at(at);
        }
    }

    /// Writes every buffer with edits now: the window lost the focus, a tab was left, the
    /// workspace is being switched or the window is closing. Does nothing when auto save is off.
    pub(crate) fn auto_save_flush(&mut self, cx: &mut Cx) {
        self.sync_clean_buffers(cx);
        if !self.settings.auto_save {
            return;
        }
        let now = cx.now();
        let mut due = Vec::new();
        for c in self.autosave_candidates(cx) {
            if c.conflict || c.changed_by_agent {
                self.autosave.forget(&c.id);
                continue;
            }
            self.autosave.observe(&c.id, c.version, c.saved, now);
            if self.autosave.pending(&c.id) {
                due.push(c.id);
            }
        }
        for id in due {
            self.auto_save_buffer(cx, &id);
        }
    }

    /// Writes one buffer quietly; a conflict is refused without a word, it is marked already.
    fn auto_save_buffer(&mut self, cx: &mut Cx, id: &str) {
        let Some(b) = self.live().and_then(|l| l.buffer(id)) else { return };
        if b.conflict || b.changed_by_agent.is_some() {
            return;
        }
        let version = cx.read(&b.editor, |e| e.doc.model().version());
        self.autosave.attempted(id, version);
        let _ = self.write_buffer(cx, id, true);
    }

    /// The window lost the focus or is closing.
    pub fn save_moment(&mut self, cx: &mut Cx, moment: taco_platform::SaveMoment) {
        let _ = moment;
        self.auto_save_flush(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAVED: u64 = 7;

    #[test]
    fn a_buffer_is_written_a_second_after_the_last_edit() {
        let mut a = AutoSave::default();
        assert_eq!(a.observe("f", SAVED, SAVED, 0.0), Verdict::Idle, "clean");
        assert_eq!(a.observe("f", 8, SAVED, 10.0), Verdict::WaitUntil(11.0));
        assert_eq!(a.observe("f", 8, SAVED, 10.5), Verdict::WaitUntil(11.0));
        assert_eq!(a.observe("f", 8, SAVED, 11.0), Verdict::Due);
    }

    #[test]
    fn every_edit_restarts_the_wait() {
        let mut a = AutoSave::default();
        a.observe("f", SAVED, SAVED, 0.0);
        a.observe("f", 8, SAVED, 10.0);
        // Typing on, with pauses shorter than a second: never due.
        assert_eq!(a.observe("f", 9, SAVED, 10.8), Verdict::WaitUntil(11.8));
        assert_eq!(a.observe("f", 10, SAVED, 11.6), Verdict::WaitUntil(12.6));
        assert_eq!(a.observe("f", 10, SAVED, 12.6), Verdict::Due);
    }

    #[test]
    fn a_saved_buffer_is_idle_and_an_attempt_is_not_repeated() {
        let mut a = AutoSave::default();
        a.observe("f", SAVED, SAVED, 0.0);
        assert_eq!(a.observe("f", 8, SAVED, 1.0), Verdict::WaitUntil(2.0));
        assert_eq!(a.observe("f", 8, SAVED, 2.0), Verdict::Due);
        a.attempted("f", 8);
        // The write failed: the version is still not on disk, and nothing asks again.
        assert_eq!(a.observe("f", 8, SAVED, 3.0), Verdict::Idle);
        assert!(!a.pending("f"));
        // The next edit starts over.
        assert_eq!(a.observe("f", 9, SAVED, 4.0), Verdict::WaitUntil(5.0));
        assert!(a.pending("f"));
        // Saved by hand (Ctrl+S): the saved version caught up.
        assert_eq!(a.observe("f", 9, 9, 4.5), Verdict::Idle);
        assert!(!a.pending("f"));
    }

    #[test]
    fn a_buffer_restored_unsaved_waits_for_its_own_edit() {
        let mut a = AutoSave::default();
        assert_eq!(a.observe("f", 3, u64::MAX, 0.0), Verdict::Idle);
        assert_eq!(a.observe("f", 3, u64::MAX, 5.0), Verdict::Idle, "never written, never edited here");
        assert_eq!(a.observe("f", 4, u64::MAX, 6.0), Verdict::WaitUntil(7.0));
    }

    #[test]
    fn a_buffer_modified_before_the_first_look_counts_as_edited() {
        let mut a = AutoSave::default();
        assert_eq!(a.observe("f", 8, SAVED, 5.0), Verdict::WaitUntil(6.0));
        assert!(a.pending("f"));
    }

    #[test]
    fn buffers_are_tracked_apart_and_forgotten_on_request() {
        let mut a = AutoSave::default();
        a.observe("a", 1, 1, 0.0);
        a.observe("b", 1, 1, 0.0);
        a.observe("a", 2, 1, 1.0);
        assert!(a.pending("a"));
        assert!(!a.pending("b"));
        a.forget("a");
        assert!(!a.pending("a"));
        a.reset();
        assert!(!a.pending("b"));
    }

    #[test]
    fn the_hash_tells_texts_apart() {
        assert_eq!(text_hash("same"), text_hash("same"));
        assert_ne!(text_hash("one"), text_hash("two"));
    }
}
