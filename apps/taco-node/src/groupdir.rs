//! The group directory: what one device keeps on disk about its group.
//!
//! ```text
//! device.key    the secret of this device (hex), never printed
//! group.key     the group's secret, only on the device that created the group
//! group.state   the signed device list and revocations (public, safe to copy)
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

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use taco_identity::{DeviceId, DeviceKey, GroupKey, GroupState};
use taco_net::{PeerAddr, RelayChoice};

/// Why a device without the current group key cannot remove another one.
pub const NO_KEY_TO_REMOVE: &str = "this device does not hold the group key, so it cannot replace it when it removes a \
     device: remove the device from a device that joined with a pairing code or that created the group";

#[derive(Debug)]
pub struct GroupDir {
    path: PathBuf,
}

/// What a group directory holds, loaded.
pub struct Loaded {
    pub device: DeviceKey,
    /// The key of `group.key`, which may be of an earlier epoch; see [`current_group_key`](Self::current_group_key).
    pub group_key: Option<GroupKey>,
    pub state: GroupState,
}

impl Loaded {
    /// The group key of the current epoch: `group.key` while the group has not rotated since it was
    /// written, else this device's share of the last rotation.
    pub fn current_group_key(&self) -> Option<GroupKey> {
        self.state.group_key(&self.device, self.group_key.as_ref())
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

    /// Creates a group with this device as its first member.
    pub fn init(&self, device_name: &str) -> io::Result<DeviceId> {
        fs::create_dir_all(&self.path)?;
        if self.file("device.key").exists() {
            return Err(bad("the directory already holds a device"));
        }
        let device = DeviceKey::generate();
        let group_key = GroupKey::generate();
        let state = GroupState::create(&group_key, &device, device_name, unix_now()).map_err(|e| bad(e.to_string()))?;
        write_secret(&self.file("device.key"), &device.secret_bytes())?;
        write_secret(&self.file("group.key"), &group_key.secret_bytes())?;
        self.save_state(&state)?;
        Ok(device.id())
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
        let group_key = match fs::read_to_string(self.file("group.key")) {
            Ok(text) => Some(GroupKey::from_secret_bytes(from_hex32(&text)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let bytes = fs::read(self.file("group.state")).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                bad("this device is not in a group yet: pair it with a device of the group (Pair a device and Join a group in the editor or the tray)")
            } else {
                e
            }
        })?;
        let state = GroupState::from_bytes(&bytes).map_err(|e| bad(e.to_string()))?;
        if !state.admits(&device.id()) {
            return Err(bad("this device is not an admitted member of the group in group.state"));
        }
        Ok(Loaded { device, group_key, state })
    }

    pub fn save_state(&self, state: &GroupState) -> io::Result<()> {
        let bytes = state.to_bytes().map_err(|e| bad(e.to_string()))?;
        fs::write(self.file("group.state"), bytes)
    }

    /// Adds a device to the group. Only the device that holds `group.key` can do it.
    pub fn enroll(&self, device: DeviceId, name: &str) -> io::Result<()> {
        let loaded = self.load()?;
        let group_key = loaded
            .current_group_key()
            .ok_or_else(|| bad("this directory has no group.key: enroll on the introducer"))?;
        let mut state = loaded.state;
        state.add_device(&group_key, device, name, unix_now()).map_err(|e| bad(e.to_string()))?;
        self.save_state(&state)
    }

    /// The devices of the group as `taco-node group list` prints them: one line each, this device
    /// marked, with the short id the panel shows and the whole id. The devices removed from the group
    /// follow, each marked `(removed YYYY-MM-DD)` with the date of its removal (UTC); they cannot be
    /// removed again, and their old key never comes back.
    pub fn member_lines(&self) -> io::Result<Vec<String>> {
        let loaded = self.load()?;
        let me = loaded.device.id();
        let members = loaded.state.members().map_err(|e| bad(e.to_string()))?;
        let removed = loaded.state.removed_devices();
        Ok(members
            .iter()
            .map(|d| {
                let this = if d.id == me { " (this device)" } else { "" };
                format!("{}{this}  {}  {}", d.name, d.id.short(), d.id.to_hex())
            })
            .chain(removed.iter().map(|r| {
                let when = taco_session::clock::date_of(i64::try_from(r.at).unwrap_or(i64::MAX));
                format!("{} (removed {when})  {}  {}", r.entry.name, r.entry.id.short(), r.entry.id.to_hex())
            }))
            .collect())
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

    /// Removes another device from the group: this device signs the revocation and replaces the
    /// group key in the same step (`GroupState::remove_device`), and the new state is written to
    /// `group.state` at once (a file beside it, then a rename), so that a node running on this
    /// directory never reads half of it. The node takes it over within a second. A directory without
    /// the current group key (a device enrolled by hand before any rotation) cannot remove.
    pub fn remove(&self, query: &str) -> io::Result<taco_identity::DeviceEntry> {
        let entry = self.removable(query)?;
        let loaded = self.load()?;
        let key = loaded.current_group_key().ok_or_else(|| bad(NO_KEY_TO_REMOVE))?;
        let mut state = loaded.state;
        state.remove_device(&loaded.device, &key, entry.id, unix_now()).map_err(|e| bad(e.to_string()))?;
        let bytes = state.to_bytes().map_err(|e| bad(e.to_string()))?;
        let tmp = self.file("group.state.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, self.file("group.state"))?;
        Ok(entry)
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
        assert!(loaded.group_key.is_none());
        assert!(loaded.state.admits(&a_id) && loaded.state.admits(&b_id));
        // Only the introducer can enroll.
        assert!(b.enroll(DeviceKey::generate().id(), "third").is_err());
        let _ = (fs::remove_dir_all(a.path()), fs::remove_dir_all(b.path()));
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
