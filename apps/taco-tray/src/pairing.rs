//! What the tray's "Pair a device" and "Join a group" do, without a window system, so that every
//! platform tests it: the same exchange as the editor's dialogs (`taco-pair`) on the group
//! directory of the node. A device that pairs here is in the group of the node, and the node takes
//! the new `group.state` over from disk.

use std::net::IpAddr;
use std::path::Path;

use taco_pair::identity::GroupDir;
use taco_pair::pair::{self, PairHost};

/// A pairing code as the other device shows it: `taco-pair:1:...`, no spaces inside.
const CODE_PREFIX: &str = "taco-pair:";

/// The pairing code in a text copied from somewhere (the clipboard), or `None` when the text holds
/// none. Spaces and line breaks around the code, and quotes, are dropped.
pub fn code_in(text: &str) -> Option<String> {
    let t = text.trim().trim_matches(|c| c == '"' || c == '\'' || c == '`').trim();
    (t.starts_with(CODE_PREFIX) && !t.chars().any(char::is_whitespace)).then(|| t.to_owned())
}

/// A pairing code for the group of `dir`. A device in no group is refused: the group is created by
/// "Create a group on this device", whose window shows the recovery code first.
pub fn start_pairing(dir: &Path, advertise: IpAddr, ttl_secs: u64) -> Result<PairHost, String> {
    let group = GroupDir::new(dir);
    if !group.has_group() {
        return Err(NO_GROUP.to_owned());
    }
    let identity = group.load().map_err(|e| format!("the group cannot be loaded: {e}"))?;
    // Through the relay of the node and on the local network: the relay needs no rule in the firewall.
    let options = pair::HostOptions::everywhere(advertise, 0, ttl_secs, relay_setting(dir));
    PairHost::start_with(&identity, &options).map_err(|e| e.to_string())
}

/// Why "Pair a device" does nothing on a device in no group.
pub const NO_GROUP: &str = "this device is in no group yet: choose Create a group on this device first (it shows the \
                            recovery code of the new group), or Join a group";

/// The relay of the node: the file `relay` of its folder, `None` (public) without one.
fn relay_setting(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join("relay")).ok()
}

/// Joins the group of the code. Returns how many devices the group has now. A device that is in a
/// group already is refused (`taco_pair::pair::join` checks it too), so that the keys of its group
/// are never overwritten.
pub fn join_group(dir: &Path, code: &str, device_name: &str) -> Result<usize, String> {
    let options = pair::JoinOptions {
        net: Some(pair::NetPaths { relay: relay_setting(dir), ..pair::NetPaths::default() }),
        ..pair::JoinOptions::default()
    };
    pair::join_with(&GroupDir::new(dir), code, device_name, &options, taco_pair::machine::hint)
        .map_err(|e| e.to_string())
}

/// The QR code as pixels for a window: `0x00RRGGBB` per pixel, rows from the top, `scale` pixels per
/// module and a quiet zone of four modules. Returns the side in pixels and the pixels.
pub fn qr_pixels(matrix: &taco_pair::QrMatrix, scale: usize) -> (usize, Vec<u32>) {
    const QUIET: usize = 4;
    let scale = scale.max(1);
    let side = (matrix.width() + 2 * QUIET) * scale;
    let mut pixels = vec![0x00FF_FFFFu32; side * side];
    for y in 0..matrix.width() {
        for x in 0..matrix.width() {
            if !matrix.is_dark(x, y) {
                continue;
            }
            for dy in 0..scale {
                let row = ((y + QUIET) * scale + dy) * side + (x + QUIET) * scale;
                pixels[row..row + scale].fill(0);
            }
        }
    }
    (side, pixels)
}

/// The question of the confirmation box that "Leave this group" asks.
pub fn leave_text() -> String {
    "Leave the group? The node of this device stops and the device forgets the group: the device list is removed from this computer. The device key stays. Other devices of the group keep it in their list and show this one as offline; the recovery code removes it from there. A device that is alone in the group loses the group for good."
        .to_owned()
}

/// What the pairing window says about an earlier entry on the same machine, if there is one: the
/// device that joined has a new key, and the old entry stays until the recovery code removes it.
pub fn same_machine_note(joined: &taco_pair::pair::Joined) -> Option<String> {
    joined.same_machine.as_ref().map(|old| {
        format!(
            "It is on the same machine as \"{}\", which is still in the group. If that entry is the old key of this \
             machine, remove it with the recovery code.",
            old.name
        )
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
/// What the pairing window says once a device has joined.
pub fn joined_text(joined: &taco_pair::pair::Joined) -> String {
    let note = same_machine_note(joined).map(|n| format!("\n{n}")).unwrap_or_default();
    format!(
        "The device \"{}\" joined the group.{note}

You can close this window.",
        joined.name
    )
}

#[cfg_attr(not(windows), allow(dead_code))]
/// The text next to the QR code of a pairing code.
pub fn code_text(code: &str, copied: bool, minutes: u64) -> String {
    let mut text = format!(
        "Pairing code for another device. It works once and for {minutes} minutes.

{code}

"
    );
    if copied {
        text.push_str("The code is on the clipboard. ");
    }
    text.push_str(
        "On the other device choose Join a group: in the editor on a tablet, Scan QR code reads the picture above; in the editor on a desktop, Device: Join a group takes the code as text; in the tray menu, Join a group takes the code from the clipboard. Keep this window open until that device has joined.",
    );
    text
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::path::PathBuf;

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("taco-tray-pairing-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    #[test]
    fn a_code_is_found_in_what_was_copied() {
        assert_eq!(code_in("taco-pair:1:abc"), Some("taco-pair:1:abc".into()));
        assert_eq!(code_in("  \"taco-pair:1:abc\"\r\n"), Some("taco-pair:1:abc".into()));
        assert_eq!(code_in("taco-pair:1:abc def"), None);
        assert_eq!(code_in("see taco-pair:1:abc"), None);
        assert_eq!(code_in(""), None);
        assert_eq!(code_in("https://example.invalid"), None);
    }

    #[test]
    fn pairing_on_a_device_without_a_group_creates_none() {
        let node = temp("node-none");
        let refused = start_pairing(&node, LOOPBACK, 60).err().expect("no code without a group");
        assert!(refused.contains("Create a group"), "{refused}");
        assert!(!GroupDir::new(&node).has_group(), "no group whose recovery code nobody saw");
        let _ = std::fs::remove_dir_all(node);
    }

    #[test]
    fn the_next_device_joins_the_group_of_the_node() {
        let node = temp("node-new");
        let other = temp("other");
        GroupDir::new(&node).create_group("desk").unwrap();
        let host = start_pairing(&node, LOOPBACK, 60).unwrap();
        assert_eq!(join_group(&other, host.code(), "tablet"), Ok(2));
        // The node's folder lists both devices, and the other device holds the same group.
        let in_node = GroupDir::new(&node).load().unwrap();
        let in_other = GroupDir::new(&other).load().unwrap();
        assert_eq!(in_node.members().len(), 2);
        assert_eq!(in_other.members().len(), 2);
        assert_eq!(in_node.state().read().unwrap().group(), in_other.state().read().unwrap().group());
        for d in [node, other] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn pairing_in_a_group_that_exists_keeps_it() {
        let node = temp("node-has");
        GroupDir::new(&node).create_group("desk").unwrap();
        let before = GroupDir::new(&node).load().unwrap().state().read().unwrap().group();
        let host = start_pairing(&node, LOOPBACK, 60).unwrap();
        assert_eq!(GroupDir::new(&node).load().unwrap().state().read().unwrap().group(), before);
        drop(host);
        let _ = std::fs::remove_dir_all(node);
    }

    #[test]
    fn a_device_that_is_in_a_group_does_not_join_another_and_loses_nothing() {
        let a = temp("intro");
        let b = temp("joined-already");
        GroupDir::new(&a).create_group("desk").unwrap();
        let host = start_pairing(&a, LOOPBACK, 60).unwrap();
        GroupDir::new(&b).create_group("tablet").unwrap();
        let key_before = std::fs::read(b.join("device.key")).unwrap();
        let state_before = std::fs::read(b.join("group.state")).unwrap();
        let refused = join_group(&b, host.code(), "tablet").unwrap_err();
        assert!(refused.contains("already in a group"), "{refused}");
        assert_eq!(std::fs::read(b.join("device.key")).unwrap(), key_before);
        assert_eq!(std::fs::read(b.join("group.state")).unwrap(), state_before);
        for d in [a, b] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn the_qr_pixels_are_square_with_a_quiet_zone_and_dark_modules() {
        let m = taco_pair::QrMatrix::encode(b"taco").unwrap();
        let (side, pixels) = qr_pixels(&m, 3);
        assert_eq!(side, (m.width() + 8) * 3);
        assert_eq!(pixels.len(), side * side);
        assert_eq!(pixels[0], 0x00FF_FFFF, "the quiet zone is light");
        // The top-left finder module is dark, and all of its 3x3 pixels are.
        let at = |x: usize, y: usize| pixels[(4 * 3 + y) * side + 4 * 3 + x];
        assert!((0..3).all(|dy| (0..3).all(|dx| at(dx, dy) == 0)));
        assert_eq!(qr_pixels(&m, 0).0, m.width() + 8, "a scale of zero counts as one");
    }

    #[test]
    fn the_box_says_what_to_do_and_whether_the_clipboard_has_the_code() {
        let with = code_text("taco-pair:1:x", true, 5);
        assert!(with.contains("taco-pair:1:x") && with.contains("on the clipboard") && with.contains("5 minutes"));
        assert!(!code_text("taco-pair:1:x", false, 5).contains("on the clipboard"));
    }
}
