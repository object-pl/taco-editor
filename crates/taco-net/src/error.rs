use taco_identity::IdentityError;

/// Application close code a node uses when it refuses a device that is not (or no longer) in
/// the group.
pub const CLOSE_REFUSED: u32 = 403;

/// Application close code (with [`BACKGROUND_REASON`]) of a node that closes its endpoint because
/// its app went to the background: the device is asleep, not gone.
pub const CLOSE_BACKGROUND: u32 = 410;

/// The reason text sent with [`CLOSE_BACKGROUND`].
pub const BACKGROUND_REASON: &[u8] = b"background";

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("cannot start the endpoint: {0}")]
    Bind(String),
    #[error("cannot connect to {peer}: {reason}")]
    Connect { peer: String, reason: String },
    /// The peer closed the connection because this device is not a member of its group.
    #[error("the peer refused this device: {0}")]
    Refused(String),
    /// This node does not call the device: the group does not admit it (it was removed).
    #[error("{0} is not a member of the group")]
    NotMember(String),
    #[error("connection failed: {0}")]
    Io(String),
    /// The peer handled the request and answered with an error.
    #[error("the peer answered with an error: {0}")]
    Remote(String),
    #[error("message larger than {0} bytes")]
    TooLarge(usize),
    #[error("malformed frame: {0}")]
    Frame(&'static str),
    #[error("no address to reach {0} on the chosen path")]
    NoPath(String),
    #[error("invalid configuration: {0}")]
    Config(String),
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

impl NetError {
    /// Whether a new connection could help. Refusals and errors the peer reported stay the
    /// same on a second try.
    pub fn is_retryable(&self) -> bool {
        matches!(self, NetError::Connect { .. } | NetError::Io(_))
    }
}

pub type Result<T> = std::result::Result<T, NetError>;
