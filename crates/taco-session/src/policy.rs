//! When to take a snapshot (spec 6.1): a strategy, driven by timestamps from a [`Clock`].
//!
//! [`Clock`]: crate::Clock

/// Events from the platform that call for a snapshot at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleEvent {
    /// The machine goes to sleep.
    Sleep,
    /// The window or the app closes.
    Close,
    /// The window loses focus.
    FocusLost,
    /// Android's `onPause`.
    Pause,
}

/// Decides when the coordinator takes a snapshot. Times are milliseconds from the coordinator's
/// clock. Two implementations: [`IdleDebounce`] and [`EventsOnly`].
pub trait SnapshotPolicy: Send {
    /// Something was edited (a keystroke, a save, a change of the UI state).
    fn on_edit(&mut self, now_ms: u64);

    /// A platform event. True means: snapshot now.
    fn on_event(&mut self, event: LifecycleEvent, now_ms: u64) -> bool;

    /// True when a snapshot is due at `now_ms`.
    fn due(&self, now_ms: u64) -> bool;

    /// The coordinator took a snapshot.
    fn taken(&mut self);

    /// When `due` will turn true if nothing else happens, for a timer. `None` when no timer runs.
    fn deadline(&self) -> Option<u64>;
}

/// The default: a snapshot after `idle_ms` without an edit (1500 ms), and on every event.
#[derive(Clone, Debug)]
pub struct IdleDebounce {
    idle_ms: u64,
    last_edit: Option<u64>,
}

impl IdleDebounce {
    pub const DEFAULT_IDLE_MS: u64 = 1500;

    pub fn new(idle_ms: u64) -> Self {
        Self { idle_ms, last_edit: None }
    }
}

impl Default for IdleDebounce {
    fn default() -> Self {
        Self::new(Self::DEFAULT_IDLE_MS)
    }
}

impl SnapshotPolicy for IdleDebounce {
    fn on_edit(&mut self, now_ms: u64) {
        self.last_edit = Some(now_ms);
    }

    fn on_event(&mut self, _event: LifecycleEvent, _now_ms: u64) -> bool {
        true
    }

    fn due(&self, now_ms: u64) -> bool {
        self.last_edit.is_some_and(|t| now_ms.saturating_sub(t) >= self.idle_ms)
    }

    fn taken(&mut self) {
        self.last_edit = None;
    }

    fn deadline(&self) -> Option<u64> {
        self.last_edit.map(|t| t + self.idle_ms)
    }
}

/// No timer: snapshots only on events and on request. For a metered connection or a battery
/// saver.
#[derive(Clone, Debug, Default)]
pub struct EventsOnly;

impl SnapshotPolicy for EventsOnly {
    fn on_edit(&mut self, _now_ms: u64) {}

    fn on_event(&mut self, _event: LifecycleEvent, _now_ms: u64) -> bool {
        true
    }

    fn due(&self, _now_ms: u64) -> bool {
        false
    }

    fn taken(&mut self) {}

    fn deadline(&self) -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_timer_restarts_on_every_edit() {
        let mut p = IdleDebounce::default();
        assert!(!p.due(10_000), "no edit, nothing to snapshot");
        p.on_edit(1_000);
        assert!(!p.due(2_499));
        assert!(p.due(2_500));
        p.on_edit(2_400); // typing resumes
        assert!(!p.due(2_500));
        assert_eq!(p.deadline(), Some(3_900));
        assert!(p.due(3_900));
        p.taken();
        assert!(!p.due(99_999));
        assert_eq!(p.deadline(), None);
    }

    #[test]
    fn events_snapshot_at_once() {
        for ev in [LifecycleEvent::Sleep, LifecycleEvent::Close, LifecycleEvent::FocusLost, LifecycleEvent::Pause] {
            assert!(IdleDebounce::default().on_event(ev, 0));
            assert!(EventsOnly.on_event(ev, 0));
        }
    }

    #[test]
    fn events_only_has_no_timer() {
        let mut p = EventsOnly;
        p.on_edit(0);
        assert!(!p.due(1_000_000));
        assert_eq!(p.deadline(), None);
    }
}
