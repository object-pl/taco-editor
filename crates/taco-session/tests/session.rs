//! Sessions end to end: coordinators on two "devices" against a bare repository served by
//! `git http-backend`. Needs `git` and `python3` (skipped without them unless TACO_REQUIRE_GIT).

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};

use common::{Fixture, TestGroup, clone_device, fixture, read, wgit, write};
use taco_session::config::{Placement, RemoteSpec, SessionRemotes};
use taco_session::git::{Auth, Fetched, GitCliStore, GitSessionStore, HttpStore, Object, ObjectId};
use taco_session::local::LocalRepo;
use taco_session::session_doc::{Pos, UiState, UiTab};
use taco_session::{
    Coordinator, EventsOnly, LeaseState, LifecycleEvent, ManualClock, OpenOutcome, RefUpdate, SessionError,
    SessionStore, Settings, StatusEvent, StoreError,
};

/// 2026-11-30 12:00:00 UTC, in milliseconds.
const T0: u64 = 1_796_040_000_000;

type Hook = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

/// A store that can be cut off from the server, and that can run a hook just before a write.
struct Wire<S> {
    inner: S,
    up: Arc<AtomicBool>,
    before_write: Hook,
}

impl<S> Wire<S> {
    fn new(inner: S) -> (Self, Arc<AtomicBool>, Hook) {
        let up = Arc::new(AtomicBool::new(true));
        let hook = Arc::new(Mutex::new(None));
        (Self { inner, up: up.clone(), before_write: hook.clone() }, up, hook)
    }

    fn check(&self) -> Result<(), StoreError> {
        if self.up.load(Ordering::SeqCst) { Ok(()) } else { Err(StoreError::Unavailable("network is down".into())) }
    }
}

impl<S: SessionStore> SessionStore for Wire<S> {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        self.check()?;
        self.inner.read(name)
    }

    fn write(&self, updates: &[RefUpdate]) -> Result<(), StoreError> {
        self.check()?;
        let hook = self.before_write.lock().unwrap().take();
        if let Some(h) = hook {
            h();
        }
        self.inner.write(updates)
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        self.check()?;
        self.inner.list(prefix)
    }
}

impl<S: GitSessionStore> GitSessionStore for Wire<S> {
    fn stage(&self, objects: &[Object]) -> Result<(), StoreError> {
        self.inner.stage(objects)
    }

    fn clear_staged(&self) {
        self.inner.clear_staged()
    }

    fn fetch(&self, refs: &[String], have: &[ObjectId]) -> Result<Fetched, StoreError> {
        self.check()?;
        self.inner.fetch(refs, have)
    }
}

struct Device {
    dir: PathBuf,
    coord: Coordinator,
    clock: Arc<ManualClock>,
    up: Arc<AtomicBool>,
    hook: Hook,
}

fn device(fx: &Fixture, group: &Arc<TestGroup>, name: &str, cli: bool) -> Device {
    let dir = clone_device(fx, name);
    device_in(fx, group, name, dir, cli)
}

fn device_in(fx: &Fixture, group: &Arc<TestGroup>, name: &str, dir: PathBuf, cli: bool) -> Device {
    let clock = Arc::new(ManualClock::new(T0));
    let (store, up, hook): (Box<dyn GitSessionStore + Send>, _, _) = if cli {
        let s = GitCliStore::new(fx.url.clone(), Auth::None, dir.join(".git")).unwrap();
        let (w, up, hook) = Wire::new(s);
        (Box::new(w), up, hook)
    } else {
        let (w, up, hook) = Wire::new(HttpStore::new(fx.url.clone(), Auth::None));
        (Box::new(w), up, hook)
    };
    let coord = Coordinator::new(store, group.device(name), clock.clone(), Settings::new(&dir)).unwrap();
    Device { dir, coord, clock, up, hook }
}

fn opened(outcome: OpenOutcome) -> taco_session::RestoredSession {
    match outcome {
        OpenOutcome::Opened(r) => *r,
        other => panic!("expected the session to open, got {other:?}"),
    }
}

fn ui_state() -> UiState {
    UiState {
        tabs: vec![
            UiTab { path: "src/main.rs".into(), cursors: vec![Pos { line: 4, col: 2 }], ..Default::default() },
            UiTab { path: "src/lib.rs".into(), ..Default::default() },
        ],
        active_tab: Some(1),
        layout: serde_json::json!({"sidebar": 260, "split": "vertical"}),
    }
}

fn events(d: &Device) -> Vec<StatusEvent> {
    d.coord.changes_since(0).events.into_iter().map(|(_, e)| e).collect()
}

fn count(d: &Device, f: impl Fn(&StatusEvent) -> bool) -> usize {
    events(d).iter().filter(|e| f(e)).count()
}

#[test]
fn edit_on_a_release_open_on_b_with_the_same_state() {
    let Some(fx) = fixture("handover") else { return };
    let group = TestGroup::new(&["tab-a", "tab-b"]);
    let mut a = device(&fx, &group, "tab-a", false);
    // B uses the git adapter, so both fetch paths are covered.
    let mut b = device(&fx, &group, "tab-b", true);

    assert_eq!(opened(a.coord.open().unwrap()).snapshot, None, "nothing to restore the first time");
    assert_eq!(a.coord.status().state, LeaseState::Held);

    // A saved edit, a new file, a file in a new directory, a deleted file, an ignored file,
    // an unsaved buffer over a tracked file and an unsaved new file.
    write(&a.dir, "src/main.rs", "fn main() { println!(\"a\"); }\n");
    write(&a.dir, "notes.txt", "remember\n");
    write(&a.dir, "docs/deep/guide.md", "# guide\n");
    std::fs::remove_file(a.dir.join("README.md")).unwrap();
    write(&a.dir, "debug.log", "noise\n");
    write(&a.dir, "build/out.bin", "binary\n");
    // Left by a save that was cut off; it may hold the text of an ignored file.
    write(&a.dir, "docs/.taco-save-7-0-42.tmp", "cut off\n");
    a.coord.record_edit("src/lib.rs", b"pub fn lib() { /* unsaved */ }\n".to_vec()).unwrap();
    a.coord.record_edit("scratch.rs", b"// only in a buffer\n".to_vec()).unwrap();
    a.coord.record_edit("secret.log", b"an ignored buffer\n".to_vec()).unwrap();
    a.coord.set_ui_state(ui_state()).unwrap();

    let snap = a.coord.snapshot_now().unwrap().expect("a snapshot");
    assert!(snap.changed >= 5);
    assert!(!a.coord.status().unpushed, "pushed");
    a.coord.release().unwrap();
    assert_eq!(a.coord.status().state, LeaseState::Released);

    // The server holds the three refs, the lease says released, and nothing ignored is in the tree.
    let group_id = group.id();
    let refs = wgit(&fx.bare, &["for-each-ref", &format!("refs/taco/{group_id}")]);
    for part in ["/lease", "/session", "/wip/main"] {
        assert!(refs.contains(part), "{refs}");
    }
    let tree = wgit(&fx.bare, &["ls-tree", "-r", "--name-only", &format!("refs/taco/{group_id}/wip/main")]);
    assert!(tree.contains("notes.txt") && tree.contains("docs/deep/guide.md") && tree.contains("scratch.rs"), "{tree}");
    assert!(
        !tree.contains("debug.log") && !tree.contains("build/") && !tree.contains("secret.log"),
        "ignored files synced: {tree}"
    );
    assert!(!tree.contains(".taco-save-"), "the temporary file of a save was synced: {tree}");
    assert!(!tree.contains("README.md"), "deleted file is still in the snapshot");
    // The session document is encrypted: the paths of the tabs are not readable in it.
    let session_blob = wgit(&fx.bare, &["show", &format!("refs/taco/{group_id}/session:session.json")]);
    assert!(!session_blob.contains("src/main.rs") && !session_blob.contains("sidebar"), "{session_blob}");
    let fsck = common::git(&fx.bare, &["fsck", "--strict", "--no-dangling"]);
    assert!(fsck.0, "fsck: {}", fsck.1);

    // B opens: same files, same unsaved buffers, same UI state.
    let restored = opened(b.coord.open().unwrap());
    assert_eq!(b.coord.status().state, LeaseState::Held);
    assert_eq!(restored.snapshot, Some(snap.commit));
    assert_eq!(read(&b.dir, "src/main.rs").as_deref(), Some("fn main() { println!(\"a\"); }\n"));
    assert_eq!(read(&b.dir, "notes.txt").as_deref(), Some("remember\n"));
    assert_eq!(read(&b.dir, "docs/deep/guide.md").as_deref(), Some("# guide\n"));
    assert_eq!(read(&b.dir, "README.md"), None, "the deletion is restored");
    assert_eq!(read(&b.dir, "debug.log"), None);
    assert_eq!(read(&b.dir, "build/out.bin"), None);
    assert_eq!(
        read(&b.dir, "src/lib.rs").as_deref(),
        Some("pub fn lib() {}\n"),
        "an unsaved buffer stays off the disk"
    );
    let mut names: Vec<&str> = restored.buffers.keys().map(String::as_str).collect();
    names.sort();
    assert_eq!(names, vec!["scratch.rs", "src/lib.rs"]);
    assert_eq!(restored.buffers["src/lib.rs"], b"pub fn lib() { /* unsaved */ }\n");
    assert_eq!(restored.ui, Some(ui_state()));
    assert!(restored.conflicts.is_empty());
    assert_eq!(b.coord.buffers().len(), 2, "B keeps the buffers for its next snapshots");

    // B's next snapshot continues A's chain.
    b.coord.record_edit("src/lib.rs", b"pub fn lib() { /* b */ }\n".to_vec()).unwrap();
    let next = b.coord.snapshot_now().unwrap().unwrap();
    let parents = wgit(&fx.bare, &["rev-list", "--parents", "-n1", &next.commit.to_hex()]);
    assert!(parents.contains(&snap.commit.to_hex()), "the chain goes on from A's snapshot: {parents}");
}

#[test]
fn with_autocrlf_only_real_edits_travel_and_restored_files_get_crlf() {
    let Some(fx) = fixture("autocrlf") else { return };
    let group = TestGroup::new(&["tab-a", "tab-b"]);
    let dir_a = common::clone_device_with(&fx, "tab-a", "true");
    let dir_b = common::clone_device_with(&fx, "tab-b", "true");
    assert_eq!(read(&dir_a, "src/lib.rs").as_deref(), Some("pub fn lib() {}\r\n"), "the checkout has CRLF");
    let mut a = device_in(&fx, &group, "tab-a", dir_a, false);
    let mut b = device_in(&fx, &group, "tab-b", dir_b, true);

    opened(a.coord.open().unwrap());
    write(&a.dir, "src/main.rs", "fn main() { crlf(); }\r\n");
    let snap = a.coord.snapshot_now().unwrap().expect("a snapshot");
    assert_eq!(snap.changed, 1, "untouched CRLF files are not changes");
    let blob = wgit(&fx.bare, &["cat-file", "-p", &format!("{}:src/main.rs", snap.commit)]);
    assert_eq!(blob, "fn main() { crlf(); }", "the blob has no CR");
    a.coord.release().unwrap();

    let restored = opened(b.coord.open().unwrap());
    assert!(restored.conflicts.is_empty(), "{:?}", restored.conflicts);
    assert_eq!(read(&b.dir, "src/main.rs").as_deref(), Some("fn main() { crlf(); }\r\n"));
}

#[test]
fn a_cut_off_device_ends_on_a_fork_branch_with_its_work() {
    let Some(fx) = fixture("cut") else { return };
    let group = TestGroup::new(&["tab-a", "tab-b"]);
    let mut a = device(&fx, &group, "tab-a", false);
    let mut b = device(&fx, &group, "tab-b", false);

    opened(a.coord.open().unwrap());
    write(&a.dir, "src/main.rs", "fn main() { /* before the cut */ }\n");
    a.coord.snapshot_now().unwrap().unwrap();
    a.clock.advance(60_000);

    // The tablet loses the network. A keeps working: the snapshot waits in the queue.
    a.up.store(false, Ordering::SeqCst);
    a.coord.record_edit("src/lib.rs", b"pub fn lib() { /* unpushed buffer */ }\n".to_vec()).unwrap();
    write(&a.dir, "offline.txt", "written while cut off\n");
    a.coord.snapshot_now().unwrap().unwrap();
    assert!(a.coord.status().unpushed && !a.coord.status().online);

    // B sees the session as active on A, and takes it over.
    let info = match b.coord.open().unwrap() {
        OpenOutcome::Busy(info) => info,
        other => panic!("expected Busy, got {other:?}"),
    };
    assert_eq!(info.holder.0, "tab-a");
    assert_eq!(info.generation, 1);
    assert!(info.last_snapshot.is_some());
    assert_eq!(b.coord.status().busy.as_ref().map(|i| i.holder.0.clone()), Some("tab-a".into()));
    let restored = opened(b.coord.take_over().unwrap());
    assert_eq!(b.coord.status().generation, 2, "taking over bumps the generation");
    assert_eq!(read(&b.dir, "src/main.rs").as_deref(), Some("fn main() { /* before the cut */ }\n"));
    assert_eq!(read(&b.dir, "offline.txt"), None, "A's unpushed work is not on the server");
    assert!(restored.buffers.is_empty());
    write(&b.dir, "from_b.txt", "b's work\n");
    b.coord.snapshot_now().unwrap().unwrap();

    // A comes back. Its next push is refused as a whole, A turns read-only and saves a fork.
    a.up.store(true, Ordering::SeqCst);
    a.clock.advance(10_000);
    a.coord.tick();
    let status = a.coord.status();
    assert_eq!(status.state, LeaseState::Forked, "{:?}", events(&a));
    assert_eq!(status.fork_branch.as_deref(), Some("fork/tab-a-2026-11-30"));
    assert!(
        count(&a, |e| matches!(e, StatusEvent::Cut { by, generation } if by.0 == "tab-b" && *generation == 2)) == 1
    );
    assert_eq!(count(&a, |e| matches!(e, StatusEvent::ForkSaved { .. })), 1);

    // The fork is a normal branch with A's whole state, unsaved buffer included.
    let fork = "refs/heads/fork/tab-a-2026-11-30";
    assert_eq!(wgit(&fx.bare, &["show", &format!("{fork}:offline.txt")]), "written while cut off");
    assert_eq!(wgit(&fx.bare, &["show", &format!("{fork}:src/lib.rs")]), "pub fn lib() { /* unpushed buffer */ }");
    assert_eq!(wgit(&fx.bare, &["show", &format!("{fork}:src/main.rs")]), "fn main() { /* before the cut */ }");
    // B's session is untouched: lease at generation 2, B's work on the wip ref, A's work not there.
    let wip = format!("refs/taco/{}/wip/main", group.id());
    assert_eq!(wgit(&fx.bare, &["show", &format!("{wip}:from_b.txt")]), "b's work");
    assert!(!common::git(&fx.bare, &["cat-file", "-e", &format!("{wip}:offline.txt")]).0);

    // A is on the fork now: edits continue there and reach the branch.
    a.coord.record_edit("src/lib.rs", b"pub fn lib() { /* on the fork */ }\n".to_vec()).unwrap();
    a.coord.snapshot_now().unwrap().unwrap();
    assert_eq!(wgit(&fx.bare, &["show", &format!("{fork}:src/lib.rs")]), "pub fn lib() { /* on the fork */ }");
    // and B still holds the lease and keeps writing.
    write(&b.dir, "from_b.txt", "b's work, again\n");
    b.coord.snapshot_now().unwrap().unwrap();
    assert_eq!(b.coord.status().state, LeaseState::Held);
}

#[test]
fn taking_over_works_while_the_holder_keeps_renewing_its_lease() {
    let Some(fx) = fixture("renew") else { return };
    let group = TestGroup::new(&["tab-a", "tab-b"]);
    let mut a = device(&fx, &group, "tab-a", false);
    let mut b = device(&fx, &group, "tab-b", false);
    opened(a.coord.open().unwrap());
    assert!(matches!(b.coord.open().unwrap(), OpenOutcome::Busy(_)));
    // While B's user reads the choice, A pushes a snapshot: the lease ref moves, the holder and the
    // generation do not.
    let lease = format!("refs/taco/{}/lease", group.id());
    let before = wgit(&fx.bare, &["rev-parse", &lease]);
    write(&a.dir, "renewal.txt", "a keeps working\n");
    a.coord.snapshot_now().unwrap().unwrap();
    assert_ne!(before, wgit(&fx.bare, &["rev-parse", &lease]));
    // The user's decision stands: B takes the session instead of being asked again.
    opened(b.coord.take_over().unwrap());
    assert_eq!(b.coord.status().generation, 2);
    assert_eq!(read(&b.dir, "renewal.txt").as_deref(), Some("a keeps working\n"));
}

#[test]
fn a_conditional_write_racing_a_takeover_changes_nothing() {
    let Some(fx) = fixture("race") else { return };
    let group = TestGroup::new(&["tab-a", "tab-b"]);
    let mut a = device(&fx, &group, "tab-a", false);
    let b = device(&fx, &group, "tab-b", false);
    let b = Arc::new(Mutex::new(b));

    opened(a.coord.open().unwrap());
    assert!(matches!(b.lock().unwrap().coord.open().unwrap(), OpenOutcome::Busy(_)));

    // Between A's capture and A's push, B takes the lease.
    let b2 = b.clone();
    *a.hook.lock().unwrap() = Some(Box::new(move || {
        let outcome = b2.lock().unwrap().coord.take_over().unwrap();
        assert!(matches!(outcome, OpenOutcome::Opened(_)));
    }));
    write(&a.dir, "race.txt", "a's edit\n");
    let wip = format!("refs/taco/{}/wip/main", group.id());
    let lease = format!("refs/taco/{}/lease", group.id());
    let before = wgit(&fx.bare, &["rev-parse", &lease]);
    let result = a.coord.snapshot_now();
    assert_eq!(result, Err(SessionError::ReadOnly(LeaseState::Cut)));
    // A's write put nothing on the server: no wip ref, and the lease is B's.
    assert!(!common::git(&fx.bare, &["rev-parse", "--verify", "-q", &wip]).0);
    let after = wgit(&fx.bare, &["rev-parse", &lease]);
    assert_ne!(before, after);
    let doc = wgit(&fx.bare, &["show", &format!("{lease}:lease.json")]);
    assert!(doc.contains("tab-b") && doc.contains("\"generation\":2"), "{doc}");
    assert_eq!(a.coord.status().state, LeaseState::Forked);
    assert!(wgit(&fx.bare, &["show", "refs/heads/fork/tab-a-2026-11-30:race.txt"]).contains("a's edit"));
}

#[test]
fn two_devices_opening_at_once_only_one_gets_the_lease() {
    let Some(fx) = fixture("open-race") else { return };
    let group = TestGroup::new(&["tab-a", "tab-b"]);
    let mut a = device(&fx, &group, "tab-a", false);
    let mut b = device(&fx, &group, "tab-b", false);
    for round in 0..4 {
        let barrier = Arc::new(Barrier::new(2));
        let (ba, bb) = (barrier.clone(), barrier.clone());
        let ha = std::thread::spawn(move || {
            ba.wait();
            let r = a.coord.open().unwrap();
            (a, r)
        });
        let hb = std::thread::spawn(move || {
            bb.wait();
            let r = b.coord.open().unwrap();
            (b, r)
        });
        let ((a2, ra), (b2, rb)) = (ha.join().unwrap(), hb.join().unwrap());
        (a, b) = (a2, b2);
        let a_won = matches!(ra, OpenOutcome::Opened(_));
        let b_won = matches!(rb, OpenOutcome::Opened(_));
        assert!(a_won != b_won, "round {round}: exactly one device holds the lease ({ra:?} / {rb:?})");
        let (winner, loser) = if a_won { (&mut a, &mut b) } else { (&mut b, &mut a) };
        assert!(matches!(
            if a_won { &rb } else { &ra },
            OpenOutcome::Busy(info) if info.holder.0 == winner.coord_device()
        ));
        assert_eq!(loser.coord.status().state, LeaseState::Released);
        winner.coord.release().unwrap();
    }
}

trait Name {
    fn coord_device(&self) -> String;
}

impl Name for Device {
    fn coord_device(&self) -> String {
        self.dir.file_name().unwrap().to_string_lossy().into_owned()
    }
}

#[test]
fn the_snapshot_policy_runs_on_the_clock_it_is_given() {
    let Some(fx) = fixture("policy") else { return };
    let group = TestGroup::new(&["tab-a"]);
    let mut a = device(&fx, &group, "tab-a", false);
    opened(a.coord.open().unwrap());
    let taken = |a: &Device| count(a, |e| matches!(e, StatusEvent::SnapshotTaken { .. }));

    a.coord.record_edit("src/lib.rs", b"v1\n".to_vec()).unwrap();
    a.clock.advance(1_000);
    a.coord.tick();
    assert_eq!(taken(&a), 0, "1.0 s after the edit is too early");
    // typing goes on: the timer starts over
    a.coord.record_edit("src/lib.rs", b"v2\n".to_vec()).unwrap();
    a.clock.advance(1_400);
    a.coord.tick();
    assert_eq!(taken(&a), 0, "1.4 s after the last keystroke is too early");
    a.clock.advance(100);
    a.coord.tick();
    assert_eq!(taken(&a), 1, "1.5 s after the last keystroke");
    assert!(!a.coord.status().unpushed);
    a.coord.tick();
    a.clock.advance(10_000);
    a.coord.tick();
    assert_eq!(taken(&a), 1, "no edit, no new snapshot");

    // Events snapshot at once, with no waiting.
    for (i, ev) in [LifecycleEvent::FocusLost, LifecycleEvent::Pause, LifecycleEvent::Sleep, LifecycleEvent::Close]
        .into_iter()
        .enumerate()
    {
        a.coord.record_edit("src/lib.rs", format!("event {i}\n").into_bytes()).unwrap();
        a.coord.notify(ev).unwrap();
        assert_eq!(taken(&a), 2 + i, "{ev:?}");
    }
    // Nothing changed since the last snapshot: an event does not make an empty one.
    a.coord.notify(LifecycleEvent::FocusLost).unwrap();
    assert_eq!(taken(&a), 5);
}

#[test]
fn the_events_only_policy_has_no_idle_timer() {
    let Some(fx) = fixture("events-only") else { return };
    let group = TestGroup::new(&["tab-a"]);
    let mut a = device(&fx, &group, "tab-a", false);
    a.coord = a.coord.with_policy(Box::new(EventsOnly));
    opened(a.coord.open().unwrap());
    a.coord.record_edit("src/lib.rs", b"x\n".to_vec()).unwrap();
    a.clock.advance(3_600_000);
    a.coord.tick();
    assert_eq!(count(&a, |e| matches!(e, StatusEvent::SnapshotTaken { .. })), 0);
    a.coord.notify(LifecycleEvent::Pause).unwrap();
    assert_eq!(count(&a, |e| matches!(e, StatusEvent::SnapshotTaken { .. })), 1);
}

#[test]
fn snapshots_wait_in_a_queue_while_offline_and_go_out_in_one_push() {
    let Some(fx) = fixture("queue") else { return };
    let group = TestGroup::new(&["tab-a"]);
    let mut a = device(&fx, &group, "tab-a", false);
    opened(a.coord.open().unwrap());
    a.up.store(false, Ordering::SeqCst);

    for i in 0..3 {
        write(&a.dir, "src/main.rs", &format!("fn main() {{ /* {i} */ }}\n"));
        a.coord.record_edit("src/lib.rs", format!("pub fn lib() {{ /* {i} */ }}\n").into_bytes()).unwrap();
        a.clock.advance(2_000);
        a.coord.tick();
    }
    assert_eq!(count(&a, |e| matches!(e, StatusEvent::SnapshotTaken { .. })), 3);
    assert!(count(&a, |e| matches!(e, StatusEvent::Queued { .. })) >= 1);
    assert!(a.coord.status().unpushed && !a.coord.status().online);
    let wip = format!("refs/taco/{}/wip/main", group.id());
    assert!(!common::git(&fx.bare, &["rev-parse", "--verify", "-q", &wip]).0, "nothing reached the server");

    // Back online. Before the retry interval nothing happens; after it, one push carries all three.
    a.up.store(true, Ordering::SeqCst);
    a.coord.tick();
    assert!(a.coord.status().unpushed, "the retry interval has not passed");
    a.clock.advance(5_000);
    a.coord.tick();
    assert!(!a.coord.status().unpushed && a.coord.status().online);
    assert_eq!(count(&a, |e| matches!(e, StatusEvent::Pushed { .. })), 1);
    let log = wgit(&fx.bare, &["rev-list", "--count", &wip, "--not", "refs/heads/main"]);
    assert_eq!(log, "3", "all three snapshots are in the chain");
    assert_eq!(wgit(&fx.bare, &["show", &format!("{wip}:src/main.rs")]), "fn main() { /* 2 */ }");
}

#[test]
fn a_real_commit_starts_the_chain_over_on_the_new_head() {
    let Some(fx) = fixture("reset") else { return };
    let group = TestGroup::new(&["tab-a"]);
    let mut a = device(&fx, &group, "tab-a", false);
    opened(a.coord.open().unwrap());
    let head0 = wgit(&a.dir, &["rev-parse", "HEAD"]);
    write(&a.dir, "one.txt", "1\n");
    let s1 = a.coord.snapshot_now().unwrap().unwrap();
    write(&a.dir, "two.txt", "2\n");
    let s2 = a.coord.snapshot_now().unwrap().unwrap();
    let parents = |id: &str| wgit(&fx.bare, &["rev-list", "--parents", "-n1", id]);
    assert!(parents(&s1.commit.to_hex()).contains(&head0));
    assert!(parents(&s2.commit.to_hex()).contains(&s1.commit.to_hex()));

    // The user commits what they have and pushes it (the session remote needs HEAD's objects).
    wgit(&a.dir, &["add", "-A"]);
    wgit(&a.dir, &["commit", "-q", "-m", "real commit"]);
    wgit(&a.dir, &["push", "-q", "origin", "main"]);
    let head1 = wgit(&a.dir, &["rev-parse", "HEAD"]);
    write(&a.dir, "three.txt", "3\n");
    let s3 = a.coord.snapshot_now().unwrap().unwrap();
    assert_eq!(s3.changed, 1, "only the file after the commit differs from the new HEAD");
    let p = parents(&s3.commit.to_hex());
    assert!(p.contains(&head1) && !p.contains(&s2.commit.to_hex()), "the chain restarts on the new HEAD: {p}");
}

#[test]
fn without_a_connection_the_device_works_on_a_fork() {
    let Some(fx) = fixture("offline-fork") else { return };
    let group = TestGroup::new(&["tab-a"]);
    let mut a = device(&fx, &group, "tab-a", false);
    a.up.store(false, Ordering::SeqCst);
    assert!(matches!(a.coord.open().unwrap(), OpenOutcome::Unreachable(_)));
    assert_eq!(a.coord.status().state, LeaseState::Released);
    let branch = a.coord.open_fork().unwrap();
    assert_eq!(branch, "fork/tab-a-2026-11-30");
    assert_eq!(a.coord.status().state, LeaseState::Forked);

    write(&a.dir, "offline.txt", "made offline\n");
    a.coord.record_edit("src/lib.rs", b"pub fn lib() { /* fork */ }\n".to_vec()).unwrap();
    a.coord.snapshot_now().unwrap().unwrap();
    assert!(a.coord.status().unpushed);
    a.up.store(true, Ordering::SeqCst);
    a.clock.advance(5_000);
    a.coord.tick();
    assert!(!a.coord.status().unpushed);
    assert_eq!(wgit(&fx.bare, &["show", "refs/heads/fork/tab-a-2026-11-30:offline.txt"]), "made offline");
    // No lease and no wip ref were written.
    let taco = wgit(&fx.bare, &["for-each-ref", "refs/taco"]);
    assert_eq!(taco, "", "a fork writes only its branch");
}

#[test]
fn a_lease_of_a_removed_device_does_not_hold() {
    let Some(fx) = fixture("removed") else { return };
    let group = TestGroup::new(&["tab-a", "tab-b"]);
    let mut a = device(&fx, &group, "tab-a", false);
    let mut b = device(&fx, &group, "tab-b", false);
    opened(a.coord.open().unwrap());
    group.remove("tab-a");
    // The lease document of a removed device fails verification and is ignored: B just opens.
    opened(b.coord.open().unwrap());
    assert_eq!(b.coord.status().generation, 1, "an ignored lease counts as no lease");
}

#[test]
fn documents_of_a_removed_device_are_ignored_on_restore() {
    let Some(fx) = fixture("removed-restore") else { return };
    let group = TestGroup::new(&["tab-a", "tab-b"]);
    let mut a = device(&fx, &group, "tab-a", false);
    opened(a.coord.open().unwrap());
    write(&a.dir, "x.txt", "x\n");
    a.coord.snapshot_now().unwrap().unwrap();
    a.coord.release().unwrap();
    // The device list no longer holds A: its snapshot and session fail verification, so B
    // restores nothing and does not trust A's files.
    group.remove("tab-a");
    let mut b = device(&fx, &group, "tab-b", false);
    let restored = opened(b.coord.open().unwrap());
    assert_eq!(restored.snapshot, None);
    assert_eq!(read(&b.dir, "x.txt"), None);
    assert!(events(&b).iter().any(|e| matches!(e, StatusEvent::Warning(m) if m.contains("no valid signature"))));
}

#[test]
fn others_writing_to_the_repository_are_detected() {
    let Some(fx) = fixture("writers") else { return };
    let dir = clone_device(&fx, "tab-a");
    let repo = LocalRepo::open(&dir).unwrap();
    assert!(!repo.detect_writers(&[], 100).unwrap().has_others(), "the seed commit is by the same user");

    write(&dir, "other.txt", "by someone else\n");
    wgit(&dir, &["add", "-A"]);
    wgit(&dir, &["-c", "user.email=other@example.invalid", "-c", "user.name=Other", "commit", "-q", "-m", "other"]);
    let report = repo.detect_writers(&[], 100).unwrap();
    assert_eq!(report.own, 1);
    assert_eq!(report.others.get("other@example.invalid"), Some(&1));

    let remotes =
        SessionRemotes { project: RemoteSpec::http(fx.url.clone(), Auth::None), private: None, prefer_private: false };
    assert!(matches!(remotes.choose(&report), Err(SessionError::PrivateRepoRequired { .. })));
    let with_private = SessionRemotes {
        private: Some(RemoteSpec::http("https://example.invalid/me/sessions.git", Auth::None)),
        ..remotes
    };
    let (placement, spec) = with_private.choose(&report).unwrap();
    assert_eq!(placement, Placement::Private);
    assert!(spec.url.contains("sessions.git"));
}
