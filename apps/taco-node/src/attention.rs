//! Whether an editor of this device is in the front, as far as the tray's node can tell.
//!
//! On a desktop the node is one process per device and the editors are other processes that reach
//! it over the local link ([`crate::ipc`]). Each editor reports `foreground` when its window gains
//! or loses the focus, and repeats the report every [`REPORT_EVERY`] so that a node that was
//! restarted learns it again. The node counts as being in the foreground while
//!
//! - an editor said it is in the front (and spoke within [`Timing::report_ttl`]), or
//! - the last editor to lose the focus lost it less than [`Timing::background_after`] ago, so that a
//!   look at the browser does not close the connections of the group, or
//! - no editor ever reported since the node started, but a client of the link spoke within
//!   [`Timing::legacy_ttl`]: an editor of an earlier version reports nothing and polls the node every second,
//!   which is all that tells that it is open.
//!
//! Otherwise (every window unfocused for a while, no editor open, an editor that stopped
//! reporting) the node is in the background: idle connections sleep and gossip runs at the idle
//! pace. It still accepts tasks and answers every request that arrives; only what it starts
//! itself is quieter.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How often an editor repeats its report.
pub const REPORT_EVERY: Duration = Duration::from_secs(30);

/// The three waits of the rules above.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// How long the node stays in the foreground after the last window lost the focus.
    pub background_after: Duration,
    /// An editor that has not reported for this long is taken as closed.
    pub report_ttl: Duration,
    /// How long a client of an earlier version, which only polls, counts as an open editor.
    pub legacy_ttl: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            background_after: Duration::from_secs(30),
            // Three missed reports.
            report_ttl: REPORT_EVERY * 3,
            legacy_ttl: Duration::from_secs(15),
        }
    }
}

#[derive(Debug)]
struct Editor {
    foreground: bool,
    reported: Instant,
    /// When `foreground` last changed.
    changed: Instant,
}

/// The reports of the editors of this device and the rule that turns them into one answer.
#[derive(Debug, Default)]
pub struct Attention {
    timing: Timing,
    editors: HashMap<u32, Editor>,
    /// An editor reported at least once since the node started.
    declared: bool,
    /// The last time any client of the link spoke.
    contact: Option<Instant>,
}

impl Attention {
    pub fn new(timing: Timing) -> Self {
        Attention { timing, ..Attention::default() }
    }

    /// Editor `editor` (its process id) is in the front or not.
    pub fn report(&mut self, editor: u32, foreground: bool, now: Instant) {
        self.declared = true;
        self.contact = Some(now);
        let entry = self.editors.entry(editor).or_insert(Editor { foreground, reported: now, changed: now });
        if entry.foreground != foreground {
            entry.changed = now;
        }
        entry.foreground = foreground;
        entry.reported = now;
        self.forget_gone(now);
    }

    /// A client of the link sent any request.
    pub fn contact(&mut self, now: Instant) {
        self.contact = Some(now);
    }

    fn forget_gone(&mut self, now: Instant) {
        let ttl = self.timing.report_ttl;
        self.editors.retain(|_, e| now.saturating_duration_since(e.reported) < ttl);
    }

    /// Whether the node counts as being in the foreground at `now`.
    pub fn foreground(&self, now: Instant) -> bool {
        let t = &self.timing;
        let live = self.editors.values().filter(|e| now.saturating_duration_since(e.reported) < t.report_ttl);
        for e in live {
            if e.foreground || now.saturating_duration_since(e.changed) < t.background_after {
                return true;
            }
        }
        !self.declared && self.contact.is_some_and(|at| now.saturating_duration_since(at) < t.legacy_ttl)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn at(t0: Instant, secs: u64) -> Instant {
        t0 + s(secs)
    }

    #[test]
    fn a_node_that_no_editor_has_spoken_to_is_in_the_background() {
        let a = Attention::default();
        assert!(!a.foreground(Instant::now()), "no editor is running");
    }

    #[test]
    fn an_editor_in_the_front_keeps_the_node_in_the_foreground() {
        let (mut a, t0) = (Attention::default(), Instant::now());
        a.report(10, true, t0);
        assert!(a.foreground(at(t0, 1)));
        assert!(a.foreground(at(t0, 89)), "the report is good for three intervals");
    }

    #[test]
    fn the_node_goes_to_the_background_only_after_a_while_without_focus() {
        let (mut a, t0) = (Attention::default(), Instant::now());
        a.report(10, true, t0);
        a.report(10, false, at(t0, 10));
        assert!(a.foreground(at(t0, 11)), "a look at another window");
        assert!(a.foreground(at(t0, 39)));
        assert!(!a.foreground(at(t0, 41)), "unfocused for 30 s");
        a.report(10, true, at(t0, 50));
        assert!(a.foreground(at(t0, 50)), "coming back is at once");
    }

    #[test]
    fn a_repeated_report_does_not_restart_the_wait() {
        let (mut a, t0) = (Attention::default(), Instant::now());
        a.report(10, false, t0);
        a.report(10, false, at(t0, 20));
        assert!(!a.foreground(at(t0, 31)), "the 30 s count from the change, not from the repeat");
    }

    #[test]
    fn one_editor_in_front_is_enough() {
        let (mut a, t0) = (Attention::default(), Instant::now());
        a.report(10, false, t0);
        a.report(11, true, at(t0, 1));
        assert!(a.foreground(at(t0, 100 - 20)), "the second editor is in front");
        a.report(11, true, at(t0, 60));
        assert!(a.foreground(at(t0, 100)));
        a.report(11, false, at(t0, 100));
        assert!(!a.foreground(at(t0, 131)), "both without focus for more than 30 s");
    }

    #[test]
    fn an_editor_that_stops_reporting_counts_as_closed() {
        let (mut a, t0) = (Attention::default(), Instant::now());
        a.report(10, true, t0);
        assert!(!a.foreground(at(t0, 91)), "no report for three intervals: the editor is gone");
        a.report(10, true, at(t0, 100));
        assert!(a.foreground(at(t0, 101)), "and back with the next report (the node was restarted)");
    }

    #[test]
    fn an_editor_of_an_earlier_version_is_known_by_its_polling() {
        let (mut a, t0) = (Attention::default(), Instant::now());
        a.contact(t0);
        assert!(a.foreground(at(t0, 5)), "it reports nothing, and it is open");
        assert!(!a.foreground(at(t0, 16)), "it stopped polling: closed");
        a.contact(at(t0, 20));
        assert!(a.foreground(at(t0, 21)));
    }

    #[test]
    fn polling_alone_does_not_hold_the_foreground_once_an_editor_has_reported() {
        let (mut a, t0) = (Attention::default(), Instant::now());
        a.report(10, false, t0);
        for i in 1..60 {
            a.contact(at(t0, i));
        }
        assert!(!a.foreground(at(t0, 60)), "an editor that reports speaks for itself, however often it polls");
    }
}
