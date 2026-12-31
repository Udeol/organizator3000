//! What a command answers when it fails: a code that the UI translates, never a sentence.

use orgzr_core::CoreError;
use orgzr_net::NetError;
use serde::Serialize;

/// The variant's name in snake_case.
pub fn error_code(error: &NetError) -> &'static str {
    match error {
        NetError::Io(_) => "io",
        NetError::Timeout => "timeout",
        NetError::KeyFile { .. } => "key_file",
        NetError::Unreachable => "unreachable",
        NetError::InvalidInvite => "invalid_invite",
        NetError::InviteRefused => "invite_refused",
        NetError::OwnInvite => "own_invite",
        NetError::UnknownPeer(_) => "unknown_peer",
        NetError::UntrustedPeer => "untrusted_peer",
        NetError::IncompatibleProtocol => "incompatible_protocol",
        NetError::MessageTooLarge { .. } => "message_too_large",
        NetError::Protocol(_) => "protocol",
        NetError::Remote(_) => "remote",
        NetError::Core(_) => "core",
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct AppError {
    code: &'static str,
}

impl AppError {
    pub(crate) const fn new(code: &'static str) -> Self {
        Self { code }
    }

    pub fn code(&self) -> &'static str {
        self.code
    }
}

// The cause only goes to the log.
impl From<NetError> for AppError {
    fn from(error: NetError) -> Self {
        eprintln!("orgzr: {error}");
        Self::new(error_code(&error))
    }
}

impl From<CoreError> for AppError {
    fn from(error: CoreError) -> Self {
        eprintln!("orgzr: {error}");
        Self::new(match error {
            CoreError::InvalidName(_) => "invalid_name",
            _ => "database",
        })
    }
}
