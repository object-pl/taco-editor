//! The device's identity on disk: the group directory, in the layout `apps/taco-node` uses
//! (`device.key`, `group.state`), so the editor and the node on one machine can share the folder.
//! On Android it is a folder of the app's private files.
//!
//! ```text
//! device.key   the secret of this device (hex), never printed
//! group.state  the member lists signed with the recovery code, the `Add` entries signed by
//!              members and the devices' own names (public); written by one process at a time
//!              ([`crate::writer`])
//! group.lock   the lock of the process that writes group.state
//! group.inbox/ requests to that process
//! group.seen   when the node last heard another member (unix seconds)
//! peers.known  where the other nodes of the group were last reached, one line per device in the
//!              form of `peers.txt`; written by the joining device from the introductions of the
//!              grant and kept up to date by the node (`taco-node`), read by the node at start
//! ```
//!
//! No file holds a secret of the group. The recovery code is shown once when the group is created
//! and is not stored. A folder of an earlier version may still hold `group.key`; nothing reads it,
//! and its group is created again (docs/security.md).
//!
//! [`Identity`] is what a running app keeps: the device key and the group state behind a lock, so a
//! device that joins while the app runs is seen by the next sign, verify and encrypt of a session
//! (`IdentityCrypto` shares the lock).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use taco_identity::{DeviceId, DeviceKey, GroupState, Introduction, RecoveryCode};
use taco_session::IdentityCrypto;

use crate::writer::{self, Change, WriterLock};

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

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// What to call this device in the group's device list; see [`crate::naming`].
pub fn device_name() -> String {
    crate::naming::device_name()
}

/// The folder and the files in it.
#[derive(Clone, Debug)]
pub struct GroupDir {
    path: PathBuf,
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

    pub fn has_device(&self) -> bool {
        self.file("device.key").exists()
    }

    pub fn has_group(&self) -> bool {
        self.file("group.state").exists()
    }

    /// Creates a group with this device as its first member and returns its recovery code, which
    /// the caller shows once; it is stored nowhere. The device key is made if the folder has none yet.
    pub fn create_group(&self, device_name: &str) -> io::Result<RecoveryCode> {
        self.create_group_with(device_name, crate::machine::hint)
    }

    /// [`create_group`](Self::create_group) with the machine hint given by `hint` (tests).
    pub fn create_group_with(
        &self,
        device_name: &str,
        hint: impl FnOnce(&taco_identity::GroupId) -> Option<taco_identity::MachineHint>,
    ) -> io::Result<RecoveryCode> {
        let code = RecoveryCode::generate();
        self.create_group_from(&code, device_name, hint)?;
        Ok(code)
    }

    /// Creates the group of a code the person has already been shown and has written down: the
    /// windows of the editor and the tray create the group only once the person confirms, so that
    /// no group exists whose code nobody saw.
    pub fn create_group_from(
        &self,
        code: &RecoveryCode,
        device_name: &str,
        hint: impl FnOnce(&taco_identity::GroupId) -> Option<taco_identity::MachineHint>,
    ) -> io::Result<()> {
        fs::create_dir_all(&self.path)?;
        if self.has_group() {
            return Err(bad("the folder already holds a group"));
        }
        let device = self.ensure_device()?;
        let recovery = code.key();
        // The machine this device is on, so that it is recognized when it joins again with a new key.
        let machine = hint(&recovery.id());
        let state = GroupState::create_with(&recovery, &device, device_name, machine, unix_now())
            .map_err(|e| bad(e.to_string()))?;
        drop(recovery);
        let _lock = WriterLock::take_within(&self.path, writer::ANSWER_WAIT)?
            .ok_or_else(|| bad("another process holds the group folder"))?;
        self.save_state(&state)
    }

    /// Takes this device out of its group: the files that make it a member (`group.state`, the
    /// peers the group last reached, this device's own address line, a `group.key` of an earlier
    /// version) and the node's two repositories of the group (`peers.git`, `session.git`) are
    /// removed. The device key stays. It is the identity of this device, not a secret of the
    /// group: the device keeps its id when it creates or joins another group, and nothing about
    /// the old group can be read from it. `peers.txt`, `machine.toml` and `relay` are the owner's
    /// own settings and stay as well. The caller stops the node first; a node that runs keeps
    /// what it has loaded. A folder without a group is left as it is.
    pub fn leave(&self) -> io::Result<()> {
        for name in ["group.state", "group.key", "group.seen", "peers.known", "peers.known.tmp", "self.addr"] {
            match fs::remove_file(self.file(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(io::Error::new(e.kind(), format!("{name} was not removed: {e}"))),
            }
        }
        for name in ["peers.git", "session.git", writer::INBOX_DIR] {
            match fs::remove_dir_all(self.file(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(io::Error::new(e.kind(), format!("{name} was not removed: {e}"))),
            }
        }
        Ok(())
    }

    /// Makes the device key if there is none; a device that will join a group needs one first.
    pub fn ensure_device(&self) -> io::Result<DeviceKey> {
        fs::create_dir_all(&self.path)?;
        if !self.has_device() {
            let d = DeviceKey::generate();
            write_secret(&self.file("device.key"), &d.secret_bytes())?;
            return Ok(d);
        }
        Ok(DeviceKey::from_secret_bytes(from_hex32(&fs::read_to_string(self.file("device.key"))?)?))
    }

    /// Replaces the device key with a new one, for a device that is in no group: its old key was
    /// removed from the group it joins again (a removed key stays out for good), or is still listed
    /// there after it left. The machine is the same, so the introducer can tell the person that the
    /// new device may be the old entry again.
    pub fn renew_device(&self) -> io::Result<DeviceKey> {
        if self.has_group() {
            return Err(bad("the device key of a device in a group is not replaced"));
        }
        fs::create_dir_all(&self.path)?;
        let d = DeviceKey::generate();
        write_secret(&self.file("device.key"), &d.secret_bytes())?;
        Ok(d)
    }

    /// Writes `group.state` in one step. Only the process that holds the writer lock calls it
    /// ([`change`](Self::change), the node, the joining device before its node starts).
    pub fn save_state(&self, state: &GroupState) -> io::Result<()> {
        let bytes = state.to_bytes().map_err(|e| bad(e.to_string()))?;
        writer::write_atomic(&self.path, "group.state", &bytes)
    }

    /// The group state on disk, checked.
    pub fn read_state(&self) -> io::Result<GroupState> {
        let bytes = fs::read(self.file("group.state")).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound { bad("this device is not in a group yet") } else { e }
        })?;
        GroupState::from_bytes(&bytes).map_err(|e| bad(e.to_string()))
    }

    /// Makes `change` and returns the state after it. When no other process holds the group folder,
    /// this one takes the lock, signs and writes; when one does (the node), the change goes to its
    /// inbox and this waits for the answer (at most [`writer::ANSWER_WAIT`]).
    pub fn change(&self, change: Change) -> io::Result<GroupState> {
        match WriterLock::try_take(&self.path)? {
            Some(_lock) => {
                let key = self.ensure_device()?;
                let mut state = self.read_state()?;
                writer::apply(&mut state, &key, &change, unix_now()).map_err(io::Error::other)?;
                self.save_state(&state)?;
                Ok(state)
            }
            None => {
                writer::submit(&self.path, &change, writer::ANSWER_WAIT)?;
                self.read_state()
            }
        }
    }

    /// When the node last heard another member of the group, if it ever did. The window of the
    /// recovery code warns when it is long ago: the lists signed then may miss what the group did
    /// since (docs/security.md, "Races").
    pub fn last_seen(&self) -> Option<u64> {
        fs::read_to_string(self.file("group.seen")).ok()?.trim().parse().ok()
    }

    /// Notes that the node heard another member at `now`.
    pub fn mark_seen(&self, now: u64) -> io::Result<()> {
        writer::write_atomic(&self.path, "group.seen", now.to_string().as_bytes())
    }

    /// The introductions of `peers.known`, `peers.txt` and `self.addr`: lines of a device id and
    /// `relay=` / `addr=` hints. A missing file, a comment and a bad line are skipped.
    fn read_introductions(&self, name: &str) -> Vec<Introduction> {
        let Ok(text) = fs::read_to_string(self.file(name)) else { return Vec::new() };
        text.lines()
            .filter_map(Introduction::from_line)
            .map(|mut i| {
                i.hints.retain(|h| h.starts_with("relay=") || h.starts_with("addr="));
                i
            })
            .filter(|i| !i.hints.is_empty())
            .collect()
    }

    /// Where the other nodes were last reached (`peers.known`).
    pub fn known_peers(&self) -> Vec<Introduction> {
        self.read_introductions("peers.known")
    }

    /// Replaces `peers.known`. The file is written next to its name and renamed, so the node
    /// that reads it never sees half of it.
    pub fn save_known_peers(&self, list: &[Introduction]) -> io::Result<()> {
        fs::create_dir_all(&self.path)?;
        let text: String = list
            .iter()
            .map(|i| {
                format!(
                    "{}
",
                    i.to_line()
                )
            })
            .collect();
        let tmp = self.file("peers.known.tmp");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, self.file("peers.known"))
    }

    /// What this device tells a device it enrolls: its own node (`self.addr`, written by the
    /// node), then the nodes of `peers.txt` and of `peers.known`. Only devices that `state`
    /// admits are named, `except` (the new device) is left out, and a device is named once, by
    /// the first file that has it. The addresses are hints; the device list decides who is a member.
    pub fn introductions(&self, state: &GroupState, except: &DeviceId) -> Vec<Introduction> {
        let mut out: Vec<Introduction> = Vec::new();
        for name in ["self.addr", "peers.txt", "peers.known"] {
            for i in self.read_introductions(name) {
                if &i.device != except && state.admits(&i.device) && !out.iter().any(|o| o.device == i.device) {
                    out.push(i);
                }
            }
        }
        out
    }

    /// Adds a device to the group by hand, with an `Add` signed by this device. Pairing does this
    /// through [`crate::pair`]; tests and scripts use this one.
    pub fn enroll(&self, device: DeviceId, name: &str) -> io::Result<()> {
        self.load()?;
        self.change(Change::Add { device, name: name.to_owned(), machine: None, browser: false }).map(|_| ())
    }

    /// Loads the identity. Fails when there is no device key, no group state, or this device is not
    /// an admitted member.
    pub fn load(&self) -> io::Result<Identity> {
        let secret = from_hex32(&fs::read_to_string(self.file("device.key"))?)?;
        let device = DeviceKey::from_secret_bytes(secret);
        let state = self.read_state()?;
        if !state.admits(&device.id()) {
            return Err(bad("this device is not an admitted member of the group in group.state"));
        }
        Ok(Identity { dir: self.clone(), secret, id: device.id(), state: Arc::new(RwLock::new(state)) })
    }
}

/// A loaded identity: cheap to clone the pieces out of, never printed. A clone shares the group
/// state with the original, so a pairing started on another thread updates what the window shows.
#[derive(Clone)]
pub struct Identity {
    dir: GroupDir,
    secret: [u8; 32],
    id: DeviceId,
    state: Arc<RwLock<GroupState>>,
}

impl Identity {
    pub fn dir(&self) -> &GroupDir {
        &self.dir
    }

    pub fn device_id(&self) -> DeviceId {
        self.id
    }

    /// This device's key, for signing a decision of the approval inbox. Handle it like any secret.
    pub fn device_key(&self) -> DeviceKey {
        DeviceKey::from_secret_bytes(self.secret)
    }

    pub fn state(&self) -> Arc<RwLock<GroupState>> {
        self.state.clone()
    }

    /// The `GroupCrypto` for a session on this device; it shares the group state with `self`.
    pub fn crypto(&self) -> Arc<IdentityCrypto> {
        Arc::new(IdentityCrypto::new(DeviceKey::from_secret_bytes(self.secret), self.state.clone()))
    }

    /// The names in the device list, for the "Pair a device" dialog.
    pub fn members(&self) -> Vec<(DeviceId, String)> {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        state.members().map(|m| m.into_iter().map(|e| (e.id, e.name)).collect()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("taco-app-identity-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_group_is_created_and_a_device_enrolled_by_hand() {
        let a = GroupDir::new(temp("a"));
        let b = GroupDir::new(temp("b"));
        assert!(a.load().is_err(), "an empty folder holds no identity");
        let code = a.create_group("first").unwrap();
        assert!(a.create_group("again").is_err());
        let b_key = b.ensure_device().unwrap();
        assert!(b.load().is_err(), "a device key is not membership");
        a.enroll(b_key.id(), "second").unwrap();
        fs::copy(a.path().join("group.state"), b.path().join("group.state")).unwrap();
        let loaded = b.load().unwrap();
        assert_eq!(loaded.members().len(), 2);
        // The code is the group's key and is in no file; b, a member, enrolls the next device.
        assert_eq!(code.key().id(), loaded.state().read().unwrap().group());
        let words = code.to_text();
        for file in fs::read_dir(a.path()).unwrap().flatten() {
            let text = fs::read(file.path()).unwrap_or_default();
            assert!(!text.windows(words.len()).any(|w| w == words.as_bytes()), "{:?}", file.path());
        }
        b.enroll(DeviceKey::generate().id(), "third").unwrap();
        assert_eq!(b.load().unwrap().members().len(), 3);
        let _ = (fs::remove_dir_all(a.path()), fs::remove_dir_all(b.path()));
    }

    #[test]
    fn a_change_goes_to_the_inbox_while_another_process_holds_the_folder() {
        let a = GroupDir::new(temp("held"));
        a.create_group("first").unwrap();
        // The node: it holds the lock and reads the inbox.
        let lock = WriterLock::try_take(a.path()).unwrap().unwrap();
        let node = {
            let a = a.clone();
            std::thread::spawn(move || {
                let key = a.ensure_device().unwrap();
                let mut state = a.read_state().unwrap();
                for _ in 0..100 {
                    if writer::process_inbox(a.path(), &mut state, &key, unix_now()) {
                        a.save_state(&state).unwrap();
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            })
        };
        let tablet = DeviceKey::generate().id();
        let state = a.change(Change::Add { device: tablet, name: "tablet".into(), machine: None, browser: false });
        node.join().unwrap();
        assert!(state.unwrap().admits(&tablet));
        drop(lock);
        let _ = fs::remove_dir_all(a.path());
    }

    #[test]
    fn leaving_removes_the_membership_and_keeps_the_device() {
        let a = GroupDir::new(temp("leave"));
        a.create_group("first").unwrap();
        let id = a.load().unwrap().device_id();
        for name in ["peers.known", "self.addr"] {
            fs::write(
                a.path().join(name),
                "x
",
            )
            .unwrap();
        }
        for name in ["peers.txt", "machine.toml"] {
            fs::write(
                a.path().join(name),
                "mine
",
            )
            .unwrap();
        }
        fs::create_dir_all(a.path().join("peers.git/objects")).unwrap();
        fs::create_dir_all(a.path().join("session.git")).unwrap();
        a.leave().unwrap();
        assert!(!a.path().join("peers.git").exists() && !a.path().join("session.git").exists());
        assert!(!a.has_group());
        for gone in ["group.state", "peers.known", "self.addr"] {
            assert!(!a.path().join(gone).exists(), "{gone} is still there");
        }
        assert!(a.has_device(), "the device key stays");
        assert!(a.path().join("peers.txt").exists() && a.path().join("machine.toml").exists());
        assert!(a.load().is_err(), "a device outside a group does not load");
        a.leave().unwrap();
        // The same device starts a new group, or would join one, under the same id.
        a.create_group("again").unwrap();
        assert_eq!(a.load().unwrap().device_id(), id);
        let _ = fs::remove_dir_all(a.path());
    }

    #[test]
    fn introductions_name_admitted_devices_once_and_leave_out_the_new_one() {
        let a = GroupDir::new(temp("intro"));
        a.create_group("first").unwrap();
        let (third, newcomer, stranger) =
            (DeviceKey::generate().id(), DeviceKey::generate().id(), DeviceKey::generate().id());
        a.enroll(third, "third").unwrap();
        a.enroll(newcomer, "new").unwrap();
        let me = a.load().unwrap();
        let line = |d: &DeviceId, hint: &str| {
            format!(
                "{d} {hint}
"
            )
        };
        fs::write(
            a.path().join("self.addr"),
            line(&me.device_id(), "relay=https://relay.example/ addr=192.0.2.1:4000"),
        )
        .unwrap();
        fs::write(
            a.path().join("peers.txt"),
            format!(
                "# bootstrap
{}{}",
                line(&third, "addr=192.0.2.3:4003"),
                line(&stranger, "addr=192.0.2.66:1")
            ),
        )
        .unwrap();
        a.save_known_peers(&[
            Introduction::from_line(&line(&third, "addr=192.0.2.99:9")).unwrap(),
            Introduction::from_line(&line(&newcomer, "addr=192.0.2.4:4004")).unwrap(),
            Introduction::from_line(&line(&stranger, "addr=192.0.2.66:2")).unwrap(),
        ])
        .unwrap();
        let state = me.state();
        let got = a.introductions(&state.read().unwrap(), &newcomer);
        let ids: Vec<DeviceId> = got.iter().map(|i| i.device).collect();
        assert_eq!(ids, [me.device_id(), third], "{got:?}");
        assert!(got[0].hints.iter().any(|h| h == "relay=https://relay.example/"));
        assert_eq!(got[1].hints, ["addr=192.0.2.3:4003"], "peers.txt comes before peers.known");
        assert!(!a.path().join("peers.known.tmp").exists());
        let _ = fs::remove_dir_all(a.path());
    }

    #[test]
    fn introductions_without_any_file_are_empty() {
        let a = GroupDir::new(temp("intro-empty"));
        a.create_group("first").unwrap();
        let me = a.load().unwrap();
        assert!(a.introductions(&me.state().read().unwrap(), &DeviceKey::generate().id()).is_empty());
        assert!(a.known_peers().is_empty());
        let _ = fs::remove_dir_all(a.path());
    }

    #[test]
    fn the_device_key_is_kept_between_loads() {
        let a = GroupDir::new(temp("keep"));
        a.create_group("x").unwrap();
        let first = a.load().unwrap().device_id();
        assert_eq!(a.load().unwrap().device_id(), first);
        assert_eq!(a.ensure_device().unwrap().id(), first);
        let _ = fs::remove_dir_all(a.path());
    }
}
