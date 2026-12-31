//! Wire protocol version 2 (IF-3): one request and one answer, each a 4-byte big-endian length
//! then that many bytes of gzipped JSON.

use std::io::Read;
use std::time::Duration;

use flate2::Compression;
use flate2::read::{GzDecoder, GzEncoder};
use iroh::endpoint::{RecvStream, SendStream};
use orgzr_core::Snapshot;
use orgzr_core::kit::Id;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

use crate::NetError;

pub(crate) const ALPN: &[u8] = b"orgzr/2";
/// Size limit of a first message from a key that is not a trusted peer.
pub(crate) const STRANGER_LIMIT: usize = 64 * 1024;
/// Size limit of any message, compressed or not.
pub(crate) const PEER_LIMIT: usize = 64 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Request {
    Pair {
        secret: String,
        device_id: Id,
        name: String,
    },
    Sync {
        device_id: Id,
        snapshot: Snapshot,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Answer {
    Paired { device_id: Id, name: String },
    Synced { snapshot: Snapshot },
    Error { reason: Reason },
}

/// Why the serving side refused.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    Untrusted,
    Invite,
    Protocol,
    TooLarge,
    Internal,
}

impl Reason {
    /// What to tell the caller; `None` when the connection is what failed.
    pub(crate) fn of(error: &NetError) -> Option<Reason> {
        match error {
            NetError::UntrustedPeer => Some(Reason::Untrusted),
            NetError::InviteRefused => Some(Reason::Invite),
            NetError::Protocol(_) => Some(Reason::Protocol),
            NetError::MessageTooLarge { .. } => Some(Reason::TooLarge),
            NetError::Core(_) => Some(Reason::Internal),
            _ => None,
        }
    }

    /// The caller's error; `sent` is the size of the request it sent.
    pub(crate) fn into_error(self, sent: usize) -> NetError {
        match self {
            Reason::Untrusted => NetError::UntrustedPeer,
            Reason::Invite => NetError::InviteRefused,
            Reason::Protocol => NetError::Protocol("refused by the other device".into()),
            Reason::TooLarge => NetError::MessageTooLarge { size: sent },
            Reason::Internal => NetError::Remote("internal error".into()),
        }
    }
}

/// A message ready to send: length, then gzipped JSON.
pub(crate) fn pack(message: &impl Serialize) -> Result<Vec<u8>, NetError> {
    let json = serde_json::to_vec(message).map_err(|e| NetError::Protocol(e.to_string()))?;
    within_limit(json.len(), PEER_LIMIT)?;
    let mut frame = vec![0u8; 4];
    GzEncoder::new(&json[..], Compression::default()).read_to_end(&mut frame)?;
    let body = frame.len() - 4;
    within_limit(body, PEER_LIMIT)?;
    frame[..4].copy_from_slice(&(body as u32).to_be_bytes());
    Ok(frame)
}

/// Reads a message body; decompression stops one byte past `limit`.
fn unpack<T: DeserializeOwned>(body: &[u8], limit: usize) -> Result<T, NetError> {
    let mut json = Vec::new();
    GzDecoder::new(body)
        .take(limit as u64 + 1)
        .read_to_end(&mut json)
        .map_err(|e| NetError::Protocol(format!("bad gzip body: {e}")))?;
    within_limit(json.len(), limit)?;
    serde_json::from_slice(&json).map_err(|e| NetError::Protocol(format!("bad message: {e}")))
}

fn within_limit(size: usize, limit: usize) -> Result<(), NetError> {
    if size > limit {
        return Err(NetError::MessageTooLarge { size });
    }
    Ok(())
}

/// Sends a packed message and ends our side of the stream; fails after `silence` without progress.
pub(crate) async fn send(
    stream: &mut SendStream,
    frame: &[u8],
    silence: Duration,
) -> Result<(), NetError> {
    for chunk in frame.chunks(CHUNK) {
        timeout(silence, stream.write_all(chunk))
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(NetError::lost)?;
    }
    stream.finish().map_err(NetError::lost)
}

/// Reads one message of at most `limit` bytes; fails after `silence` without a byte.
pub(crate) async fn receive<T: DeserializeOwned + Send + 'static>(
    stream: &mut RecvStream,
    limit: usize,
    silence: Duration,
) -> Result<T, NetError> {
    let length = receive_length(stream, silence).await?;
    receive_body(stream, length, limit, silence).await
}

/// The first 4 bytes of a message: the length of its body.
pub(crate) async fn receive_length(
    stream: &mut RecvStream,
    silence: Duration,
) -> Result<usize, NetError> {
    let length = read_bytes(stream, 4, silence).await?;
    Ok(u32::from_be_bytes([length[0], length[1], length[2], length[3]]) as usize)
}

pub(crate) async fn receive_body<T: DeserializeOwned + Send + 'static>(
    stream: &mut RecvStream,
    length: usize,
    limit: usize,
    silence: Duration,
) -> Result<T, NetError> {
    within_limit(length, limit)?;
    let body = read_bytes(stream, length, silence).await?;
    crate::node::blocking(move || unpack(&body, limit)).await
}

/// The buffer grows with what arrives, not with what was announced.
async fn read_bytes(
    stream: &mut RecvStream,
    length: usize,
    silence: Duration,
) -> Result<Vec<u8>, NetError> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0u8; CHUNK];
    while bytes.len() < length {
        let want = (length - bytes.len()).min(CHUNK);
        let read = timeout(silence, stream.read(&mut chunk[..want]))
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(NetError::lost)?
            .ok_or_else(|| NetError::Protocol("message cut short".into()))?;
        bytes.extend_from_slice(&chunk[..read]);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_survives_packing() {
        let frame = pack(&Answer::Error {
            reason: Reason::TooLarge,
        })
        .unwrap();
        let body = &frame[4..];
        assert_eq!(frame[..4], (body.len() as u32).to_be_bytes());
        let value: serde_json::Value = unpack(body, 100).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"type": "error", "reason": "too_large"})
        );
    }

    #[test]
    fn decompression_stops_just_past_the_limit() {
        let frame = pack(&"a".repeat(10_000)).unwrap();
        // 10 002 bytes of JSON: accepted at that limit, refused below without reading it all.
        assert!(unpack::<String>(&frame[4..], 10_002).is_ok());
        let refused = unpack::<String>(&frame[4..], 100);
        assert!(matches!(
            refused,
            Err(NetError::MessageTooLarge { size: 101 })
        ));
    }

    #[test]
    fn a_body_that_is_not_gzipped_json_is_a_protocol_error() {
        for body in [&b"plain"[..], &pack(&"text").unwrap()[4..]] {
            let result = unpack::<u32>(body, 100);
            assert!(matches!(result, Err(NetError::Protocol(_))), "{result:?}");
        }
    }
}
