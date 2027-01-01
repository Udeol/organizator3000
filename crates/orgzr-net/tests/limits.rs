//! IF-1: 16 connections are served at once, the next ones are refused.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::endpoint::{Connection, PortmapperConfig, RecvStream, SendStream, presets};
use iroh::{Endpoint, EndpointAddr, RelayMode};
use orgzr_core::Core;
use orgzr_net::{Identity, Node, Options, Reach};
use tokio::time::timeout;

const ALPN: &[u8] = b"orgzr/3";

/// A connection on which the first byte of a message was sent, so it stays in service.
async fn occupy(
    from: &Endpoint,
    to: &EndpointAddr,
) -> Option<(Connection, SendStream, RecvStream)> {
    let conn = from.connect(to.clone(), ALPN).await.ok()?;
    let (mut send, recv) = conn.open_bi().await.ok()?;
    send.write_all(&[0]).await.ok()?;
    // A refusal shows as a close.
    let closed = timeout(Duration::from_millis(200), conn.closed()).await;
    closed.is_err().then_some((conn, send, recv))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_seventeenth_connection_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(Mutex::new(Core::open(dir.path().join("a.db")).unwrap()));
    let id = Identity::load_or_create(&dir.path().join("a.key")).unwrap();
    let node = Node::start(core, &id, Reach::Loopback, Options::default())
        .await
        .unwrap();
    let node = Arc::new(node);
    let serving = node.clone();
    tokio::spawn(async move { serving.serve(|_| {}).await });
    let caller = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .portmapper_config(PortmapperConfig::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap();

    let mut served = Vec::new();
    for n in 1..=16 {
        let conn = occupy(&caller, &node.addr()).await;
        served.push(conn.unwrap_or_else(|| panic!("connection {n} refused")));
    }
    assert!(occupy(&caller, &node.addr()).await.is_none());
}
