//! Pairing over the network: the introducer's service and the joining device's call.
//!
//! The service is an open route: the caller is not a member yet. What lets it in is the
//! one-time token from the QR code, checked by `taco_identity::Pairing`. The introducer signs the
//! `Add` with its own device key; the answer carries the group state and no secret.

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use taco_identity::{DeviceId, DeviceKey, GroupState, JoinGrant, JoinRequest, Pairing, PairingOffer, Signed};
use tokio::sync::mpsc;

use crate::access::Membership;
use crate::error::Result;
use crate::peers::PeerAddr;
use crate::transport::{Handler, Transport};

/// The ALPN of this service.
pub const PAIR_ALPN: &[u8] = b"taco/pair/1";

/// Seconds since the unix epoch.
pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The introducer's side. Register it with `ServerBuilder::open_service`.
pub struct PairingService {
    introducer: Arc<DeviceKey>,
    membership: Membership,
    pairing: Mutex<Pairing>,
    browser: bool,
    joined: mpsc::UnboundedSender<DeviceId>,
}

impl PairingService {
    /// The receiver yields the id of each device that joined. `introducer` is the key of the
    /// device that shows the code; it signs the `Add`.
    pub fn new(
        introducer: Arc<DeviceKey>,
        membership: Membership,
        pairing: Pairing,
    ) -> (Self, mpsc::UnboundedReceiver<DeviceId>) {
        let (joined, rx) = mpsc::unbounded_channel();
        (Self { introducer, membership, pairing: Mutex::new(pairing), browser: false, joined }, rx)
    }

    /// The devices that join through this service are browsers: their `Add` is marked, and they
    /// add nobody themselves.
    pub fn for_browsers(mut self) -> Self {
        self.browser = true;
        self
    }
}

impl Handler for PairingService {
    async fn handle(&self, _from: DeviceId, request: Vec<u8>) -> Result<Vec<u8>> {
        let request = Signed::<JoinRequest>::from_bytes(&request)?;
        let now = unix_now();
        let grant = {
            let mut pairing = self.pairing.lock().expect("pairing lock");
            self.membership.update(|state| {
                if self.browser {
                    pairing.accept_browser(&self.introducer, state, &request, now)
                } else {
                    pairing.accept(&self.introducer, state, &request, now)
                }
            })?
        };
        let _ = self.joined.send(DeviceId::from_bytes(*request.signer())?);
        Ok(grant.to_bytes()?)
    }
}

/// The joining device's side: sends the request to the introducer named in the code and
/// opens the grant. `transport` must be able to dial the introducer, so its path strategy
/// has to work with the address hints in the code.
pub async fn join<T: Transport>(
    transport: &T,
    offer: &PairingOffer,
    device: &DeviceKey,
    name: &str,
) -> Result<GroupState> {
    let peer = PeerAddr::from_hints(offer.introducer, &offer.hints);
    let request = offer.join_request(device, name)?;
    let answer = transport.call(&peer, request.to_bytes()?).await?;
    Ok(JoinGrant::from_bytes(&answer)?.open(device, &offer.group)?)
}
