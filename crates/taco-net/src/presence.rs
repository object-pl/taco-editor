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

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use taco_identity::DeviceId;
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

/// A dial that takes less than this is not shown as "connecting": the row and the status line
/// would flicker for a handshake that is over before anybody reads it.
pub const CONNECTING_AFTER: Duration = Duration::from_millis(300);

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

/// What a node in the background does about gossip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Background {
    /// No rounds until the app comes back or a request arrives (an Android app: the system
    /// decides what a background app may do).
    Silent,
    /// One round every idle interval, as when nothing is going on in the foreground (the node
    /// of a desktop whose editor windows are all unfocused, or that has no editor open: it
    /// still has to be seen by the group, and it accepts tasks).
    Idle,
}

/// The gossip rate of a node. Shared between the calling side, the serving side and whoever
/// knows whether the app is in the foreground.
pub struct Pace {
    active: Mutex<Duration>,
    idle: Mutex<Option<Duration>>,
    fixed: AtomicBool,
    foreground: AtomicBool,
    background: Mutex<Background>,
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
            background: Mutex::new(Background::Silent),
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

    fn idle_interval(&self) -> Duration {
        self.idle.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or(self.active() * IDLE_FACTOR)
    }

    /// What this node does about gossip in the background: [`Background::Silent`] unless told otherwise.
    pub fn with_background(self, mode: Background) -> Self {
        *self.background.lock().unwrap_or_else(|e| e.into_inner()) = mode;
        self
    }

    /// Whether the app is in the foreground.
    pub fn is_foreground(&self) -> bool {
        self.foreground.load(Ordering::Relaxed)
    }

    /// The time to the next round now; `None` while the app is in the background and the node is
    /// [`Background::Silent`], when only a real action starts one.
    pub fn interval(&self) -> Option<Duration> {
        let active = self.active();
        if self.fixed.load(Ordering::Relaxed) || self.boosted() {
            Some(active)
        } else if self.foreground.load(Ordering::Relaxed) {
            Some(self.idle_interval())
        } else {
            match *self.background.lock().unwrap_or_else(|e| e.into_inner()) {
                Background::Silent => None,
                Background::Idle => Some(self.idle_interval()),
            }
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

/// The dials in progress, one entry per peer, shared by every transport of a node. The group
/// panel and the places that started an action read it to show "connecting" while a connection
/// that slept (or a peer that went offline) is being dialed.
#[derive(Default)]
pub struct Dials {
    open: Mutex<HashMap<DeviceId, (usize, Instant)>>,
}

/// A dial in progress; it ends when the guard is dropped, whatever the outcome.
pub struct DialGuard {
    dials: Arc<Dials>,
    device: DeviceId,
}

impl Dials {
    pub fn new() -> Arc<Dials> {
        Arc::new(Dials::default())
    }

    /// A dial to `device` starts now and ends when the guard is dropped. Two dials to one device
    /// at once (two services) count as one that started with the first.
    pub fn begin(self: &Arc<Self>, device: DeviceId) -> DialGuard {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.entry(device).and_modify(|(n, _)| *n += 1).or_insert((1, Instant::now()));
        DialGuard { dials: self.clone(), device }
    }

    /// How long a dial to `device` has been going on, `None` when none is.
    pub fn since(&self, device: &DeviceId) -> Option<Duration> {
        self.open.lock().unwrap_or_else(|e| e.into_inner()).get(device).map(|(_, at)| at.elapsed())
    }

    /// Whether to show "connecting" for `device`: a dial is going on and has taken longer than
    /// [`CONNECTING_AFTER`].
    pub fn connecting(&self, device: &DeviceId) -> bool {
        self.since(device).is_some_and(|d| d >= CONNECTING_AFTER)
    }
}

impl Drop for DialGuard {
    fn drop(&mut self) {
        let mut open = self.dials.open.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((n, _)) = open.get_mut(&self.device) {
            *n -= 1;
            if *n == 0 {
                open.remove(&self.device);
            }
        }
    }
}

/// The devices that closed a connection with the reason `background` (their app went to the
/// background and closed the endpoint, see [`crate::node::Node::close_for_background`]), and when.
/// A device in it is shown as idle until it is heard from again or [`OFFLINE_AFTER`] has passed,
/// whatever the failed dials say: it is asleep, not gone.
#[derive(Default)]
pub struct Away {
    at: Mutex<HashMap<DeviceId, Instant>>,
}

impl Away {
    pub fn new() -> Arc<Away> {
        Arc::new(Away::default())
    }

    /// `device` said it went to the background, now.
    pub fn mark(&self, device: DeviceId) {
        self.at.lock().unwrap_or_else(|e| e.into_inner()).insert(device, Instant::now());
    }

    /// Whether `device` said so after `heard`, the last time anything else was heard from it.
    pub fn since(&self, device: &DeviceId, heard: Instant) -> bool {
        self.at.lock().unwrap_or_else(|e| e.into_inner()).get(device).is_some_and(|at| *at >= heard)
    }
}

/// What a node knows about the last dials to one peer.
#[derive(Debug, Default)]
pub(crate) struct Health {
    pub failures: u32,
    pub next_at: Option<Instant>,
    pub failed_at: Option<Instant>,
    pub inflight: bool,
    /// Why the last dial failed, until one succeeds.
    pub last_error: Option<String>,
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
        self.last_error = None;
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

    #[test]
    fn a_node_that_gossips_in_the_background_does_it_at_the_idle_rate() {
        let pace = Pace::new(s(2)).with_background(Background::Idle);
        pace.set_foreground(false);
        assert!(!pace.is_foreground());
        assert_eq!(pace.interval(), Some(s(300)), "the tray of a desktop with no focused editor");
        pace.boost(BOOST);
        assert_eq!(pace.interval(), Some(s(2)), "real work still speeds it up");
        let silent = Pace::new(s(2));
        silent.set_foreground(false);
        assert_eq!(silent.interval(), None, "the default stays as the tablet app had it");
    }

    #[test]
    fn a_dial_shows_as_connecting_only_after_a_moment_and_ends_with_its_guard() {
        let dials = Dials::new();
        let device = taco_identity::DeviceKey::generate().id();
        assert!(!dials.connecting(&device) && dials.since(&device).is_none());
        let guard = dials.begin(device);
        assert!(dials.since(&device).is_some());
        assert!(!dials.connecting(&device), "a dial that is over within 300 ms never shows");
        std::thread::sleep(CONNECTING_AFTER + Duration::from_millis(50));
        assert!(dials.connecting(&device));
        drop(guard);
        assert!(!dials.connecting(&device) && dials.since(&device).is_none(), "success or failure ends it");
    }

    #[test]
    fn two_dials_to_one_device_are_one_until_both_end() {
        let dials = Dials::new();
        let device = taco_identity::DeviceKey::generate().id();
        let first = dials.begin(device);
        std::thread::sleep(Duration::from_millis(20));
        let second = dials.begin(device);
        assert!(dials.since(&device).unwrap() >= Duration::from_millis(20), "counted from the first");
        drop(first);
        assert!(dials.since(&device).is_some(), "the second is still going");
        drop(second);
        assert!(dials.since(&device).is_none());
    }

    #[test]
    fn a_failed_dial_keeps_its_reason_until_the_next_success() {
        let mut h = Health { last_error: Some("timed out".into()), ..Health::default() };
        h.failed(Instant::now());
        assert_eq!(h.last_error.as_deref(), Some("timed out"));
        h.succeeded();
        assert!(h.last_error.is_none());
    }
}
