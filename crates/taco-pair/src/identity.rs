//! The device's identity on disk: the group directory, in the layout `apps/taco-node` uses
//! (`device.key`, `group.key`, `group.state`), so the editor and the node on one machine can share
//! the folder. On Android it is a folder of the app's private files.
//!
//! ```text
//! device.key   the secret of this device (hex), never printed
//! group.key    the group's secret; the creator has it, and a device that joined got it in the grant
//! group.state  the signed device list and revocations (public)
//! ```
//!
//! [`Identity`] is what a running app keeps: the device key, the group key when there is one and the
//! group state behind a lock, so a device that joins while the app runs is seen by the next sign,
//! verify and encrypt of a session (`IdentityCrypto` shares the lock).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use taco_identity::{DeviceId, DeviceKey, GroupKey, GroupState};
use taco_session::IdentityCrypto;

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

/// What to call this device in the group's device list.
pub fn device_name() -> String {
    ["COMPUTERNAME", "HOSTNAME", "HOST"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| if cfg!(target_os = "android") { "tablet".into() } else { "device".into() })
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

    /// Creates a group with this device as its first member. The device key is made if the folder
    /// has none yet.
    pub fn create_group(&self, device_name: &str) -> io::Result<()> {
        fs::create_dir_all(&self.path)?;
        if self.has_group() {
            return Err(bad("the folder already holds a group"));
        }
        let device = if self.has_device() {
            DeviceKey::from_secret_bytes(from_hex32(&fs::read_to_string(self.file("device.key"))?)?)
        } else {
            let d = DeviceKey::generate();
            write_secret(&self.file("device.key"), &d.secret_bytes())?;
            d
        };
        let group_key = GroupKey::generate();
        let state = GroupState::create(&group_key, &device, device_name, unix_now()).map_err(|e| bad(e.to_string()))?;
        write_secret(&self.file("group.key"), &group_key.secret_bytes())?;
        self.save_state(&state)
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

    pub fn save_state(&self, state: &GroupState) -> io::Result<()> {
        let bytes = state.to_bytes().map_err(|e| bad(e.to_string()))?;
        fs::write(self.file("group.state"), bytes)
    }

    pub fn save_group_key(&self, key: &GroupKey) -> io::Result<()> {
        write_secret(&self.file("group.key"), &key.secret_bytes())
    }

    /// Adds a device to the group by hand; only the device that holds `group.key` can. Pairing does
    /// this through [`crate::pair`]; tests and scripts use this one.
    pub fn enroll(&self, device: DeviceId, name: &str) -> io::Result<()> {
        let loaded = self.load()?;
        let group_key = loaded.group_key().ok_or_else(|| bad("this folder has no group.key"))?;
        let mut state = loaded.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        state.add_device(&group_key, device, name, unix_now()).map_err(|e| bad(e.to_string()))?;
        self.save_state(&state)
    }

    /// Loads the identity. Fails when there is no device key, no group state, or this device is not
    /// an admitted member.
    pub fn load(&self) -> io::Result<Identity> {
        let secret = from_hex32(&fs::read_to_string(self.file("device.key"))?)?;
        let device = DeviceKey::from_secret_bytes(secret);
        let group_key = match fs::read_to_string(self.file("group.key")) {
            Ok(text) => Some(GroupKey::from_secret_bytes(from_hex32(&text)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let bytes = fs::read(self.file("group.state")).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound { bad("this device is not in a group yet") } else { e }
        })?;
        let state = GroupState::from_bytes(&bytes).map_err(|e| bad(e.to_string()))?;
        if !state.admits(&device.id()) {
            return Err(bad("this device is not an admitted member of the group in group.state"));
        }
        Ok(Identity {
            dir: self.clone(),
            secret,
            id: device.id(),
            group_key_secret: group_key.map(|k| k.secret_bytes()),
            state: Arc::new(RwLock::new(state)),
        })
    }
}

/// A loaded identity: cheap to clone the pieces out of, never printed.
pub struct Identity {
    dir: GroupDir,
    secret: [u8; 32],
    id: DeviceId,
    group_key_secret: Option<[u8; 32]>,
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

    pub fn group_key(&self) -> Option<GroupKey> {
        self.group_key_secret.map(GroupKey::from_secret_bytes)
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
        a.create_group("first").unwrap();
        assert!(a.create_group("again").is_err());
        let b_key = b.ensure_device().unwrap();
        assert!(b.load().is_err(), "a device key is not membership");
        a.enroll(b_key.id(), "second").unwrap();
        fs::copy(a.path().join("group.state"), b.path().join("group.state")).unwrap();
        let loaded = b.load().unwrap();
        assert_eq!(loaded.members().len(), 2);
        assert!(loaded.group_key().is_none(), "the introducer keeps the group key");
        let _ = (fs::remove_dir_all(a.path()), fs::remove_dir_all(b.path()));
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
