#![allow(dead_code)]
//! Shared helpers for the acceptance tests: devices on loopback, comparisons, and a plain iroh
//! endpoint that speaks wire protocol v2 by hand (docs/specs/release-0.1.md, IF-3).

use std::collections::BTreeMap;
use std::future::{Future, IntoFuture};
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use iroh::endpoint::{Connection, PortmapperConfig, RecvStream, SendStream, presets};
use iroh::{Endpoint, RelayMode, SecretKey};
use orgzr_core::kit::Id;
use orgzr_core::shopz::NewItem;
use orgzr_core::sync::{MergeReport, PlugReport, SqlValue};
use orgzr_core::taskz::NewTask;
use orgzr_core::{Core, Snapshot, Strategy, TrustedPeer};
use orgzr_net::{EndpointAddr, Event, Identity, NetError, Node, Options, Reach, SharedCore};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinHandle;

pub const ALPN: &[u8] = b"orgzr/2";
/// Upper bound of any single wait in the tests.
pub const LIMIT: Duration = Duration::from_secs(30);

pub async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(LIMIT, future)
        .await
        .expect("test wait exceeded its limit")
}

pub fn opts() -> Options {
    Options {
        connect_timeout: Duration::from_secs(5),
        hello_timeout: Duration::from_secs(10),
        idle_timeout: Duration::from_secs(10),
        invite_ttl: Duration::from_secs(60),
    }
}

pub fn err_of<T>(result: Result<T, NetError>) -> NetError {
    match result {
        Err(e) => e,
        Ok(_) => panic!("expected an error, got Ok"),
    }
}

// --- Devices ---

/// A core behind the shared lock, an identity, and a node that is serving.
pub struct Device {
    pub core: SharedCore,
    pub key: [u8; 32],
    pub node: Arc<Node>,
    server: JoinHandle<()>,
    events: UnboundedReceiver<Event>,
}

pub fn new_core(name: &str) -> SharedCore {
    let mut core = Core::open_in_memory().unwrap();
    core.set_device_name(name).unwrap();
    Arc::new(Mutex::new(core))
}

pub async fn start(core: SharedCore, id: &Identity, options: Options) -> Device {
    let node = within(Node::start(core.clone(), id, Reach::Loopback, options))
        .await
        .unwrap_or_else(|e| panic!("start: {e:?}"));
    let node = Arc::new(node);
    let (tx, events) = unbounded_channel();
    let serving = node.clone();
    let server = tokio::spawn(async move {
        serving
            .serve(move |event| {
                let _ = tx.send(event);
            })
            .await
    });
    Device {
        core,
        key: id.public_key(),
        node,
        server,
        events,
    }
}

pub async fn device_with(name: &str, options: Options) -> Device {
    start(new_core(name), &Identity::generate(), options).await
}

pub async fn device(name: &str) -> Device {
    device_with(name, opts()).await
}

/// Two serving devices, Alice and Bob, that already trust each other.
pub async fn paired() -> (Device, Device) {
    let (a, b) = (device("Alice").await, device("Bob").await);
    a.trust(&b, "Bob");
    b.trust(&a, "Alice");
    (a, b)
}

impl Device {
    pub fn lock(&self) -> MutexGuard<'_, Core> {
        lock_within(&self.core, Duration::from_secs(5))
    }

    pub fn device_id(&self) -> Id {
        self.lock().device_id()
    }

    pub fn socket(&self) -> SocketAddr {
        *self
            .node
            .addr()
            .ip_addrs()
            .find(|a| a.ip().is_loopback())
            .expect("a loopback address")
    }

    pub fn trust(&self, other: &Device, name: &str) {
        let id = other.device_id();
        trust_key(&mut self.lock(), id, other.key, name);
    }

    pub fn peers(&self) -> Vec<TrustedPeer> {
        self.lock().trusted_peers().unwrap()
    }

    pub fn state(&self) -> (Snapshot, Vec<TrustedPeer>) {
        state(&self.lock())
    }

    pub fn add_data(&self, item: &str, task: &str) {
        add_data(&mut self.lock(), item, task);
    }

    pub async fn event(&mut self) -> Event {
        within(self.events.recv()).await.expect("event channel")
    }

    /// The error of the next `Failed` event, skipping the other events.
    pub async fn failure(&mut self) -> NetError {
        loop {
            if let Event::Failed(e) = self.event().await {
                return e;
            }
        }
    }

    /// Stops serving and drops the node; returns the core.
    pub async fn stop(self) -> SharedCore {
        self.server.abort();
        let _ = within(self.server).await;
        drop(self.node);
        self.core
    }
}

/// Never blocks forever: a lock held across a network wait fails the test instead.
pub fn lock_within(core: &SharedCore, limit: Duration) -> MutexGuard<'_, Core> {
    let start = Instant::now();
    loop {
        match core.try_lock() {
            Ok(guard) => return guard,
            Err(std::sync::TryLockError::Poisoned(e)) => return e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                assert!(start.elapsed() < limit, "the core stays locked");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

pub fn trust_key(core: &mut Core, device_id: Id, public_key: [u8; 32], name: &str) {
    core.trust_peer(&TrustedPeer {
        device_id,
        name: name.to_string(),
        public_key,
        paired_at: 1_700_000_000_000,
    })
    .unwrap();
}

// --- Data ---

pub fn add_data(core: &mut Core, item: &str, task: &str) {
    core.shopz().add(NewItem::new(item, None)).unwrap();
    core.taskz().add(NewTask::new(task)).unwrap();
}

pub fn titles(core: &mut Core) -> Vec<String> {
    let mut t: Vec<String> = core
        .taskz()
        .list()
        .unwrap()
        .into_iter()
        .map(|t| t.title)
        .collect();
    t.sort();
    t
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

pub fn converged(a: &Device, b: &Device) -> bool {
    let ca = content(&a.lock());
    let cb = content(&b.lock());
    !ca.is_empty() && ca == cb
}

pub fn assert_converged(a: &Device, b: &Device) {
    let ca = content(&a.lock());
    let cb = content(&b.lock());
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

// --- Invite text (IF-2) ---

pub fn decode_invite(text: &str) -> Value {
    let body = text.strip_prefix("orgzr1:").expect("orgzr1: prefix");
    let bytes = BASE64URL_NOPAD
        .decode(body.as_bytes())
        .expect("base64url without padding");
    serde_json::from_slice(&bytes).expect("JSON")
}

pub fn encode_invite(value: &Value) -> String {
    format!(
        "orgzr1:{}",
        BASE64URL_NOPAD.encode(&serde_json::to_vec(value).unwrap())
    )
}

pub fn secret_of(text: &str) -> String {
    decode_invite(text)["secret"].as_str().unwrap().to_string()
}

/// A secret of the right shape that differs from `secret`.
pub fn wrong_secret(secret: &str) -> String {
    let mut bytes = HEXLOWER.decode(secret.to_lowercase().as_bytes()).unwrap();
    bytes[0] ^= 1;
    HEXLOWER.encode(&bytes)
}

// --- Raw iroh peer (IF-3 by hand) ---

pub fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

/// An endpoint on 127.0.0.1 with no relay, no lookup and no port mapping.
pub async fn raw_endpoint(alpn: &[u8], secret: Option<[u8; 32]>) -> Endpoint {
    let mut builder = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .portmapper_config(PortmapperConfig::Disabled)
        .alpns(vec![alpn.to_vec()])
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap();
    if let Some(bytes) = secret {
        builder = builder.secret_key(SecretKey::from_bytes(&bytes));
    }
    within(builder.bind()).await.expect("bind raw endpoint")
}

pub fn raw_socket(endpoint: &Endpoint) -> SocketAddr {
    endpoint.bound_sockets()[0]
}

pub fn raw_addr(endpoint: &Endpoint) -> EndpointAddr {
    EndpointAddr::new(endpoint.id()).with_ip_addr(raw_socket(endpoint))
}

pub fn raw_key(endpoint: &Endpoint) -> [u8; 32] {
    *endpoint.id().as_bytes()
}

/// One connection and its single bidirectional stream.
pub struct Raw {
    pub conn: Connection,
    pub send: SendStream,
    pub recv: RecvStream,
}

impl Raw {
    pub async fn connect(from: &Endpoint, to: EndpointAddr) -> Raw {
        let conn = within(from.connect(to, ALPN)).await.expect("raw connect");
        let (send, recv) = within(conn.open_bi()).await.expect("open stream");
        Raw { conn, send, recv }
    }

    /// Accepts one connection; the stream appears once the caller has sent something.
    pub async fn accept(on: &Endpoint) -> Raw {
        let incoming = within(on.accept()).await.expect("endpoint open");
        let conn = within(incoming.into_future()).await.expect("handshake");
        let (send, recv) = within(conn.accept_bi()).await.expect("accept stream");
        Raw { conn, send, recv }
    }

    pub async fn send_bytes(&mut self, bytes: &[u8]) {
        within(self.send.write_all(bytes)).await.expect("raw write");
    }

    /// Sends an already compressed message with its length.
    pub async fn send_frame(&mut self, body: &[u8]) {
        self.send_bytes(&(body.len() as u32).to_be_bytes()).await;
        self.send_bytes(body).await;
    }

    pub async fn send_json(&mut self, value: &Value) {
        self.send_frame(&gzip(&serde_json::to_vec(value).unwrap()))
            .await;
    }

    pub async fn recv_json(&mut self) -> Value {
        let mut len = [0u8; 4];
        within(self.recv.read_exact(&mut len))
            .await
            .expect("message length");
        let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
        within(self.recv.read_exact(&mut body))
            .await
            .expect("message body");
        let mut json = Vec::new();
        GzDecoder::new(&body[..])
            .read_to_end(&mut json)
            .expect("gzip body");
        serde_json::from_slice(&json).expect("JSON message")
    }

    /// The caller closes first.
    pub fn close(&self) {
        self.conn.close(0u32.into(), b"done");
    }

    /// The side that sent last waits for the other to close.
    pub async fn wait_closed(&self) {
        within(self.conn.closed()).await;
    }
}

/// One whole exchange as a caller: one request, one answer, close.
pub async fn raw_call(from: &Endpoint, to: EndpointAddr, request: &Value) -> Value {
    let mut raw = Raw::connect(from, to).await;
    raw.send_json(request).await;
    let answer = raw.recv_json().await;
    raw.close();
    answer
}

pub fn pair_request(secret: &str, device_id: Id, name: &str) -> Value {
    json!({"type": "pair", "secret": secret, "device_id": device_id.to_string(), "name": name})
}

pub fn error_answer(reason: &str) -> Value {
    json!({"type": "error", "reason": reason})
}
