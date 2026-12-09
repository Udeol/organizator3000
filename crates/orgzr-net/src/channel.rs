//! Framing, the Noise handshake and typed messages (wire protocol v1).

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use orgzr_core::Snapshot;
use orgzr_core::kit::Id;
use serde::{Deserialize, Serialize};

use crate::{Identity, Mode, NetError};

pub(crate) const PROTO: u32 = 1;
pub(crate) const PATTERN: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const MAX_MESSAGE: usize = 64 << 20;
/// A Noise frame holds 65535 bytes, 16 of them the authentication tag.
const CHUNK: usize = 65519;

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Msg {
    Hello {
        proto: u32,
        mode: Mode,
        device_id: Id,
        name: String,
    },
    Confirm {
        accepted: bool,
    },
    Snapshot {
        snapshot: Box<Snapshot>,
    },
    Error {
        reason: Reason,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    WrongMode,
    Untrusted,
    Protocol,
    Incompatible,
    Rejected,
    Internal,
}

impl From<Reason> for NetError {
    fn from(reason: Reason) -> NetError {
        match reason {
            Reason::WrongMode => NetError::WrongMode,
            Reason::Untrusted => NetError::UntrustedPeer,
            Reason::Protocol => NetError::Protocol("the other device rejected a message".into()),
            Reason::Incompatible => NetError::IncompatibleProtocol {
                ours: PROTO,
                theirs: 0,
            },
            Reason::Rejected => NetError::PairingRejected,
            Reason::Internal => NetError::Remote("internal".into()),
        }
    }
}

pub(crate) struct Hello {
    pub device_id: Id,
    pub name: String,
}

fn map_io(e: std::io::Error) -> NetError {
    match e.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => NetError::Timeout,
        _ => NetError::Io(e),
    }
}

fn hs_err(e: snow::Error) -> NetError {
    NetError::Handshake(e.to_string())
}

fn write_frame(stream: &mut TcpStream, bytes: &[u8]) -> Result<(), NetError> {
    let len = u16::try_from(bytes.len()).expect("a Noise message fits one frame");
    stream.write_all(&len.to_be_bytes()).map_err(map_io)?;
    stream.write_all(bytes).map_err(map_io)
}

/// Reads `buf.len()` bytes before `deadline`, however slowly they trickle in.
fn read_exact_by(
    stream: &mut TcpStream,
    buf: &mut [u8],
    deadline: Instant,
) -> Result<(), NetError> {
    let mut got = 0;
    while got < buf.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(NetError::Timeout);
        }
        stream.set_read_timeout(Some(left))?;
        match stream.read(&mut buf[got..]) {
            Ok(0) => return Err(std::io::Error::from(ErrorKind::UnexpectedEof).into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(map_io(e)),
        }
    }
    Ok(())
}

/// One whole frame within `timeout`.
fn read_frame(stream: &mut TcpStream, timeout: Duration) -> Result<Vec<u8>, NetError> {
    let deadline = Instant::now() + timeout;
    let mut len = [0u8; 2];
    read_exact_by(stream, &mut len, deadline)?;
    let mut buf = vec![0u8; u16::from_be_bytes(len).into()];
    read_exact_by(stream, &mut buf, deadline)?;
    Ok(buf)
}

/// An encrypted connection to the other device.
pub(crate) struct Channel {
    stream: TcpStream,
    /// Bound for each frame read.
    timeout: Duration,
    noise: snow::TransportState,
    hash: Vec<u8>,
    pub remote_key: [u8; 32],
}

impl Channel {
    /// Noise XX with empty payloads; the connecting side is the initiator.
    pub fn handshake(
        mut stream: TcpStream,
        id: &Identity,
        initiator: bool,
        io_timeout: Duration,
    ) -> Result<Channel, NetError> {
        stream.set_write_timeout(Some(io_timeout))?;
        let builder = snow::Builder::new(PATTERN.parse().map_err(hs_err)?)
            .prologue(b"orgzr/1")
            .map_err(hs_err)?
            .local_private_key(&id.secret)
            .map_err(hs_err)?;
        let mut hs = if initiator {
            builder.build_initiator()
        } else {
            builder.build_responder()
        }
        .map_err(hs_err)?;
        let mut buf = vec![0u8; 65535];
        for step in 0..3 {
            // The initiator writes messages 1 and 3, the responder message 2.
            if (step % 2 == 0) == initiator {
                let n = hs.write_message(&[], &mut buf).map_err(hs_err)?;
                write_frame(&mut stream, &buf[..n])?;
            } else {
                hs.read_message(&read_frame(&mut stream, io_timeout)?, &mut buf)
                    .map_err(hs_err)?;
            }
        }
        let remote_key = hs
            .get_remote_static()
            .and_then(|k| k.try_into().ok())
            .ok_or_else(|| NetError::Handshake("no static key".into()))?;
        let hash = hs.get_handshake_hash().to_vec();
        Ok(Channel {
            stream,
            timeout: io_timeout,
            noise: hs.into_transport_mode().map_err(hs_err)?,
            hash,
            remote_key,
        })
    }

    /// The 6 digits both users compare during pairing.
    pub fn code(&self) -> String {
        let n = u32::from_be_bytes(self.hash[..4].try_into().expect("hash has 32 bytes"));
        format!("{:06}", n % 1_000_000)
    }

    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    fn send_encrypted(&mut self, plain: &[u8]) -> Result<(), NetError> {
        let mut buf = vec![0u8; plain.len() + 16];
        let n = self
            .noise
            .write_message(plain, &mut buf)
            .map_err(|e| NetError::Protocol(e.to_string()))?;
        write_frame(&mut self.stream, &buf[..n])
    }

    fn recv_encrypted(&mut self) -> Result<Vec<u8>, NetError> {
        let frame = read_frame(&mut self.stream, self.timeout)?;
        let mut buf = vec![0u8; frame.len()];
        let n = self
            .noise
            .read_message(&frame, &mut buf)
            .map_err(|e| NetError::Protocol(e.to_string()))?;
        buf.truncate(n);
        Ok(buf)
    }

    fn send(&mut self, msg: &Msg) -> Result<(), NetError> {
        let bytes = serde_json::to_vec(msg).map_err(|e| NetError::Protocol(e.to_string()))?;
        if bytes.len() > MAX_MESSAGE {
            return Err(NetError::MessageTooLarge { size: bytes.len() });
        }
        self.send_encrypted(&(bytes.len() as u32).to_be_bytes())?;
        bytes.chunks(CHUNK).try_for_each(|c| self.send_encrypted(c))
    }

    /// Next message; an `error` message from the other side becomes the matching error.
    fn recv(&mut self) -> Result<Msg, NetError> {
        let len: [u8; 4] = self
            .recv_encrypted()?
            .try_into()
            .map_err(|_| NetError::Protocol("bad length frame".into()))?;
        let len = u32::from_be_bytes(len) as usize;
        if len > MAX_MESSAGE {
            return Err(NetError::MessageTooLarge { size: len });
        }
        let mut bytes = Vec::with_capacity(len);
        while bytes.len() < len {
            bytes.extend(self.recv_encrypted()?);
        }
        if bytes.len() != len {
            return self.fail(Reason::Protocol, NetError::Protocol("bad chunk".into()));
        }
        match serde_json::from_slice(&bytes) {
            Ok(Msg::Error { reason }) => Err(reason.into()),
            Ok(msg) => Ok(msg),
            Err(e) => self.fail(Reason::Protocol, NetError::Protocol(e.to_string())),
        }
    }

    /// Tells the other side why, then returns the local error.
    pub fn fail<T>(&mut self, reason: Reason, error: NetError) -> Result<T, NetError> {
        let _ = self.send(&Msg::Error { reason });
        Err(error)
    }

    /// Reports a core failure to the other side as `internal`.
    pub fn or_internal<T>(&mut self, result: orgzr_core::Result<T>) -> Result<T, NetError> {
        match result {
            Ok(v) => Ok(v),
            Err(e) => self.fail(Reason::Internal, e.into()),
        }
    }

    pub fn send_hello(&mut self, mode: Mode, device_id: Id, name: &str) -> Result<(), NetError> {
        self.send(&Msg::Hello {
            proto: PROTO,
            mode,
            device_id,
            name: name.to_string(),
        })
    }

    /// Receives a hello and checks protocol version, then mode.
    pub fn recv_hello(&mut self, mode: Mode) -> Result<Hello, NetError> {
        match self.recv()? {
            Msg::Hello { proto, .. } if proto != PROTO => self.fail(
                Reason::Incompatible,
                NetError::IncompatibleProtocol {
                    ours: PROTO,
                    theirs: proto,
                },
            ),
            Msg::Hello { mode: m, .. } if m != mode => {
                self.fail(Reason::WrongMode, NetError::WrongMode)
            }
            Msg::Hello {
                device_id, name, ..
            } => match orgzr_core::valid_device_name(&name) {
                Some(name) => Ok(Hello {
                    device_id,
                    name: name.to_string(),
                }),
                None => self.fail(Reason::Protocol, NetError::Protocol("invalid name".into())),
            },
            _ => self.unexpected(),
        }
    }

    pub fn send_confirm(&mut self, accepted: bool) -> Result<(), NetError> {
        self.send(&Msg::Confirm { accepted })
    }

    pub fn recv_confirm(&mut self) -> Result<bool, NetError> {
        match self.recv()? {
            Msg::Confirm { accepted } => Ok(accepted),
            _ => self.unexpected(),
        }
    }

    pub fn send_snapshot(&mut self, snapshot: Snapshot) -> Result<(), NetError> {
        self.send(&Msg::Snapshot {
            snapshot: Box::new(snapshot),
        })
    }

    pub fn recv_snapshot(&mut self) -> Result<Snapshot, NetError> {
        match self.recv()? {
            Msg::Snapshot { snapshot } if snapshot.format == orgzr_core::sync::FORMAT => {
                Ok(*snapshot)
            }
            _ => self.unexpected(),
        }
    }

    fn unexpected<T>(&mut self) -> Result<T, NetError> {
        self.fail(
            Reason::Protocol,
            NetError::Protocol("unexpected message".into()),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    fn pair() -> (Channel, Channel) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let timeout = Duration::from_secs(30);
        thread::scope(|s| {
            let server = s.spawn(|| {
                let (stream, _) = listener.accept().unwrap();
                Channel::handshake(stream, &Identity::generate(), false, timeout).unwrap()
            });
            let stream = TcpStream::connect(addr).unwrap();
            let client = Channel::handshake(stream, &Identity::generate(), true, timeout).unwrap();
            (client, server.join().unwrap())
        })
    }

    fn hello(name: String) -> Msg {
        Msg::Hello {
            proto: PROTO,
            mode: Mode::Sync,
            device_id: Id::new(),
            name,
        }
    }

    #[test]
    fn both_sides_compute_the_same_six_digit_code() {
        let (a, b) = pair();
        assert_eq!(a.code(), b.code());
        assert_eq!(a.code().len(), 6);
        assert!(a.code().chars().all(|c| c.is_ascii_digit()));
        assert_ne!(a.code(), pair().0.code());
    }

    #[test]
    fn message_of_exactly_the_maximum_size_goes_through() {
        let base = serde_json::to_vec(&hello(String::new())).unwrap().len();
        let msg = hello("x".repeat(MAX_MESSAGE - base));
        let (mut a, mut b) = pair();
        let received = thread::scope(|s| {
            let h = s.spawn(|| b.recv());
            a.send(&msg).unwrap();
            h.join().unwrap()
        });
        match received {
            Ok(Msg::Hello { name, .. }) => assert_eq!(name.len(), MAX_MESSAGE - base),
            _ => panic!("expected the hello back"),
        }
    }

    #[test]
    fn one_byte_over_the_maximum_is_refused_on_send_and_receive() {
        let base = serde_json::to_vec(&hello(String::new())).unwrap().len();
        let (mut a, mut b) = pair();
        let too_big = hello("x".repeat(MAX_MESSAGE + 1 - base));
        assert!(matches!(
            a.send(&too_big),
            Err(NetError::MessageTooLarge { size }) if size == MAX_MESSAGE + 1
        ));
        a.send_encrypted(&((MAX_MESSAGE as u32 + 1).to_be_bytes()))
            .unwrap();
        assert!(matches!(
            b.recv(),
            Err(NetError::MessageTooLarge { size }) if size == MAX_MESSAGE + 1
        ));
    }
}
