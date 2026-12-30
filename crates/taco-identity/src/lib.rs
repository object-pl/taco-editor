//! Keys, the device group, signatures and encryption of session state (age format) (spec 11).
//! The first device creates the group and shows its recovery code once; later devices join by QR
//! code. Only the recovery code removes a device (docs/security.md, "Membership signed by device
//! keys and the recovery key").
//!
//! The crate does no I/O and reads no clock. Timestamps are unix seconds passed by the caller.
//!
//! - [`keys`]: [`DeviceKey`] (also the iroh identity) and the public ids of devices and groups.
//! - [`recovery`]: the recovery code and the [`RecoveryKey`] it stands for; its public key is the group id.
//! - [`signed`]: [`Signed`], a document with a domain-separated ed25519 signature.
//! - [`group`]: member lists signed with the recovery key, `Add` entries signed by members, and
//!   [`GroupState`] that computes the members from both.
//! - [`machine`]: the keyed hash that tells a device that joins again from a new one.
//! - [`pairing`]: the QR payload, the join request and the grant that carries the group state.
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
pub mod recovery;
pub mod signed;

pub use error::IdentityError;
pub use group::{
    Add, DeviceEntry, DeviceRecord, GroupState, ListMember, MAX_ADDERS, MAX_ADDS_PER_AUTHOR, MAX_ADDS_PER_EPOCH,
    MAX_LIST_ADDERS, MAX_LISTS_PER_EPOCH, MAX_MEMBERS, MAX_NAME_CHARS, MAX_REMOVAL_LISTS, MAX_REMOVED, MAX_STATE_BYTES,
    MemberList, MemberLists, Message, RawState, clean_name,
};
pub use keys::{DeviceId, DeviceKey, GroupId};
pub use machine::MachineHint;
pub use pairing::{Introduction, JoinCandidate, JoinGrant, JoinRequest, MAX_INTRODUCTIONS, Pairing, PairingOffer};
pub use qr::{QrMatrix, Scanned, scan_luma};
pub use recovery::{CodeError, RecoveryCode, RecoveryKey};
pub use signed::{Document, Signed, Signer, sign_raw, verify_raw};
