//! Which physical machine this device is, as a hint for the group.
//!
//! A device that joins a group again with a new key (Taco was reinstalled, its data cleared) is a
//! new device to the group. The introducer can tell that it is the same machine when both keys
//! were added with the same [`MachineHint`]: a hash of an identifier the platform keeps across
//! reinstalls and of the group id (`taco_identity::machine`). The raw identifier is read here and
//! never leaves this module except as that hash.
//!
//! The identifier comes from the first of these that has one:
//!
//! 1. an override ([`set_override`], for tests and for `TACO_MACHINE_ID`),
//! 2. the reader the app installed ([`install`]): on Android `Settings.Secure.ANDROID_ID`, read
//!    through JNI by `taco-platform-android`,
//! 3. Windows: `HKLM\SOFTWARE\Microsoft\Cryptography\MachineGuid`; Linux: `/etc/machine-id`, else
//!    `/var/lib/dbus/machine-id`; macOS: `IOPlatformUUID` from `ioreg`.
//!
//! A device that has none sends no hint and is never recognized; nothing else changes for it.

use std::sync::{Mutex, OnceLock};

use taco_identity::{GroupId, MachineHint};

/// What the system knows about this machine. The answer may be missing or empty.
pub trait SystemMachine: Send + Sync {
    fn machine_id(&self) -> Option<String>;
}

static SYSTEM: OnceLock<Box<dyn SystemMachine>> = OnceLock::new();
static OVERRIDE: Mutex<Option<String>> = Mutex::new(None);

/// Installs the reader of the system's identifier. The first call counts.
pub fn install(system: Box<dyn SystemMachine>) {
    let _ = SYSTEM.set(system);
}

/// Replaces the identifier for this process; `None` takes it back. Tests use it so that no real
/// identifier is read.
pub fn set_override(raw: Option<String>) {
    *OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = raw;
}

fn present(raw: Option<String>) -> Option<String> {
    raw.map(|r| r.trim().to_owned()).filter(|r| !r.is_empty())
}

/// The raw identifier of this machine. Not for display, logs or the network: use [`hint`].
fn raw_id() -> Option<String> {
    if let Some(raw) = present(OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()).clone()) {
        return Some(raw);
    }
    if let Some(raw) = present(std::env::var("TACO_MACHINE_ID").ok()) {
        return Some(raw);
    }
    if let Some(raw) = SYSTEM.get().and_then(|s| present(s.machine_id())) {
        return Some(raw);
    }
    present(platform_id())
}

/// The hint of this machine in `group`; `None` when the platform gives no identifier.
pub fn hint(group: &GroupId) -> Option<MachineHint> {
    MachineHint::derive(group, &raw_id()?)
}

#[cfg(target_os = "linux")]
fn platform_id() -> Option<String> {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"].iter().find_map(|p| std::fs::read_to_string(p).ok())
}

#[cfg(target_os = "macos")]
fn platform_id() -> Option<String> {
    let out = std::process::Command::new("ioreg").args(["-rd1", "-c", "IOPlatformExpertDevice"]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.contains("IOPlatformUUID"))?;
    line.split('"').nth(3).map(str::to_owned)
}

#[cfg(windows)]
fn platform_id() -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};

    let key: Vec<u16> = "SOFTWARE\\Microsoft\\Cryptography\0".encode_utf16().collect();
    let value: Vec<u16> = "MachineGuid\0".encode_utf16().collect();
    let mut buffer = [0u16; 128];
    let mut bytes = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: the strings end in a NUL, and `buffer` is `bytes` long.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let units = (bytes as usize / 2).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..units]);
    Some(text.trim_end_matches('\0').to_owned())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn platform_id() -> Option<String> {
    // Android has the installed reader; anything else gives no hint.
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use taco_identity::RecoveryKey;

    /// The override is process-wide, so the tests that set it run one after the other.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn the_override_decides_and_the_hint_follows_the_group() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let (a, b) = (RecoveryKey::generate().id(), RecoveryKey::generate().id());
        set_override(Some("fake-machine-0001".into()));
        assert_eq!(hint(&a), MachineHint::derive(&a, "fake-machine-0001"));
        assert_ne!(hint(&a), hint(&b));
        set_override(Some("  ".into()));
        // A blank override is no override: the platform answers, whatever it is.
        assert_eq!(hint(&a).is_some(), platform_id().and_then(|p| present(Some(p))).is_some());
        set_override(None);
    }

    #[test]
    fn this_platform_answers_with_a_non_empty_identifier_or_nothing() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        set_override(None);
        if let Some(raw) = present(platform_id()) {
            assert!(raw.len() >= 8, "an identifier this short cannot tell machines apart");
        }
    }
}
