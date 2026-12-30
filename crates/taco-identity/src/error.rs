/// Everything that can go wrong in this crate. Messages never contain key material.
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error("malformed data: {0}")]
    Malformed(&'static str),
    #[error("encoding failed: {0}")]
    Encoding(String),
    #[error("signature does not verify")]
    BadSignature,
    #[error("signed by a key that is not allowed to sign this document")]
    WrongSigner,
    #[error("document belongs to another group")]
    WrongGroup,
    #[error("device is not a member of the group")]
    NotMember,
    #[error("device was removed from the group")]
    Removed,
    #[error("device is already a member")]
    AlreadyMember,
    #[error("this device has added as many devices as it may until the recovery code is used again")]
    Budget,
    #[error("pairing code expired")]
    Expired,
    #[error("pairing code was already used")]
    AlreadyUsed,
    #[error("pairing token is wrong")]
    BadToken,
    #[error("no device to encrypt to")]
    NoRecipients,
    #[error("encryption failed: {0}")]
    Encrypt(String),
    #[error("decryption failed: {0}")]
    Decrypt(String),
    #[error("qr code: {0}")]
    Qr(String),
}

pub type Result<T> = std::result::Result<T, IdentityError>;
