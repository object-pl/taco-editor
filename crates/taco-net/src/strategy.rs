//! The path a connection takes: directly, through the relay, or whichever works (spec 10).
//!
//! A strategy turns what is known about a peer into the address iroh dials. With both a relay
//! and direct addresses iroh starts through the relay and moves to a direct path once hole
//! punching succeeds. `Direct` and `RelayOnly` pin the path, for the LAN-only case and for
//! tests of the relay.

use iroh::{EndpointAddr, EndpointId, RelayUrl, TransportAddr};

use crate::error::{NetError, Result};
use crate::peers::PeerAddr;

pub trait PathStrategy: Send + Sync {
    fn plan(&self, peer: &PeerAddr) -> Result<EndpointAddr>;

    /// Whether a peer that has no relay of its own may be dialed through the relay this node is
    /// attached to. Strategies that pin the path say no.
    fn may_use_home_relay(&self) -> bool {
        false
    }
}

fn endpoint_id(peer: &PeerAddr) -> Result<EndpointId> {
    EndpointId::from_bytes(peer.device.as_bytes())
        .map_err(|e| NetError::Config(format!("device id is not an endpoint id: {e}")))
}

fn relay_addr(peer: &PeerAddr) -> Result<Option<TransportAddr>> {
    match &peer.relay {
        None => Ok(None),
        Some(url) => {
            let url: RelayUrl = url.parse().map_err(|e| NetError::Config(format!("relay url {url}: {e}")))?;
            Ok(Some(TransportAddr::Relay(url)))
        }
    }
}

fn direct_addrs(peer: &PeerAddr) -> impl Iterator<Item = TransportAddr> + '_ {
    peer.direct.iter().copied().map(TransportAddr::Ip)
}

/// Only the IP addresses the peer published. Fails when there are none.
pub struct Direct;

impl PathStrategy for Direct {
    fn plan(&self, peer: &PeerAddr) -> Result<EndpointAddr> {
        if peer.direct.is_empty() {
            return Err(NetError::NoPath(peer.device.short()));
        }
        Ok(EndpointAddr::from_parts(endpoint_id(peer)?, direct_addrs(peer)))
    }
}

/// Only the relay the peer is attached to. Fails when the peer published none.
pub struct RelayOnly;

impl PathStrategy for RelayOnly {
    fn plan(&self, peer: &PeerAddr) -> Result<EndpointAddr> {
        let relay = relay_addr(peer)?.ok_or_else(|| NetError::NoPath(peer.device.short()))?;
        Ok(EndpointAddr::from_parts(endpoint_id(peer)?, [relay]))
    }
}

/// The choice a node makes in its settings (`--paths`): everything known, or the relay only.
/// With `RelayOnly` the endpoint also has no IP transport (see `NetConfig::paths`), so nothing
/// can take a direct path, whatever the other side offers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Paths {
    #[default]
    Auto,
    RelayOnly,
}

impl Paths {
    /// `auto` or `relay`.
    pub fn parse(text: &str) -> Result<Self> {
        match text.trim() {
            "auto" => Ok(Self::Auto),
            "relay" => Ok(Self::RelayOnly),
            other => Err(NetError::Config(format!("unknown paths `{other}`: auto or relay"))),
        }
    }
}

impl PathStrategy for Paths {
    fn may_use_home_relay(&self) -> bool {
        matches!(self, Paths::Auto)
    }

    fn plan(&self, peer: &PeerAddr) -> Result<EndpointAddr> {
        match self {
            Paths::Auto => Auto.plan(peer),
            Paths::RelayOnly => RelayOnly.plan(peer),
        }
    }
}

/// Everything known; iroh picks and upgrades the path. This is the default.
pub struct Auto;

impl PathStrategy for Auto {
    fn may_use_home_relay(&self) -> bool {
        true
    }

    fn plan(&self, peer: &PeerAddr) -> Result<EndpointAddr> {
        let mut addrs: Vec<TransportAddr> = direct_addrs(peer).collect();
        addrs.extend(relay_addr(peer)?);
        if addrs.is_empty() {
            return Err(NetError::NoPath(peer.device.short()));
        }
        Ok(EndpointAddr::from_parts(endpoint_id(peer)?, addrs))
    }
}

#[cfg(test)]
mod tests {
    use taco_identity::DeviceKey;

    use super::*;

    fn peer(relay: bool, direct: bool) -> PeerAddr {
        let mut p = PeerAddr::new(DeviceKey::generate().id());
        if relay {
            p.relay = Some("https://relay.example/".into());
        }
        if direct {
            p.direct.push("192.0.2.1:5000".parse().unwrap());
        }
        p
    }

    #[test]
    fn direct_uses_only_ip_addresses() {
        let addr = Direct.plan(&peer(true, true)).unwrap();
        assert_eq!(addr.addrs.len(), 1);
        assert!(addr.addrs.iter().all(|a| a.is_ip()));
        assert!(matches!(Direct.plan(&peer(true, false)), Err(NetError::NoPath(_))));
    }

    #[test]
    fn relay_only_uses_only_the_relay() {
        let addr = RelayOnly.plan(&peer(true, true)).unwrap();
        assert_eq!(addr.addrs.len(), 1);
        assert!(addr.addrs.iter().all(|a| a.is_relay()));
        assert!(matches!(RelayOnly.plan(&peer(false, true)), Err(NetError::NoPath(_))));
    }

    #[test]
    fn auto_uses_everything() {
        assert_eq!(Auto.plan(&peer(true, true)).unwrap().addrs.len(), 2);
        assert_eq!(Auto.plan(&peer(false, true)).unwrap().addrs.len(), 1);
        assert!(Auto.plan(&peer(false, false)).is_err());
    }

    #[test]
    fn the_paths_setting_picks_the_strategy() {
        assert_eq!(Paths::parse("auto").unwrap(), Paths::Auto);
        assert_eq!(Paths::parse("relay\n").unwrap(), Paths::RelayOnly);
        assert!(Paths::parse("direct").is_err());
        assert_eq!(Paths::default().plan(&peer(true, true)).unwrap().addrs.len(), 2);
        let relay_only = Paths::RelayOnly.plan(&peer(true, true)).unwrap();
        assert!(relay_only.addrs.iter().all(|a| a.is_relay()));
    }

    #[test]
    fn a_bad_relay_url_is_a_config_error() {
        let mut p = peer(false, false);
        p.relay = Some("not a url".into());
        assert!(matches!(RelayOnly.plan(&p), Err(NetError::Config(_))));
    }
}
