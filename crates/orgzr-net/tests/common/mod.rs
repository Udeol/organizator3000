#![allow(dead_code)]
//! Shared helpers for the acceptance tests: cores, trust setup, comparisons and a hand-made
//! Noise peer that speaks wire protocol v1 byte by byte (independent of the implementation).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

use orgzr_core::kit::Id;
use orgzr_core::sync::{MergeReport, PlugReport, SqlValue};
use orgzr_core::{Core, Snapshot, Strategy, TrustedPeer};
use orgzr_net::{Identity, NetError, Options};

pub const PATTERN: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";

pub fn opts() -> Options {
    Options {
        io_timeout: Duration::from_secs(5),
        confirm_timeout: Duration::from_secs(5),
    }
}

pub fn loopback() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr)
}

pub fn err_of<T>(result: Result<T, NetError>) -> NetError {
    match result {
        Err(e) => e,
        Ok(_) => panic!("expected an error, got Ok"),
    }
}

/// A device: in-memory core plus a fresh identity.
pub fn device() -> (Core, Identity) {
    (Core::open_in_memory().unwrap(), Identity::generate())
}

/// Makes `core` trust the device (`other_core`, `other_id`) as paired.
pub fn trust(core: &mut Core, other_core: &Core, other_id: &Identity, name: &str) {
    core.trust_peer(&TrustedPeer {
        device_id: other_core.device_id(),
        name: name.to_string(),
        public_key: other_id.public_key(),
        paired_at: 1_700_000_000_000,
    })
    .unwrap();
}

/// Two devices that trust each other.
pub fn paired() -> ((Core, Identity), (Core, Identity)) {
    let (mut a, ida) = device();
    let (mut b, idb) = device();
    trust(&mut a, &b, &idb, "Bob");
    trust(&mut b, &a, &ida, "Alice");
    ((a, ida), (b, idb))
}

pub fn all_merge() -> BTreeMap<String, Strategy> {
    ["mealz", "shopz", "taskz"]
        .into_iter()
        .map(|p| (p.to_string(), Strategy::Merge))
        .collect()
}

/// "Database unchanged" state: full export (rows, clocks, seq, marks) and trusted peers.
pub fn state(core: &Core) -> (Snapshot, Vec<TrustedPeer>) {
    (core.export(&[]).unwrap(), core.trusted_peers().unwrap())
}

type Row = (String, Id, Vec<SqlValue>);

/// "Converge" content: (table, row id, values) for every table, clocks and seq ignored.
pub fn content(core: &Core) -> Vec<Row> {
    let mut out = Vec::new();
    for plug in core.export(&[]).unwrap().plugs {
        for table in plug.tables {
            for row in table.rows {
                out.push((table.name.clone(), row.id, row.values));
            }
        }
    }
    out.sort_by(|x, y| (&x.0, x.1).cmp(&(&y.0, y.1)));
    out
}

pub fn assert_converged(a: &Core, b: &Core) {
    let (ca, cb) = (content(a), content(b));
    assert!(!ca.is_empty(), "nothing to compare");
    assert_eq!(ca, cb);
}

pub fn total(report: &MergeReport) -> PlugReport {
    report
        .plugs
        .iter()
        .fold(PlugReport::default(), |mut acc, p| {
            acc.inserted += p.inserted;
            acc.updated += p.updated;
            acc.conflicts += p.conflicts;
            acc.resurrected += p.resurrected;
            acc.removed += p.removed;
            acc
        })
}

// --- Raw Noise peer ---

fn params() -> snow::params::NoiseParams {
    PATTERN.parse().unwrap()
}

pub struct RawKeys {
    pub private: Vec<u8>,
    pub public: [u8; 32],
}

pub fn raw_keys() -> RawKeys {
    let kp = snow::Builder::new(params()).generate_keypair().unwrap();
    RawKeys {
        public: kp.public.clone().try_into().unwrap(),
        private: kp.private,
    }
}

pub fn write_frame(stream: &mut TcpStream, bytes: &[u8]) {
    assert!(bytes.len() <= 65535);
    stream
        .write_all(&(bytes.len() as u16).to_be_bytes())
        .unwrap();
    stream.write_all(bytes).unwrap();
}

pub fn read_frame(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut len = [0u8; 2];
    stream.read_exact(&mut len)?;
    let mut buf = vec![0u8; u16::from_be_bytes(len) as usize];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

/// A hand-made peer after the Noise handshake.
pub struct Raw {
    pub stream: TcpStream,
    transport: snow::TransportState,
}

impl Raw {
    /// Connects and runs the XX handshake as initiator (empty payloads, prologue `orgzr/1`).
    pub fn connect(addr: SocketAddr, keys: &RawKeys) -> Raw {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut hs = snow::Builder::new(params())
            .prologue(b"orgzr/1")
            .unwrap()
            .local_private_key(&keys.private)
            .unwrap()
            .build_initiator()
            .unwrap();
        let mut buf = vec![0u8; 65535];
        let n = hs.write_message(&[], &mut buf).unwrap();
        write_frame(&mut stream, &buf[..n]);
        let msg = read_frame(&mut stream).unwrap();
        hs.read_message(&msg, &mut buf).unwrap();
        let n = hs.write_message(&[], &mut buf).unwrap();
        write_frame(&mut stream, &buf[..n]);
        Raw {
            stream,
            transport: hs.into_transport_mode().unwrap(),
        }
    }

    /// Accepts one connection and runs the XX handshake as responder.
    pub fn accept(listener: &TcpListener, keys: &RawKeys) -> Raw {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut hs = snow::Builder::new(params())
            .prologue(b"orgzr/1")
            .unwrap()
            .local_private_key(&keys.private)
            .unwrap()
            .build_responder()
            .unwrap();
        let mut buf = vec![0u8; 65535];
        let msg = read_frame(&mut stream).unwrap();
        hs.read_message(&msg, &mut buf).unwrap();
        let n = hs.write_message(&[], &mut buf).unwrap();
        write_frame(&mut stream, &buf[..n]);
        let msg = read_frame(&mut stream).unwrap();
        hs.read_message(&msg, &mut buf).unwrap();
        Raw {
            stream,
            transport: hs.into_transport_mode().unwrap(),
        }
    }

    fn send_encrypted(&mut self, plain: &[u8]) {
        let mut buf = vec![0u8; plain.len() + 16];
        let n = self.transport.write_message(plain, &mut buf).unwrap();
        write_frame(&mut self.stream, &buf[..n]);
    }

    fn recv_encrypted(&mut self) -> std::io::Result<Vec<u8>> {
        let frame = read_frame(&mut self.stream)?;
        let mut buf = vec![0u8; frame.len()];
        let n = self
            .transport
            .read_message(&frame, &mut buf)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        buf.truncate(n);
        Ok(buf)
    }

    /// Sends one application message: length frame, then chunks of at most 65519 bytes.
    pub fn send(&mut self, json: &serde_json::Value) {
        let bytes = serde_json::to_vec(json).unwrap();
        self.send_length(bytes.len() as u32);
        for chunk in bytes.chunks(65519) {
            self.send_encrypted(chunk);
        }
    }

    /// Announces a message length and sends nothing else.
    pub fn send_length(&mut self, len: u32) {
        self.send_encrypted(&len.to_be_bytes());
    }

    /// Receives one application message.
    pub fn recv(&mut self) -> std::io::Result<serde_json::Value> {
        let len = self.recv_encrypted()?;
        let len = u32::from_be_bytes(len.try_into().unwrap()) as usize;
        let mut bytes = Vec::with_capacity(len);
        while bytes.len() < len {
            bytes.extend(self.recv_encrypted()?);
        }
        Ok(serde_json::from_slice(&bytes).unwrap())
    }

    pub fn hello(&mut self, proto: u32, mode: &str, device_id: Id, name: &str) {
        self.send(&serde_json::json!({
            "type": "hello", "proto": proto, "mode": mode,
            "device_id": device_id.to_string(), "name": name,
        }));
    }
}

/// A raw client that is trusted by `core` and has said a valid sync hello; returns it after
/// reading the listener's hello.
pub fn trusted_raw_client(addr: SocketAddr, keys: &RawKeys, raw_id: Id) -> Raw {
    let mut raw = Raw::connect(addr, keys);
    raw.hello(1, "sync", raw_id, "Raw");
    let reply = raw.recv().unwrap();
    assert_eq!(reply["type"], "hello", "listener's first message: {reply}");
    raw
}

pub fn trust_raw(core: &mut Core, keys: &RawKeys, raw_id: Id) {
    core.trust_peer(&TrustedPeer {
        device_id: raw_id,
        name: "Raw".to_string(),
        public_key: keys.public,
        paired_at: 1_700_000_000_000,
    })
    .unwrap();
}
