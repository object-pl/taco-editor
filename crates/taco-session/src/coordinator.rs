//! The coordinator the UI calls (Mediator, spec 13). It owns the session of one repository on one
//! device: it keeps the unsaved buffers, takes snapshots by the policy, writes them to the
//! session store together with the lease, and hands the session over to another device.
//!
//! Everything here is synchronous. The methods that touch the network block, so the app runs the
//! coordinator on its own worker thread and sends it the calls of the UI. The UI learns what
//! happened from [`Coordinator::changes_since`], a versioned log, not from callbacks.
//!
//! # Writes
//!
//! A snapshot reaches the remote in one atomic conditional push: the lease ref (checked against
//! the value this device wrote last), the `wip` ref and the `session` ref. The push is judged as
//! a whole. A refusal because the lease ref changed means another device took the session: this
//! device turns read-only and saves its work on a `fork/<device>-<date>` branch. A failure of the
//! connection leaves the snapshot in the queue; the next `tick` retries.
//!
//! # Limits
//!
//! The commit that a snapshot points to as its parent (`HEAD`) must exist on the session remote,
//! or the server refuses the push for missing objects. With the session in the project
//! repository that holds once `HEAD` is pushed. A private session repository has to be a fork
//! that carries the history, or `HEAD` must be pushed to it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path};
use std::sync::Arc;

use crate::clock::{Clock, date_of};
use crate::crypto::{DeviceId, GroupCrypto};
use crate::git::{GitSessionStore, Object, ObjectId, build_commit, parse_commit, parse_tree};
use crate::lease::{LeaseDoc, LeaseEvent, LeaseRead};
use crate::local::Head;
use crate::policy::{IdleDebounce, LifecycleEvent, SnapshotPolicy};
use crate::session_doc::{self, ObjectMap, SessionPayload, UiState, object_map};
use crate::snapshot::{Capturer, DEFAULT_MAX_FILE_SIZE, signed_message, verify_commit};
use crate::status::{BusyInfo, Changes, Status, StatusEvent, StatusLog};
use crate::{LeaseState, RefUpdate, SessionError, StoreError};

/// Settings of one session.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The working tree of the project.
    pub workdir: std::path::PathBuf,
    /// A file larger than this is not part of a snapshot.
    pub max_file_size: u64,
    /// How long `tick` waits before it retries a push that failed for lack of a connection.
    pub retry_interval_ms: u64,
    /// How many events the status log keeps.
    pub log_capacity: usize,
}

impl Settings {
    pub fn new(workdir: impl Into<std::path::PathBuf>) -> Self {
        Self {
            workdir: workdir.into(),
            max_file_size: DEFAULT_MAX_FILE_SIZE,
            retry_interval_ms: 5_000,
            log_capacity: 1_000,
        }
    }
}

/// The result of `open` and `take_over`.
#[derive(Debug)]
pub enum OpenOutcome {
    /// The lease is this device's. The state of the session was restored.
    Opened(Box<RestoredSession>),
    /// Another device holds the session. Nothing changed. The user waits (calls `open` again
    /// later) or takes over (`take_over`), or works on a fork (`open_fork`).
    Busy(BusyInfo),
    /// The remote cannot be reached, so the lease cannot be taken. `open_fork` continues
    /// without it.
    Unreachable(String),
}

/// What `open` brought back from the session.
#[derive(Debug, Default, PartialEq)]
pub struct RestoredSession {
    /// The snapshot the state comes from. `None` when the session was empty.
    pub snapshot: Option<ObjectId>,
    pub ui: Option<UiState>,
    /// Files written to the working tree.
    pub written: Vec<String>,
    /// Files removed from the working tree.
    pub deleted: Vec<String>,
    /// Unsaved buffers: path to content. The UI opens them as modified.
    pub buffers: BTreeMap<String, Vec<u8>>,
    /// Paths where the working tree here differs from `HEAD`, so the restored content was not
    /// written to disk. It is in `buffers` instead.
    pub conflicts: Vec<String>,
}

/// A snapshot as the caller sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub commit: ObjectId,
    pub time: i64,
    /// Files that differ from `HEAD`.
    pub changed: usize,
}

struct Own {
    /// What the lease ref holds: the commit this device wrote last.
    value: ObjectId,
    doc: LeaseDoc,
}

struct Latest {
    commit: ObjectId,
    tree: ObjectId,
    time: i64,
}

struct Fork {
    ref_name: String,
    /// The value of the branch on the remote, `None` before the first push.
    tip: Option<ObjectId>,
}

enum Resolution {
    Retry,
    Cut,
}

/// The dependencies of a coordinator, passed in explicitly (no globals).
pub struct Coordinator {
    store: Box<dyn GitSessionStore + Send>,
    crypto: Arc<dyn GroupCrypto>,
    clock: Arc<dyn Clock>,
    policy: Box<dyn SnapshotPolicy>,
    settings: Settings,
    capturer: Capturer,

    state: LeaseState,
    own: Option<Own>,
    /// The lease document seen when `open` answered `Busy`.
    observed: Option<LeaseRead>,
    busy: Option<BusyInfo>,

    buffers: BTreeMap<String, Vec<u8>>,
    ui: Option<UiState>,
    ui_dirty: bool,

    latest: Option<Latest>,
    /// The commit the next snapshot goes on, and the `HEAD` the chain started from.
    chain_tip: Option<ObjectId>,
    chain_base: Option<ObjectId>,
    snapshot_unpushed: bool,
    /// Objects the remote may not have yet.
    pending: HashMap<ObjectId, Object>,
    /// Objects the remote has.
    known: HashSet<ObjectId>,
    /// Values of the refs this device writes, as last seen on the remote.
    known_refs: HashMap<String, Option<ObjectId>>,

    fork: Option<Fork>,
    fork_unsaved: bool,

    online: bool,
    next_retry_ms: u64,
    warned: HashSet<String>,
    log: StatusLog,
}

fn unavailable(e: &SessionError) -> bool {
    matches!(e, SessionError::Store(StoreError::Unavailable(_)))
}

impl Coordinator {
    /// A coordinator for the repository at `settings.workdir`. The session is not open yet.
    pub fn new(
        store: Box<dyn GitSessionStore + Send>,
        crypto: Arc<dyn GroupCrypto>,
        clock: Arc<dyn Clock>,
        settings: Settings,
    ) -> Result<Self, SessionError> {
        let capturer = Capturer::open(&settings.workdir, settings.max_file_size)?;
        Ok(Self {
            store,
            crypto,
            clock,
            policy: Box::new(IdleDebounce::default()),
            log: StatusLog::new(settings.log_capacity),
            settings,
            capturer,
            state: LeaseState::Released,
            own: None,
            observed: None,
            busy: None,
            buffers: BTreeMap::new(),
            ui: None,
            ui_dirty: false,
            latest: None,
            chain_tip: None,
            chain_base: None,
            snapshot_unpushed: false,
            pending: HashMap::new(),
            known: HashSet::new(),
            known_refs: HashMap::new(),
            fork: None,
            fork_unsaved: false,
            online: true,
            next_retry_ms: 0,
            warned: HashSet::new(),
        })
    }

    /// Replaces the snapshot policy (the default is [`IdleDebounce`], 1.5 s).
    pub fn with_policy(mut self, policy: Box<dyn SnapshotPolicy>) -> Self {
        self.policy = policy;
        self
    }

    // ----- observation -------------------------------------------------------------------

    pub fn status(&self) -> Status {
        Status {
            state: self.state,
            generation: self.own.as_ref().map(|o| o.doc.generation).unwrap_or(0),
            read_only: self.state.is_read_only() || self.state == LeaseState::Released,
            last_snapshot: self.latest.as_ref().map(|l| l.commit),
            unpushed: self.snapshot_unpushed || self.ui_dirty || self.fork_unsaved,
            online: self.online,
            fork_branch: self.fork.as_ref().map(|f| f.ref_name.trim_start_matches("refs/heads/").to_string()),
            busy: self.busy.clone(),
            version: self.log.version(),
        }
    }

    /// Events after `version`. Start with 0 and pass `Changes::version` next time.
    pub fn changes_since(&self, version: u64) -> Changes {
        self.log.since(version)
    }

    /// The unsaved buffers the coordinator knows about.
    pub fn buffers(&self) -> &BTreeMap<String, Vec<u8>> {
        &self.buffers
    }

    // ----- refs --------------------------------------------------------------------------

    fn lease_ref(&self) -> String {
        format!("refs/taco/{}/lease", self.crypto.group())
    }

    fn session_ref(&self) -> String {
        format!("refs/taco/{}/session", self.crypto.group())
    }

    fn wip_ref(&self, head: &Head) -> String {
        format!("refs/taco/{}/wip/{}", self.crypto.group(), head.branch.as_deref().unwrap_or("detached"))
    }

    fn me(&self) -> &DeviceId {
        self.crypto.device()
    }

    fn set_state(&mut self, event: LeaseEvent) -> Result<(), SessionError> {
        let next = self.state.on(event).ok_or(SessionError::ReadOnly(self.state))?;
        if next != self.state {
            self.state = next;
            self.log.push(StatusEvent::Lease(next));
        }
        Ok(())
    }

    /// The value of a ref as the remote has it. Remembered after the first read.
    fn expected(&mut self, name: &str) -> Result<Option<ObjectId>, SessionError> {
        if let Some(v) = self.known_refs.get(name) {
            return Ok(*v);
        }
        let v = self.store.read(name)?.and_then(|b| ObjectId::from_bytes(&b));
        self.known_refs.insert(name.to_string(), v);
        Ok(v)
    }

    fn refresh_ref(&mut self, name: &str) -> Result<(), SessionError> {
        self.known_refs.remove(name);
        self.expected(name).map(|_| ())
    }

    fn read_lease(&self) -> Result<LeaseRead, SessionError> {
        let name = self.lease_ref();
        let Some(value) = self.store.read(&name)?.and_then(|b| ObjectId::from_bytes(&b)) else {
            return Ok(LeaseRead { value: None, doc: None });
        };
        let fetched = self.store.fetch(std::slice::from_ref(&name), &[])?;
        let tip = fetched.tip(&name).unwrap_or(value);
        let doc = LeaseDoc::from_commit(self.crypto.as_ref(), &object_map(fetched.objects), tip);
        Ok(LeaseRead { value: Some(tip), doc })
    }

    fn busy_info(doc: &LeaseDoc) -> BusyInfo {
        BusyInfo {
            holder: doc.holder(),
            generation: doc.generation,
            last_seen: doc.time,
            last_snapshot: doc.last_snapshot,
        }
    }

    // ----- opening and handover ----------------------------------------------------------

    /// Opens the session: takes the lease if it is free (or already this device's) and restores
    /// the state. If another device holds it, answers `Busy` and changes nothing.
    pub fn open(&mut self) -> Result<OpenOutcome, SessionError> {
        if self.state == LeaseState::Held {
            return Ok(OpenOutcome::Opened(Box::default()));
        }
        if self.state == LeaseState::Cut {
            return Err(SessionError::ReadOnly(self.state));
        }
        let read = match self.read_lease() {
            Ok(r) => r,
            Err(SessionError::Store(StoreError::Unavailable(m))) => return Ok(OpenOutcome::Unreachable(m)),
            Err(e) => return Err(e),
        };
        self.acquire(read, false)
    }

    /// Takes the lease from the device that holds it. The generation goes up by one, so the
    /// old holder is cut at its next write. Call after `open` answered `Busy`. If the lease
    /// changed since, the answer is `Busy` again with the new holder.
    pub fn take_over(&mut self) -> Result<OpenOutcome, SessionError> {
        if self.state == LeaseState::Cut {
            return Err(SessionError::ReadOnly(self.state));
        }
        let seen = self.observed.clone().ok_or(SessionError::NotBusy)?;
        let read = match self.read_lease() {
            Ok(r) => r,
            Err(SessionError::Store(StoreError::Unavailable(m))) => return Ok(OpenOutcome::Unreachable(m)),
            Err(e) => return Err(e),
        };
        // The holder renews the lease with every snapshot, so the ref moves while the user decides.
        // Only another holder or generation (someone took it, or it was released and taken again)
        // makes the choice stale.
        let same_holder = match (&read.doc, &seen.doc) {
            (Some(now), Some(then)) => now.holder() == then.holder() && now.generation == then.generation,
            _ => false,
        };
        if read.value != seen.value && !read.is_free() && !same_holder {
            return self.acquire(read, false);
        }
        self.acquire(read, true)
    }

    fn acquire(&mut self, mut read: LeaseRead, force: bool) -> Result<OpenOutcome, SessionError> {
        for _ in 0..3 {
            if let Some(doc) = read.doc.as_ref().filter(|d| d.held && d.holder() != *self.me())
                && !force
            {
                let info = Self::busy_info(doc);
                self.observed = Some(read.clone());
                self.busy = Some(info.clone());
                self.log.push(StatusEvent::Busy(info.clone()));
                return Ok(OpenOutcome::Busy(info));
            }
            let generation = read.doc.as_ref().map(|d| d.generation).unwrap_or(0) + 1;
            let now = self.clock.now_secs();
            let doc = LeaseDoc::new(self.crypto.as_ref(), generation, 1, now, true, None);
            let commit = doc.to_commit();
            let name = self.lease_ref();
            let update = match read.value {
                Some(v) => RefUpdate::update(&name, v.to_vec(), commit.commit.to_vec()),
                None => RefUpdate::create(&name, commit.commit.to_vec()),
            };
            self.store.clear_staged();
            self.store.stage(&commit.objects)?;
            match self.store.write(&[update]) {
                Ok(()) => {
                    self.known_refs.insert(name, Some(commit.commit));
                    self.own = Some(Own { value: commit.commit, doc });
                    self.observed = None;
                    self.busy = None;
                    self.online = true;
                    self.set_state(LeaseEvent::Acquire)?;
                    self.log.push(StatusEvent::Opened { generation });
                    let restored = self.restore()?;
                    return Ok(OpenOutcome::Opened(Box::new(restored)));
                }
                Err(StoreError::Conflict(_)) => {
                    // Another device wrote the lease between the read and the write.
                    read = match self.read_lease() {
                        Ok(r) => r,
                        Err(SessionError::Store(StoreError::Unavailable(m))) => return Ok(OpenOutcome::Unreachable(m)),
                        Err(e) => return Err(e),
                    };
                }
                Err(StoreError::Unavailable(m)) => {
                    self.set_offline(&m);
                    return Ok(OpenOutcome::Unreachable(m));
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(StoreError::Conflict(self.lease_ref()).into())
    }

    /// Continues without the lease, on a `fork/<device>-<date>` branch that starts at the last
    /// known snapshot. For a device that cannot take the lease (no connection, or the session
    /// is active elsewhere and the user does not want to take it). Snapshots then go to the
    /// branch, and the branch is created with the first one that can be pushed.
    pub fn open_fork(&mut self) -> Result<String, SessionError> {
        self.set_state(LeaseEvent::StartFork)?;
        let head = self.capturer.repo().head()?;
        let wip = self.wip_ref(&head);
        // The last known snapshot: from this session's earlier reads, or from the remote if
        // it answers. Without either, the fork starts at HEAD.
        let base = self.expected(&wip).unwrap_or(None).or(head.commit);
        let ref_name = self.fork_ref_name(0);
        self.fork = Some(Fork { ref_name: ref_name.clone(), tip: None });
        self.chain_tip = base;
        self.chain_base = head.commit;
        self.busy = None;
        self.log.push(StatusEvent::ForkSaved { branch: ref_name.trim_start_matches("refs/heads/").to_string() });
        Ok(ref_name.trim_start_matches("refs/heads/").to_string())
    }

    fn fork_ref_name(&self, attempt: u32) -> String {
        let suffix = if attempt == 0 { String::new() } else { format!("-{}", attempt + 1) };
        format!("refs/heads/fork/{}-{}{suffix}", self.me().short(), date_of(self.clock.now_secs()))
    }

    // ----- restoring ---------------------------------------------------------------------

    fn restore(&mut self) -> Result<RestoredSession, SessionError> {
        let head = self.capturer.repo().head()?;
        let wip_ref = self.wip_ref(&head);
        let session_ref = self.session_ref();
        self.known_refs.remove(&wip_ref);
        self.known_refs.remove(&session_ref);
        let wip = self.expected(&wip_ref)?;
        let session = self.expected(&session_ref)?;
        let mut refs = Vec::new();
        if wip.is_some() {
            refs.push(wip_ref.clone());
        }
        if session.is_some() {
            refs.push(session_ref.clone());
        }
        if refs.is_empty() {
            self.reset_chain(&head);
            return Ok(RestoredSession::default());
        }
        let have: Vec<ObjectId> = head.commit.into_iter().collect();
        let fetched = self.store.fetch(&refs, &have)?;
        // The store fetches the tips as of its own list of refs, which can be newer than the
        // values read above (the other device went on writing); the decision uses the fetched ones.
        let wip = fetched.tip(&wip_ref).or(wip);
        let session = fetched.tip(&session_ref).or(session);
        self.known.extend(fetched.objects.iter().map(Object::id));
        let objects: ObjectMap = object_map(fetched.objects);

        let head_tree = match head.commit {
            Some(c) => Some(self.capturer.repo().tree_of(c)?),
            None => None,
        };
        let head_flat = self.capturer.head_flat(&head)?.clone();
        let opened = session.and_then(|tip| session_doc::open(self.crypto.as_ref(), &objects, tip));
        let lookup = |id: ObjectId| objects.get(&id).cloned().or_else(|| self.capturer.repo().read(id));

        // The snapshot: the one the session document names, else the tip of the chain.
        let named = opened.as_ref().and_then(|o| o.payload.snapshot.as_deref()).and_then(ObjectId::from_hex);
        let snapshot = [named, wip].into_iter().flatten().find(|id| lookup(*id).is_some());
        let mut restored = RestoredSession::default();
        let Some(snapshot) = snapshot else {
            self.reset_chain(&head);
            return Ok(restored);
        };
        let commit_obj = lookup(snapshot).expect("found above");
        if verify_commit(self.crypto.as_ref(), &commit_obj).is_none() {
            self.log.push(StatusEvent::Warning(format!("snapshot {snapshot} has no valid signature and was ignored")));
            self.reset_chain(&head);
            return Ok(restored);
        }
        let info = parse_commit(&commit_obj.data).map_err(|e| SessionError::Local(e.to_string()))?;

        let mut changes = BTreeMap::new();
        diff_trees(&lookup, Some(info.tree), head_tree, "", &mut changes)?;
        let unsaved: HashSet<&str> =
            opened.as_ref().map(|o| o.payload.unsaved.iter().map(String::as_str).collect()).unwrap_or_default();

        let workdir = self.settings.workdir.clone();
        let mut buffers = BTreeMap::new();
        for (path, change) in changes {
            if !safe_path(&path) {
                self.log.push(StatusEvent::Warning(format!("path {path:?} in the snapshot was skipped")));
                continue;
            }
            let data = match change {
                Some((mode, id)) => {
                    if mode == 0o120000 || mode == 0o160000 {
                        continue;
                    }
                    Some((
                        mode,
                        id,
                        lookup(id).ok_or_else(|| SessionError::Local(format!("blob {id} is missing")))?.data,
                    ))
                }
                None => None,
            };
            if unsaved.contains(path.as_str()) {
                if let Some((_, _, bytes)) = data {
                    buffers.insert(path, bytes);
                }
                continue;
            }
            let desired = data.as_ref().map(|(_, id, _)| *id);
            let current = self.capturer.repo().disk_id(&path);
            if current == desired {
                continue;
            }
            let head_id = head_flat.files.get(&path).map(|(_, id)| *id);
            if current == head_id {
                let target = workdir.join(&path);
                match data {
                    Some((_, _, bytes)) => {
                        if let Some(dir) = target.parent() {
                            std::fs::create_dir_all(dir).map_err(|e| SessionError::Local(e.to_string()))?;
                        }
                        std::fs::write(&target, self.capturer.repo().to_worktree(bytes))
                            .map_err(|e| SessionError::Local(e.to_string()))?;
                        restored.written.push(path);
                    }
                    None => {
                        std::fs::remove_file(&target).map_err(|e| SessionError::Local(e.to_string()))?;
                        restored.deleted.push(path);
                    }
                }
            } else {
                // This device has its own change to the file. The restored content does not
                // overwrite it; the UI gets it as a buffer to compare.
                if let Some((_, _, bytes)) = data {
                    buffers.insert(path.clone(), bytes);
                }
                restored.conflicts.push(path);
            }
        }
        for c in &restored.conflicts {
            self.log.push(StatusEvent::Warning(format!(
                "{c}: this device has its own change, the session's version is a buffer"
            )));
        }

        self.latest = Some(Latest { commit: snapshot, tree: info.tree, time: self.clock.now_secs() });
        self.chain_tip = Some(snapshot);
        self.chain_base = head.commit;
        self.snapshot_unpushed = false;
        self.pending.clear();
        self.ui = opened.as_ref().map(|o| o.payload.ui.clone());
        self.ui_dirty = false;
        self.buffers = buffers.clone();
        restored.snapshot = Some(snapshot);
        restored.ui = self.ui.clone();
        restored.buffers = buffers;
        Ok(restored)
    }

    fn reset_chain(&mut self, head: &Head) {
        self.latest = None;
        self.chain_tip = None;
        self.chain_base = head.commit;
        self.snapshot_unpushed = false;
    }

    // ----- recording edits ---------------------------------------------------------------

    fn writable(&self) -> Result<(), SessionError> {
        match self.state {
            LeaseState::Held | LeaseState::Forked => Ok(()),
            LeaseState::Released => Err(SessionError::NotOpen),
            LeaseState::Cut => Err(SessionError::ReadOnly(self.state)),
        }
    }

    /// An unsaved buffer changed. `path` is relative to the working tree, with `/`.
    pub fn record_edit(&mut self, path: &str, content: Vec<u8>) -> Result<(), SessionError> {
        self.writable()?;
        self.buffers.insert(path.to_string(), content);
        self.policy.on_edit(self.clock.now_ms());
        Ok(())
    }

    /// The buffer was saved: the disk holds its content now.
    pub fn buffer_saved(&mut self, path: &str) -> Result<(), SessionError> {
        self.writable()?;
        self.buffers.remove(path);
        self.policy.on_edit(self.clock.now_ms());
        Ok(())
    }

    /// The UI state changed (tabs, layout, cursors, selections, scroll, folds).
    pub fn set_ui_state(&mut self, ui: UiState) -> Result<(), SessionError> {
        self.writable()?;
        self.ui = Some(ui);
        // The session document is written with the lease; a fork branch has neither, so the UI
        // state waits for nothing there.
        self.ui_dirty = self.state == LeaseState::Held;
        self.policy.on_edit(self.clock.now_ms());
        Ok(())
    }

    /// A platform event. Takes a snapshot when the policy asks for one. Does nothing when the
    /// session is not open.
    pub fn notify(&mut self, event: LifecycleEvent) -> Result<(), SessionError> {
        if self.writable().is_err() {
            return Ok(());
        }
        if self.policy.on_event(event, self.clock.now_ms()) {
            self.snapshot_now()?;
        }
        Ok(())
    }

    /// The UI's heartbeat, a few times a second. Takes a snapshot when the policy says it is
    /// due, and retries a queued push when the retry interval has passed. Errors go to the log.
    pub fn tick(&mut self) {
        let now = self.clock.now_ms();
        let result = if self.writable().is_ok() && self.policy.due(now) {
            self.snapshot_now().map(|_| ())
        } else if (self.snapshot_unpushed || self.ui_dirty || self.fork_unsaved) && now >= self.next_retry_ms {
            self.flush()
        } else {
            Ok(())
        };
        if let Err(e) = result
            && !matches!(e, SessionError::ReadOnly(_))
        {
            self.log.push(StatusEvent::Warning(e.to_string()));
        }
    }

    // ----- snapshots ---------------------------------------------------------------------

    /// Takes a snapshot now and tries to push it. A failed connection is not an error: the
    /// snapshot waits in the queue. `None` when nothing changed since the last snapshot.
    pub fn snapshot_now(&mut self) -> Result<Option<SnapshotInfo>, SessionError> {
        self.writable()?;
        let taken = self.capture(false)?;
        self.flush()?;
        Ok(taken)
    }

    /// Builds the snapshot commit from the working tree and the buffers. Does not touch the
    /// network. With `force`, a snapshot is made even if the tree equals the last one.
    fn capture(&mut self, force: bool) -> Result<Option<SnapshotInfo>, SessionError> {
        let prepared = self.capturer.prepare(&self.buffers, &self.known)?;
        for path in &prepared.skipped {
            if self.warned.insert(path.clone()) {
                self.log
                    .push(StatusEvent::Warning(format!("{path} is larger than the limit and is not in the snapshot")));
            }
        }
        // A real commit of the user moves HEAD and starts the chain over (spec 6.1). A fork
        // keeps its own chain.
        if self.state != LeaseState::Forked && self.chain_base != prepared.head.commit {
            self.latest = None;
            self.chain_tip = None;
            self.chain_base = prepared.head.commit;
        }
        let same = match &self.latest {
            Some(l) => l.tree == prepared.tree,
            None => prepared.changed == 0,
        };
        self.policy.taken();
        if same && !force {
            return Ok(None);
        }
        let parent = self.chain_tip.or(prepared.head.commit);
        let parents: Vec<ObjectId> = parent.into_iter().collect();
        let now = self.clock.now_secs();
        let message = signed_message(self.crypto.as_ref(), prepared.tree, &parents, now);
        let commit = build_commit(prepared.tree, &parents, &message, now);
        let id = commit.id();
        for o in prepared.objects.into_iter().chain([commit]) {
            self.pending.insert(o.id(), o);
        }
        self.latest = Some(Latest { commit: id, tree: prepared.tree, time: now });
        self.chain_tip = Some(id);
        self.snapshot_unpushed = true;
        self.log.push(StatusEvent::SnapshotTaken { commit: id, changed: prepared.changed });
        Ok(Some(SnapshotInfo { commit: id, time: now, changed: prepared.changed }))
    }

    fn set_offline(&mut self, reason: &str) {
        self.next_retry_ms = self.clock.now_ms() + self.settings.retry_interval_ms;
        if self.online {
            self.online = false;
        }
        self.log.push(StatusEvent::Queued { reason: reason.to_string() });
    }

    /// Writes what is waiting. A connection failure queues it (`Ok`); a lost lease makes the
    /// device read-only and saves a fork.
    fn flush(&mut self) -> Result<(), SessionError> {
        match self.state {
            LeaseState::Held => self.flush_held(false),
            LeaseState::Forked => self.flush_fork(),
            LeaseState::Cut if self.fork_unsaved => match self.save_fork() {
                Err(e) if unavailable(&e) => {
                    self.set_offline("saving the fork");
                    Ok(())
                }
                other => other,
            },
            _ => Ok(()),
        }
    }

    fn unsaved_paths(&self) -> Vec<String> {
        self.buffers
            .iter()
            .filter(|(p, data)| {
                self.capturer.repo().disk_id(p) != Some(Object::new(crate::git::Kind::Blob, (*data).clone()).id())
            })
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// The write of a snapshot with the lease, and with the session document: one atomic
    /// conditional push, judged as a whole.
    fn flush_held(&mut self, release: bool) -> Result<(), SessionError> {
        if !release && !self.snapshot_unpushed && !self.ui_dirty {
            return Ok(());
        }
        for attempt in 0..2 {
            match self.try_flush_held(release) {
                Ok(()) => return Ok(()),
                Err(SessionError::Store(StoreError::Unavailable(m))) => {
                    self.set_offline(&m);
                    return if release { Err(StoreError::Unavailable(m).into()) } else { Ok(()) };
                }
                Err(SessionError::Store(StoreError::Conflict(name))) if attempt == 0 => {
                    match self.resolve_conflict(&name) {
                        Ok(Resolution::Retry) => continue,
                        Ok(Resolution::Cut) => return Err(SessionError::ReadOnly(LeaseState::Cut)),
                        Err(e) if unavailable(&e) => {
                            self.set_offline("connection lost while checking the lease");
                            return if release { Err(e) } else { Ok(()) };
                        }
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn try_flush_held(&mut self, release: bool) -> Result<(), SessionError> {
        let now = self.clock.now_secs();
        let own = self.own.as_ref().ok_or(SessionError::NotOpen)?;
        let (own_value, own_doc) = (own.value, own.doc.clone());
        let head = self.capturer.repo().head()?;
        let wip_ref = self.wip_ref(&head);
        let session_ref = self.session_ref();
        let lease_ref = self.lease_ref();

        let last_snapshot = self.latest.as_ref().map(|l| l.time).or(own_doc.last_snapshot);
        let lease =
            LeaseDoc::new(self.crypto.as_ref(), own_doc.generation, own_doc.serial + 1, now, !release, last_snapshot);
        let lease_commit = lease.to_commit();

        let mut objects: Vec<Object> = self.pending.values().cloned().collect();
        objects.extend(lease_commit.objects.iter().cloned());
        let mut updates = vec![RefUpdate::update(&lease_ref, own_value.to_vec(), lease_commit.commit.to_vec())];

        let mut new_wip = None;
        if self.snapshot_unpushed
            && let Some(commit) = self.latest.as_ref().map(|l| l.commit)
        {
            let expected = self.expected(&wip_ref)?;
            updates.push(ref_update(&wip_ref, expected, commit));
            new_wip = Some(commit);
        }
        let payload = SessionPayload {
            v: session_doc::FORMAT_VERSION,
            snapshot: self.latest.as_ref().map(|l| l.commit.to_hex()),
            branch: head.branch.clone().unwrap_or_else(|| "detached".into()),
            unsaved: self.unsaved_paths(),
            ui: self.ui.clone().unwrap_or_default(),
        };
        let session = session_doc::seal(self.crypto.as_ref(), &payload, own_doc.generation, now)?;
        let expected_session = self.expected(&session_ref)?;
        updates.push(ref_update(&session_ref, expected_session, session.commit));
        objects.extend(session.objects.iter().cloned());

        self.store.clear_staged();
        self.store.stage(&objects)?;
        self.store.write(&updates)?;

        // The whole write went through.
        self.known.extend(objects.iter().map(Object::id));
        self.pending.clear();
        self.snapshot_unpushed = false;
        self.ui_dirty = false;
        self.online = true;
        self.known_refs.insert(session_ref, Some(session.commit));
        if let Some(c) = new_wip {
            self.known_refs.insert(wip_ref, Some(c));
            self.log.push(StatusEvent::Pushed { commit: c });
        }
        self.known_refs.insert(lease_ref, Some(lease_commit.commit));
        self.own = Some(Own { value: lease_commit.commit, doc: lease });
        if release {
            self.set_state(LeaseEvent::Release)?;
            self.log.push(StatusEvent::Released);
        }
        Ok(())
    }

    /// A conditional write was refused. If the lease is still this device's, the refusal was
    /// about another ref or a lost answer, and the write is tried again with fresh values. If
    /// not, another device holds the session: this device is cut.
    fn resolve_conflict(&mut self, name: &str) -> Result<Resolution, SessionError> {
        let read = self.read_lease()?;
        let own_gen = self.own.as_ref().map(|o| o.doc.generation);
        if let (Some(doc), Some(value)) = (&read.doc, read.value)
            && doc.holder() == *self.me()
            && Some(doc.generation) == own_gen
            && doc.held
        {
            self.own = Some(Own { value, doc: doc.clone() });
            self.known_refs.insert(self.lease_ref(), Some(value));
            if name != self.lease_ref() {
                self.refresh_ref(name)?;
            }
            return Ok(Resolution::Retry);
        }
        let (by, generation) = match &read.doc {
            Some(d) => (d.holder(), d.generation),
            None => (DeviceId("unknown".into()), 0),
        };
        self.set_state(LeaseEvent::Supersede)?;
        self.log.push(StatusEvent::Cut { by, generation });
        self.own = None;
        self.fork_unsaved = true;
        // Save the unpushed work as a branch at once. If the connection fails now, `tick` retries.
        match self.save_fork() {
            Ok(()) => {}
            Err(e) if unavailable(&e) => self.set_offline("saving the fork"),
            Err(e) => return Err(e),
        }
        Ok(Resolution::Cut)
    }

    /// The cut device saves what it has as a normal branch `fork/<device>-<date>`. The branch
    /// starts at the last snapshot this device knows (or `HEAD`) and holds one commit with the
    /// full working state, unsaved buffers included.
    fn save_fork(&mut self) -> Result<(), SessionError> {
        let head = self.capturer.repo().head()?;
        let prepared = self.capturer.prepare(&self.buffers, &self.known)?;
        let wip = self.wip_ref(&head);
        let base = self.known_refs.get(&wip).copied().flatten().or(head.commit);
        let parents: Vec<ObjectId> = base.into_iter().collect();
        let now = self.clock.now_secs();
        let message = format!("Unsaved work of device {} before it was cut off, {}\n", self.me(), date_of(now));
        let commit = build_commit(prepared.tree, &parents, &message, now);
        let id = commit.id();
        let mut objects: Vec<Object> = self.pending.values().cloned().collect();
        objects.extend(prepared.objects);
        objects.push(commit);

        for attempt in 0..9 {
            let ref_name = self.fork_ref_name(attempt);
            self.store.clear_staged();
            self.store.stage(&objects)?;
            match self.store.write(&[RefUpdate::create(&ref_name, id.to_vec())]) {
                Ok(()) => {
                    self.known.extend(objects.iter().map(Object::id));
                    self.pending.clear();
                    self.snapshot_unpushed = false;
                    self.fork_unsaved = false;
                    self.online = true;
                    self.latest = Some(Latest { commit: id, tree: prepared.tree, time: now });
                    self.chain_tip = Some(id);
                    let branch = ref_name.trim_start_matches("refs/heads/").to_string();
                    self.fork = Some(Fork { ref_name, tip: Some(id) });
                    self.set_state(LeaseEvent::ForkSaved)?;
                    self.log.push(StatusEvent::ForkSaved { branch });
                    return Ok(());
                }
                Err(StoreError::Conflict(_)) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(StoreError::Conflict("fork branch".into()).into())
    }

    /// Writes a snapshot to the fork branch. No lease is involved.
    fn flush_fork(&mut self) -> Result<(), SessionError> {
        if !self.snapshot_unpushed {
            return Ok(());
        }
        let Some(latest) = self.latest.as_ref().map(|l| l.commit) else { return Ok(()) };
        for attempt in 0..9 {
            let fork = self.fork.as_ref().ok_or(SessionError::NotOpen)?;
            let (ref_name, tip) = (fork.ref_name.clone(), fork.tip);
            let update = ref_update(&ref_name, tip, latest);
            let objects: Vec<Object> = self.pending.values().cloned().collect();
            self.store.clear_staged();
            self.store.stage(&objects)?;
            match self.store.write(&[update]) {
                Ok(()) => {
                    self.known.extend(objects.iter().map(Object::id));
                    self.pending.clear();
                    self.snapshot_unpushed = false;
                    self.online = true;
                    self.fork = Some(Fork { ref_name, tip: Some(latest) });
                    self.log.push(StatusEvent::Pushed { commit: latest });
                    return Ok(());
                }
                // The name is taken by an older fork: take the next one. Only before the first push.
                Err(StoreError::Conflict(_)) if tip.is_none() => {
                    self.fork = Some(Fork { ref_name: self.fork_ref_name(attempt + 1), tip: None });
                }
                Err(StoreError::Unavailable(m)) => {
                    self.set_offline(&m);
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(StoreError::Conflict("fork branch".into()).into())
    }

    /// Hands the lease back: takes a last snapshot, writes it with the session and the lease
    /// marked released, in one atomic push. Fails with `Unavailable` when the remote cannot be
    /// reached; the device then still holds the lease, and another device can take it over.
    pub fn release(&mut self) -> Result<(), SessionError> {
        match self.state {
            LeaseState::Held => {
                self.capture(false)?;
                self.flush_held(true)
            }
            LeaseState::Forked => {
                self.capture(false)?;
                self.flush_fork()?;
                self.set_state(LeaseEvent::Release)?;
                self.log.push(StatusEvent::Released);
                Ok(())
            }
            LeaseState::Released => Ok(()),
            LeaseState::Cut => Err(SessionError::ReadOnly(self.state)),
        }
    }
}

fn ref_update(name: &str, expected: Option<ObjectId>, new: ObjectId) -> RefUpdate {
    match expected {
        Some(old) => RefUpdate::update(name, old.to_vec(), new.to_vec()),
        None => RefUpdate::create(name, new.to_vec()),
    }
}

/// Paths from a snapshot become files on this device, so they must stay inside the working tree.
fn safe_path(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path).components().all(|c| matches!(c, Component::Normal(p) if !p.eq_ignore_ascii_case(".git")))
        && !path.contains('\\')
        && !path.contains(':')
}

type Changes2 = BTreeMap<String, Option<(u32, ObjectId)>>;

/// The paths where tree `new` differs from tree `old`: `Some` for a file that is new or changed,
/// `None` for one that is gone. Subtrees with the same id are skipped.
fn diff_trees(
    lookup: &dyn Fn(ObjectId) -> Option<Object>,
    new: Option<ObjectId>,
    old: Option<ObjectId>,
    prefix: &str,
    out: &mut Changes2,
) -> Result<(), SessionError> {
    if new == old {
        return Ok(());
    }
    let read = |id: Option<ObjectId>| -> Result<Vec<crate::git::TreeEntry>, SessionError> {
        match id {
            None => Ok(Vec::new()),
            Some(id) => {
                let obj = lookup(id).ok_or_else(|| SessionError::Local(format!("tree {id} is missing")))?;
                parse_tree(&obj.data).map_err(|e| SessionError::Local(e.to_string()))
            }
        }
    };
    let (new_entries, old_entries) = (read(new)?, read(old)?);
    let mut names: Vec<&str> = new_entries.iter().chain(old_entries.iter()).map(|e| e.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    for name in names {
        let n = new_entries.iter().find(|e| e.name == name);
        let o = old_entries.iter().find(|e| e.name == name);
        let path = if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") };
        if let (Some(n), Some(o)) = (n, o)
            && n.id == o.id
            && n.mode == o.mode
        {
            continue;
        }
        let new_dir = n.filter(|e| e.is_dir()).map(|e| e.id);
        let old_dir = o.filter(|e| e.is_dir()).map(|e| e.id);
        if new_dir.is_some() || old_dir.is_some() {
            diff_trees(lookup, new_dir, old_dir, &path, out)?;
        }
        match n {
            Some(n) if !n.is_dir() => {
                out.insert(path, Some((n.mode, n.id)));
            }
            None if o.is_some_and(|o| !o.is_dir()) => {
                out.insert(path, None);
            }
            Some(_) if o.is_some_and(|o| !o.is_dir()) => {
                // A file replaced by a directory.
                out.insert(path, None);
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{Kind, MODE_FILE, build_tree};

    fn tree_of(files: &[(&str, &str)]) -> (ObjectId, HashMap<ObjectId, Object>) {
        let mut entries = BTreeMap::new();
        let mut objects = HashMap::new();
        for (p, c) in files {
            let b = Object::new(Kind::Blob, c.as_bytes().to_vec());
            entries.insert(p.to_string(), (MODE_FILE, b.id()));
            objects.insert(b.id(), b);
        }
        let (root, trees) = build_tree(&entries).unwrap();
        for t in trees {
            objects.insert(t.id(), t);
        }
        (root, objects)
    }

    #[test]
    fn diff_finds_changed_added_and_removed_files() {
        let (old, mut objs) = tree_of(&[("a.txt", "1"), ("src/x.rs", "x"), ("src/y.rs", "y"), ("gone/f", "f")]);
        let (new, more) = tree_of(&[("a.txt", "2"), ("src/x.rs", "x"), ("src/y.rs", "y"), ("src/z.rs", "z")]);
        objs.extend(more);
        let lookup = |id: ObjectId| objs.get(&id).cloned();
        let mut out = Changes2::new();
        diff_trees(&lookup, Some(new), Some(old), "", &mut out).unwrap();
        let paths: Vec<(&str, bool)> = out.iter().map(|(p, v)| (p.as_str(), v.is_some())).collect();
        assert_eq!(paths, vec![("a.txt", true), ("gone/f", false), ("src/z.rs", true)]);
    }

    #[test]
    fn diff_against_nothing_lists_everything() {
        let (new, objs) = tree_of(&[("a", "1"), ("d/b", "2")]);
        let lookup = |id: ObjectId| objs.get(&id).cloned();
        let mut out = Changes2::new();
        diff_trees(&lookup, Some(new), None, "", &mut out).unwrap();
        assert_eq!(out.keys().map(String::as_str).collect::<Vec<_>>(), vec!["a", "d/b"]);
    }

    #[test]
    fn restored_paths_stay_inside_the_working_tree() {
        for ok in ["a", "src/main.rs", "a/b/c.txt"] {
            assert!(safe_path(ok), "{ok}");
        }
        for bad in ["", "../x", "a/../../x", "/etc/passwd", ".git/config", "a/.GIT/x", "a\\b", "C:/x"] {
            assert!(!safe_path(bad), "{bad}");
        }
    }
}
