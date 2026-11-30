//! What the coordinator tells the UI: a versioned log of events and a current status.
//!
//! The UI polls `changes_since(version)` and keeps the version it saw last. There are no
//! callbacks (spec 13), the same way `changes_since` works in Rustaco.

use std::collections::VecDeque;

use crate::LeaseState;
use crate::crypto::DeviceId;
use crate::git::ObjectId;

/// Who holds a session that this device wanted to open, and since when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BusyInfo {
    pub holder: DeviceId,
    pub generation: u64,
    /// Unix seconds of the holder's last lease write (it is renewed with every snapshot push).
    pub last_seen: i64,
    /// Unix seconds of the holder's last snapshot, when the holder wrote one.
    pub last_snapshot: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusEvent {
    /// The lease state of this device changed.
    Lease(LeaseState),
    /// The session is open on this device with this generation.
    Opened { generation: u64 },
    /// Another device holds the session. The user decides: wait or take over.
    Busy(BusyInfo),
    /// A snapshot exists locally. `changed` counts files that differ from `HEAD`.
    SnapshotTaken { commit: ObjectId, changed: usize },
    /// A snapshot and the session document reached the session remote.
    Pushed { commit: ObjectId },
    /// The push failed for lack of a connection; it waits in the queue.
    Queued { reason: String },
    /// Another device took the lease. This device is read-only.
    Cut { by: DeviceId, generation: u64 },
    /// Unpushed work was saved on a normal branch.
    ForkSaved { branch: String },
    /// The lease was handed back.
    Released,
    /// A file was left out (too large), a restore conflicted, or similar.
    Warning(String),
}

/// A copy of the current state, for a status line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub state: LeaseState,
    pub generation: u64,
    /// True when edits are refused.
    pub read_only: bool,
    pub last_snapshot: Option<ObjectId>,
    /// True when a snapshot or the session document has not reached the remote.
    pub unpushed: bool,
    pub online: bool,
    pub fork_branch: Option<String>,
    pub busy: Option<BusyInfo>,
    /// The version of the log at this moment.
    pub version: u64,
}

/// What `changes_since` returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changes {
    /// Events after the given version, oldest first, each with its own version.
    pub events: Vec<(u64, StatusEvent)>,
    /// Pass this next time.
    pub version: u64,
    /// True when events between the given version and the first returned one were dropped,
    /// so the UI should read `status()` instead of replaying.
    pub truncated: bool,
}

/// A bounded log. Versions start at 1 for the first event; version 0 is "nothing seen".
#[derive(Debug)]
pub struct StatusLog {
    events: VecDeque<(u64, StatusEvent)>,
    version: u64,
    capacity: usize,
}

impl StatusLog {
    pub fn new(capacity: usize) -> Self {
        Self { events: VecDeque::new(), version: 0, capacity: capacity.max(1) }
    }

    pub fn push(&mut self, event: StatusEvent) {
        self.version += 1;
        self.events.push_back((self.version, event));
        while self.events.len() > self.capacity {
            self.events.pop_front();
        }
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn since(&self, seen: u64) -> Changes {
        let first = self.events.front().map(|(v, _)| *v).unwrap_or(self.version + 1);
        Changes {
            events: self.events.iter().filter(|(v, _)| *v > seen).cloned().collect(),
            version: self.version,
            truncated: seen + 1 < first,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_truncation() {
        let mut log = StatusLog::new(3);
        assert_eq!(log.since(0), Changes { events: vec![], version: 0, truncated: false });
        for i in 0..5 {
            log.push(StatusEvent::Warning(format!("w{i}")));
        }
        let all = log.since(0);
        assert_eq!(all.version, 5);
        assert_eq!(all.events.len(), 3);
        assert!(all.truncated, "events 1 and 2 were dropped");
        let tail = log.since(4);
        assert_eq!(tail.events.len(), 1);
        assert!(!tail.truncated);
        assert!(!log.since(2).truncated, "event 3 is the next one and still there");
        assert!(log.since(5).events.is_empty());
    }
}
