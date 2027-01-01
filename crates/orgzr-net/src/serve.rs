//! The serving side: one task per connection, one request answered on each.

use std::future::IntoFuture;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use data_encoding::HEXLOWER_PERMISSIVE;
use iroh::endpoint::{Connection, Incoming, IncomingAddr, RecvStream, SendStream};
use orgzr_core::kit::{Id, now_ms};
use orgzr_core::{Core, MergeOptions, Snapshot, valid_device_name};
use subtle::ConstantTimeEq;
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};

use crate::node::{Shared, check_format, lock, merge, sent_name};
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
                    let Ok(permit) = self.shared.sessions.clone().try_acquire_owned() else {
                        incoming.refuse();
                        continue;
                    };
                    let (shared, on_event) = (self.shared.clone(), on_event.clone());
                    sessions.spawn(async move {
                        session(&shared, incoming, &*on_event).await;
                        drop(permit);
                    });
                }
                Some(_) = sessions.join_next() => {}
            }
        }
        std::future::pending().await
    }
}

type OnEvent = dyn Fn(Event) + Send + Sync;

/// How long a refused stranger gets to read why before being dropped: it holds one of the
/// sessions served at once.
const STRANGER_LINGER: Duration = Duration::from_secs(1);

async fn session(shared: &Shared, incoming: Incoming, on_event: &OnEvent) {
    if let Err(error) = serve_one(shared, incoming, on_event).await {
        on_event(Event::Failed(error));
    }
}

/// One connection, its single stream and who is on the other end.
struct Session {
    conn: Connection,
    send: SendStream,
    recv: RecvStream,
    caller: Caller,
    trusted: bool,
}

impl Session {
    /// What to answer for `error`. A stranger over its limit is told it is not trusted: it may
    /// be a device that was removed.
    fn refusal(&self, error: &NetError) -> Option<Reason> {
        match error {
            NetError::MessageTooLarge { .. } if !self.trusted => Some(Reason::Untrusted),
            _ => Reason::of(error),
        }
    }
}

/// Reads the request, answers it, and waits for the caller to close. A change is reported as
/// soon as it is stored: a failed answer does not undo it.
async fn serve_one(
    shared: &Shared,
    incoming: Incoming,
    on_event: &OnEvent,
) -> Result<(), NetError> {
    let deadline = Instant::now() + shared.options.hello_timeout;
    let mut session = open(incoming, deadline).await?;
    let handled = match read_request(shared, &mut session, deadline).await {
        Ok(request) => handle(shared, session.caller, request).await,
        Err(e) => Err(e),
    };
    match handled {
        Ok((frame, event)) => {
            on_event(event);
            let linger = shared.options.idle_timeout;
            answer(shared, &mut session, &frame, linger).await
        }
        Err(error) => {
            if let Some(reason) = session.refusal(&error) {
                // The refusal is reported here even if the caller never receives it.
                let frame = wire::pack(&Answer::Error { reason })?;
                let idle = shared.options.idle_timeout;
                let linger = if session.trusted {
                    idle
                } else {
                    idle.min(STRANGER_LINGER)
                };
                let _ = answer(shared, &mut session, &frame, linger).await;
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
        trusted: false,
    })
}

/// A stranger's whole message must be there by `deadline`; a trusted peer's only has to have
/// started, then to keep coming.
async fn read_request(
    shared: &Shared,
    session: &mut Session,
    deadline: Instant,
) -> Result<Request, NetError> {
    session.trusted = is_trusted(shared, session.caller.key).await?;
    let options = &shared.options;
    let (hello, idle) = (options.hello_timeout, options.idle_timeout);
    let recv = &mut session.recv;
    let length = by(deadline, wire::receive_length(recv, hello)).await??;
    if session.trusted {
        wire::receive_body(recv, length, PEER_LIMIT, idle).await
    } else {
        let body = wire::receive_body(recv, length, STRANGER_LIMIT, hello);
        by(deadline, body).await?
    }
}

async fn by<T: IntoFuture>(deadline: Instant, step: T) -> Result<T::Output, NetError> {
    timeout_at(deadline, step)
        .await
        .map_err(|_| NetError::Timeout)
}

async fn is_trusted(shared: &Shared, key: [u8; 32]) -> Result<bool, NetError> {
    shared
        .with_core(move |core| Ok(core.trusted_peers()?.iter().any(|p| p.public_key == key)))
        .await
}

/// The side that sends last waits for the other to close, at most `linger`.
async fn answer(
    shared: &Shared,
    session: &mut Session,
    frame: &[u8],
    linger: Duration,
) -> Result<(), NetError> {
    wire::send(&mut session.send, frame, shared.options.idle_timeout).await?;
    let _ = tokio::time::timeout(linger, session.conn.closed()).await;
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
    let (own_id, own_name) = shared
        .with_core(|core| Ok((core.device_id(), sent_name(core)?)))
        .await?;
    let name = consume_invite(shared, secret, name, device_id == own_id)?;
    // Packed before the peer is stored, so that nothing can fail between storing and reporting.
    let frame = wire::pack(&Answer::Paired {
        device_id: own_id,
        name: own_name,
    })?;
    let peer = shared
        .trust(device_id, name, caller.key, caller.address)
        .await?;
    Ok((frame, Event::Paired(peer)))
}

/// Takes the invite if the request is acceptable, so that only one caller gets it. Returns the
/// name to store.
fn consume_invite(
    shared: &Shared,
    secret: &str,
    name: &str,
    own_id: bool,
) -> Result<String, NetError> {
    let secret = HEXLOWER_PERMISSIVE
        .decode(secret.as_bytes())
        .unwrap_or_default();
    let mut open = lock(&shared.invite);
    let accepted = open.as_ref().is_some_and(|invite| {
        !invite.expired(std::time::Instant::now(), now_ms())
            && bool::from(invite.secret[..].ct_eq(&secret))
    });
    if !accepted {
        return Err(NetError::InviteRefused);
    }
    // A copy of this database: the two could not tell their edits apart.
    if own_id {
        return Err(NetError::Protocol("the caller has our own id".into()));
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
    check_format(theirs)?;
    let plugs: Vec<&str> = theirs.plugs.iter().map(|p| p.id.as_str()).collect();
    let mut ours = core.export(&plugs)?;
    ours.ack = Some(theirs.seq);
    ours.strategies = theirs.strategies.clone();
    let options = MergeOptions {
        strategies: theirs.strategies.clone(),
        acked_seq: Some(ours.seq),
    };
    // Packed under the lock and before the merge: an answer too large leaves the database as is.
    let frame = wire::pack(&Answer::Synced { snapshot: ours })?;
    let merge = merge(core, theirs, options)?;
    Ok((frame, Event::Synced(SessionReport { peer, merge })))
}
