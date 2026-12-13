//! One writer of `group.state` (docs/security.md, "Where the state lives and how it travels").
//!
//! The editor, the tray, `taco-node` and its command line work on one group folder as separate
//! processes. Only the process that holds the lock of `group.lock` signs and writes the state:
//! the node for as long as it runs, any other process only for one change while no node runs.
//! A process without the lock puts an unsigned request into `group.inbox/` and waits for the
//! answer of the holder ([`submit`]); the holder reads the inbox every second ([`process_inbox`]).
//!
//! A request names a change: add a device, describe this device, or take in what was signed
//! elsewhere (a member list signed with the recovery code). The holder signs an `Add` or a record
//! with the device key of the folder, which is the same key for every process on it. The inbox
//! takes at most [`MAX_INBOX_FILES`] requests of [`MAX_REQUEST_BYTES`] each. Any process that can
//! write the inbox can also read `device.key`, so the inbox gives a local process nothing it did
//! not have.
//!
//! Every file is written beside its name, flushed to disk and renamed over it; on Unix the folder
//! is flushed after the rename as well. On Windows a rename onto a file another process has open
//! fails, so it is tried again for half a second.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use taco_identity::{DeviceId, DeviceKey, GroupState, MachineHint, MemberLists};

/// The file whose lock makes a process the writer.
pub const LOCK_FILE: &str = "group.lock";
/// The folder of requests to the writer.
pub const INBOX_DIR: &str = "group.inbox";
/// Most requests waiting in the inbox; a further one is refused by the requester. The writer reads
/// at most this many per round; the rest wait for the next round.
pub const MAX_INBOX_FILES: usize = 32;
/// The largest request the writer reads: a `Merge` of any state a device can hold, with room for
/// the encoding of the request. The member lists of a group of 32 devices take about 2.6 KB a list,
/// those of 1000 devices about 78 KB.
pub const MAX_REQUEST_BYTES: usize = taco_identity::MAX_STATE_BYTES + 4096;
/// How long a requester waits for the writer's answer.
pub const ANSWER_WAIT: Duration = Duration::from_secs(5);
/// Answers nobody collected are removed after this long.
const STALE_ANSWER: Duration = Duration::from_secs(60);

fn bad(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// A change of the group state that a process asks the writer for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    /// An `Add` of a device, signed by the device of this folder (pairing).
    Add { device: DeviceId, name: String, machine: Option<MachineHint>, browser: bool },
    /// This device's own name and machine.
    Describe { name: String, machine: Option<MachineHint> },
    /// A group state or the member lists of the remote, signed elsewhere: a removal signed with
    /// the recovery code comes this way.
    Merge(Vec<u8>),
}

/// Applies `change` to `state` with the device key of the folder. Returns whether the state
/// changed, or why the change was refused.
pub fn apply(state: &mut GroupState, key: &DeviceKey, change: &Change, now: u64) -> Result<bool, String> {
    match change {
        Change::Add { device, name, machine, browser } => {
            state.add_device_from(key, *device, name, *machine, *browser, now).map(|()| true).map_err(|e| e.to_string())
        }
        Change::Describe { name, machine } => state.describe_self(key, name, *machine, now).map_err(|e| e.to_string()),
        Change::Merge(bytes) => match state.merge_bytes(bytes) {
            Ok(changed) => Ok(changed),
            Err(_) => {
                let lists = MemberLists::from_bytes(bytes).map_err(|e| e.to_string())?;
                state.merge_member_lists(&lists).map_err(|e| e.to_string())
            }
        },
    }
}

/// Writes `bytes` to `dir/name` so that a reader sees the old file or the new one, never half.
pub fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{name}.{}.tmp", unique()));
    let written = (|| {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = rename_over(&tmp, &dir.join(name)) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    sync_dir(dir);
    Ok(())
}

#[cfg(windows)]
fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    // Another process that has the file open (a reader, an antivirus) makes the rename fail.
    let mut tries = 0;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if tries < 10 && matches!(e.kind(), io::ErrorKind::PermissionDenied) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(not(windows))]
fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// Flushes the folder itself, so that the rename survives a power cut (Unix; a no-op elsewhere).
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn unique() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{}-{nanos:x}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// The lock that makes this process the writer, held until it is dropped.
#[derive(Debug)]
pub struct WriterLock {
    _file: File,
}

impl WriterLock {
    /// Takes the lock of `dir/group.lock` when no other process holds it. `None` when one does.
    pub fn try_take(dir: &Path) -> io::Result<Option<WriterLock>> {
        fs::create_dir_all(dir)?;
        let file = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(LOCK_FILE))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(WriterLock { _file: file })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// Waits up to `wait` for the lock: another process may hold it for one change.
    pub fn take_within(dir: &Path, wait: Duration) -> io::Result<Option<WriterLock>> {
        let started = Instant::now();
        loop {
            if let Some(lock) = Self::try_take(dir)? {
                return Ok(Some(lock));
            }
            if started.elapsed() >= wait {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn inbox(dir: &Path) -> PathBuf {
    dir.join(INBOX_DIR)
}

fn requests(inbox: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(inbox) else { return Vec::new() };
    let mut out: Vec<PathBuf> =
        entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "req")).collect();
    out.sort();
    out
}

/// Asks the writer of `dir` for `change` and waits up to `wait` for its answer. An error says
/// why the writer refused, or that no writer answered.
pub fn submit(dir: &Path, change: &Change, wait: Duration) -> io::Result<()> {
    let bytes = postcard::to_stdvec(change).map_err(|e| bad(e.to_string()))?;
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(bad("the request is too large for the inbox of the node"));
    }
    let inbox = inbox(dir);
    fs::create_dir_all(&inbox)?;
    if requests(&inbox).len() >= MAX_INBOX_FILES {
        return Err(io::Error::other("the node has too many requests waiting; try again in a moment"));
    }
    let id = unique();
    // The order of the requests is the order of their names.
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let name = format!("{stamp:016x}-{id}");
    write_atomic(&inbox, &format!("{name}.req"), &bytes)?;
    let (ok, err) = (inbox.join(format!("{name}.ok")), inbox.join(format!("{name}.err")));
    let started = Instant::now();
    while started.elapsed() < wait {
        if ok.exists() {
            let _ = fs::remove_file(&ok);
            return Ok(());
        }
        if let Ok(why) = fs::read_to_string(&err) {
            let _ = fs::remove_file(&err);
            return Err(io::Error::other(why));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = fs::remove_file(inbox.join(format!("{name}.req")));
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "the node that holds the group folder did not answer within 5 seconds; is it still running?",
    ))
}

/// The writer's side: applies the waiting requests to `state` and answers each. A change is
/// written to `group.state` before its answer, so that the requester reads the state with it (a
/// pairing grants the new device from that state). Returns whether the state changed. A request
/// that is too large or does not decode is answered with an error and removed; at most
/// [`MAX_INBOX_FILES`] are read per call.
pub fn process_inbox(dir: &Path, state: &mut GroupState, key: &DeviceKey, now: u64) -> bool {
    let inbox = inbox(dir);
    let mut changed = false;
    for path in requests(&inbox).into_iter().take(MAX_INBOX_FILES) {
        let answer = read_request(&path).and_then(|change| apply(state, key, &change, now)).and_then(|c| {
            if c {
                let bytes = state.to_bytes().map_err(|e| e.to_string())?;
                write_atomic(dir, "group.state", &bytes).map_err(|e| format!("group.state not written: {e}"))?;
            }
            Ok(c)
        });
        match answer {
            Ok(c) => {
                changed |= c;
                let _ = write_atomic(&inbox, &answer_name(&path, "ok"), b"");
            }
            Err(why) => {
                let _ = write_atomic(&inbox, &answer_name(&path, "err"), why.as_bytes());
            }
        }
        let _ = fs::remove_file(&path);
    }
    remove_stale_answers(&inbox);
    changed
}

fn read_request(path: &Path) -> Result<Change, String> {
    let size = fs::metadata(path).map(|m| m.len()).map_err(|e| e.to_string())?;
    if size > MAX_REQUEST_BYTES as u64 {
        return Err("the request is too large".into());
    }
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    postcard::from_bytes(&bytes).map_err(|_| "the request does not decode".to_owned())
}

fn answer_name(request: &Path, ext: &str) -> String {
    let stem = request.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    format!("{stem}.{ext}")
}

fn remove_stale_answers(inbox: &Path) {
    let Ok(entries) = fs::read_dir(inbox) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let answer = path.extension().is_some_and(|x| x == "ok" || x == "err" || x == "tmp");
        let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if answer && old.is_some_and(|age| age > STALE_ANSWER) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use taco_identity::RecoveryKey;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("taco-pair-writer-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn one_process_holds_the_lock_at_a_time() {
        let dir = temp("lock");
        let first = WriterLock::try_take(&dir).unwrap();
        assert!(first.is_some());
        // A second open file description of the same file is refused, as another process would be.
        assert!(WriterLock::try_take(&dir).unwrap().is_none());
        drop(first);
        assert!(WriterLock::try_take(&dir).unwrap().is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_atomic_write_leaves_no_temporary_file() {
        let dir = temp("atomic");
        write_atomic(&dir, "group.state", b"one").unwrap();
        write_atomic(&dir, "group.state", b"two").unwrap();
        assert_eq!(fs::read(dir.join("group.state")).unwrap(), b"two");
        let names: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names.len(), 1, "{names:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_request_is_signed_by_the_writer_and_answered() {
        let dir = temp("inbox");
        let key = DeviceKey::generate();
        let code = RecoveryKey::generate();
        let mut state = GroupState::create(&code, &key, "desktop", 1).unwrap();
        let new = DeviceKey::generate().id();
        let writer = {
            let dir = dir.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                while started.elapsed() < Duration::from_secs(5) {
                    if process_inbox(&dir, &mut state, &key, 2) {
                        return state;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                state
            })
        };
        let add = Change::Add { device: new, name: "tablet".into(), machine: None, browser: false };
        submit(&dir, &add, ANSWER_WAIT).unwrap();
        let state = writer.join().unwrap();
        assert!(state.admits(&new));
        // A refused change comes back as the writer's reason.
        let again = Change::Add { device: new, name: "tablet".into(), machine: None, browser: false };
        let dir2 = dir.clone();
        let refuse = std::thread::spawn(move || {
            let mut state = state;
            let key = DeviceKey::generate();
            for _ in 0..100 {
                process_inbox(&dir2, &mut state, &key, 3);
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let err = submit(&dir, &again, ANSWER_WAIT).unwrap_err();
        assert!(err.to_string().contains("not a member"), "{err}");
        refuse.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_a_writer_the_request_times_out_and_is_taken_back() {
        let dir = temp("nowriter");
        let change = Change::Describe { name: "x".into(), machine: None };
        let err = submit(&dir, &change, Duration::from_millis(200)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(requests(&inbox(&dir)).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_inbox_is_limited_in_count_and_size() {
        let dir = temp("limits");
        let inbox = inbox(&dir);
        fs::create_dir_all(&inbox).unwrap();
        for n in 0..MAX_INBOX_FILES {
            fs::write(inbox.join(format!("{n:04}.req")), b"x").unwrap();
        }
        let change = Change::Describe { name: "x".into(), machine: None };
        assert!(submit(&dir, &change, Duration::from_millis(100)).is_err());
        // The writer answers the garbage and a request that is too large with an error.
        fs::write(inbox.join("zzzz.req"), vec![0u8; MAX_REQUEST_BYTES + 1]).unwrap();
        let key = DeviceKey::generate();
        let mut state = GroupState::create(&RecoveryKey::generate(), &key, "a", 1).unwrap();
        assert!(!process_inbox(&dir, &mut state, &key, 2));
        assert!(fs::read_to_string(inbox.join("0000.err")).unwrap().contains("decode"));
        // Only 32 are read per call: the large one waits for the next.
        assert!(inbox.join("zzzz.req").exists());
        process_inbox(&dir, &mut state, &key, 2);
        assert!(fs::read_to_string(inbox.join("zzzz.err")).unwrap().contains("too large"));
        let big = Change::Merge(vec![0; MAX_REQUEST_BYTES + 1]);
        assert!(submit(&dir, &big, Duration::from_millis(100)).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Review point 9: the member lists of a large group, signed with the code elsewhere, fit a
    /// request. 32 devices take about 2.6 KB a list; 1000 take about 78 KB, over the old 64 KiB.
    #[test]
    fn the_lists_of_a_large_group_fit_the_inbox() {
        use taco_identity::{ListMember, MemberList, MemberLists, Signed};
        let dir = temp("large");
        let key = DeviceKey::generate();
        let code = RecoveryKey::generate();
        let mut state = GroupState::create(&code, &key, "desktop", 1).unwrap();
        let held = state.clone();
        let members: Vec<ListMember> = std::iter::once(key.id())
            .chain((0..999).map(|_| DeviceKey::generate().id()))
            .map(|id| ListMember { id, added_by: vec![key.id()], browser: false, added_at: 2 })
            .collect();
        let removed = vec![DeviceKey::generate().id()];
        let list = MemberList {
            group: code.id(),
            epoch: 2,
            members,
            removed,
            removed_unlisted: Vec::new(),
            recovery: Vec::new(),
            written_at: 3,
        };
        let lists =
            MemberLists { group: code.id(), lists: vec![Signed::sign(&code, &list).unwrap()], removals: Vec::new() };
        let bytes = lists.to_bytes().unwrap();
        assert!(bytes.len() > 64 * 1024, "{} bytes", bytes.len());
        let writer = {
            let dir = dir.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                while started.elapsed() < Duration::from_secs(10) {
                    if process_inbox(&dir, &mut state, &key, 4) {
                        return state;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                state
            })
        };
        submit(&dir, &Change::Merge(bytes), Duration::from_secs(10)).unwrap();
        let state = writer.join().unwrap();
        assert_eq!(state.epoch(), 2);
        assert_eq!(state.members().unwrap().len(), 1000);
        assert_eq!(held.epoch(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_removal_signed_elsewhere_is_merged_by_the_writer() {
        let key = DeviceKey::generate();
        let code = RecoveryKey::generate();
        let mut state = GroupState::create(&code, &key, "desktop", 1).unwrap();
        let tablet = DeviceKey::generate().id();
        state.add_device(&key, tablet, "tablet", 2).unwrap();
        let mut signed_elsewhere = state.clone();
        signed_elsewhere.remove_with_code(&code, &[tablet], 3).unwrap();
        let lists = signed_elsewhere.member_lists().to_bytes().unwrap();
        assert_eq!(apply(&mut state, &key, &Change::Merge(lists), 4), Ok(true));
        assert!(state.is_removed(&tablet));
    }
}
