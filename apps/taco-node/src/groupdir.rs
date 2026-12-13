//! The group directory: what one device keeps on disk about its group.
//!
//! ```text
//! device.key    the secret of this device (hex), never printed
//! group.state   the member lists signed with the recovery code, the `Add` entries signed by
//!               members and the names (public, safe to copy); written only by the process that
//!               holds group.lock (`taco_pair::writer`): the running node, else one command
//! group.lock    the lock of that process
//! group.inbox/  requests of the other processes to it
//! group.seen    when the node last heard another member
//! peers.txt     bootstrap and override: one peer per line: <device id> addr=IP:PORT [relay=URL]
//! self.addr     this device's own line for peers.txt, written by `run`
//! peers.known   where the other nodes were last reached, same lines; written by `run` and by the
//!               pairing of a new device (the introductions of the grant), read at start. Lowest
//!               priority: the peer list and peers.txt win for a device they have
//! machine.toml  optional machine settings (labels, exclusions, rules)
//! relay         optional: `public`, `none` or the URL(s) of your own relay; `run --relay` wins
//! work/         warm worktrees, one per project
//! history.txt   how long earlier tasks took, for the estimate in an announcement
//! ```
//!
//! The signed peer list in `refs/taco/<group>/peers` is the source of the addresses (see
//! `peerlist`); `peers.txt` is read as well and wins for a device that is in both.
//!
//! No file holds a secret of the group: the recovery code is shown once by `init` and stored
//! nowhere. A directory of a version before round ten holds `group.key` and a `group.state` this
//! version does not read; its group is created again.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use taco_identity::{DeviceId, DeviceKey, GroupState, RecoveryCode, RecoveryKey};
use taco_net::{Membership, PeerAddr, RelayChoice};
use taco_pair::writer::{self, Change, WriterLock};

#[derive(Debug)]
pub struct GroupDir {
    path: PathBuf,
}

/// What a group directory holds, loaded.
pub struct Loaded {
    pub device: DeviceKey,
    pub state: GroupState,
}

/// What a removal with the recovery code took out: each device with the name the group showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removed {
    pub devices: Vec<(DeviceId, String)>,
}

/// What `taco-node group remove` shows before it asks for the code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovalPlan {
    /// The device named, then the devices only it (or they) added.
    pub targets: Vec<(DeviceId, String)>,
    /// Devices added since the newest list that stay: to check that the person knows them.
    pub added_since: Vec<(DeviceId, String)>,
    /// Set when this device may not have the newest state of the group.
    pub behind: Option<String>,
    /// This device would leave with the targets (it was added only by devices that leave). It is
    /// left out of them: a device leaves the group itself, with "Leave this group".
    pub this_device_stays: bool,
}

/// A device that has not heard the group for this long warns before a removal.
pub const STALE_AFTER_SECS: u64 = 7 * 24 * 3600;

/// Every write of `group.state` by a running node. Each write takes the live state under one lock
/// and saves it, so a write never puts back a state older than one an earlier write saved. The
/// inbox is applied to the live state itself, under its write lock, inside the same lock: a list
/// that a hello brought in meanwhile is in the state the inbox changes and saves.
#[derive(Clone)]
pub struct StateWriter {
    path: PathBuf,
    membership: Membership,
    lock: Arc<Mutex<()>>,
}

impl StateWriter {
    pub fn new(path: &Path, membership: Membership) -> Self {
        Self { path: path.to_owned(), membership, lock: Arc::new(Mutex::new(())) }
    }

    /// Saves the live state and returns what it saved.
    pub fn save(&self) -> io::Result<GroupState> {
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let state = self.membership.snapshot();
        GroupDir::new(&self.path).save_state(&state)?;
        Ok(state)
    }

    /// Applies the requests of the other processes (`taco_pair::writer::process_inbox`, which saves
    /// before it answers each) to the live state. Returns the state when it changed.
    pub fn process_inbox(&self, key: &DeviceKey, now: u64) -> Option<GroupState> {
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let changed = self.membership.update(|state| writer::process_inbox(&self.path, state, key, now));
        changed.then(|| self.membership.snapshot())
    }

    /// Holds the lock: for a test that lines up the writers.
    #[cfg(test)]
    fn hold(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap()
    }
}

fn bad(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex32(text: &str) -> io::Result<[u8; 32]> {
    let text = text.trim();
    if text.len() != 64 || !text.is_ascii() {
        return Err(bad("a key file must hold 64 hex characters"));
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).map_err(|_| bad("a key file is not hex"))?;
    }
    Ok(out)
}

fn write_secret(path: &Path, secret: &[u8; 32]) -> io::Result<()> {
    fs::write(path, to_hex(secret))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl GroupDir {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// Creates a group with this device as its first member, for tests and scripts that do not
    /// need the recovery code. `taco-node init` uses [`init_with_code`](Self::init_with_code).
    pub fn init(&self, device_name: &str) -> io::Result<DeviceId> {
        self.init_with_code(device_name).map(|(id, _)| id)
    }

    /// Creates a group with this device as its first member and returns the recovery code, which
    /// the caller shows once. Nothing about the code is written.
    pub fn init_with_code(&self, device_name: &str) -> io::Result<(DeviceId, RecoveryCode)> {
        fs::create_dir_all(&self.path)?;
        if self.file("device.key").exists() {
            return Err(bad("the directory already holds a device"));
        }
        let device = DeviceKey::generate();
        let code = RecoveryCode::generate();
        let state =
            GroupState::create(&code.key(), &device, device_name, unix_now()).map_err(|e| bad(e.to_string()))?;
        write_secret(&self.file("device.key"), &device.secret_bytes())?;
        self.save_state(&state)?;
        Ok((device.id(), code))
    }

    /// Creates only a device key. The device is not in a group until the introducer enrolls it
    /// and the new `group.state` is copied here.
    pub fn new_device(&self) -> io::Result<DeviceId> {
        fs::create_dir_all(&self.path)?;
        if self.file("device.key").exists() {
            return Err(bad("the directory already holds a device"));
        }
        let device = DeviceKey::generate();
        write_secret(&self.file("device.key"), &device.secret_bytes())?;
        Ok(device.id())
    }

    /// The id of this directory's device, without loading the group.
    pub fn device_id(&self) -> io::Result<DeviceId> {
        Ok(DeviceKey::from_secret_bytes(from_hex32(&fs::read_to_string(self.file("device.key"))?)?).id())
    }

    pub fn load(&self) -> io::Result<Loaded> {
        let device = DeviceKey::from_secret_bytes(from_hex32(&fs::read_to_string(self.file("device.key"))?)?);
        let state = self.read_state()?;
        if !state.admits(&device.id()) {
            return Err(bad("this device is not an admitted member of the group in group.state"));
        }
        Ok(Loaded { device, state })
    }

    /// The group state on disk, checked.
    pub fn read_state(&self) -> io::Result<GroupState> {
        let bytes = fs::read(self.file("group.state")).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                bad("this device is not in a group yet: pair it with a device of the group (Pair a device and Join a group in the editor or the tray)")
            } else {
                e
            }
        })?;
        GroupState::from_bytes(&bytes).map_err(|e| {
            if fs::metadata(self.file("group.key")).is_ok() {
                bad("group.state is of a version before the recovery code; create the group again (docs/security.md)")
            } else {
                bad(e.to_string())
            }
        })
    }

    /// Writes `group.state` in one step. Only the holder of the writer lock calls it.
    pub fn save_state(&self, state: &GroupState) -> io::Result<()> {
        let bytes = state.to_bytes().map_err(|e| bad(e.to_string()))?;
        writer::write_atomic(&self.path, "group.state", &bytes)
    }

    /// Makes `change`: with the writer lock when no node runs on this directory, else through the
    /// node's inbox. Returns the state after it.
    pub fn change(&self, change: Change) -> io::Result<GroupState> {
        taco_pair::identity::GroupDir::new(&self.path).change(change)
    }

    /// The writer lock, for the node: held for as long as it runs.
    pub fn take_writer_lock(&self, wait: std::time::Duration) -> io::Result<WriterLock> {
        WriterLock::take_within(&self.path, wait)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "another node, the editor or the tray holds this group directory (group.lock)",
            )
        })
    }

    /// Adds a device to the group with an `Add` signed by this device's key. Any member that is not
    /// a browser can.
    pub fn enroll(&self, device: DeviceId, name: &str) -> io::Result<()> {
        self.load()?;
        self.change(Change::Add { device, name: name.to_owned(), machine: None, browser: false }).map(|_| ())
    }

    /// The devices of the group as `taco-node group list` prints them: one line each, this device
    /// marked, with the short id the panel shows and the whole id; then the removed devices, each
    /// with the date of the list that removed it.
    pub fn member_lines(&self) -> io::Result<Vec<String>> {
        let loaded = self.load()?;
        let me = loaded.device.id();
        let members = loaded.state.members().map_err(|e| bad(e.to_string()))?;
        let mut lines: Vec<String> = members
            .iter()
            .map(|d| {
                let this = if d.id == me { " (this device)" } else { "" };
                format!("{}{this}  {}  {}", d.name, d.id.short(), d.id.to_hex())
            })
            .collect();
        let removed = loaded.state.removed_devices();
        if !removed.is_empty() {
            lines.push(String::new());
            lines.push("Removed with the recovery code:".to_owned());
            for (id, at) in removed {
                lines.push(format!("  {}  {}  removed {}", id.short(), id.to_hex(), date(at)));
            }
        }
        Ok(lines)
    }

    /// The member `query` names (see `GroupState::find_member`), when it is another device than this one.
    pub fn removable(&self, query: &str) -> io::Result<taco_identity::DeviceEntry> {
        let loaded = self.load()?;
        let entry = loaded.state.find_member(query).map_err(bad)?;
        if entry.id == loaded.device.id() {
            return Err(bad("this is the device of this directory; it leaves the group (Leave this group) instead"));
        }
        Ok(entry)
    }

    /// What removing the member `query` names takes out, for the person to check before typing the
    /// code: that device, and unless `only`, its descendants (`GroupState::descendants`, docs/security.md,
    /// "Removing a device"). It also names the devices added since the newest list, which a thief
    /// may have added from a device that is not removed, and says when this device has not heard
    /// the group for a week or more, so that its list may miss newer devices.
    pub fn plan_removal(&self, query: &str, only: bool) -> io::Result<RemovalPlan> {
        let entry = self.removable(query)?;
        let me = self.device_id()?;
        let state = self.read_state()?;
        let named = |id: DeviceId| (id, state.name_of(&id).unwrap_or_else(|| id.short()));
        let mut targets = vec![(entry.id, entry.name)];
        let mut this_device_stays = false;
        if !only {
            // This device stays, and with it the devices it links to: the descendants are counted
            // with it as a root.
            this_device_stays = state.descendants(&[entry.id]).contains(&me);
            targets.extend(state.descendants_keeping(&[entry.id], &[me]).into_iter().map(named));
        }
        let added_since = state
            .added_since_list()
            .into_iter()
            .filter(|id| *id != me && !targets.iter().any(|(t, _)| t == id))
            .map(named)
            .collect();
        let now = unix_now();
        let behind = match self.last_seen() {
            None => Some("This device has not heard another device of the group yet.".to_owned()),
            Some(at) if now.saturating_sub(at) >= STALE_AFTER_SECS => {
                Some(format!("This device last heard the group on {}.", date(at)))
            }
            Some(_) => None,
        };
        Ok(RemovalPlan { targets, added_since, behind, this_device_stays })
    }

    /// Removes `targets` with the recovery key: signs the member list of the next epoch on the state
    /// on disk, which the node keeps current, and hands it to the writer. The key is dropped, and
    /// with it overwritten, when this returns.
    pub fn remove_with(&self, recovery: RecoveryKey, targets: &[DeviceId]) -> io::Result<Removed> {
        let loaded = self.load()?;
        if targets.contains(&loaded.device.id()) {
            return Err(bad("this is the device of this directory; it leaves the group (Leave this group) instead"));
        }
        let mut state = loaded.state;
        let names: Vec<(DeviceId, String)> =
            targets.iter().map(|t| (*t, state.name_of(t).unwrap_or_else(|| t.short()))).collect();
        state.remove_with_code(&recovery, targets, unix_now()).map_err(|e| bad(e.to_string()))?;
        drop(recovery);
        let lists = state.member_lists().to_bytes().map_err(|e| bad(e.to_string()))?;
        self.change(Change::Merge(lists))?;
        Ok(Removed { devices: names })
    }

    /// When the node last heard another member, if it ever did.
    pub fn last_seen(&self) -> Option<u64> {
        taco_pair::identity::GroupDir::new(&self.path).last_seen()
    }

    /// Notes that the node heard another member at `now`.
    pub fn mark_seen(&self, now: u64) -> io::Result<()> {
        taco_pair::identity::GroupDir::new(&self.path).mark_seen(now)
    }

    /// The peers in `peers.txt`. A missing file is no peers; a bad line is an error.
    pub fn read_peers(&self) -> io::Result<Vec<PeerAddr>> {
        let text = match fs::read_to_string(self.file("peers.txt")) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(parse_peer).collect()
    }

    /// The peers in `peers.known`. A missing file is no peers; a line that does not parse is skipped,
    /// since the file is written by machines and a half-written line should not stop a node.
    pub fn read_known(&self) -> Vec<PeerAddr> {
        let text = fs::read_to_string(self.file("peers.known")).unwrap_or_default();
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|l| parse_peer(l).ok())
            .collect()
    }

    /// Replaces `peers.known`: written next to its name and renamed, so a device that reads it
    /// (the pairing of another device) never sees half of it.
    pub fn write_known(&self, peers: &[PeerAddr]) -> io::Result<()> {
        let text: String = peers
            .iter()
            .map(|p| {
                format!(
                    "{}
",
                    peer_line(p)
                )
            })
            .collect();
        let tmp = self.file("peers.known.tmp");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, self.file("peers.known"))
    }

    pub fn write_self_addr(&self, addr: &PeerAddr) -> io::Result<()> {
        fs::write(self.file("self.addr"), format!("{}\n", peer_line(addr)))
    }

    pub fn machine_settings_path(&self) -> PathBuf {
        self.file("machine.toml")
    }

    /// The relay choice of this device for the group: the file `relay` (see [`RelayChoice::parse`]).
    /// `None` when there is no such file; an empty file is `public`.
    pub fn relay_setting(&self) -> io::Result<Option<RelayChoice>> {
        match fs::read_to_string(self.file("relay")) {
            Ok(text) => RelayChoice::parse(&text).map(Some).map_err(|e| bad(format!("relay: {e}"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Where the warm worktrees of the projects live.
    pub fn work_dir(&self) -> PathBuf {
        self.file("work")
    }

    /// What earlier tasks took, one sample per line (`taco_node::history`).
    pub fn history_path(&self) -> PathBuf {
        self.file("history.txt")
    }

    /// The bare repository the peer list is staged in.
    pub fn peers_git_dir(&self) -> PathBuf {
        self.file("peers.git")
    }

    /// A bare repository for the session store when the project is not a git checkout.
    pub fn session_git_dir(&self) -> PathBuf {
        self.file("session.git")
    }
}

/// Unix seconds as a UTC date, `YYYY-MM-DD`.
pub fn date(unix: u64) -> String {
    // Days since 1970-01-01 to a civil date (H. Hinnant's algorithm).
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

pub fn peer_line(addr: &PeerAddr) -> String {
    let mut line = addr.device.to_hex();
    for hint in addr.to_hints() {
        line.push(' ');
        line.push_str(&hint);
    }
    line
}

pub fn parse_peer(line: &str) -> io::Result<PeerAddr> {
    let mut parts = line.split_whitespace();
    let id = parts.next().ok_or_else(|| bad("empty peer line"))?;
    let device: DeviceId = id.parse().map_err(|_| bad(format!("not a device id: {id}")))?;
    let hints: Vec<String> = parts.map(str::to_owned).collect();
    Ok(PeerAddr::from_hints(device, &hints))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("taco-groupdir-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_second_device_joins_by_enrolling_and_copying_the_state() {
        let a = GroupDir::new(temp("a"));
        let b = GroupDir::new(temp("b"));
        let a_id = a.init("first").unwrap();
        let b_id = b.new_device().unwrap();
        assert!(b.load().is_err(), "not a member yet");
        a.enroll(b_id, "second").unwrap();
        fs::copy(a.path().join("group.state"), b.path().join("group.state")).unwrap();
        let loaded = b.load().unwrap();
        assert!(loaded.state.admits(&a_id) && loaded.state.admits(&b_id));
        // Every member enrolls with its own key; a directory outside the group cannot.
        b.enroll(DeviceKey::generate().id(), "third").unwrap();
        assert_eq!(b.load().unwrap().state.members().unwrap().len(), 3);
        let stranger = GroupDir::new(temp("stranger"));
        stranger.new_device().unwrap();
        fs::copy(a.path().join("group.state"), stranger.path().join("group.state")).unwrap();
        assert!(stranger.enroll(DeviceKey::generate().id(), "fourth").is_err());
        let _ = (fs::remove_dir_all(a.path()), fs::remove_dir_all(b.path()), fs::remove_dir_all(stranger.path()));
    }

    #[test]
    fn the_recovery_code_removes_and_the_list_shows_the_removed() {
        let a = GroupDir::new(temp("code"));
        let (_, code) = a.init_with_code("desk").unwrap();
        let tablet = DeviceKey::generate().id();
        a.enroll(tablet, "tablet").unwrap();
        // The words are in no file of the directory.
        let words = code.to_text();
        for f in fs::read_dir(a.path()).unwrap().flatten() {
            let bytes = fs::read(f.path()).unwrap_or_default();
            assert!(!bytes.windows(words.len()).any(|w| w == words.as_bytes()));
        }
        // A code of another group is refused before anything is signed.
        let other = RecoveryCode::generate();
        assert!(a.remove_with(other.key(), &[tablet]).is_err());
        let removed = a.remove_with(code.key(), &[tablet]).unwrap();
        assert_eq!(removed.devices, [(tablet, "tablet".to_owned())]);
        let lines = a.member_lines().unwrap();
        assert!(lines.iter().any(|l| l == "Removed with the recovery code:"), "{lines:?}");
        assert!(lines.last().unwrap().contains(&tablet.to_hex()), "{lines:?}");
        assert!(a.remove_with(code.key(), &[a.device_id().unwrap()]).is_err(), "not this device");
        let _ = fs::remove_dir_all(a.path());
    }

    /// Review point 5: a pairing request waits in the inbox while a hello brings the list of the
    /// next epoch. Both writers wait for the lock; whichever goes first, `group.state` ends with the
    /// list and the paired device. The old loop changed a copy taken before the hello and could
    /// save it over the list.
    #[test]
    fn the_inbox_and_a_hello_both_end_in_the_file() {
        let d = GroupDir::new(temp("writers"));
        let (_, code) = d.init_with_code("desk").unwrap();
        let tablet = DeviceKey::generate().id();
        d.enroll(tablet, "tablet").unwrap();
        let loaded = d.load().unwrap();
        let membership = Membership::new(loaded.state.clone());
        let files = StateWriter::new(d.path(), membership.clone());

        // The list of epoch 2, signed elsewhere, removes the tablet.
        let mut elsewhere = loaded.state.clone();
        elsewhere.remove_with_code(&code.key(), &[tablet], unix_now()).unwrap();
        let lists = elsewhere.member_lists();

        // A pairing in the editor asks the node to add a phone.
        let phone = DeviceKey::generate().id();
        let path = d.path().to_owned();
        let ask = std::thread::spawn(move || {
            let change = Change::Add { device: phone, name: "phone".into(), machine: None, browser: false };
            writer::submit(&path, &change, std::time::Duration::from_secs(20))
        });
        let inbox = d.path().join(writer::INBOX_DIR);
        while !fs::read_dir(&inbox).is_ok_and(|e| e.flatten().any(|f| f.path().extension().is_some_and(|x| x == "req")))
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let held = files.hold();
        let inbox_writer = {
            let (files, key) = (files.clone(), DeviceKey::from_secret_bytes(loaded.device.secret_bytes()));
            std::thread::spawn(move || files.process_inbox(&key, unix_now()))
        };
        // The hello: the list is taken into the live state, then saved.
        assert!(membership.update(|s| s.merge_member_lists(&lists)).unwrap());
        let hello_writer = {
            let files = files.clone();
            std::thread::spawn(move || files.save())
        };
        drop(held);
        assert!(inbox_writer.join().unwrap().is_some());
        hello_writer.join().unwrap().unwrap();
        ask.join().unwrap().unwrap();

        let on_disk = d.read_state().unwrap();
        assert_eq!(on_disk.epoch(), 2);
        assert!(!on_disk.admits(&tablet), "the list is in the file");
        assert!(on_disk.admits(&phone), "the paired device is in the file");
        assert!(membership.snapshot().admits(&phone) && !membership.admits(&tablet));
        let _ = fs::remove_dir_all(d.path());
    }

    /// Review point 6: this device was added only by the device being removed. It is not among the
    /// targets, the plan says that it stays, and the removal goes through.
    #[test]
    fn a_removal_plan_leaves_this_device_out() {
        let x = GroupDir::new(temp("plan-x"));
        let me = GroupDir::new(temp("plan-me"));
        let (x_id, code) = x.init_with_code("old laptop").unwrap();
        let me_id = me.new_device().unwrap();
        x.enroll(me_id, "desk").unwrap();
        let phone = DeviceKey::generate().id();
        x.enroll(phone, "phone").unwrap();
        fs::copy(x.path().join("group.state"), me.path().join("group.state")).unwrap();

        let plan = me.plan_removal(&x_id.to_hex(), false).unwrap();
        let targets: Vec<DeviceId> = plan.targets.iter().map(|(id, _)| *id).collect();
        assert_eq!(targets, [x_id, phone]);
        assert!(plan.this_device_stays);
        assert!(plan.added_since.iter().all(|(id, _)| *id != me_id));
        let removed = me.remove_with(code.key(), &targets).unwrap();
        assert_eq!(removed.devices.len(), 2);
        assert!(me.load().unwrap().state.admits(&me_id));

        // Without the device of this directory among the descendants the plan says nothing of it.
        let other = DeviceKey::generate().id();
        me.enroll(other, "tablet").unwrap();
        assert!(!me.plan_removal(&other.to_hex(), false).unwrap().this_device_stays);
        let _ = (fs::remove_dir_all(x.path()), fs::remove_dir_all(me.path()));
    }

    /// Review 2, point 13: the old laptop X added this desk D, and D added a phone P. Removing X from
    /// D leaves D and everything D paired: P is neither a target nor a device that "leaves".
    #[test]
    fn a_removal_plan_leaves_the_devices_this_one_paired() {
        let x = GroupDir::new(temp("plan-sub-x"));
        let me = GroupDir::new(temp("plan-sub-me"));
        let (x_id, code) = x.init_with_code("old laptop").unwrap();
        let me_id = me.new_device().unwrap();
        x.enroll(me_id, "desk").unwrap();
        fs::copy(x.path().join("group.state"), me.path().join("group.state")).unwrap();
        let phone = DeviceKey::generate().id();
        me.enroll(phone, "phone").unwrap();
        // X pairs a tablet of its own; this desk hears of it.
        let by_x = DeviceKey::generate().id();
        x.enroll(by_x, "x's tablet").unwrap();
        let mut state = me.read_state().unwrap();
        state.merge_bytes(&fs::read(x.path().join("group.state")).unwrap()).unwrap();
        fs::write(me.path().join("group.state"), state.to_bytes().unwrap()).unwrap();

        let plan = me.plan_removal(&x_id.to_hex(), false).unwrap();
        let targets: Vec<DeviceId> = plan.targets.iter().map(|(id, _)| *id).collect();
        assert_eq!(targets, [x_id, by_x], "the phone this desk paired stays");
        assert!(plan.this_device_stays);
        me.remove_with(code.key(), &targets).unwrap();
        let after = me.load().unwrap().state;
        assert!(after.admits(&me_id) && after.admits(&phone));
        let _ = (fs::remove_dir_all(x.path()), fs::remove_dir_all(me.path()));
    }

    #[test]
    fn dates_are_utc_days() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(date(1_798_675_200), "2026-12-31");
    }

    #[test]
    fn a_directory_of_an_earlier_version_says_to_create_the_group_again() {
        let d = GroupDir::new(temp("earlier"));
        d.new_device().unwrap();
        fs::write(d.path().join("group.key"), "00".repeat(32)).unwrap();
        fs::write(d.path().join("group.state"), [1, 2, 3]).unwrap();
        let err = d.load().err().unwrap().to_string();
        assert!(err.contains("create the group again"), "{err}");
        let _ = fs::remove_dir_all(d.path());
    }

    #[test]
    fn peer_lines_round_trip_and_bad_ones_fail() {
        let id = DeviceKey::generate().id();
        let line = format!("{id} relay=https://relay.example/ addr=192.168.1.5:4433");
        let peer = parse_peer(&line).unwrap();
        assert_eq!(peer.direct.len(), 1);
        assert_eq!(peer_line(&peer), line);
        assert!(parse_peer("nothex addr=1.2.3.4:5").is_err());
    }

    #[test]
    fn known_peers_round_trip_and_a_bad_line_is_skipped() {
        let d = GroupDir::new(temp("known"));
        fs::create_dir_all(d.path()).unwrap();
        assert!(d.read_known().is_empty());
        let a = PeerAddr::from_hints(DeviceKey::generate().id(), &["addr=192.0.2.5:4433".into()]);
        let b = PeerAddr::from_hints(DeviceKey::generate().id(), &["relay=https://relay.example/".into()]);
        d.write_known(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(d.read_known(), [a.clone(), b]);
        fs::write(
            d.path().join("peers.known"),
            format!(
                "garbage
{}
",
                peer_line(&a)
            ),
        )
        .unwrap();
        assert_eq!(d.read_known(), [a]);
        assert!(!d.path().join("peers.known.tmp").exists());
        let _ = fs::remove_dir_all(d.path());
    }

    #[test]
    fn a_directory_holds_one_device() {
        let d = GroupDir::new(temp("once"));
        d.init("x").unwrap();
        assert!(d.init("y").is_err());
        assert!(d.new_device().is_err());
        let _ = fs::remove_dir_all(d.path());
    }
}
