//! Local network transport for orgzr sync: one-time pairing, then authenticated sessions.
//! Blocking TCP, Noise XX, wire protocol v1 (docs/specs/sync-network.md).

mod channel;
mod discovery;

use std::collections::BTreeMap;
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use orgzr_core::kit::{Id, now_ms};
use orgzr_core::{Core, CoreError, MergeOptions, MergeReport, Snapshot, Strategy, TrustedPeer};
use serde::{Deserialize, Serialize};

use channel::{Channel, Reason};
pub use discovery::{Advertisement, Found, advertise, browse};

/// Static X25519 key pair of this device.
pub struct Identity {
    secret: [u8; 32],
    public: [u8; 32],
}

impl Identity {
    pub fn generate() -> Identity {
        let pair = snow::Builder::new(channel::PATTERN.parse().expect("valid pattern"))
            .generate_keypair()
            .expect("key generation");
        Identity {
            secret: pair.private.try_into().expect("32-byte key"),
            public: pair.public.try_into().expect("32-byte key"),
        }
    }

    /// Reads the key file, or creates it (32 raw bytes, mode 0600) if missing.
    pub fn load_or_create(path: &Path) -> Result<Identity, NetError> {
        let key_error = |reason: String| NetError::KeyFile {
            path: path.to_path_buf(),
            reason,
        };
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::create(path),
            Err(e) => return Err(key_error(e.to_string())),
        };
        let secret: [u8; 32] = bytes
            .try_into()
            .map_err(|_| key_error("expected 32 bytes".into()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path)?.permissions().mode();
            if mode & 0o077 != 0 {
                return Err(key_error(format!(
                    "permissions {:o} are too open, expected 600",
                    mode & 0o777
                )));
            }
        }
        Ok(Identity {
            public: public_of(&secret),
            secret,
        })
    }

    fn create(path: &Path) -> Result<Identity, NetError> {
        let id = Identity::generate();
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path)?.write_all(&id.secret)?;
        Ok(id)
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.public
    }
}

fn public_of(secret: &[u8; 32]) -> [u8; 32] {
    use snow::resolvers::{CryptoResolver, DefaultResolver};
    let mut dh = DefaultResolver
        .resolve_dh(&snow::params::DHChoice::Curve25519)
        .expect("curve25519 is built in");
    dh.set(secret);
    dh.pubkey().try_into().expect("32-byte key")
}

/// `<db>.key`, next to the database (same rule as `orgzr_core::lock_path`).
pub fn key_path(db: &Path) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(".key");
    PathBuf::from(name)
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
#[derive(Debug, Clone)]
pub struct PairingRequest {
    pub code: String,
    pub peer_name: String,
    pub peer_id: Id,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Pair,
    Sync,
}

pub struct SessionReport {
    pub peer: TrustedPeer,
    pub merge: MergeReport,
}

fn connect(addr: SocketAddr, id: &Identity, options: &Options) -> Result<Channel, NetError> {
    let stream = TcpStream::connect_timeout(&addr, options.io_timeout)?;
    Channel::handshake(stream, id, true, options.io_timeout)
}

fn accept(listener: &TcpListener, id: &Identity, options: &Options) -> Result<Channel, NetError> {
    let (stream, _) = listener.accept()?;
    Channel::handshake(stream, id, false, options.io_timeout)
}

pub fn pair_listen(
    listener: &TcpListener,
    core: &mut Core,
    id: &Identity,
    name: &str,
    options: &Options,
    confirm: impl FnOnce(&PairingRequest) -> bool,
) -> Result<TrustedPeer, NetError> {
    let mut ch = accept(listener, id, options)?;
    let hello = ch.recv_hello(Mode::Pair)?;
    ch.send_hello(Mode::Pair, core.device_id(), name)?;
    finish_pairing(ch, hello, core, options, confirm)
}

pub fn pair_connect(
    addr: SocketAddr,
    core: &mut Core,
    id: &Identity,
    name: &str,
    options: &Options,
    confirm: impl FnOnce(&PairingRequest) -> bool,
) -> Result<TrustedPeer, NetError> {
    let mut ch = connect(addr, id, options)?;
    ch.send_hello(Mode::Pair, core.device_id(), name)?;
    let hello = ch.recv_hello(Mode::Pair)?;
    finish_pairing(ch, hello, core, options, confirm)
}

/// Both users compare the code; the peer is stored only if both say yes.
fn finish_pairing(
    mut ch: Channel,
    hello: channel::Hello,
    core: &mut Core,
    options: &Options,
    confirm: impl FnOnce(&PairingRequest) -> bool,
) -> Result<TrustedPeer, NetError> {
    let accepted = confirm(&PairingRequest {
        code: ch.code(),
        peer_name: hello.name.clone(),
        peer_id: hello.device_id,
    });
    ch.send_confirm(accepted)?;
    ch.set_timeout(options.confirm_timeout);
    // Always read the answer, even after saying no: closing early could reset the connection
    // before the other side has read ours.
    if !(ch.recv_confirm()? && accepted) {
        return Err(NetError::PairingRejected);
    }
    let peer = TrustedPeer {
        device_id: hello.device_id,
        name: hello.name,
        public_key: ch.remote_key,
        paired_at: now_ms(),
    };
    core.trust_peer(&peer)?;
    Ok(peer)
}

pub fn sync_serve(
    listener: &TcpListener,
    core: &mut Core,
    id: &Identity,
    options: &Options,
) -> Result<SessionReport, NetError> {
    let mut ch = accept(listener, id, options)?;
    let hello = ch.recv_hello(Mode::Sync)?;
    let peer = core
        .trusted_peers()?
        .into_iter()
        .find(|p| p.public_key == ch.remote_key && p.device_id == hello.device_id);
    let Some(peer) = peer else {
        return ch.fail(Reason::Untrusted, NetError::UntrustedPeer);
    };
    let name = hello_name(core)?;
    ch.send_hello(Mode::Sync, core.device_id(), &name)?;

    let remote = recv_peer_snapshot(&mut ch, &peer)?;
    let plugs = plug_ids(&remote);
    let plugs: Vec<&str> = plugs.iter().map(String::as_str).collect();
    let mut ours = ch.or_internal(core.export(&plugs))?;
    ours.ack = Some(remote.seq);
    ours.strategies = remote.strategies.clone();
    let acked_seq = Some(ours.seq);
    ch.send_snapshot(ours)?;
    let strategies = remote.strategies.clone();
    let merge = ch.or_internal(merge(core, &remote, strategies, acked_seq))?;
    Ok(SessionReport { peer, merge })
}

/// `plugs` empty means all plugs.
pub fn sync_connect(
    addr: SocketAddr,
    core: &mut Core,
    id: &Identity,
    peer: Id,
    plugs: &[&str],
    strategies: BTreeMap<String, Strategy>,
    options: &Options,
) -> Result<SessionReport, NetError> {
    let mut ch = connect(addr, id, options)?;
    let name = hello_name(core)?;
    ch.send_hello(Mode::Sync, core.device_id(), &name)?;
    let hello = ch.recv_hello(Mode::Sync)?;
    let expected = core
        .trusted_peers()?
        .into_iter()
        .find(|p| p.device_id == peer)
        .filter(|p| p.public_key == ch.remote_key && p.device_id == hello.device_id);
    let Some(peer) = expected else {
        return ch.fail(Reason::Untrusted, NetError::UntrustedPeer);
    };

    let mut ours = ch.or_internal(core.export(plugs))?;
    ours.strategies = strategies.clone();
    ch.send_snapshot(ours)?;
    let remote = recv_peer_snapshot(&mut ch, &peer)?;
    let acked_seq = remote.ack;
    let merge = ch.or_internal(merge(core, &remote, strategies, acked_seq))?;
    Ok(SessionReport { peer, merge })
}

/// Our name in a sync hello; the other side refuses an empty one.
fn hello_name(core: &Core) -> Result<String, CoreError> {
    Ok(core.device_name()?.unwrap_or_else(|| "unnamed".into()))
}

fn recv_peer_snapshot(ch: &mut Channel, peer: &TrustedPeer) -> Result<Snapshot, NetError> {
    let snapshot = ch.recv_snapshot()?;
    if snapshot.device_id != peer.device_id {
        return ch.fail(
            Reason::Protocol,
            NetError::Protocol("snapshot from another device".into()),
        );
    }
    Ok(snapshot)
}

fn plug_ids(snapshot: &Snapshot) -> Vec<String> {
    snapshot.plugs.iter().map(|p| p.id.clone()).collect()
}

/// Merges `remote` for the plugs it carries.
fn merge(
    core: &mut Core,
    remote: &Snapshot,
    mut strategies: BTreeMap<String, Strategy>,
    acked_seq: Option<i64>,
) -> Result<MergeReport, CoreError> {
    let plugs = plug_ids(remote);
    strategies.retain(|plug, _| plugs.contains(plug));
    core.merge(
        remote,
        &MergeOptions {
            strategies,
            acked_seq,
        },
    )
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
    /// The other side's key is not in the trusted peers (sync) or not the expected one.
    #[error("the other device is not trusted")]
    UntrustedPeer,
    /// One side answered no during pairing.
    #[error("pairing rejected")]
    PairingRejected,
    /// The other side is listening in the other mode (pair vs sync).
    #[error("the other device is listening in the other mode")]
    WrongMode,
    #[error("incompatible protocol: ours {ours}, theirs {theirs}")]
    IncompatibleProtocol { ours: u32, theirs: u32 },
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
