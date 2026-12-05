//! Local network transport for orgzr sync: one-time pairing, then authenticated sessions.
//! Stub: public interface from docs/specs/sync-network.md, not implemented yet.

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::Duration;

use orgzr_core::kit::Id;
use orgzr_core::{Core, CoreError, MergeReport, Strategy, TrustedPeer};

/// Static X25519 key pair of this device.
pub struct Identity {
    _secret: [u8; 32],
    public: [u8; 32],
}

impl Identity {
    pub fn generate() -> Identity {
        todo!()
    }

    /// Reads the key file, or creates it (32 raw bytes, mode 0600) if missing.
    pub fn load_or_create(_path: &Path) -> Result<Identity, NetError> {
        todo!()
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.public
    }
}

/// `<db>.key`, next to the database.
pub fn key_path(_db: &Path) -> PathBuf {
    todo!()
}

pub struct Options {
    /// Read/write timeout for every network step except waiting for the user.
    pub io_timeout: Duration,
    /// How long pairing waits for the other side's confirmation.
    pub confirm_timeout: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            io_timeout: Duration::from_secs(30),
            confirm_timeout: Duration::from_secs(120),
        }
    }
}

/// What the user compares during pairing.
pub struct PairingRequest {
    pub code: String,
    pub peer_name: String,
    pub peer_id: Id,
}

pub fn pair_listen(
    _listener: &TcpListener,
    _core: &mut Core,
    _id: &Identity,
    _name: &str,
    _options: &Options,
    _confirm: impl FnOnce(&PairingRequest) -> bool,
) -> Result<TrustedPeer, NetError> {
    todo!()
}

pub fn pair_connect(
    _addr: SocketAddr,
    _core: &mut Core,
    _id: &Identity,
    _name: &str,
    _options: &Options,
    _confirm: impl FnOnce(&PairingRequest) -> bool,
) -> Result<TrustedPeer, NetError> {
    todo!()
}

pub struct SessionReport {
    pub peer: TrustedPeer,
    pub merge: MergeReport,
}

pub fn sync_serve(
    _listener: &TcpListener,
    _core: &mut Core,
    _id: &Identity,
    _options: &Options,
) -> Result<SessionReport, NetError> {
    todo!()
}

/// `plugs` empty means all plugs.
pub fn sync_connect(
    _addr: SocketAddr,
    _core: &mut Core,
    _id: &Identity,
    _peer: Id,
    _plugs: &[&str],
    _strategies: BTreeMap<String, Strategy>,
    _options: &Options,
) -> Result<SessionReport, NetError> {
    todo!()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Pair,
    Sync,
}

/// Advertises `_orgzr._tcp.local.` until dropped.
pub struct Advertisement {}

pub fn advertise(
    _name: &str,
    _device_id: Id,
    _mode: Mode,
    _port: u16,
) -> Result<Advertisement, NetError> {
    todo!()
}

pub struct Found {
    pub name: String,
    pub device_id: Id,
    pub addr: SocketAddr,
}

/// Listeners in `mode` seen within `wait`.
pub fn browse(_mode: Mode, _wait: Duration) -> Result<Vec<Found>, NetError> {
    todo!()
}

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
    #[error("timed out")]
    Timeout,
    #[error("key file {path}: {reason}")]
    KeyFile { path: PathBuf, reason: String },
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("the other device is not trusted")]
    UntrustedPeer,
    #[error("pairing rejected")]
    PairingRejected,
    #[error("the other device is listening in the other mode")]
    WrongMode,
    #[error("incompatible protocol: ours {ours}, theirs {theirs}")]
    IncompatibleProtocol { ours: u32, theirs: u32 },
    #[error("message too large: {size} bytes")]
    MessageTooLarge { size: usize },
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("the other device reported: {0}")]
    Remote(String),
    #[error(transparent)]
    Core(#[from] CoreError),
}
