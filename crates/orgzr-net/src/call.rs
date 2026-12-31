//! The calling side: join an invite, or sync with a paired device.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use iroh::endpoint::{
    ConnectError, ConnectingError, Connection, ConnectionError, TransportErrorCode,
};
use iroh::{EndpointAddr, PublicKey};
use orgzr_core::kit::Id;
use orgzr_core::{MergeOptions, Strategy, TrustedPeer, valid_device_name};

use crate::node::{blocking, check_format, lock, merge, sent_name};
use crate::wire::{self, ALPN, Answer, PEER_LIMIT, Request, STRANGER_LIMIT};
use crate::{Invite, NetError, Node, Reach, SessionReport};

/// The TLS alert `no_application_protocol`: the other side does not speak our ALPN.
const NO_ALPN: u8 = 120;

impl Node {
    pub async fn join(&self, invite: &Invite) -> Result<TrustedPeer, NetError> {
        if invite.addr.id == self.shared.endpoint.id() {
            return Err(NetError::OwnInvite);
        }
        // The key dialled is the one of the invite: the secret goes to nobody else.
        let conn = self.connect(invite.addr.clone()).await?;
        let secret = invite.secret_hex();
        let (own_id, name) = self
            .shared
            .with_core(|core| Ok((core.device_id(), sent_name(core)?)))
            .await?;
        let request = wire::pack(&Request::Pair {
            secret,
            device_id: own_id,
            name,
        })?;
        match self.exchange(&conn, &request, STRANGER_LIMIT).await? {
            // A copy of this database: the two could not tell their edits apart.
            Answer::Paired { device_id, .. } if device_id == own_id => {
                Err(NetError::Protocol("the other device has our own id".into()))
            }
            Answer::Paired { device_id, name } => {
                let name = valid_device_name(&name)
                    .ok_or_else(|| NetError::Protocol("invalid device name".into()))?
                    .to_owned();
                let key = *invite.addr.id.as_bytes();
                let address = invite.addr.ip_addrs().next().copied();
                self.shared.trust(device_id, name, key, address).await
            }
            Answer::Error { reason } => Err(reason.into_error(request.len())),
            Answer::Synced { .. } => Err(unexpected()),
        }
    }

    /// `plugs` empty means all plugs. `addr` is for `Reach::Loopback`, which looks nothing up:
    /// without it, the node uses the address of a device it paired with since it started.
    pub async fn sync_with(
        &self,
        peer: Id,
        addr: Option<SocketAddr>,
        plugs: &[&str],
        strategies: BTreeMap<String, Strategy>,
    ) -> Result<SessionReport, NetError> {
        let peer = self
            .shared
            .with_core(move |core| {
                let found = core
                    .trusted_peers()?
                    .into_iter()
                    .find(|p| p.device_id == peer);
                found.ok_or(NetError::UnknownPeer(peer))
            })
            .await?;
        let conn = self.connect(self.address_of(&peer, addr)?).await?;
        let plugs: Vec<String> = plugs.iter().map(|p| p.to_string()).collect();
        let proposed = strategies.clone();
        let (device_id, snapshot) = self
            .shared
            .with_core(move |core| {
                let plugs: Vec<&str> = plugs.iter().map(String::as_str).collect();
                let mut snapshot = core.export(&plugs)?;
                snapshot.strategies = proposed;
                Ok((core.device_id(), snapshot))
            })
            .await?;
        // Compressing takes a while: away from the runtime and from the core lock.
        let request = blocking(move || {
            wire::pack(&Request::Sync {
                device_id,
                snapshot,
            })
        })
        .await?;
        let theirs = match self.exchange(&conn, &request, PEER_LIMIT).await? {
            Answer::Synced { snapshot } if snapshot.device_id == peer.device_id => snapshot,
            Answer::Error { reason } => return Err(reason.into_error(request.len())),
            _ => return Err(unexpected()),
        };
        check_format(&theirs)?;
        let merge = self
            .shared
            .with_core(move |core| {
                let options = MergeOptions {
                    strategies,
                    acked_seq: theirs.ack,
                };
                merge(core, &theirs, options)
            })
            .await?;
        Ok(SessionReport { peer, merge })
    }

    fn address_of(
        &self,
        peer: &TrustedPeer,
        addr: Option<SocketAddr>,
    ) -> Result<EndpointAddr, NetError> {
        let key = PublicKey::from_bytes(&peer.public_key).map_err(|_| NetError::Unreachable)?;
        let known = addr.or_else(|| lock(&self.shared.addresses).get(&peer.public_key).copied());
        match (self.shared.reach, addr, known) {
            (Reach::Loopback, _, None) => Err(NetError::Unreachable),
            (Reach::Loopback, _, Some(at)) | (Reach::Internet, Some(at), _) => {
                Ok(EndpointAddr::new(key).with_ip_addr(at))
            }
            // The lookup finds where the key is now.
            (Reach::Internet, None, _) => Ok(EndpointAddr::new(key)),
        }
    }

    async fn connect(&self, to: EndpointAddr) -> Result<Connection, NetError> {
        let connecting = self.shared.endpoint.connect(to, ALPN);
        tokio::time::timeout(self.shared.options.connect_timeout, connecting)
            .await
            .map_err(|_| NetError::Unreachable)?
            .map_err(connect_error)
    }

    /// Sends the request, reads the answer and closes.
    async fn exchange(
        &self,
        conn: &Connection,
        request: &[u8],
        limit: usize,
    ) -> Result<Answer, NetError> {
        let idle = self.shared.options.idle_timeout;
        let (mut send, mut recv) = tokio::time::timeout(idle, conn.open_bi())
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(NetError::lost)?;
        // A refusal can arrive before the whole request is sent: the answer says why.
        let sent = wire::send(&mut send, request, idle).await;
        let answer = wire::receive(&mut recv, limit, idle).await;
        conn.close(0u32.into(), b"done");
        match answer {
            Ok(answer) => Ok(answer),
            Err(e) => Err(sent.err().unwrap_or(e)),
        }
    }
}

fn connect_error(error: ConnectError) -> NetError {
    let cause = match &error {
        ConnectError::Connection { source, .. } => Some(source),
        ConnectError::Connecting {
            source: ConnectingError::ConnectionError { source, .. },
            ..
        } => Some(source),
        _ => None,
    };
    match cause {
        Some(ConnectionError::ConnectionClosed(close))
            if close.error_code == TransportErrorCode::crypto(NO_ALPN) =>
        {
            NetError::IncompatibleProtocol
        }
        _ => NetError::Unreachable,
    }
}

fn unexpected() -> NetError {
    NetError::Protocol("unexpected answer".into())
}
