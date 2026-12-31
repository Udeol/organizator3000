//! The serving side: one task per connection, one request answered on each.

use std::future::IntoFuture;
use std::net::SocketAddr;
use std::sync::Arc;

use data_encoding::HEXLOWER_PERMISSIVE;
use iroh::endpoint::{Connection, Incoming, IncomingAddr, RecvStream, SendStream};
use orgzr_core::kit::Id;
use orgzr_core::{Core, MergeOptions, Snapshot, valid_device_name};
use subtle::ConstantTimeEq;
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};

use crate::node::{Shared, lock, merge, sent_name};
use crate::wire::{self, Answer, PEER_LIMIT, Reason, Request, STRANGER_LIMIT};
use crate::{Event, NetError, Node, SessionReport};

/// Who is calling, as proven by the connection.
#[derive(Clone, Copy)]
struct Caller {
    key: [u8; 32],
    address: Option<SocketAddr>,
}

impl Node {
    /// Accepts connections until the future is dropped; one task per connection. Never returns
    /// by itself.
    pub async fn serve(&self, on_event: impl Fn(Event) + Send + Sync + 'static) {
        let on_event = Arc::new(on_event);
        let mut sessions = JoinSet::new();
        loop {
            tokio::select! {
                incoming = self.shared.endpoint.accept() => {
                    let Some(incoming) = incoming else { break };
                    let (shared, on_event) = (self.shared.clone(), on_event.clone());
                    sessions.spawn(async move {
                        session(&shared, incoming, &*on_event).await;
                    });
                }
                Some(_) = sessions.join_next() => {}
            }
        }
        std::future::pending().await
    }
}

async fn session(shared: &Shared, incoming: Incoming, on_event: &(dyn Fn(Event) + Send + Sync)) {
    let outcome = serve_one(shared, incoming).await;
    on_event(outcome.unwrap_or_else(Event::Failed));
}

/// One connection, its single stream and who is on the other end.
struct Session {
    conn: Connection,
    send: SendStream,
    recv: RecvStream,
    caller: Caller,
}

/// Reads the request, answers it, and waits for the caller to close.
async fn serve_one(shared: &Shared, incoming: Incoming) -> Result<Event, NetError> {
    let deadline = Instant::now() + shared.options.hello_timeout;
    let mut session = open(incoming, deadline).await?;
    let handled = match read_request(shared, &mut session, deadline).await {
        Ok(request) => handle(shared, session.caller, request).await,
        Err(e) => Err(e),
    };
    match handled {
        Ok((frame, event)) => {
            answer(shared, &mut session, &frame).await?;
            Ok(event)
        }
        Err(error) => {
            if let Some(reason) = Reason::of(&error) {
                // The refusal is reported here even if the caller never receives it.
                let frame = wire::pack(&Answer::Error { reason })?;
                let _ = answer(shared, &mut session, &frame).await;
            }
            Err(error)
        }
    }
}

async fn open(incoming: Incoming, deadline: Instant) -> Result<Session, NetError> {
    let address = match incoming.remote_addr() {
        IncomingAddr::Ip(address) => Some(address),
        _ => None,
    };
    let conn = by(deadline, incoming).await?.map_err(NetError::lost)?;
    let (send, recv) = by(deadline, conn.accept_bi())
        .await?
        .map_err(NetError::lost)?;
    let caller = Caller {
        key: *conn.remote_id().as_bytes(),
        address,
    };
    Ok(Session {
        conn,
        send,
        recv,
        caller,
    })
}

/// The whole first message must be there by `deadline`.
async fn read_request(
    shared: &Shared,
    session: &mut Session,
    deadline: Instant,
) -> Result<Request, NetError> {
    let limit = limit_for(shared, session.caller.key).await?;
    let hello = shared.options.hello_timeout;
    by(deadline, wire::receive(&mut session.recv, limit, hello)).await?
}

async fn by<T: IntoFuture>(deadline: Instant, step: T) -> Result<T::Output, NetError> {
    timeout_at(deadline, step)
        .await
        .map_err(|_| NetError::Timeout)
}

/// A trusted peer may send large snapshots; anyone else, only a pair request.
async fn limit_for(shared: &Shared, key: [u8; 32]) -> Result<usize, NetError> {
    let trusted = shared
        .with_core(move |core| Ok(core.trusted_peers()?.iter().any(|p| p.public_key == key)))
        .await?;
    Ok(if trusted { PEER_LIMIT } else { STRANGER_LIMIT })
}

/// The side that sends last waits for the other to close.
async fn answer(shared: &Shared, session: &mut Session, frame: &[u8]) -> Result<(), NetError> {
    let idle = shared.options.idle_timeout;
    wire::send(&mut session.send, frame, idle).await?;
    let _ = tokio::time::timeout(idle, session.conn.closed()).await;
    Ok(())
}

/// The packed answer to send, and what to report once it is sent.
async fn handle(
    shared: &Shared,
    caller: Caller,
    request: Request,
) -> Result<(Vec<u8>, Event), NetError> {
    match request {
        Request::Pair {
            secret,
            device_id,
            name,
        } => pair(shared, caller, &secret, device_id, &name).await,
        Request::Sync {
            device_id,
            snapshot,
        } => {
            shared
                .with_core(move |core| sync(core, caller.key, device_id, &snapshot))
                .await
        }
    }
}

async fn pair(
    shared: &Shared,
    caller: Caller,
    secret: &str,
    device_id: Id,
    name: &str,
) -> Result<(Vec<u8>, Event), NetError> {
    let name = consume_invite(shared, secret, name)?;
    let peer = shared
        .trust(device_id, name, caller.key, caller.address)
        .await?;
    let frame = shared
        .with_core(|core| {
            wire::pack(&Answer::Paired {
                device_id: core.device_id(),
                name: sent_name(core)?,
            })
        })
        .await?;
    Ok((frame, Event::Paired(peer)))
}

/// Takes the invite if the secret and the name are right, so that only one caller gets it.
/// Returns the name to store.
fn consume_invite(shared: &Shared, secret: &str, name: &str) -> Result<String, NetError> {
    let secret = HEXLOWER_PERMISSIVE
        .decode(secret.as_bytes())
        .unwrap_or_default();
    let mut open = lock(&shared.invite);
    let accepted = open.as_ref().is_some_and(|invite| {
        invite.expires > std::time::Instant::now() && bool::from(invite.secret[..].ct_eq(&secret))
    });
    if !accepted {
        return Err(NetError::InviteRefused);
    }
    let name =
        valid_device_name(name).ok_or_else(|| NetError::Protocol("invalid device name".into()))?;
    *open = None;
    Ok(name.to_owned())
}

/// Exports and merges under one lock, so that no local edit falls between the two.
fn sync(
    core: &mut Core,
    key: [u8; 32],
    device_id: Id,
    theirs: &Snapshot,
) -> Result<(Vec<u8>, Event), NetError> {
    let peer = core
        .trusted_peers()?
        .into_iter()
        .find(|p| p.public_key == key && p.device_id == device_id)
        .ok_or(NetError::UntrustedPeer)?;
    if theirs.device_id != peer.device_id {
        return Err(NetError::Protocol("snapshot from another device".into()));
    }
    let plugs: Vec<&str> = theirs.plugs.iter().map(|p| p.id.as_str()).collect();
    let mut ours = core.export(&plugs)?;
    ours.ack = Some(theirs.seq);
    ours.strategies = theirs.strategies.clone();
    let options = MergeOptions {
        strategies: theirs.strategies.clone(),
        acked_seq: Some(ours.seq),
    };
    let frame = wire::pack(&Answer::Synced { snapshot: ours })?;
    let merge = merge(core, theirs, options)?;
    Ok((frame, Event::Synced(SessionReport { peer, merge })))
}
