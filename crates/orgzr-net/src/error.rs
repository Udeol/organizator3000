use std::path::PathBuf;

use orgzr_core::CoreError;
use orgzr_core::kit::Id;

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
    #[error("timed out")]
    Timeout,
    #[error("key file {path}: {reason}")]
    KeyFile { path: PathBuf, reason: String },
    /// No connection to the other device within the time allowed.
    #[error("the other device cannot be reached")]
    Unreachable,
    #[error("not an orgzr invite")]
    InvalidInvite,
    #[error("the invite is wrong, used, expired or cancelled")]
    InviteRefused,
    #[error("this invite comes from this device")]
    OwnInvite,
    #[error("no trusted peer with id {0}")]
    UnknownPeer(Id),
    /// The caller is not in the trusted peers of the serving side.
    #[error("the other device is not trusted")]
    UntrustedPeer,
    #[error("the other device speaks another version of the protocol")]
    IncompatibleProtocol,
    #[error("message too large: {size} bytes")]
    MessageTooLarge { size: usize },
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The other side reported an error; its reason as text.
    #[error("the other device reported: {0}")]
    Remote(String),
    #[error(transparent)]
    Core(#[from] CoreError),
}

impl NetError {
    /// A failure of the connection itself, after it was established.
    pub(crate) fn lost(cause: impl std::error::Error + Send + Sync + 'static) -> NetError {
        NetError::Io(std::io::Error::other(cause))
    }
}
