//! Settings of a node's network side.

use std::net::SocketAddr;

use iroh::{RelayMode, RelayUrl};

use crate::error::{NetError, Result};

/// Which relays a node uses (spec 10). A company installation that handles client code points
/// this at its own relay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RelayChoice {
    /// The public relays operated by the iroh project.
    #[default]
    Public,
    /// One or more relays of the user's own, for example `https://relay.example.com/`.
    Own(Vec<String>),
    /// No relay: direct connections only.
    None,
}

#[derive(Clone, Debug, Default)]
pub struct NetConfig {
    pub relay: RelayChoice,
    /// Local address to bind. `None` binds all interfaces on a random port.
    pub bind: Option<SocketAddr>,
}

impl NetConfig {
    pub fn with_relay(mut self, relay: RelayChoice) -> Self {
        self.relay = relay;
        self
    }

    pub fn with_bind(mut self, bind: SocketAddr) -> Self {
        self.bind = Some(bind);
        self
    }

    pub(crate) fn relay_mode(&self) -> Result<RelayMode> {
        match &self.relay {
            RelayChoice::Public => Ok(RelayMode::Default),
            RelayChoice::None => Ok(RelayMode::Disabled),
            RelayChoice::Own(urls) => {
                if urls.is_empty() {
                    return Err(NetError::Config("own relay list is empty".into()));
                }
                let parsed: Result<Vec<RelayUrl>> = urls
                    .iter()
                    .map(|u| u.parse::<RelayUrl>().map_err(|e| NetError::Config(format!("relay url {u}: {e}"))))
                    .collect();
                Ok(RelayMode::custom(parsed?))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_relays_are_the_default() {
        assert_eq!(NetConfig::default().relay, RelayChoice::Public);
        assert!(matches!(NetConfig::default().relay_mode().unwrap(), RelayMode::Default));
    }

    #[test]
    fn own_relay_is_parsed_and_validated() {
        let config = NetConfig::default().with_relay(RelayChoice::Own(vec!["https://relay.example.com".into()]));
        assert!(matches!(config.relay_mode().unwrap(), RelayMode::Custom(_)));
        let bad = NetConfig::default().with_relay(RelayChoice::Own(vec!["::".into()]));
        assert!(bad.relay_mode().is_err());
        let empty = NetConfig::default().with_relay(RelayChoice::Own(vec![]));
        assert!(empty.relay_mode().is_err());
    }

    #[test]
    fn relay_can_be_switched_off() {
        let config = NetConfig::default().with_relay(RelayChoice::None);
        assert!(matches!(config.relay_mode().unwrap(), RelayMode::Disabled));
    }
}
