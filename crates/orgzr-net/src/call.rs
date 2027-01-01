//! The calling side: join an invite, receive from a paired device, or announce to it.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use iroh::endpoint::{
    ConnectError, ConnectingError, Connection, ConnectionError, TransportErrorCode,
};
use iroh::{EndpointAddr, PublicKey};
use orgzr_core::kit::Id;
use orgzr_core::{
    Core, MergeOptions, MergeReport, Snapshot, Strategy, TrustedPeer, sync, valid_device_name,
};

use crate::node::{lock, sent_name};
use crate::wire::{self, ALPN, Answer, PEER_LIMIT, Request, SMALL_LIMIT};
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
        match self.exchange(&conn, &request, SMALL_LIMIT).await? {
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
            _ => Err(unexpected()),
        }
    }

    /// Brings the peer's changes here; nothing changes on the peer, and the strategies apply
    /// to this device only. `plugs` empty means all plugs. `addr` is for `Reach::Loopback`,
    /// which looks nothing up: without it, the node uses the address of a device it paired
    /// with since it started.
    pub async fn receive_from(
        &self,
        peer: Id,
        addr: Option<SocketAddr>,
        plugs: &[&str],
        strategies: BTreeMap<String, Strategy>,
    ) -> Result<SessionReport, NetError> {
        let plugs: Vec<String> = plugs.iter().map(|p| p.to_string()).collect();
        let request = |device_id| Request::Receive { device_id, plugs };
        let (peer, answer) = self.call(peer, addr, request, PEER_LIMIT).await?;
        let theirs = match answer {
            Answer::Snapshot { snapshot } if snapshot.device_id == peer.device_id => snapshot,
            _ => return Err(unexpected()),
        };
        let merge = self
            .shared
            .with_core(move |core| merge(core, &theirs, strategies))
            .await?;
        Ok(SessionReport { peer, merge })
    }

    /// Tells the peer that there is something new to receive here. Carries no data.
    pub async fn announce(&self, peer: Id, addr: Option<SocketAddr>) -> Result<(), NetError> {
        let request = |device_id| Request::Changed { device_id };
        match self.call(peer, addr, request, SMALL_LIMIT).await?.1 {
            Answer::Noted => Ok(()),
            _ => Err(unexpected()),
        }
    }

    /// One request to a paired device and its answer; a refusal is returned as the error.
    async fn call(
        &self,
        peer: Id,
        addr: Option<SocketAddr>,
        request: impl FnOnce(Id) -> Request,
        limit: usize,
    ) -> Result<(TrustedPeer, Answer), NetError> {
        let (peer, own_id) = self
            .shared
            .with_core(move |core| {
                let found = core
                    .trusted_peers()?
                    .into_iter()
                    .find(|p| p.device_id == peer);
                Ok((found.ok_or(NetError::UnknownPeer(peer))?, core.device_id()))
            })
            .await?;
        let conn = self.connect(self.address_of(&peer, addr)?).await?;
        let request = wire::pack(&request(own_id))?;
        match self.exchange(&conn, &request, limit).await? {
            Answer::Error { reason } => Err(reason.into_error(request.len())),
            answer => Ok((peer, answer)),
        }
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

/// Merges `remote` for the plugs it carries, if its format is ours.
fn merge(
    core: &mut Core,
    remote: &Snapshot,
    mut strategies: BTreeMap<String, Strategy>,
) -> Result<MergeReport, NetError> {
    if remote.format != sync::FORMAT {
        return Err(NetError::Protocol("unsupported snapshot format".into()));
    }
    strategies.retain(|plug, _| remote.plugs.iter().any(|p| &p.id == plug));
    Ok(core.merge(remote, &MergeOptions { strategies })?)
}

fn unexpected() -> NetError {
    NetError::Protocol("unexpected answer".into())
}

#[cfg(test)]
mod tests {
    use orgzr_core::shopz::NewItem;

    use super::*;

    #[test]
    fn strategies_for_plugs_that_were_not_received_are_ignored() {
        let mut ours = Core::open_in_memory().unwrap();
        let mut theirs = Core::open_in_memory().unwrap();
        theirs.shopz().add(NewItem::new("milk", None)).unwrap();
        let snapshot = theirs.export(&["shopz"]).unwrap();
        let every = theirs.export(&[]).unwrap().plugs;
        let strategies = every.into_iter().map(|p| (p.id, Strategy::Merge));

        let report = merge(&mut ours, &snapshot, strategies.collect()).unwrap();

        assert_eq!(report.plugs.len(), 1);
        assert_eq!(report.plugs[0].inserted, 1);
    }
}
