//! Pairing over the network: the introducer's service and the joining device's call.
//!
//! The service is an open route: the caller is not a member yet. What lets it in is the
//! one-time token from the QR code, checked by `taco_identity::Pairing`.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use taco_identity::{DeviceId, DeviceKey, GroupKey, GroupState, JoinGrant, JoinRequest, Pairing, PairingOffer, Signed};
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
    group_key: GroupKey,
    membership: Membership,
    pairing: Mutex<Pairing>,
    joined: mpsc::UnboundedSender<DeviceId>,
}

impl PairingService {
    /// The receiver yields the id of each device that joined.
    pub fn new(
        group_key: GroupKey,
        membership: Membership,
        pairing: Pairing,
    ) -> (Self, mpsc::UnboundedReceiver<DeviceId>) {
        let (joined, rx) = mpsc::unbounded_channel();
        (Self { group_key, membership, pairing: Mutex::new(pairing), joined }, rx)
    }
}

impl Handler for PairingService {
    async fn handle(&self, _from: DeviceId, request: Vec<u8>) -> Result<Vec<u8>> {
        let request = Signed::<JoinRequest>::from_bytes(&request)?;
        let now = unix_now();
        let grant = {
            let mut pairing = self.pairing.lock().expect("pairing lock");
            self.membership.update(|state| pairing.accept(&self.group_key, state, &request, now))?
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
) -> Result<(GroupKey, GroupState)> {
    let peer = PeerAddr::from_hints(offer.introducer, &offer.hints);
    let request = offer.join_request(device, name)?;
    let answer = transport.call(&peer, request.to_bytes()?).await?;
    Ok(JoinGrant::from_bytes(&answer)?.open(device, &offer.group)?)
}
