//! When the node of an app in the background closes its network.
//!
//! On Android the app's node closes its iroh endpoint some time after the app went to the
//! background, and builds it again when the app comes back: the relay link of the endpoint (a ping
//! every 15 s) cannot be suspended without closing the endpoint. The device is unreachable while
//! the network is closed; its peers show it as idle ("away"), not offline (they were told by the
//! reason `background` on the closed connections, `taco_net::error::CLOSE_BACKGROUND`).
//!
//! The rule is [`SuspendPolicy::verdict`]: after [`BACKGROUND_GRACE`] in the background the network
//! is closed if nothing is going on here ([`crate::node::Node::busy`]); if something is, the rule
//! looks again, and gives up after [`ACTIVE_WAIT_CAP`] more and closes anyway. The desktop's node
//! (the tray) accepts tasks for the group and never closes: its policy is [`SuspendPolicy::off`].

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::node::Node;

/// How long the app stays in the background before its network closes.
pub const BACKGROUND_GRACE: Duration = Duration::from_secs(30);

/// How long after the grace period a node waits for what is going on to end before it closes anyway.
pub const ACTIVE_WAIT_CAP: Duration = Duration::from_secs(10 * 60);

/// Whether and when a node closes its network in the background.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SuspendPolicy {
    pub enabled: bool,
    pub grace: Duration,
    pub cap: Duration,
}

/// What the rule says about a node in the background.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing to do: the policy is off, the app is in front, or the grace period is not over.
    Stay,
    /// Something is going on: look again.
    Wait,
    /// Close the network.
    Close,
    /// Close the network although something is going on: it waited as long as it may.
    CloseAnyway,
}

impl SuspendPolicy {
    /// The node never closes its network (a desktop's tray, which accepts tasks).
    pub const fn off() -> Self {
        Self { enabled: false, grace: BACKGROUND_GRACE, cap: ACTIVE_WAIT_CAP }
    }

    /// The node closes its network in the background.
    pub const fn on() -> Self {
        Self { enabled: true, grace: BACKGROUND_GRACE, cap: ACTIVE_WAIT_CAP }
    }

    /// On for the app on Android, off everywhere else.
    pub const fn platform_default() -> Self {
        if cfg!(target_os = "android") { Self::on() } else { Self::off() }
    }

    /// The verdict for an app that has been in the background for `in_background` (`None` when it
    /// is in front) while `busy` says whether something is going on.
    pub fn verdict(&self, in_background: Option<Duration>, busy: bool) -> Verdict {
        let Some(elapsed) = in_background.filter(|_| self.enabled) else { return Verdict::Stay };
        if elapsed < self.grace {
            Verdict::Stay
        } else if !busy {
            Verdict::Close
        } else if elapsed >= self.grace.saturating_add(self.cap) {
            Verdict::CloseAnyway
        } else {
            Verdict::Wait
        }
    }
}

/// What a host (the app) knows about its place in the background, and the rule applied to a node.
pub struct Suspender {
    policy: SuspendPolicy,
    state: Mutex<SuspenderState>,
}

#[derive(Default)]
struct SuspenderState {
    /// Since when the app is in the background; `None` in front.
    since: Option<Instant>,
    /// Something outside the node that needs the network (an open pairing dialog), said by the app.
    external: Option<String>,
}

impl Suspender {
    pub fn new(policy: SuspendPolicy) -> Self {
        Self { policy, state: Mutex::default() }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, SuspenderState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The app went to the background (`false`; the clock starts if it was not running) or came back (`true`).
    pub fn set_foreground(&self, foreground: bool) {
        let mut state = self.state();
        if foreground {
            state.since = None;
        } else {
            state.since.get_or_insert_with(Instant::now);
        }
    }

    /// How long the app has been in the background, `None` in front.
    pub fn in_background(&self) -> Option<Duration> {
        self.state().since.map(|since| since.elapsed())
    }

    /// Something outside the node needs the network until it is `None` again (see `GroupConnector::set_busy`).
    pub fn set_external(&self, reason: Option<String>) {
        self.state().external = reason;
    }

    /// What holds the network open: what the node is doing and what the app said, in words.
    pub fn busy(&self, node: Option<&Node>) -> Option<String> {
        let own = node.and_then(Node::busy);
        let outside = self.state().external.clone();
        match (own, outside) {
            (Some(a), Some(b)) => Some(format!("{a}, {b}")),
            (a, b) => a.or(b),
        }
    }

    /// One look at `node`: the verdict of the rule, and what holds the network open when something does.
    pub fn look(&self, node: Option<&Node>) -> (Verdict, Option<String>) {
        let Some(elapsed) = self.in_background() else { return (Verdict::Stay, None) };
        if self.policy.verdict(Some(elapsed), false) == Verdict::Stay {
            return (Verdict::Stay, None);
        }
        let busy = self.busy(node);
        (self.policy.verdict(Some(elapsed), busy.is_some()), busy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn the_network_closes_after_the_grace_period_when_nothing_is_going_on() {
        let p = SuspendPolicy::on();
        assert_eq!(p.verdict(None, false), Verdict::Stay, "in front");
        assert_eq!(p.verdict(Some(s(0)), false), Verdict::Stay);
        assert_eq!(p.verdict(Some(s(29)), false), Verdict::Stay, "a look at another app closes nothing");
        assert_eq!(p.verdict(Some(s(30)), false), Verdict::Close);
        assert_eq!(p.verdict(Some(s(5000)), false), Verdict::Close);
    }

    #[test]
    fn something_going_on_holds_the_network_open_until_the_cap() {
        let p = SuspendPolicy::on();
        assert_eq!(p.verdict(Some(s(29)), true), Verdict::Stay);
        assert_eq!(p.verdict(Some(s(30)), true), Verdict::Wait);
        assert_eq!(p.verdict(Some(s(629)), true), Verdict::Wait, "ten minutes after the grace period");
        assert_eq!(p.verdict(Some(s(630)), true), Verdict::CloseAnyway);
        // What was going on ended meanwhile: the next look closes it without the cap.
        assert_eq!(p.verdict(Some(s(100)), false), Verdict::Close);
    }

    #[test]
    fn a_policy_that_is_off_never_closes() {
        let p = SuspendPolicy::off();
        for secs in [0, 30, 700, 100_000] {
            assert_eq!(p.verdict(Some(s(secs)), false), Verdict::Stay);
            assert_eq!(p.verdict(Some(s(secs)), true), Verdict::Stay);
        }
    }

    #[test]
    fn only_android_closes_by_default() {
        assert_eq!(SuspendPolicy::platform_default().enabled, cfg!(target_os = "android"));
    }
}
