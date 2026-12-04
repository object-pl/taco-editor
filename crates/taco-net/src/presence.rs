//! When connections between nodes sleep, when a node wakes them, and when a device counts as gone.
//!
//! A connection to a peer is closed after [`IDLE_CLOSE`] without Taco traffic and dialed again by
//! the next real action (a task, a shell, a language server, a hello). Nothing keeps an idle
//! connection open: no keep-alive of ours, and the QUIC heartbeat ends with the connection. The
//! one link that stays is the iroh relay connection of the endpoint, which is what lets a sleeping
//! node be reached again.
//!
//! Gossip still runs, at a pace that follows what is going on: every active interval for
//! [`BOOST`] after a real action, one round every `active * IDLE_FACTOR` (5 min for the default
//! 2 s) otherwise, which dials a sleeping peer and so doubles as the slow reachability check, and
//! not at all while the app is in the background.
//!
//! What the group shows for a device is a [`Presence`], a function of how long ago anything was
//! heard from it and of the failed dials since: online while the connection can still be open,
//! idle (asleep, reachable on demand) after that, offline when [`DOWN_AFTER`] dials in a row failed
//! or nothing was heard for [`OFFLINE_AFTER`]. A peer that fails is tried again after a growing
//! wait ([`backoff`]) instead of every round.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

/// A connection that carried nothing for this long is closed (by the side that dialed it).
pub const IDLE_CLOSE: Duration = Duration::from_secs(60);
/// A device heard from within this long may still have its connection open: it is online.
pub const CONNECTED_FOR: Duration = Duration::from_secs(70);
/// A device not heard from for this long is offline, whatever the rounds say.
pub const OFFLINE_AFTER: Duration = Duration::from_secs(600);
/// An idle node gossips every `active * IDLE_FACTOR`: 5 min for the default 2 s.
pub const IDLE_FACTOR: u32 = 150;
/// Failed dials in a row after which a peer is shown as offline.
pub const DOWN_AFTER: u32 = 3;
/// How long a request that is not gossip (a bid, an award, a report) keeps the node at its active rate.
pub const BOOST: Duration = Duration::from_secs(30);

const BACKOFF_BASE: Duration = Duration::from_secs(1);
const BACKOFF_CAP: Duration = Duration::from_secs(300);

/// How a device is shown in the group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    /// Heard from recently: the connection is, or just was, open.
    Online,
    /// The connection sleeps. The device is reachable on demand; the time it was last heard from is shown.
    Idle,
    /// Dials failed, or nothing was heard for a long time.
    Offline,
}

impl Presence {
    /// Whether work can be sent there: online or asleep.
    pub fn reachable(self) -> bool {
        self != Presence::Offline
    }
}

/// The presence of a device last heard from `age` ago, `down` when the dials failed in a row.
/// The thresholds are windows, not timers: a device only moves from online to idle to offline as
/// the time passes, and back to online with the next word from it.
pub fn judge(age: Duration, down: bool, connected_for: Duration, offline_after: Duration) -> Presence {
    if down || age > offline_after {
        Presence::Offline
    } else if age > connected_for {
        Presence::Idle
    } else {
        Presence::Online
    }
}

/// How long to wait before trying a peer again after `failures` failed dials in a row (at least
/// one): 1 s, 2 s, 4 s, ... up to 5 min. No failures, no wait.
pub fn backoff(failures: u32) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    let doublings = (failures - 1).min(16);
    BACKOFF_BASE.saturating_mul(1u32 << doublings).min(BACKOFF_CAP)
}

/// The gossip rate of a node. Shared between the calling side, the serving side and whoever
/// knows whether the app is in the foreground.
pub struct Pace {
    active: Mutex<Duration>,
    idle: Mutex<Option<Duration>>,
    fixed: AtomicBool,
    foreground: AtomicBool,
    boosted_until: Mutex<Option<Instant>>,
    wake: Notify,
}

impl Pace {
    /// A pace with `active` as the rate while something is going on.
    pub fn new(active: Duration) -> Self {
        Self {
            active: Mutex::new(active),
            idle: Mutex::new(None),
            fixed: AtomicBool::new(false),
            foreground: AtomicBool::new(true),
            boosted_until: Mutex::new(None),
            wake: Notify::new(),
        }
    }

    /// The time between rounds of an idle node, instead of `active * IDLE_FACTOR`.
    pub fn with_idle(self, idle: Duration) -> Self {
        *self.idle.lock().unwrap_or_else(|e| e.into_inner()) = Some(idle);
        self
    }

    /// Always `every`, whatever happens (tests, and `spawn_gossip` with an explicit interval).
    pub fn fix(&self, every: Duration) {
        *self.active.lock().unwrap_or_else(|e| e.into_inner()) = every;
        self.fixed.store(true, Ordering::Relaxed);
    }

    fn active(&self) -> Duration {
        *self.active.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn boosted(&self) -> bool {
        self.boosted_until.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|t| Instant::now() < t)
    }

    /// The time to the next round now; `None` while the app is in the background, when only a
    /// real action starts one.
    pub fn interval(&self) -> Option<Duration> {
        let active = self.active();
        if self.fixed.load(Ordering::Relaxed) || self.boosted() {
            Some(active)
        } else if self.foreground.load(Ordering::Relaxed) {
            Some(self.idle.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or(active * IDLE_FACTOR))
        } else {
            None
        }
    }

    /// Keeps the active rate for `for_how_long` from now, and starts a round at once if the
    /// node was slower.
    pub fn boost(&self, for_how_long: Duration) {
        let was = self.interval();
        *self.boosted_until.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + for_how_long);
        if self.interval() != was {
            self.wake.notify_one();
        }
    }

    /// The app came to the front (`true`) or went to the background (`false`). Coming back
    /// starts a round at once, which dials the peers again.
    pub fn set_foreground(&self, foreground: bool) {
        let was = self.foreground.swap(foreground, Ordering::Relaxed);
        if foreground && !was {
            self.wake.notify_one();
        }
    }

    /// Waits for the next round: the interval, or less when the pace sped up meanwhile.
    pub(crate) async fn tick(&self) {
        match self.interval() {
            Some(every) => tokio::select! {
                () = tokio::time::sleep(every) => {}
                () = self.wake.notified() => {}
            },
            None => self.wake.notified().await,
        }
    }
}

/// What a node knows about the last dials to one peer.
#[derive(Debug, Default)]
pub(crate) struct Health {
    pub failures: u32,
    pub next_at: Option<Instant>,
    pub failed_at: Option<Instant>,
    pub inflight: bool,
}

impl Health {
    pub fn due(&self, now: Instant) -> bool {
        !self.inflight && self.next_at.is_none_or(|t| now >= t)
    }

    pub fn succeeded(&mut self) {
        self.failures = 0;
        self.next_at = None;
        self.failed_at = None;
        self.inflight = false;
    }

    /// Returns whether the peer now counts as down.
    pub fn failed(&mut self, now: Instant) -> bool {
        self.failures += 1;
        self.failed_at = Some(now);
        self.next_at = Some(now + backoff(self.failures));
        self.inflight = false;
        self.failures >= DOWN_AFTER
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn the_wait_after_failures_doubles_and_stops_at_five_minutes() {
        let secs: Vec<u64> = (0..11).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, [0, 1, 2, 4, 8, 16, 32, 64, 128, 256, 300]);
        assert_eq!(backoff(u32::MAX), s(300));
    }

    #[test]
    fn presence_moves_online_idle_offline_with_time() {
        let j = |age, down| judge(age, down, CONNECTED_FOR, OFFLINE_AFTER);
        assert_eq!(j(s(0), false), Presence::Online);
        assert_eq!(j(s(70), false), Presence::Online, "the window includes its end");
        assert_eq!(j(s(71), false), Presence::Idle);
        assert_eq!(j(s(599), false), Presence::Idle, "asleep, not gone");
        assert_eq!(j(s(601), false), Presence::Offline);
        assert_eq!(j(s(1), true), Presence::Offline, "the dials failed");
        assert!(Presence::Idle.reachable() && Presence::Online.reachable() && !Presence::Offline.reachable());
    }

    #[test]
    fn a_missed_slow_round_does_not_flip_a_device() {
        // Rounds every 5 min while idle: a device heard 5 min ago is idle, not offline.
        let j = |age| judge(age, false, CONNECTED_FOR, OFFLINE_AFTER);
        assert_eq!(j(s(300)), Presence::Idle);
        assert_eq!(j(s(599)), Presence::Idle);
    }

    #[test]
    fn rounds_follow_what_is_going_on() {
        let pace = Pace::new(s(2));
        assert_eq!(pace.interval(), Some(s(300)), "idle");
        pace.boost(BOOST);
        assert_eq!(pace.interval(), Some(s(2)), "something is going on");
        *pace.boosted_until.lock().unwrap() = None;
        pace.set_foreground(false);
        assert_eq!(pace.interval(), None, "no rounds in the background");
        pace.boost(BOOST);
        assert_eq!(pace.interval(), Some(s(2)), "a real action in the background still runs a round");
        *pace.boosted_until.lock().unwrap() = None;
        pace.set_foreground(true);
        assert_eq!(pace.interval(), Some(s(300)));
    }

    #[test]
    fn a_fixed_pace_does_not_change() {
        let pace = Pace::new(s(2));
        pace.fix(Duration::from_millis(100));
        pace.set_foreground(false);
        assert_eq!(pace.interval(), Some(Duration::from_millis(100)));
    }

    #[test]
    fn a_peer_is_down_after_three_failures_and_up_at_the_first_success() {
        let mut h = Health::default();
        let now = Instant::now();
        assert!(h.due(now));
        assert!(!h.failed(now));
        assert!(!h.due(now), "waits before the next try");
        assert!(h.due(now + s(2)));
        assert!(!h.failed(now));
        assert!(h.failed(now), "the third miss in a row");
        assert!(!h.due(now + s(3)), "and the next try is further away");
        h.succeeded();
        assert_eq!(h.failures, 0);
        assert!(!h.failed(now), "the count starts again");
    }

    #[tokio::test(start_paused = true)]
    async fn a_boost_wakes_a_node_that_waits_for_its_idle_round() {
        let pace = std::sync::Arc::new(Pace::new(s(2)));
        let waiting = {
            let pace = pace.clone();
            tokio::spawn(async move { pace.tick().await })
        };
        tokio::time::sleep(s(1)).await;
        assert!(!waiting.is_finished());
        pace.boost(BOOST);
        tokio::time::timeout(s(1), waiting).await.expect("woken by the boost").unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_node_in_the_background_waits_until_the_app_comes_back() {
        let pace = std::sync::Arc::new(Pace::new(s(2)));
        pace.set_foreground(false);
        let waiting = {
            let pace = pace.clone();
            tokio::spawn(async move { pace.tick().await })
        };
        tokio::time::sleep(s(3600)).await;
        assert!(!waiting.is_finished(), "an hour without a round");
        pace.set_foreground(true);
        tokio::time::timeout(s(1), waiting).await.expect("woken by the foreground").unwrap();
    }
}
