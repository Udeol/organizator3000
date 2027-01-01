//! spec: docs/specs/receive-sync.md
//! Receiving over loopback iroh: receive-sync AC-74 to AC-84, and the release-0.1 criteria it keeps
//! (AC-11, AC-13, AC-15 to AC-17, AC-44, AC-53) with `receive_from`.

mod common;

use std::collections::BTreeMap;
use std::io::Write;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::*;
use flate2::Compression;
use flate2::write::GzEncoder;
use orgzr_core::kit::Id;
use orgzr_core::shopz::NewItem;
use orgzr_core::taskz::NewTask;
use orgzr_core::{Core, Snapshot, Strategy, TrustedPeer};
use orgzr_net::{EndpointAddr, Event, Identity, NetError, Options, SessionReport};
use serde_json::{Value, json};

const MIB: usize = 1024 * 1024;

async fn receive_at(
    to: &Device,
    peer: Id,
    addr: Option<SocketAddr>,
    strategies: BTreeMap<String, Strategy>,
) -> Result<SessionReport, NetError> {
    within(to.node.receive_from(peer, addr, &[], strategies)).await
}

/// `to` receives from `from`.
async fn try_receive(to: &Device, from: &Device) -> Result<SessionReport, NetError> {
    receive_at(to, from.device_id(), Some(from.socket()), all_merge()).await
}

async fn receive(to: &Device, from: &Device) -> SessionReport {
    try_receive(to, from)
        .await
        .unwrap_or_else(|e| panic!("receive: {e:?}"))
}

async fn announce_to(from: &Device, to: &Device) {
    within(from.node.announce(to.device_id(), Some(to.socket())))
        .await
        .unwrap_or_else(|e| panic!("announce: {e:?}"));
}

async fn sent_event(device: &mut Device) -> TrustedPeer {
    match device.event().await {
        Event::Sent(peer) => peer,
        Event::Failed(e) => panic!("Failed: {e:?}"),
        _ => panic!("expected Sent"),
    }
}

async fn changed_event(device: &mut Device) -> TrustedPeer {
    match device.event().await {
        Event::Changed(peer) => peer,
        Event::Failed(e) => panic!("Failed: {e:?}"),
        _ => panic!("expected Changed"),
    }
}

fn changes(report: &SessionReport) -> usize {
    report.merge.plugs.iter().map(|p| p.changes.len()).sum()
}

fn counts(report: &SessionReport) -> (usize, usize, usize, usize, usize) {
    let t = total(&report.merge);
    (t.inserted, t.updated, t.conflicts, t.resurrected, t.removed)
}

fn item_names(core: &mut Core) -> Vec<String> {
    let mut names: Vec<String> = core
        .shopz()
        .list()
        .unwrap()
        .into_iter()
        .map(|i| i.name)
        .collect();
    names.sort();
    names
}

/// A caller played by hand that `a` trusts, with its own core.
async fn trusted_raw(a: &Device) -> (iroh::Endpoint, Core) {
    let endpoint = raw_endpoint(ALPN, None).await;
    let core = Core::open_in_memory().unwrap();
    trust_key(&mut a.lock(), core.device_id(), raw_key(&endpoint), "Raw");
    (endpoint, core)
}

// --- AC-74 and AC-75 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac74_receiving_brings_the_changes_here_and_leaves_the_other_as_it_was() {
    let (mut a, mut b) = paired().await;
    a.add_data("milk", "call plumber");
    b.add_data("bread", "water plants");
    let before_b = b.state();

    let report = receive(&a, &b).await;

    assert_eq!(report.peer.device_id, b.device_id());
    assert_eq!(total(&report.merge).inserted, 2);
    assert_eq!(changes(&report), 2);
    assert_eq!(item_names(&mut a.lock()), ["bread", "milk"]);
    assert_eq!(titles(&mut a.lock()), ["call plumber", "water plants"]);
    assert_eq!(sent_event(&mut b).await.device_id, a.device_id());
    assert_eq!(b.state(), before_b);

    receive(&b, &a).await;

    assert_eq!(sent_event(&mut a).await.device_id, b.device_id());
    assert_converged(&a, &b);
}

#[tokio::test(flavor = "multi_thread")]
async fn if13_only_the_asked_plugs_are_answered() {
    let mut a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let (endpoint, core) = trusted_raw(&a).await;

    let request = receive_request(core.device_id(), &["shopz", "nosuchplug"]);
    let answer = raw_call(&endpoint, a.node.addr(), &request).await;

    assert_eq!(answer["type"], "snapshot", "{answer}");
    let snapshot: Snapshot = serde_json::from_value(answer["snapshot"].clone()).unwrap();
    let plugs: Vec<&str> = snapshot.plugs.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(plugs, ["shopz"]);
    assert_eq!(snapshot.device_id, a.device_id());
    assert_eq!(sent_event(&mut a).await.device_id, core.device_id());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac75_a_second_reception_without_edits_shows_no_change() {
    let (a, b) = paired().await;
    a.add_data("milk", "call plumber");
    b.add_data("bread", "water plants");
    assert_eq!(changes(&receive(&a, &b).await), 2, "control");

    let report = receive(&a, &b).await;

    assert_eq!(changes(&report), 0);
    assert_eq!(counts(&report), (0, 0, 0, 0, 0));
}

// --- AC-76 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac76_a_device_id_that_is_not_the_one_of_the_key_is_untrusted() {
    let mut a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let (endpoint, core) = trusted_raw(&a).await;
    let b = device("Bob").await;
    a.trust(&b, "Bob");
    let stranger = raw_endpoint(ALPN, None).await;
    let before = a.state();

    // Another id, the id of another trusted peer, and a paired id under a key nobody knows.
    for (from, claimed) in [
        (&endpoint, Id::new()),
        (&endpoint, b.device_id()),
        (&stranger, core.device_id()),
    ] {
        for request in [receive_request(claimed, &[]), changed_request(claimed)] {
            let answer = raw_call(from, a.node.addr(), &request).await;
            assert_eq!(answer, error_answer("untrusted"), "{request}");
            match a.event().await {
                Event::Failed(NetError::UntrustedPeer) => {}
                Event::Failed(e) => panic!("{request}: {e:?}"),
                _ => panic!("{request}: expected Failed"),
            }
        }
    }
    assert_eq!(a.state(), before);

    // Control: the same caller with its own id is served.
    let request = receive_request(core.device_id(), &[]);
    let answer = raw_call(&endpoint, a.node.addr(), &request).await;
    assert_eq!(answer["type"], "snapshot", "{answer}");
    let request = changed_request(core.device_id());
    let answer = raw_call(&endpoint, a.node.addr(), &request).await;
    assert_eq!(answer, json!({"type": "noted"}));
}

// --- AC-77 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac77_an_announcement_is_reported_and_changes_nothing() {
    let (mut a, b) = paired().await;
    a.add_data("milk", "call plumber");
    b.add_data("bread", "water plants");
    let (before_a, before_b) = (a.state(), b.state());

    announce_to(&b, &a).await;

    assert_eq!(changed_event(&mut a).await.device_id, b.device_id());
    assert_eq!(a.state(), before_a);
    assert_eq!(b.state(), before_b);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac77_announcing_to_a_device_that_is_not_running_is_unreachable() {
    let a = device_with(
        "Alice",
        Options {
            connect_timeout: Duration::from_millis(500),
            ..opts()
        },
    )
    .await;
    let peer = Id::new();
    trust_key(
        &mut a.lock(),
        peer,
        Identity::generate().public_key(),
        "Bob",
    );
    // A bound socket that never answers: nothing else can take the port.
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();

    let result = within(a.node.announce(peer, Some(silent.local_addr().unwrap()))).await;

    let e = err_of(result);
    assert!(matches!(e, NetError::Unreachable), "{e:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn if13_announce_sends_the_changed_request() {
    let a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let endpoint = raw_endpoint(ALPN, None).await;
    let peer = Id::new();
    trust_key(&mut a.lock(), peer, raw_key(&endpoint), "Raw");

    let serve = async {
        let mut raw = Raw::accept(&endpoint).await;
        let request = raw.recv_json().await;
        raw.send_json(&json!({"type": "noted"})).await;
        raw.wait_closed().await;
        request
    };
    let call = within(a.node.announce(peer, Some(raw_socket(&endpoint))));
    let (request, result) = tokio::join!(serve, call);

    result.unwrap_or_else(|e| panic!("announce: {e:?}"));
    assert_eq!(request, changed_request(a.device_id()));
}

// --- Kept: AC-11 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac_11_an_untrusted_caller_is_refused_and_nothing_changes() {
    let a = device("Alice").await;
    let c = device("Carol").await;
    c.trust(&a, "Alice");
    a.add_data("milk", "call plumber");
    c.add_data("bread", "water plants");
    let (before_a, before_c) = (a.state(), c.state());

    let e = err_of(try_receive(&c, &a).await);

    assert!(matches!(e, NetError::UntrustedPeer), "{e:?}");
    assert_eq!(a.state(), before_a);
    assert_eq!(c.state(), before_c);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_11_a_copy_of_a_trusted_database_with_another_key_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (b_path, c_path) = (dir.path().join("b.db"), dir.path().join("c.db"));
    let a = device("Alice").await;
    let (a_id, b_identity) = (a.device_id(), Identity::generate());
    {
        let mut b = orgzr_core::Core::open(&b_path).unwrap();
        b.set_device_name("Bob").unwrap();
        trust_key(&mut b, a_id, a.key, "Alice");
        add_data(&mut b, "bread", "water plants");
        trust_key(&mut a.lock(), b.device_id(), b_identity.public_key(), "Bob");
    }
    std::fs::copy(&b_path, &c_path).unwrap();
    let c = orgzr_core::Core::open(&c_path).unwrap();
    let c = start(
        std::sync::Arc::new(std::sync::Mutex::new(c)),
        &Identity::generate(),
        opts(),
    )
    .await;
    a.add_data("milk", "call plumber");
    let before = a.state();

    let e = err_of(try_receive(&c, &a).await);

    assert!(matches!(e, NetError::UntrustedPeer), "{e:?}");
    assert_eq!(a.state(), before);
}

/// EC-4: a removed device with a long list is told it is not trusted.
#[tokio::test(flavor = "multi_thread")]
async fn ac_11_a_stranger_with_200_shopping_items_is_refused_as_untrusted() {
    let a = device("Alice").await;
    let c = device("Carol").await;
    c.trust(&a, "Alice");
    a.add_data("milk", "call plumber");
    for n in 0..200 {
        c.lock()
            .shopz()
            .add(NewItem::new(format!("item {n}"), None))
            .unwrap();
    }
    let (before_a, before_c) = (a.state(), c.state());

    let e = err_of(try_receive(&c, &a).await);

    assert!(matches!(e, NetError::UntrustedPeer), "{e:?}");
    assert_eq!(a.state(), before_a);
    assert_eq!(c.state(), before_c);
}

/// IF-3 step 7: the caller dials the stored key, so another key at that address gets nothing.
#[tokio::test(flavor = "multi_thread")]
async fn if3_another_key_at_the_peer_address_receives_no_request() {
    let a = device_with(
        "Alice",
        Options {
            connect_timeout: Duration::from_millis(500),
            ..opts()
        },
    )
    .await;
    let bob = raw_endpoint(ALPN, None).await;
    let bob_device = Id::new();
    trust_key(&mut a.lock(), bob_device, raw_key(&bob), "Bob");
    a.add_data("milk", "call plumber");
    let before = a.state();
    let impostor = raw_endpoint(ALPN, None).await;
    let addr = raw_socket(&impostor);
    let serving = tokio::spawn(async move {
        // A connection under the impostor's own key would have to complete here.
        match impostor.accept().await {
            Some(incoming) => incoming.await.is_ok(),
            None => false,
        }
    });

    let result = receive_at(&a, bob_device, Some(addr), all_merge()).await;

    assert!(result.is_err());
    assert_eq!(a.state(), before);
    let reached = tokio::time::timeout(Duration::from_millis(200), serving).await;
    assert!(
        !matches!(reached, Ok(Ok(true))),
        "the impostor was accepted"
    );
    // Control: the device that holds the stored key does receive the request.
    let serve = async {
        let mut raw = Raw::accept(&bob).await;
        let request = raw.recv_json().await;
        raw.send_json(&error_answer("internal")).await;
        raw.wait_closed().await;
        request
    };
    let call = receive_at(&a, bob_device, Some(raw_socket(&bob)), all_merge());
    let (request, _) = tokio::join!(serve, call);
    assert_eq!(request["type"], "receive");
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_13_a_large_database_is_received() {
    let (a, b) = paired().await;
    {
        let mut core = a.lock();
        for n in 0..2000 {
            core.taskz()
                .add(NewTask {
                    notes: Some(format!("{n:>10}{}", "long note ".repeat(100))),
                    ..NewTask::new(format!("task {n}"))
                })
                .unwrap();
        }
    }
    b.lock().taskz().add(NewTask::new("only on b")).unwrap();

    receive(&b, &a).await;

    assert_eq!(b.lock().taskz().list().unwrap().len(), 2001);
    assert_eq!(a.lock().taskz().list().unwrap().len(), 2000);
}

// --- AC-78 ---

/// A request whose decompressed size is above `size` bytes.
fn bomb(size: usize) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(br#"{"type":"receive","pad":""#).unwrap();
    let chunk = vec![b'a'; 64 * 1024];
    for _ in 0..size.div_ceil(chunk.len()) {
        encoder.write_all(&chunk).unwrap();
    }
    encoder.write_all(br#""}"#).unwrap();
    encoder.finish().unwrap()
}

/// Sends `bytes` as they are and expects the answer `reason`, a `Failed(MessageTooLarge)` event
/// and no change.
async fn assert_too_large(a: &mut Device, from: &iroh::Endpoint, bytes: &[u8], reason: &str) {
    let before = a.state();
    let mut raw = Raw::connect(from, a.node.addr()).await;
    raw.send_bytes(bytes).await;
    assert_eq!(raw.recv_json().await, error_answer(reason));
    raw.close();
    let e = a.failure().await;
    assert!(matches!(e, NetError::MessageTooLarge { .. }), "{e:?}");
    assert_eq!(a.state(), before);
}

fn framed(body: &[u8]) -> Vec<u8> {
    let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
    bytes.extend_from_slice(body);
    bytes
}

/// Above 64 KiB, announced or once expanded.
async fn assert_over_64_kib_is_refused(a: &mut Device, from: &iroh::Endpoint, reason: &str) {
    for announced in [(64 * 1024 + 1) as u32, u32::MAX] {
        assert_too_large(a, from, &announced.to_be_bytes(), reason).await;
    }
    let body = bomb(128 * 1024);
    assert!(body.len() < 64 * 1024, "only the decompressed size is over");
    assert_too_large(a, from, &framed(&body), reason).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ac78_a_trusted_peer_is_limited_to_64_kib() {
    let mut a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let (endpoint, _core) = trusted_raw(&a).await;

    assert_over_64_kib_is_refused(&mut a, &endpoint, "too_large").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ac78_a_stranger_is_limited_to_64_kib() {
    let mut a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let stranger = raw_endpoint(ALPN, None).await;

    assert_over_64_kib_is_refused(&mut a, &stranger, "untrusted").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ac78_a_trusted_request_slower_than_the_hello_timeout_is_not_served() {
    let mut a = device_with(
        "Alice",
        Options {
            hello_timeout: Duration::from_millis(300),
            ..opts()
        },
    )
    .await;
    let (endpoint, core) = trusted_raw(&a).await;
    let request = receive_request(core.device_id(), &[]);
    let body = framed(&gzip(&serde_json::to_vec(&request).unwrap()));

    let mut raw = Raw::connect(&endpoint, a.node.addr()).await;
    let writing = tokio::spawn(async move {
        for piece in body.chunks(body.len().div_ceil(10)) {
            if raw.send.write_all(piece).await.is_err() {
                break;
            }
            // The slowness is what is tested.
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        raw
    });

    match a.event().await {
        Event::Failed(NetError::Timeout) => {}
        Event::Failed(e) => panic!("{e:?}"),
        _ => panic!("the slow request was served"),
    }
    let mut raw = writing.await.unwrap();
    if let Some(answer) = raw.try_recv_json().await {
        assert_ne!(answer["type"], "snapshot");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ac78_an_answer_above_64_mib_is_too_large_for_the_caller() {
    let a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let endpoint = raw_endpoint(ALPN, None).await;
    let peer = Id::new();
    trust_key(&mut a.lock(), peer, raw_key(&endpoint), "Raw");
    let before = a.state();

    for bytes in [
        ((64 * MIB + 1) as u32).to_be_bytes().to_vec(),
        u32::MAX.to_be_bytes().to_vec(),
        framed(&bomb(64 * MIB + 1)),
    ] {
        let serve = async {
            let mut raw = Raw::accept(&endpoint).await;
            raw.recv_json().await;
            // The caller may close before it has everything.
            let _ = within(raw.send.write_all(&bytes)).await;
            raw.wait_closed().await;
        };
        let call = receive_at(&a, peer, Some(raw_socket(&endpoint)), all_merge());
        let (_, result) = tokio::join!(serve, call);

        let e = err_of(result);
        assert!(matches!(e, NetError::MessageTooLarge { .. }), "{e:?}");
    }
    assert_eq!(a.state(), before);
}

/// IF-3 step 4: each error reason as the caller returns it.
#[tokio::test(flavor = "multi_thread")]
async fn if3_error_answers_give_the_matching_net_error() {
    let a = device("Alice").await;
    let endpoint = raw_endpoint(ALPN, None).await;
    let peer = Id::new();
    trust_key(&mut a.lock(), peer, raw_key(&endpoint), "Raw");
    a.add_data("milk", "call plumber");
    let before = a.state();

    for reason in ["untrusted", "protocol", "too_large", "internal"] {
        let serve = async {
            let mut raw = Raw::accept(&endpoint).await;
            let request = raw.recv_json().await;
            assert_eq!(request["type"], "receive");
            raw.send_json(&error_answer(reason)).await;
            raw.wait_closed().await;
        };
        let call = receive_at(&a, peer, Some(raw_socket(&endpoint)), all_merge());
        let (_, result) = tokio::join!(serve, call);
        let e = err_of(result);
        let matched = match reason {
            "untrusted" => matches!(e, NetError::UntrustedPeer),
            "protocol" => matches!(e, NetError::Protocol(_)),
            "too_large" => matches!(e, NetError::MessageTooLarge { .. }),
            _ => matches!(e, NetError::Remote(_)),
        };
        assert!(matched, "{reason}: {e:?}");
    }
    assert_eq!(a.state(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_15_a_silent_caller_times_out() {
    let mut a = device_with(
        "Alice",
        Options {
            hello_timeout: Duration::from_millis(200),
            ..opts()
        },
    )
    .await;
    let stranger = raw_endpoint(ALPN, None).await;

    let start = Instant::now();
    let _raw = Raw::connect(&stranger, a.node.addr()).await;
    let e = a.failure().await;

    assert!(matches!(e, NetError::Timeout), "{e:?}");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_15_a_trickling_caller_times_out_on_the_whole_message() {
    let mut a = device_with(
        "Alice",
        Options {
            hello_timeout: Duration::from_millis(200),
            ..opts()
        },
    )
    .await;
    let stranger = raw_endpoint(ALPN, None).await;

    let start = Instant::now();
    let mut raw = Raw::connect(&stranger, a.node.addr()).await;
    // A 100-byte message, one byte every 150 ms: each pause is under the timeout.
    let trickle = tokio::spawn(async move {
        for byte in [0u8, 0, 0, 100].into_iter().chain([0u8; 100]) {
            if raw.send.write_all(&[byte]).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        raw
    });
    let e = a.failure().await;

    assert!(matches!(e, NetError::Timeout), "{e:?}");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
    trickle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_15_a_stalled_caller_does_not_delay_others() {
    // A long hello timeout: a server handling one connection at a time could not answer B.
    let a = device_with(
        "Alice",
        Options {
            hello_timeout: Duration::from_secs(60),
            ..opts()
        },
    )
    .await;
    let b = device("Bob").await;
    a.trust(&b, "Bob");
    b.trust(&a, "Alice");
    a.add_data("milk", "call plumber");
    let stranger = raw_endpoint(ALPN, None).await;
    let mut raw = Raw::connect(&stranger, a.node.addr()).await;
    raw.send_bytes(&[0]).await;

    let start = Instant::now();
    receive(&b, &a).await;

    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    assert_converged(&a, &b);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_16_a_serving_side_that_stops_answering_times_out() {
    let a = device_with(
        "Alice",
        Options {
            idle_timeout: Duration::from_millis(200),
            ..opts()
        },
    )
    .await;
    let endpoint = raw_endpoint(ALPN, None).await;
    let peer = Id::new();
    trust_key(&mut a.lock(), peer, raw_key(&endpoint), "Raw");
    a.add_data("milk", "call plumber");
    let before = a.state();

    // The connection is kept alive, unanswered, until the end of the test.
    let serve = async {
        let mut raw = Raw::accept(&endpoint).await;
        let request = raw.recv_json().await;
        (raw, request)
    };
    let call = async {
        let start = Instant::now();
        let result = receive_at(&a, peer, Some(raw_socket(&endpoint)), all_merge()).await;
        (result, start.elapsed())
    };
    let ((_raw, request), (result, elapsed)) = tokio::join!(serve, call);

    assert_eq!(request["type"], "receive");
    let e = err_of(result);
    assert!(matches!(e, NetError::Timeout), "{e:?}");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    assert_eq!(a.state(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_17_a_peer_that_is_not_running_is_unreachable() {
    let a = device_with(
        "Alice",
        Options {
            connect_timeout: Duration::from_millis(500),
            ..opts()
        },
    )
    .await;
    let peer = Id::new();
    trust_key(
        &mut a.lock(),
        peer,
        Identity::generate().public_key(),
        "Bob",
    );
    // A bound socket that never answers: nothing else can take the port.
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();

    let start = Instant::now();
    let result = receive_at(&a, peer, Some(silent.local_addr().unwrap()), all_merge()).await;

    let e = err_of(result);
    assert!(matches!(e, NetError::Unreachable), "{e:?}");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
}

/// IF-1: with `Loopback` and no address, only a device paired since the start can be reached.
#[tokio::test(flavor = "multi_thread")]
async fn if1_without_an_address_an_unpaired_session_peer_is_unreachable() {
    let (a, b) = paired().await;

    let result = receive_at(&b, a.device_id(), None, all_merge()).await;

    let e = err_of(result);
    assert!(matches!(e, NetError::Unreachable), "{e:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn if1_the_joiner_needs_no_address_after_pairing() {
    let a = device("Alice").await;
    let b = device("Bob").await;
    let invite = within(a.node.invite()).await.unwrap();
    within(b.node.join(&invite))
        .await
        .unwrap_or_else(|e| panic!("join: {e:?}"));
    a.add_data("milk", "call plumber");

    let report = receive_at(&b, a.device_id(), None, all_merge()).await;

    report
        .map(|_| ())
        .unwrap_or_else(|e| panic!("receive: {e:?}"));
    assert_converged(&a, &b);
}

#[tokio::test(flavor = "multi_thread")]
async fn if1_an_unknown_peer_is_named_in_the_error() {
    let a = device("Alice").await;
    let stranger = Id::new();

    let e = err_of(receive_at(&a, stranger, None, all_merge()).await);

    assert!(
        matches!(e, NetError::UnknownPeer(id) if id == stranger),
        "{e:?}"
    );
}

// --- AC-79 and AC-80 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac79_receiving_from_each_other_at_once_succeeds_and_converges() {
    let (a, b) = paired().await;
    for round in 0..3 {
        a.add_data(&format!("milk {round}"), &format!("call {round}"));
        b.add_data(&format!("bread {round}"), &format!("water {round}"));

        let (on_a, on_b) = tokio::join!(try_receive(&a, &b), try_receive(&b, &a));
        on_a.map(|_| ())
            .unwrap_or_else(|e| panic!("a, round {round}: {e:?}"));
        on_b.map(|_| ())
            .unwrap_or_else(|e| panic!("b, round {round}: {e:?}"));

        receive(&a, &b).await;
        receive(&b, &a).await;
        assert_converged(&a, &b);
        assert_eq!(a.lock().shopz().list().unwrap().len(), 2 * (round + 1));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ac80_an_item_added_while_waiting_for_the_answer_stays() {
    let a = device("Alice").await;
    let endpoint = raw_endpoint(ALPN, None).await;
    let mut theirs = Core::open_in_memory().unwrap();
    add_data(&mut theirs, "bread", "water plants");
    let peer = theirs.device_id();
    trust_key(&mut a.lock(), peer, raw_key(&endpoint), "Raw");
    let addr = raw_socket(&endpoint);

    let node = a.node.clone();
    let session = tokio::spawn(async move {
        node.receive_from(peer, Some(addr), &[], all_merge())
            .await
            .map(|_| ())
    });
    let mut raw = Raw::accept(&endpoint).await;
    raw.recv_json().await;

    a.lock().shopz().add(NewItem::new("eggs", None)).unwrap();
    assert!(!session.is_finished(), "the add returns before the end");

    raw.send_json(&snapshot_answer(&theirs.export(&[]).unwrap()))
        .await;
    within(session)
        .await
        .unwrap()
        .unwrap_or_else(|e| panic!("receive: {e:?}"));
    assert_eq!(item_names(&mut a.lock()), ["bread", "eggs"]);
}

// --- AC-81 ---

/// Alice, with an `idle_timeout` of 1.5 s.
async fn impatient_alice() -> Device {
    device_with(
        "Alice",
        Options {
            idle_timeout: Duration::from_millis(1500),
            ..opts()
        },
    )
    .await
}

/// The transfer is only a test of a slow link if the data did cross it.
fn assert_crossed(bytes: &AtomicUsize) {
    let bytes = bytes.load(Ordering::SeqCst);
    assert!(bytes > 1_400_000, "control: {bytes} bytes crossed the link");
}

#[tokio::test(flavor = "multi_thread")]
async fn ac81_a_slow_link_carries_a_large_reception() {
    let a = impatient_alice().await;
    let endpoint = raw_endpoint_v6().await;
    let link = slow_link(raw_socket(&endpoint));
    let mut theirs = Core::open_in_memory().unwrap();
    add_random_notes(&mut theirs, 200);
    let peer = theirs.device_id();
    trust_key(&mut a.lock(), peer, raw_key(&endpoint), "Raw");
    let answer = snapshot_answer(&theirs.export(&[]).unwrap());

    let serve = async {
        let mut raw = Raw::accept(&endpoint).await;
        raw.recv_json().await;
        raw.send_json(&answer).await;
        raw.wait_closed().await;
    };
    let call = receive_at(&a, peer, Some(link.addr), all_merge());
    let (_, result) = tokio::join!(serve, call);

    result
        .map(|_| ())
        .unwrap_or_else(|e| panic!("receive: {e:?}"));
    assert_eq!(a.lock().taskz().list().unwrap().len(), 200);
    assert_crossed(&link.to_caller);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac81_a_slow_link_carries_a_large_answer_of_the_serving_side() {
    let mut a = impatient_alice().await;
    add_random_notes(&mut a.lock(), 200);
    let endpoint = raw_endpoint_v6().await;
    let link = slow_link(a.socket());
    let core = Core::open_in_memory().unwrap();
    trust_key(&mut a.lock(), core.device_id(), raw_key(&endpoint), "Raw");

    let through_link = EndpointAddr::new(a.node.addr().id).with_ip_addr(link.addr);
    let mut raw = Raw::connect(&endpoint, through_link).await;
    raw.send_json(&receive_request(core.device_id(), &[])).await;
    let answer = raw.recv_json().await;
    raw.close();

    let sent: Snapshot = serde_json::from_value(answer["snapshot"].clone()).unwrap();
    let tasks: usize = sent
        .plugs
        .iter()
        .flat_map(|p| &p.tables)
        .filter(|t| t.name == "task")
        .map(|t| t.rows.len())
        .sum();
    assert_eq!(tasks, 200);
    sent_event(&mut a).await;
    assert_crossed(&link.to_caller);
}

// --- AC-82 ---

/// The `Sent` or `Changed` event, which must arrive within `limit`.
async fn reported_within(a: &mut Device, kind: &str, limit: Duration) -> TrustedPeer {
    tokio::time::timeout(limit, async {
        loop {
            match a.event().await {
                Event::Sent(peer) if kind == "receive" => return peer,
                Event::Changed(peer) if kind == "changed" => return peer,
                _ => {}
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no event for {kind} within {limit:?}"))
}

fn request_of(kind: &str, device_id: Id) -> Value {
    match kind {
        "receive" => receive_request(device_id, &[]),
        _ => changed_request(device_id),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ac82_a_request_whose_answer_is_refused_is_still_reported() {
    for kind in ["receive", "changed"] {
        let mut a = device("Alice").await;
        let (endpoint, core) = trusted_raw(&a).await;
        let request = request_of(kind, core.device_id());
        let body = framed(&gzip(&serde_json::to_vec(&request).unwrap()));
        let (start, last) = body.split_at(body.len() - 1);

        let mut raw = Raw::connect(&endpoint, a.node.addr()).await;
        raw.send_bytes(start).await;
        raw.recv.stop(0u32.into()).expect("refuse the answer");
        // The refusal must be there before the request is whole.
        tokio::time::sleep(Duration::from_millis(100)).await;
        raw.send_bytes(last).await;

        let peer = reported_within(&mut a, kind, Duration::from_secs(1)).await;
        assert_eq!(peer.public_key, raw_key(&endpoint), "{kind}");
        raw.close();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ac82_a_request_is_reported_while_the_caller_stays_connected() {
    for kind in ["receive", "changed"] {
        let mut a = device("Alice").await;
        let (endpoint, core) = trusted_raw(&a).await;

        let mut raw = Raw::connect(&endpoint, a.node.addr()).await;
        raw.send_json(&request_of(kind, core.device_id())).await;

        let peer = reported_within(&mut a, kind, Duration::from_secs(1)).await;
        assert_eq!(peer.public_key, raw_key(&endpoint), "{kind}");
        raw.close();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_44_a_stranger_gets_one_stream_only() {
    let a = device("Alice").await;
    let stranger = raw_endpoint(ALPN, None).await;
    let mut raw = Raw::connect(&stranger, a.node.addr()).await;
    raw.send_bytes(&[0]).await;
    let wait = Duration::from_millis(500);

    // A stream that is not granted keeps the opener waiting.
    let second = tokio::time::timeout(wait, raw.conn.open_bi()).await;
    assert!(!matches!(second, Ok(Ok(_))), "got a second stream");
    let one_way = tokio::time::timeout(wait, raw.conn.open_uni()).await;
    assert!(!matches!(one_way, Ok(Ok(_))), "got a unidirectional stream");
    assert!(
        raw.conn.close_reason().is_none(),
        "control: still connected"
    );
}

// --- AC-83 ---

/// `a` receives from a peer played by hand, whose answer `spoil` has altered.
async fn receive_altered(spoil: impl FnOnce(&mut Value)) {
    let a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let endpoint = raw_endpoint(ALPN, None).await;
    let mut core = Core::open_in_memory().unwrap();
    add_data(&mut core, "bread", "water plants");
    let peer = core.device_id();
    trust_key(&mut a.lock(), peer, raw_key(&endpoint), "Raw");
    let before = a.state();
    let mut answer = snapshot_answer(&core.export(&[]).unwrap());
    assert_eq!(answer["snapshot"]["format"], 2, "control");
    spoil(&mut answer);

    let serve = async {
        let mut raw = Raw::accept(&endpoint).await;
        raw.recv_json().await;
        raw.send_json(&answer).await;
        raw.wait_closed().await;
    };
    let call = receive_at(&a, peer, Some(raw_socket(&endpoint)), all_merge());
    let (_, result) = tokio::join!(serve, call);

    let e = err_of(result);
    assert!(matches!(e, NetError::Protocol(_)), "{e:?}");
    assert_eq!(a.state(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac83_an_answer_of_an_older_format_is_a_protocol_error() {
    receive_altered(|answer| answer["snapshot"]["format"] = json!(1)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ac83_an_answer_of_a_newer_format_is_a_protocol_error() {
    receive_altered(|answer| answer["snapshot"]["format"] = json!(3)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ac83_an_answer_with_the_snapshot_of_another_device_is_a_protocol_error() {
    receive_altered(|answer| answer["snapshot"]["device_id"] = json!(Id::new().to_string())).await;
}

// --- AC-84 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac84_a_caller_that_speaks_version_2_only_cannot_connect() {
    let a = device("Alice").await;
    let old = raw_endpoint(b"orgzr/2", None).await;

    let refused = within(old.connect(a.node.addr(), b"orgzr/2")).await;

    assert!(refused.is_err(), "version 2 was accepted");
    // Control: this version is accepted from the same endpoint.
    within(old.connect(a.node.addr(), b"orgzr/3"))
        .await
        .expect("orgzr/3");
}

#[tokio::test(flavor = "multi_thread")]
async fn ac84_calling_a_device_of_an_older_version_is_an_incompatible_protocol() {
    for alpn in [&b"orgzr/1"[..], b"orgzr/2"] {
        let a = device("Alice").await;
        let old = raw_endpoint(alpn, None).await;
        let peer = Id::new();
        trust_key(&mut a.lock(), peer, raw_key(&old), "Old");
        let addr = raw_socket(&old);
        let serving = tokio::spawn(async move {
            while let Some(incoming) = old.accept().await {
                let _ = incoming.await;
            }
        });

        let e = err_of(receive_at(&a, peer, Some(addr), all_merge()).await);
        assert!(matches!(e, NetError::IncompatibleProtocol), "{e:?}");
        let e = err_of(within(a.node.announce(peer, Some(addr))).await);
        assert!(matches!(e, NetError::IncompatibleProtocol), "{e:?}");
        serving.abort();
    }
}

/// IF-1: `close` lets a session that is answering finish. The answer is larger than the caller's
/// receive window and the caller reads it only after `close` was called, so it cannot be over.
#[tokio::test(flavor = "multi_thread")]
async fn if1_close_lets_an_answer_being_sent_finish() {
    let mut a = device("Alice").await;
    add_random_notes(&mut a.lock(), 300);
    let (endpoint, core) = trusted_raw(&a).await;
    let mut raw = Raw::connect(&endpoint, a.node.addr()).await;
    raw.send_json(&receive_request(core.device_id(), &[])).await;
    reported_within(&mut a, "receive", LIMIT).await;

    let node = a.node.clone();
    let closing = tokio::spawn(async move { node.close().await });
    // Time for `close` to do its damage, if it does any.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!closing.is_finished(), "closed with an answer in flight");
    let answer = raw.recv_json().await;
    raw.close();

    assert_eq!(answer["type"], "snapshot");
    within(closing).await.unwrap();
}

// --- AC-53 ---

/// The server must end the connection within 2 s, though the caller keeps it open.
async fn assert_dropped(raw: &Raw) {
    let closed = tokio::time::timeout(Duration::from_secs(2), raw.conn.closed()).await;
    assert!(closed.is_ok(), "still connected after 2 s");
}

/// Sends `request` as a stranger, expects the refusal `reason`, then the end of the connection.
async fn assert_refused_and_dropped(a: &Device, request: &Value, reason: &str) {
    let stranger = raw_endpoint(ALPN, None).await;
    let mut raw = Raw::connect(&stranger, a.node.addr()).await;
    raw.send_json(request).await;
    assert_eq!(raw.recv_json().await, error_answer(reason));
    assert_dropped(&raw).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_ac53_a_stranger_refused_a_reception_is_dropped() {
    let a = device("Alice").await;
    let request = receive_request(Id::new(), &[]);
    assert_refused_and_dropped(&a, &request, "untrusted").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_ac53_a_stranger_with_a_wrong_secret_is_dropped() {
    let a = device("Alice").await;
    let invite = within(a.node.invite()).await.unwrap().to_string();
    let request = pair_request(&wrong_secret(&secret_of(&invite)), Id::new(), "Mallory");
    assert_refused_and_dropped(&a, &request, "invite").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_ac53_a_stranger_announcing_too_large_a_message_is_dropped() {
    let a = device("Alice").await;
    let stranger = raw_endpoint(ALPN, None).await;
    let mut raw = Raw::connect(&stranger, a.node.addr()).await;
    raw.send_bytes(&((64 * 1024 + 1) as u32).to_be_bytes())
        .await;
    assert_eq!(raw.recv_json().await, error_answer("untrusted"));
    assert_dropped(&raw).await;
}

/// The guard of AC-53: a trusted peer still gets the whole `idle_timeout` to close (AC-43).
#[tokio::test(flavor = "multi_thread")]
async fn test_ac53_a_served_trusted_peer_is_not_dropped_that_fast() {
    let a = device("Alice").await;
    let (endpoint, core) = trusted_raw(&a).await;
    let mut raw = Raw::connect(&endpoint, a.node.addr()).await;
    raw.send_json(&receive_request(core.device_id(), &[])).await;
    assert_eq!(raw.recv_json().await["type"], "snapshot");

    let closed = tokio::time::timeout(Duration::from_millis(2500), raw.conn.closed()).await;

    assert!(closed.is_err(), "dropped: {closed:?}");
    raw.close();
}

/// Only a missing ALPN means another version: any other close at the handshake is `Unreachable`.
#[tokio::test(flavor = "multi_thread")]
async fn if1_a_connection_refused_at_the_handshake_is_unreachable() {
    let a = device("Alice").await;
    let busy = raw_endpoint(ALPN, None).await;
    let peer = Id::new();
    trust_key(&mut a.lock(), peer, raw_key(&busy), "Busy");
    let addr = raw_socket(&busy);
    let refused = std::sync::Arc::new(AtomicUsize::new(0));
    let count = refused.clone();
    let serving = tokio::spawn(async move {
        while let Some(incoming) = busy.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            incoming.refuse();
        }
    });

    let e = err_of(receive_at(&a, peer, Some(addr), all_merge()).await);

    assert!(matches!(e, NetError::Unreachable), "{e:?}");
    assert!(
        refused.load(Ordering::SeqCst) > 0,
        "control: nothing refused"
    );
    serving.abort();
}

/// IF-3 step 4: a failure of the serving side's database is `internal`, `Remote` for the caller.
#[tokio::test(flavor = "multi_thread")]
async fn if3_a_serving_side_whose_database_fails_answers_internal() {
    let (mut a, b) = paired().await;
    b.add_data("bread", "water plants");
    a.lock()
        .ctx()
        .conn()
        .execute_batch("DROP TABLE shopping_item")
        .unwrap();

    let e = err_of(try_receive(&b, &a).await);

    assert!(matches!(e, NetError::Remote(_)), "{e:?}");
    let e = a.failure().await;
    assert!(matches!(e, NetError::Core(_)), "{e:?}");
}
