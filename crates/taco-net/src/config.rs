//! Settings of a node's network side.

use std::net::SocketAddr;

use iroh::{RelayMode, RelayUrl};

use crate::error::{NetError, Result};
use crate::strategy::Paths;

/// Which relays a node uses (spec 10). A company installation that handles client code points
/// this at its own relay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RelayChoice {
    /// One public relay of the iroh project, the same for every device: `euc1`, in Europe. A relay
    /// only delivers to clients attached to it, so devices that pick their relay by latency (see
    /// [`PublicNearest`](Self::PublicNearest)) cannot reach each other whenever two of them pick
    /// different ones, and on a link with jitter (satellite, mobile) one device switches back and
    /// forth. One fixed relay removes that. A group outside Europe, or one that has its own relay,
    /// names it with [`Own`](Self::Own).
    #[default]
    Public,
    /// All public relays of the iroh project; each device attaches to the one with the lowest
    /// latency. Devices of one group can end up on different relays and miss each other.
    PublicNearest,
    /// One or more relays of the user's own, for example `https://relay.example.com/`.
    Own(Vec<String>),
    /// No relay: direct connections only.
    None,
}

impl RelayChoice {
    /// Reads the setting that `--relay` and the `relay` file of a group directory use: `public`,
    /// `public-nearest`, `none`, or the URLs of relays of your own separated by commas or white space. Empty text is
    /// `public`. A URL that is not `http://` or `https://` is refused.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        match text {
            "" | "public" => Ok(Self::Public),
            "public-nearest" => Ok(Self::PublicNearest),
            "none" => Ok(Self::None),
            urls => {
                let list: Vec<String> = urls
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|u| !u.is_empty())
                    .map(str::to_owned)
                    .collect();
                for url in &list {
                    if !(url.starts_with("http://") || url.starts_with("https://")) {
                        return Err(NetError::Config(format!(
                            "unknown relay choice `{url}`: public, none or the URL of a relay (http:// or https://)"
                        )));
                    }
                    url.parse::<RelayUrl>().map_err(|e| NetError::Config(format!("relay url {url}: {e}")))?;
                }
                Ok(Self::Own(list))
            }
        }
    }

    /// The relay a node with this choice attaches to, when that is known without asking the network:
    /// the fixed public relay, or the first relay of your own. `None` for no relay and for the
    /// nearest public one (it is picked by latency after the start).
    pub fn known_url(&self) -> Option<String> {
        let url = match self {
            Self::Public => format!("https://{}", iroh::defaults::prod::EU_RELAY_HOSTNAME),
            Self::Own(urls) => urls.first()?.clone(),
            Self::PublicNearest | Self::None => return None,
        };
        url.parse::<RelayUrl>().ok().map(|u| u.to_string())
    }

    /// The text [`parse`](Self::parse) reads back.
    pub fn to_setting(&self) -> String {
        match self {
            Self::Public => "public".into(),
            Self::PublicNearest => "public-nearest".into(),
            Self::None => "none".into(),
            Self::Own(urls) => urls.join(","),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct NetConfig {
    pub relay: RelayChoice,
    /// Local address to bind. `None` binds all interfaces on a random port.
    pub bind: Option<SocketAddr>,
    /// `Paths::RelayOnly` removes the IP transports from the endpoint: the node is reached and
    /// reaches others through the relay only. It needs a relay.
    pub paths: Paths,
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

    pub fn with_paths(mut self, paths: Paths) -> Self {
        self.paths = paths;
        self
    }

    pub(crate) fn relay_mode(&self) -> Result<RelayMode> {
        match &self.relay {
            RelayChoice::Public => {
                let url = format!("https://{}", iroh::defaults::prod::EU_RELAY_HOSTNAME);
                let url = url.parse::<RelayUrl>().map_err(|e| NetError::Config(format!("relay url {url}: {e}")))?;
                Ok(RelayMode::custom([url]))
            }
            RelayChoice::PublicNearest => Ok(RelayMode::Default),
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
    fn the_default_is_one_public_relay_for_every_device() {
        assert_eq!(NetConfig::default().relay, RelayChoice::Public);
        let RelayMode::Custom(map) = NetConfig::default().relay_mode().unwrap() else { panic!("one fixed relay") };
        let urls: Vec<String> = map.urls::<Vec<_>>().iter().map(|u| u.to_string()).collect();
        assert_eq!(urls, vec!["https://euc1-1.relay.n0.iroh.link./".to_string()]);
    }

    #[test]
    fn the_nearest_public_relay_is_chosen_by_name() {
        let choice = RelayChoice::parse("public-nearest").unwrap();
        assert_eq!(choice, RelayChoice::PublicNearest);
        assert_eq!(RelayChoice::parse(&choice.to_setting()).unwrap(), choice);
        assert!(matches!(NetConfig::default().with_relay(choice).relay_mode().unwrap(), RelayMode::Default));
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
    fn the_setting_text_is_read_and_written_back() {
        assert_eq!(RelayChoice::parse("").unwrap(), RelayChoice::Public);
        assert_eq!(
            RelayChoice::parse(
                " public
"
            )
            .unwrap(),
            RelayChoice::Public
        );
        assert_eq!(RelayChoice::parse("none").unwrap(), RelayChoice::None);
        let own = RelayChoice::parse(
            "https://relay.example.net/, http://192.0.2.1:3340
",
        )
        .unwrap();
        assert_eq!(own, RelayChoice::Own(vec!["https://relay.example.net/".into(), "http://192.0.2.1:3340".into()]));
        assert_eq!(RelayChoice::parse(&own.to_setting()).unwrap(), own);
        assert!(RelayChoice::parse("relay.example.net").is_err());
        assert!(RelayChoice::parse("ftp://relay.example.net").is_err());
    }

    #[test]
    fn the_relay_a_node_attaches_to_is_known_before_the_start_unless_it_is_picked_by_latency() {
        assert_eq!(RelayChoice::Public.known_url().as_deref(), Some("https://euc1-1.relay.n0.iroh.link./"));
        let own = RelayChoice::Own(vec!["https://relay.example.net".into(), "https://second.example.net/".into()]);
        assert_eq!(own.known_url().as_deref(), Some("https://relay.example.net/"));
        assert_eq!(RelayChoice::PublicNearest.known_url(), None);
        assert_eq!(RelayChoice::None.known_url(), None);
    }

    #[test]
    fn relay_can_be_switched_off() {
        let config = NetConfig::default().with_relay(RelayChoice::None);
        assert!(matches!(config.relay_mode().unwrap(), RelayMode::Disabled));
    }
}
