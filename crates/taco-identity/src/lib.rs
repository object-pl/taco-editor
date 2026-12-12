//! Keys, the device group, signatures, encryption of session state (age format) and revocation
//! (spec 11). The first device creates the group and later devices join by QR code. There is no
//! account and no recovery phrase: losing every device means creating a new group.
//!
//! The crate does no I/O and reads no clock. Timestamps are unix seconds passed by the caller.
//!
//! - [`keys`]: [`DeviceKey`] (also the iroh identity), [`GroupKey`] and their public ids.
//! - [`signed`]: [`Signed`], a document with a domain-separated ed25519 signature.
//! - [`group`]: the signed device list, signed revocations and [`GroupState`] that checks both.
//! - [`machine`]: the keyed hash that tells a device that joins again from a new one.
//! - [`pairing`]: the QR payload, the join request and the grant that carries the group key.
//! - [`qr`]: the module matrix of a QR code.
//! - [`crypt`]: encryption to a set of devices in the age format.

pub mod crypt;
pub mod error;
pub mod group;
pub mod keys;
pub mod machine;
pub mod pairchannel;
pub mod pairing;
pub mod qr;
pub mod signed;

pub use error::IdentityError;
pub use group::{
    DeviceEntry, DeviceList, GroupState, KeyRotation, KeyShare, MAX_NAME_CHARS, MachineRecord, Message, NameRecord,
    RemovedDevice, Revocation, RotationConflict, clean_name,
};
pub use keys::{DeviceId, DeviceKey, GroupId, GroupKey};
pub use machine::MachineHint;
pub use pairing::{Introduction, JoinCandidate, JoinGrant, JoinRequest, MAX_INTRODUCTIONS, Pairing, PairingOffer};
pub use qr::{QrMatrix, Scanned, scan_luma};
pub use signed::{Document, Signed, Signer, sign_raw, verify_raw};
