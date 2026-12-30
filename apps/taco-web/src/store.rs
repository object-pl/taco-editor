//! What the page keeps in `localStorage` between visits, and how it is written.
//!
//! The device key stays in this browser: it is generated here, never sent anywhere, and every
//! request to the node is signed with it by the transport. After pairing the page also keeps the
//! signed group state the node granted and the node's address from the code. No secret of the
//! group is kept: a browser is a member marked as such, it adds no device and never takes the
//! recovery code. Everything is text (hex and lines), so a bad value is a missing value and the
//! page pairs again.

use taco_identity::DeviceId;
use taco_net::PeerAddr;

pub const KEY_DEVICE: &str = "taco.device";
/// Where a version before round ten kept the group key; removed at the next pairing.
pub const KEY_GROUP_KEY_OLD: &str = "taco.group-key";
pub const KEY_GROUP_STATE: &str = "taco.group-state";
pub const KEY_NODE: &str = "taco.node";

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len() / 2).map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()).collect()
}

pub fn unhex32(text: &str) -> Option<[u8; 32]> {
    unhex(text)?.try_into().ok()
}

/// The node's address as lines: its device id, then the hints of a pairing code.
pub fn encode_node(addr: &PeerAddr) -> String {
    let mut lines = vec![addr.device.to_hex()];
    lines.extend(addr.to_hints());
    lines.join("\n")
}

pub fn decode_node(text: &str) -> Option<PeerAddr> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let device: DeviceId = lines.next()?.parse().ok()?;
    let hints: Vec<String> = lines.map(str::to_owned).collect();
    Some(PeerAddr::from_hints(device, &hints))
}

/// The relay a pairing code names, which the page uses as its own home relay (a browser can
/// reach the node only through one).
pub fn relay_of(addr: &PeerAddr) -> Option<&str> {
    addr.relay.as_deref()
}

#[cfg(test)]
mod tests {
    use taco_identity::DeviceKey;

    use super::*;

    #[test]
    fn hex_round_trips_and_refuses_what_is_not_hex() {
        assert_eq!(unhex(&hex(&[0, 1, 254, 255])), Some(vec![0, 1, 254, 255]));
        assert_eq!(unhex("abc"), None);
        assert_eq!(unhex("zz"), None);
        assert_eq!(unhex32(&hex(&[7u8; 32])), Some([7u8; 32]));
        assert_eq!(unhex32("00"), None);
    }

    #[test]
    fn the_node_address_round_trips_with_its_relay_and_direct_addresses() {
        let mut addr = PeerAddr::new(DeviceKey::generate().id());
        addr.relay = Some("http://192.0.2.7:3340/".into());
        addr.direct.push("192.0.2.7:4000".parse().unwrap());
        let back = decode_node(&encode_node(&addr)).unwrap();
        assert_eq!(back, addr);
        assert_eq!(relay_of(&back), Some("http://192.0.2.7:3340/"));
        assert_eq!(decode_node("not a device"), None);
        assert_eq!(decode_node(""), None);
    }
}
