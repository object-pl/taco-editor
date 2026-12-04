//! What this node is doing for a person right now, as far as closing its network goes: a shell
//! or a language server opened on another node, a task announced here, an agent call. A node in an
//! app that went to the background closes its network only when nothing of this is going on (see
//! [`crate::suspend`]).

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};

/// Counts of what is going on, by name.
#[derive(Default)]
pub struct Activity {
    counts: Mutex<BTreeMap<&'static str, usize>>,
}

/// One thing going on; it ends when the guard is dropped.
pub struct ActiveGuard {
    activity: Arc<Activity>,
    what: &'static str,
}

impl Activity {
    /// `what` starts now and ends when the guard is dropped.
    pub fn begin(self: &Arc<Self>, what: &'static str) -> ActiveGuard {
        *self.counts.lock().unwrap_or_else(|e| e.into_inner()).entry(what).or_default() += 1;
        ActiveGuard { activity: self.clone(), what }
    }

    /// What is going on, in words ("2 remote shells, 1 announced task"); `None` when nothing is.
    pub fn describe(&self) -> Option<String> {
        let counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if counts.is_empty() {
            return None;
        }
        Some(counts.iter().map(|(what, n)| format!("{n} {what}")).collect::<Vec<_>>().join(", "))
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let mut counts = self.activity.counts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = counts.get_mut(self.what) {
            *n -= 1;
            if *n == 0 {
                counts.remove(self.what);
            }
        }
    }
}

/// A reader or writer that counts as activity for as long as it lives (the two ends of a language
/// server stream share one guard).
pub struct Guarded<T> {
    pub inner: T,
    _guard: Arc<ActiveGuard>,
}

impl<T> Guarded<T> {
    pub fn new(inner: T, guard: Arc<ActiveGuard>) -> Self {
        Self { inner, _guard: guard }
    }
}

impl<T: io::Read> io::Read for Guarded<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<T: io::Write> io::Write for Guarded<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_going_on_is_named_until_the_guards_are_dropped() {
        let activity = Arc::new(Activity::default());
        assert_eq!(activity.describe(), None);
        let a = activity.begin("remote shell");
        let b = activity.begin("remote shell");
        let c = activity.begin("announced task");
        assert_eq!(activity.describe().as_deref(), Some("1 announced task, 2 remote shell"));
        drop(a);
        drop(c);
        assert_eq!(activity.describe().as_deref(), Some("1 remote shell"));
        drop(b);
        assert_eq!(activity.describe(), None);
    }
}
