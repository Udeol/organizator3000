//! This device on the network: its endpoint, its open invite and what it remembers of others.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use iroh::endpoint::{PortmapperConfig, presets};
use iroh::{Endpoint, EndpointAddr, RelayMode};
use orgzr_core::kit::{Id, now_ms};
use orgzr_core::{Core, MergeOptions, MergeReport, Snapshot, TrustedPeer};

use crate::wire::ALPN;
use crate::{Identity, Invite, NetError};

pub type SharedCore = Arc<Mutex<Core>>;

/// Where a node can be reached from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// iroh with n0's address lookup and public relays.
    Internet,
    /// 127.0.0.1 only: no relay, no lookup, no outside server. For tests and the CLI's `--loopback`.
    Loopback,
}

pub struct Options {
    pub connect_timeout: Duration,
    /// For the whole first message of a connection.
    pub hello_timeout: Duration,
    /// Longest silence allowed afterwards.
    pub idle_timeout: Duration,
    pub invite_ttl: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            connect_timeout: Duration::from_secs(15),
            hello_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(30),
            invite_ttl: Duration::from_secs(5 * 60),
        }
    }
}

pub struct SessionReport {
    pub peer: TrustedPeer,
    pub merge: MergeReport,
}

/// What `Node::serve` reports.
pub enum Event {
    Paired(TrustedPeer),
    Synced(SessionReport),
    Failed(NetError),
}

/// This device on the network. Dropping it closes every session.
pub struct Node {
    pub(crate) shared: Arc<Shared>,
}

/// What the calls and the serving tasks of one node have in common.
pub(crate) struct Shared {
    pub(crate) endpoint: Endpoint,
    pub(crate) core: SharedCore,
    pub(crate) reach: Reach,
    pub(crate) options: Options,
    /// The invite that pairing accepts now, if any.
    pub(crate) invite: Mutex<Option<Pending>>,
    /// Loopback address of the devices paired since the start, by public key.
    pub(crate) addresses: Mutex<HashMap<[u8; 32], SocketAddr>>,
}

pub(crate) struct Pending {
    pub(crate) secret: [u8; 16],
    pub(crate) expires: Instant,
}

impl Node {
    pub async fn start(
        core: SharedCore,
        id: &Identity,
        reach: Reach,
        options: Options,
    ) -> Result<Node, NetError> {
        let builder = match reach {
            Reach::Internet => Endpoint::builder(presets::N0),
            // Port mapping off: probing the router can raise a system prompt.
            Reach::Loopback => Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled)
                .portmapper_config(PortmapperConfig::Disabled)
                .clear_ip_transports()
                .bind_addr("127.0.0.1:0")
                .map_err(NetError::lost)?,
        };
        let endpoint = builder
            .secret_key(id.secret())
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .map_err(NetError::lost)?;
        Ok(Node {
            shared: Arc::new(Shared {
                endpoint,
                core,
                reach,
                options,
                invite: Mutex::new(None),
                addresses: Mutex::default(),
            }),
        })
    }

    /// Where this device can be reached now.
    pub fn addr(&self) -> EndpointAddr {
        let endpoint = &self.shared.endpoint;
        match self.shared.reach {
            Reach::Internet => endpoint.addr(),
            Reach::Loopback => endpoint
                .bound_sockets()
                .into_iter()
                .fold(EndpointAddr::new(endpoint.id()), EndpointAddr::with_ip_addr),
        }
    }

    /// Opens pairing and returns what the QR code carries. Replaces any previous invite.
    pub async fn invite(&self) -> Result<Invite, NetError> {
        let options = &self.shared.options;
        if self.shared.reach == Reach::Internet {
            // So that the address holds the relay; offline, the key alone is what there is.
            let _ =
                tokio::time::timeout(options.connect_timeout, self.shared.endpoint.online()).await;
        }
        let mut secret = [0u8; 16];
        getrandom::fill(&mut secret)
            .map_err(|e| NetError::Io(std::io::Error::other(e.to_string())))?;
        *lock(&self.shared.invite) = Some(Pending {
            secret,
            expires: Instant::now() + options.invite_ttl,
        });
        Ok(Invite {
            addr: self.addr(),
            secret,
            expires_at: now_ms() + options.invite_ttl.as_millis() as i64,
        })
    }

    pub fn cancel_invite(&self) {
        *lock(&self.shared.invite) = None;
    }

    /// Closes every session and waits until the other sides are told. Dropping the node does the
    /// same without waiting, which a process about to exit cannot rely on.
    pub async fn close(&self) {
        self.shared.endpoint.close().await;
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let endpoint = self.shared.endpoint.clone();
            runtime.spawn(async move { endpoint.close().await });
        }
    }
}

impl Shared {
    /// Runs `work` on the locked core, away from the async runtime.
    pub(crate) async fn with_core<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Core) -> Result<T, NetError> + Send + 'static,
    ) -> Result<T, NetError> {
        let core = self.core.clone();
        blocking(move || work(&mut lock(&core))).await
    }

    /// Stores a paired device and remembers where it was.
    pub(crate) async fn trust(
        &self,
        device_id: Id,
        name: String,
        public_key: [u8; 32],
        address: Option<SocketAddr>,
    ) -> Result<TrustedPeer, NetError> {
        let peer = TrustedPeer {
            device_id,
            name,
            public_key,
            paired_at: now_ms(),
        };
        let stored = peer.clone();
        self.with_core(move |core| Ok(core.trust_peer(&stored)?))
            .await?;
        if let Some(address) = address {
            lock(&self.addresses).insert(public_key, address);
        }
        Ok(peer)
    }
}

/// A poisoned lock is still usable: the core's writes are transactions.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, NetError> + Send + 'static,
) -> Result<T, NetError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(NetError::lost)?
}

/// Our name as sent to the other side, which refuses an empty one.
pub(crate) fn sent_name(core: &Core) -> Result<String, NetError> {
    Ok(core.device_name()?.unwrap_or_else(|| "unnamed".into()))
}

/// Merges `remote` for the plugs it carries, with the strategies of the calling side.
pub(crate) fn merge(
    core: &mut Core,
    remote: &Snapshot,
    mut options: MergeOptions,
) -> Result<MergeReport, NetError> {
    options
        .strategies
        .retain(|plug, _| remote.plugs.iter().any(|p| &p.id == plug));
    Ok(core.merge(remote, &options)?)
}
