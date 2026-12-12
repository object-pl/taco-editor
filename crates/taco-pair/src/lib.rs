//! The device's identity folder and pairing with a code (spec 11.1).
//!
//! - [`identity`]: the group directory on disk (`device.key`, `group.state`) and the identity
//!   loaded from it.
//! - [`writer`]: the one process that writes `group.state`, and the inbox of requests to it.
//! - [`machine`]: which physical machine this is, as a hash for the introducer.
//! - [`naming`]: what this device is called in the group.
//! - [`migrate`]: takes the group of the old `identity` folder over into the group directory of the node.
//! - [`pair`]: the introducer ([`pair::PairHost`]) and the joining device ([`pair::join`]), over the
//!   relay and the local network at once.
//! - `net`: the relay path of [`pair`], over `taco-net` (not in the browser build).
//!
//! The editor (`taco-app`) and the tray of the node (`apps/taco-tray`) use the same code on the
//! same folder, the group directory of the node, so a device is in one group.

pub mod identity;
pub mod machine;
pub mod migrate;
pub mod naming;
#[cfg(not(target_arch = "wasm32"))]
pub mod net;
pub mod pair;
pub mod writer;

/// The QR code of a pairing code, for a window to draw ([`pair::PairHost::qr`]).
pub use taco_identity::QrMatrix;
