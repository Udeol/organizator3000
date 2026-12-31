//! release-0.1 AC-9 to AC-20 and AC-41 to AC-45: sync sessions over loopback iroh.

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
use orgzr_core::taskz::{NewTask, TaskPatch};
use orgzr_core::{MergeOptions, Snapshot, Strategy};
use orgzr_net::{EndpointAddr, Event, Identity, NetError, Options, SessionReport};
use serde_json::{Value, json};

const MIB: usize = 1024 * 1024;

async fn sync_at(
    from: &Device,
    peer: Id,
    addr: Option<SocketAddr>,
    strategies: BTreeMap<String, Strategy>,
) -> Result<SessionReport, NetError> {
    within(from.node.sync_with(peer, addr, &[], strategies)).await
}

async fn try_sync(from: &Device, to: &Device) -> Result<SessionReport, NetError> {
    sync_at(from, to.device_id(), Some(to.socket()), all_merge()).await
}

async fn sync(from: &Device, to: &Device) -> SessionReport {
    try_sync(from, to)
        .await
        .unwrap_or_else(|e| panic!("sync: {e:?}"))
}

async fn synced_event(device: &mut Device) -> SessionReport {
    match device.event().await {
        Event::Synced(report) => report,
        Event::Failed(e) => panic!("Failed: {e:?}"),
        Event::Paired(_) => panic!("expected Synced, got Paired"),
    }
}

fn counts(report: &SessionReport) -> (usize, usize, usize, usize, usize) {
    let t = total(&report.merge);
    (t.inserted, t.updated, t.conflicts, t.resurrected, t.removed)
}

fn sync_request(device_id: Id, snapshot: &Snapshot) -> Value {
    json!({"type": "sync", "device_id": device_id.to_string(), "snapshot": snapshot})
}

/// A caller played by hand that `a` trusts, with one item and one task of its own.
async fn trusted_raw(a: &Device) -> (iroh::Endpoint, orgzr_core::Core, Snapshot) {
    let endpoint = raw_endpoint(ALPN, None).await;
    let mut core = orgzr_core::Core::open_in_memory().unwrap();
    add_data(&mut core, "bread", "water plants");
    trust_key(&mut a.lock(), core.device_id(), raw_key(&endpoint), "Raw");
    let mut snapshot = core.export(&[]).unwrap();
    snapshot.strategies = all_merge();
    (endpoint, core, snapshot)
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_9_sync_converges_and_each_side_reports_what_it_received() {
    let (mut a, b) = paired().await;
    a.add_data("milk", "call plumber");
    b.add_data("bread", "water plants");

    let report_b = sync(&b, &a).await;
    let report_a = synced_event(&mut a).await;

    assert_converged(&a, &b);
    assert_eq!(a.lock().shopz().list().unwrap().len(), 2);
    assert_eq!(titles(&mut a.lock()), vec!["call plumber", "water plants"]);
    assert_eq!(report_a.peer.device_id, b.device_id());
    assert_eq!(report_b.peer.device_id, a.device_id());
    // One shop row and one task row each way.
    assert_eq!(total(&report_a.merge).inserted, 2);
    assert_eq!(total(&report_b.merge).inserted, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_10_a_second_sync_without_edits_changes_nothing() {
    let (mut a, b) = paired().await;
    a.add_data("milk", "call plumber");
    b.add_data("bread", "water plants");
    sync(&b, &a).await;
    synced_event(&mut a).await;

    let report_b = sync(&b, &a).await;
    let report_a = synced_event(&mut a).await;

    assert_eq!(counts(&report_a), (0, 0, 0, 0, 0));
    assert_eq!(counts(&report_b), (0, 0, 0, 0, 0));
    assert_converged(&a, &b);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_11_an_untrusted_caller_is_refused_and_nothing_changes() {
    let a = device("Alice").await;
    let c = device("Carol").await;
    c.trust(&a, "Alice");
    a.add_data("milk", "call plumber");
    c.add_data("bread", "water plants");
    let (before_a, before_c) = (a.state(), c.state());

    let e = err_of(try_sync(&c, &a).await);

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

    let e = err_of(try_sync(&c, &a).await);

    assert!(matches!(e, NetError::UntrustedPeer), "{e:?}");
    assert_eq!(a.state(), before);
}

/// EC-4: a removed device with a long list is told it is not trusted, not that it is too large.
#[tokio::test(flavor = "multi_thread")]
async fn ac_11_a_stranger_with_200_shopping_items_is_refused_as_untrusted() {
    let mut a = device("Alice").await;
    let c = device("Carol").await;
    c.trust(&a, "Alice");
    a.add_data("milk", "call plumber");
    for n in 0..200 {
        c.lock()
            .shopz()
            .add(NewItem::new(format!("item {n}"), None))
            .unwrap();
    }
    let snapshot = c.lock().export(&[]).unwrap();
    let size = serde_json::to_vec(&snapshot).unwrap().len();
    assert!(size > 64 * 1024, "control: over the limit, {size} bytes");
    let (before_a, before_c) = (a.state(), c.state());

    let e = err_of(try_sync(&c, &a).await);

    assert!(matches!(e, NetError::UntrustedPeer), "{e:?}");
    let e = a.failure().await;
    assert!(matches!(e, NetError::MessageTooLarge { .. }), "{e:?}");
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

    let result = sync_at(&a, bob_device, Some(addr), all_merge()).await;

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
    let call = sync_at(&a, bob_device, Some(raw_socket(&bob)), all_merge());
    let (request, _) = tokio::join!(serve, call);
    assert_eq!(request["type"], "sync");
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_12_a_snapshot_of_another_device_is_a_protocol_error() {
    let a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let (endpoint, core, snapshot) = trusted_raw(&a).await;
    let before = a.state();
    let mut foreign = snapshot.clone();
    foreign.device_id = Id::new();

    let request = sync_request(core.device_id(), &foreign);
    let answer = raw_call(&endpoint, a.node.addr(), &request).await;

    assert_eq!(answer, error_answer("protocol"));
    assert_eq!(a.state(), before);
    // Control: the same caller with its own snapshot is served.
    let request = sync_request(core.device_id(), &snapshot);
    let answer = raw_call(&endpoint, a.node.addr(), &request).await;
    assert_eq!(answer["type"], "synced", "{answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_13_a_large_database_converges() {
    let (mut a, b) = paired().await;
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

    sync(&b, &a).await;
    synced_event(&mut a).await;

    assert_converged(&a, &b);
    assert_eq!(a.lock().taskz().list().unwrap().len(), 2001);
    assert_eq!(b.lock().taskz().list().unwrap().len(), 2001);
}

/// A sync request whose decompressed size is above `size` bytes.
fn bomb(size: usize) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(br#"{"type":"sync","pad":""#).unwrap();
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

#[tokio::test(flavor = "multi_thread")]
async fn ac_14_a_trusted_caller_is_limited_to_64_mib() {
    let mut a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let (endpoint, _core, _) = trusted_raw(&a).await;

    for announced in [(64 * MIB + 1) as u32, u32::MAX] {
        assert_too_large(&mut a, &endpoint, &announced.to_be_bytes(), "too_large").await;
    }
    let body = framed(&bomb(64 * MIB + 1));
    assert_too_large(&mut a, &endpoint, &body, "too_large").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_14_an_untrusted_caller_is_limited_to_64_kib() {
    let mut a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let stranger = raw_endpoint(ALPN, None).await;

    let announced = (64 * 1024 + 1) as u32;
    assert_too_large(&mut a, &stranger, &announced.to_be_bytes(), "untrusted").await;
    let body = bomb(128 * 1024);
    assert!(body.len() < 64 * 1024, "only the decompressed size is over");
    assert_too_large(&mut a, &stranger, &framed(&body), "untrusted").await;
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
            assert_eq!(request["type"], "sync");
            raw.send_json(&error_answer(reason)).await;
            raw.wait_closed().await;
        };
        let call = sync_at(&a, peer, Some(raw_socket(&endpoint)), all_merge());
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
    sync(&b, &a).await;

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
        let result = sync_at(&a, peer, Some(raw_socket(&endpoint)), all_merge()).await;
        (result, start.elapsed())
    };
    let ((_raw, request), (result, elapsed)) = tokio::join!(serve, call);

    assert_eq!(request["type"], "sync");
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
    let result = sync_at(&a, peer, Some(silent.local_addr().unwrap()), all_merge()).await;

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

    let result = sync_at(&b, a.device_id(), None, all_merge()).await;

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

    let report = sync_at(&b, a.device_id(), None, all_merge()).await;

    report.map(|_| ()).unwrap_or_else(|e| panic!("sync: {e:?}"));
    assert_converged(&a, &b);
}

#[tokio::test(flavor = "multi_thread")]
async fn if1_an_unknown_peer_is_named_in_the_error() {
    let a = device("Alice").await;
    let stranger = Id::new();

    let e = err_of(sync_at(&a, stranger, None, all_merge()).await);

    assert!(
        matches!(e, NetError::UnknownPeer(id) if id == stranger),
        "{e:?}"
    );
}

/// IF-3 step 1.
#[tokio::test(flavor = "multi_thread")]
async fn if3_a_device_without_the_alpn_is_an_incompatible_protocol() {
    let a = device("Alice").await;
    let old = raw_endpoint(b"orgzr/1", None).await;
    let peer = Id::new();
    trust_key(&mut a.lock(), peer, raw_key(&old), "Old");
    let addr = raw_socket(&old);
    let serving = tokio::spawn(async move {
        while let Some(incoming) = old.accept().await {
            let _ = incoming.await;
        }
    });

    let e = err_of(sync_at(&a, peer, Some(addr), all_merge()).await);

    assert!(matches!(e, NetError::IncompatibleProtocol), "{e:?}");
    serving.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_18_both_calling_at_once_succeed_and_converge() {
    let (a, b) = paired().await;
    for round in 0..3 {
        a.add_data(&format!("milk {round}"), &format!("call {round}"));
        b.add_data(&format!("bread {round}"), &format!("water {round}"));

        let (from_a, from_b) = tokio::join!(try_sync(&a, &b), try_sync(&b, &a));
        from_a
            .map(|_| ())
            .unwrap_or_else(|e| panic!("a, round {round}: {e:?}"));
        from_b
            .map(|_| ())
            .unwrap_or_else(|e| panic!("b, round {round}: {e:?}"));

        if !converged(&a, &b) {
            sync(&a, &b).await;
        }
        assert_converged(&a, &b);
        assert_eq!(a.lock().shopz().list().unwrap().len(), 2 * (round + 1));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_19_an_item_added_during_a_session_reaches_the_other_at_the_next_one() {
    // B is first played by hand, then run as a node with the same key and database.
    let dir = tempfile::tempdir().unwrap();
    let key_file = dir.path().join("b.key");
    let identity_b = Identity::load_or_create(&key_file).unwrap();
    let secret: [u8; 32] = std::fs::read(&key_file).unwrap().try_into().unwrap();
    let core_b = new_core("Bob");
    let b_id = core_b.lock().unwrap().device_id();
    let a = device("Alice").await;
    trust_key(&mut a.lock(), b_id, identity_b.public_key(), "Bob");
    trust_key(&mut core_b.lock().unwrap(), a.device_id(), a.key, "Alice");
    a.add_data("milk", "call plumber");
    let by_hand = raw_endpoint(ALPN, Some(secret)).await;
    let addr = raw_socket(&by_hand);

    let (node, a_id) = (a.node.clone(), b_id);
    let session = tokio::spawn(async move {
        node.sync_with(a_id, Some(addr), &[], all_merge())
            .await
            .map(|_| ())
    });
    let mut raw = Raw::accept(&by_hand).await;
    let request = raw.recv_json().await;

    // The whole request is received and not answered yet.
    a.lock().shopz().add(NewItem::new("eggs", None)).unwrap();
    assert!(
        !session.is_finished(),
        "the add returns before the session ends"
    );

    let theirs: Snapshot = serde_json::from_value(request["snapshot"].clone()).unwrap();
    let ours = {
        let mut core = core_b.lock().unwrap();
        let plugs: Vec<&str> = theirs.plugs.iter().map(|p| p.id.as_str()).collect();
        let mut ours = core.export(&plugs).unwrap();
        ours.ack = Some(theirs.seq);
        ours.strategies = theirs.strategies.clone();
        core.merge(
            &theirs,
            &MergeOptions {
                strategies: theirs.strategies.clone(),
                acked_seq: Some(ours.seq),
            },
        )
        .unwrap();
        ours
    };
    raw.send_json(&json!({"type": "synced", "snapshot": ours}))
        .await;
    within(session)
        .await
        .unwrap()
        .unwrap_or_else(|e| panic!("first session: {e:?}"));
    within(by_hand.close()).await;

    let names = |core: &mut orgzr_core::Core| {
        let mut n: Vec<String> = core
            .shopz()
            .list()
            .unwrap()
            .into_iter()
            .map(|i| i.name)
            .collect();
        n.sort();
        n
    };
    assert_eq!(names(&mut core_b.lock().unwrap()), vec!["milk"]);
    assert_eq!(
        names(&mut a.lock()),
        vec!["eggs", "milk"],
        "kept on the caller"
    );

    let b = start(core_b, &identity_b, opts()).await;
    sync(&a, &b).await;
    assert_eq!(names(&mut b.lock()), vec!["eggs", "milk"]);
    assert_converged(&a, &b);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_20_the_caller_preferring_itself_wins_over_a_more_recent_edit() {
    let (a, mut b) = paired().await;
    let id = b.lock().taskz().add(NewTask::new("original")).unwrap().id;
    sync(&a, &b).await;
    synced_event(&mut b).await;
    let edit = |title: &str| TaskPatch {
        title: Some(title.to_string()),
        ..Default::default()
    };
    a.lock()
        .taskz()
        .update(id, edit("from the caller"))
        .unwrap();
    // The other edit must carry a later timestamp.
    std::thread::sleep(Duration::from_millis(5));
    b.lock().taskz().update(id, edit("more recent")).unwrap();

    let mut strategies = all_merge();
    strategies.insert("taskz".to_string(), Strategy::Prefer(a.device_id()));
    sync_at(&a, b.device_id(), Some(b.socket()), strategies)
        .await
        .map(|_| ())
        .unwrap_or_else(|e| panic!("sync: {e:?}"));
    synced_event(&mut b).await;

    assert_eq!(titles(&mut a.lock()), vec!["from the caller"]);
    assert_eq!(titles(&mut b.lock()), vec!["from the caller"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_41_a_trusted_request_slower_than_the_hello_timeout_is_served() {
    let a = device_with(
        "Alice",
        Options {
            hello_timeout: Duration::from_millis(300),
            ..opts()
        },
    )
    .await;
    let (endpoint, core, snapshot) = trusted_raw(&a).await;
    let request = sync_request(core.device_id(), &snapshot);
    let body = gzip(&serde_json::to_vec(&request).unwrap());

    let mut raw = Raw::connect(&endpoint, a.node.addr()).await;
    let start = Instant::now();
    raw.send_bytes(&(body.len() as u32).to_be_bytes()).await;
    for piece in body.chunks(body.len().div_ceil(10)) {
        // The slowness is what is tested.
        tokio::time::sleep(Duration::from_millis(100)).await;
        raw.send_bytes(piece).await;
    }
    assert!(start.elapsed() >= Duration::from_millis(900), "control");
    let answer = raw.recv_json().await;
    raw.close();

    assert_eq!(answer["type"], "synced", "{answer}");
    assert_eq!(a.lock().shopz().list().unwrap().len(), 1);
}

/// Alice, with an `idle_timeout` of 1.5 s and 2 MB of incompressible notes.
async fn impatient_alice_with_2_mb() -> Device {
    let a = device_with(
        "Alice",
        Options {
            idle_timeout: Duration::from_millis(1500),
            ..opts()
        },
    )
    .await;
    add_random_notes(&mut a.lock(), 200);
    a
}

/// The transfer is only a test of a slow link if the data did cross it.
fn assert_crossed(bytes: &AtomicUsize) {
    let bytes = bytes.load(Ordering::SeqCst);
    assert!(bytes > 1_400_000, "control: {bytes} bytes crossed the link");
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_42_a_slow_link_carries_a_large_request() {
    let a = impatient_alice_with_2_mb().await;
    let endpoint = raw_endpoint_v6().await;
    let link = slow_link(raw_socket(&endpoint));
    let peer = Id::new();
    trust_key(&mut a.lock(), peer, raw_key(&endpoint), "Raw");
    let mut theirs = orgzr_core::Core::open_in_memory().unwrap();

    let serve = async {
        let mut raw = Raw::accept(&endpoint).await;
        let request = raw.recv_json().await;
        let sent: Snapshot = serde_json::from_value(request["snapshot"].clone()).unwrap();
        let mut snapshot = theirs.export(&[]).unwrap();
        snapshot.device_id = peer;
        snapshot.ack = Some(sent.seq);
        snapshot.strategies = all_merge();
        raw.send_json(&json!({"type": "synced", "snapshot": snapshot}))
            .await;
        raw.wait_closed().await;
        sent
    };
    let call = sync_at(&a, peer, Some(link.addr), all_merge());
    let (sent, result) = tokio::join!(serve, call);

    result.map(|_| ()).unwrap_or_else(|e| panic!("sync: {e:?}"));
    theirs
        .merge(
            &sent,
            &MergeOptions {
                strategies: all_merge(),
                acked_seq: None,
            },
        )
        .unwrap();
    assert_eq!(theirs.taskz().list().unwrap().len(), 200);
    assert_crossed(&link.to_server);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_42_a_slow_link_carries_a_large_answer() {
    let mut a = impatient_alice_with_2_mb().await;
    let endpoint = raw_endpoint_v6().await;
    let link = slow_link(a.socket());
    let mut theirs = orgzr_core::Core::open_in_memory().unwrap();
    trust_key(&mut a.lock(), theirs.device_id(), raw_key(&endpoint), "Raw");
    let mut snapshot = theirs.export(&[]).unwrap();
    snapshot.strategies = all_merge();

    let through_link = EndpointAddr::new(a.node.addr().id).with_ip_addr(link.addr);
    let mut raw = Raw::connect(&endpoint, through_link).await;
    raw.send_json(&sync_request(theirs.device_id(), &snapshot))
        .await;
    let answer = raw.recv_json().await;
    raw.close();

    let sent: Snapshot = serde_json::from_value(answer["snapshot"].clone()).unwrap();
    theirs
        .merge(
            &sent,
            &MergeOptions {
                strategies: all_merge(),
                acked_seq: None,
            },
        )
        .unwrap();
    assert_eq!(theirs.taskz().list().unwrap().len(), 200);
    synced_event(&mut a).await;
    assert_crossed(&link.to_caller);
}

/// The report of the `Synced` event, which must arrive within `limit`.
async fn synced_within(a: &mut Device, limit: Duration) -> SessionReport {
    tokio::time::timeout(limit, async {
        loop {
            if let Event::Synced(report) = a.event().await {
                return report;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no Synced event within {limit:?}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_43_a_sync_whose_answer_is_refused_is_still_reported() {
    let mut a = device("Alice").await;
    let (endpoint, core, snapshot) = trusted_raw(&a).await;
    let body = framed(&gzip(
        &serde_json::to_vec(&sync_request(core.device_id(), &snapshot)).unwrap(),
    ));
    let (start, last) = body.split_at(body.len() - 1);

    let mut raw = Raw::connect(&endpoint, a.node.addr()).await;
    raw.send_bytes(start).await;
    raw.recv.stop(0u32.into()).expect("refuse the answer");
    // The refusal must be there before the request is whole.
    tokio::time::sleep(Duration::from_millis(100)).await;
    raw.send_bytes(last).await;

    let report = synced_within(&mut a, Duration::from_secs(5)).await;
    assert_eq!(report.peer.public_key, raw_key(&endpoint));
    assert_eq!(a.lock().shopz().list().unwrap().len(), 1);
    raw.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_43_a_sync_is_reported_while_the_caller_stays_connected() {
    let mut a = device("Alice").await;
    let (endpoint, core, snapshot) = trusted_raw(&a).await;

    let mut raw = Raw::connect(&endpoint, a.node.addr()).await;
    raw.send_json(&sync_request(core.device_id(), &snapshot))
        .await;
    let report = synced_within(&mut a, Duration::from_secs(1)).await;

    assert_eq!(report.peer.public_key, raw_key(&endpoint));
    assert_eq!(a.lock().shopz().list().unwrap().len(), 1);
    assert_eq!(raw.recv_json().await["type"], "synced");
    raw.close();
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

#[tokio::test(flavor = "multi_thread")]
async fn ac_45_a_caller_with_another_snapshot_format_is_a_protocol_error() {
    let mut a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let (endpoint, core, snapshot) = trusted_raw(&a).await;
    let before = a.state();
    let mut request = sync_request(core.device_id(), &snapshot);
    assert_eq!(request["snapshot"]["format"], 1, "control");
    request["snapshot"]["format"] = json!(2);

    let answer = raw_call(&endpoint, a.node.addr(), &request).await;

    assert_eq!(answer, error_answer("protocol"));
    let e = a.failure().await;
    assert!(matches!(e, NetError::Protocol(_)), "{e:?}");
    assert_eq!(a.state(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_45_a_serving_side_with_another_snapshot_format_is_a_protocol_error() {
    let a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let endpoint = raw_endpoint(ALPN, None).await;
    let mut core = orgzr_core::Core::open_in_memory().unwrap();
    add_data(&mut core, "bread", "water plants");
    trust_key(&mut a.lock(), core.device_id(), raw_key(&endpoint), "Raw");
    let before = a.state();

    let serve = async {
        let mut raw = Raw::accept(&endpoint).await;
        let request = raw.recv_json().await;
        let mut snapshot = core.export(&[]).unwrap();
        snapshot.ack = request["snapshot"]["seq"].as_i64().map(|s| s as _);
        snapshot.strategies = all_merge();
        let mut answer = json!({"type": "synced", "snapshot": snapshot});
        assert_eq!(answer["snapshot"]["format"], 1, "control");
        answer["snapshot"]["format"] = json!(2);
        raw.send_json(&answer).await;
        raw.wait_closed().await;
    };
    let call = sync_at(
        &a,
        core.device_id(),
        Some(raw_socket(&endpoint)),
        all_merge(),
    );
    let (_, result) = tokio::join!(serve, call);

    let e = err_of(result);
    assert!(matches!(e, NetError::Protocol(_)), "{e:?}");
    assert_eq!(a.state(), before);
}

/// IF-1: `close` lets a session that is answering finish. The answer is larger than the caller's
/// receive window and the caller reads it only after `close` was called, so it cannot be over.
#[tokio::test(flavor = "multi_thread")]
async fn if1_close_lets_an_answer_being_sent_finish() {
    let mut a = device("Alice").await;
    add_random_notes(&mut a.lock(), 300);
    let (endpoint, core, snapshot) = trusted_raw(&a).await;
    let mut raw = Raw::connect(&endpoint, a.node.addr()).await;
    raw.send_json(&sync_request(core.device_id(), &snapshot))
        .await;
    synced_within(&mut a, LIMIT).await;

    let node = a.node.clone();
    let closing = tokio::spawn(async move { node.close().await });
    // Time for `close` to do its damage, if it does any.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!closing.is_finished(), "closed with an answer in flight");
    let answer = raw.recv_json().await;
    raw.close();

    assert_eq!(answer["type"], "synced");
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
async fn test_ac53_a_stranger_refused_a_sync_is_dropped() {
    let a = device("Alice").await;
    let core = orgzr_core::Core::open_in_memory().unwrap();
    let request = sync_request(core.device_id(), &core.export(&[]).unwrap());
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
    let (endpoint, core, snapshot) = trusted_raw(&a).await;
    let mut raw = Raw::connect(&endpoint, a.node.addr()).await;
    raw.send_json(&sync_request(core.device_id(), &snapshot))
        .await;
    assert_eq!(raw.recv_json().await["type"], "synced");

    let closed = tokio::time::timeout(Duration::from_millis(2500), raw.conn.closed()).await;

    assert!(closed.is_err(), "dropped: {closed:?}");
    raw.close();
}

/// IF-3 step 7, seen from the caller: the answer must be the snapshot of the dialled device.
#[tokio::test(flavor = "multi_thread")]
async fn if3_an_answer_with_the_snapshot_of_another_device_is_a_protocol_error() {
    let a = device("Alice").await;
    a.add_data("milk", "call plumber");
    let endpoint = raw_endpoint(ALPN, None).await;
    let mut core = orgzr_core::Core::open_in_memory().unwrap();
    add_data(&mut core, "bread", "water plants");
    trust_key(&mut a.lock(), core.device_id(), raw_key(&endpoint), "Raw");
    let before = a.state();

    let serve = async {
        let mut raw = Raw::accept(&endpoint).await;
        let request = raw.recv_json().await;
        let mut snapshot = core.export(&[]).unwrap();
        snapshot.device_id = Id::new();
        snapshot.ack = request["snapshot"]["seq"].as_i64();
        snapshot.strategies = all_merge();
        raw.send_json(&json!({"type": "synced", "snapshot": snapshot}))
            .await;
        raw.wait_closed().await;
    };
    let call = sync_at(
        &a,
        core.device_id(),
        Some(raw_socket(&endpoint)),
        all_merge(),
    );
    let (_, result) = tokio::join!(serve, call);

    let e = err_of(result);
    assert!(matches!(e, NetError::Protocol(_)), "{e:?}");
    assert_eq!(a.state(), before);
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

    let e = err_of(sync_at(&a, peer, Some(addr), all_merge()).await);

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

    let e = err_of(try_sync(&b, &a).await);

    assert!(matches!(e, NetError::Remote(_)), "{e:?}");
    let e = a.failure().await;
    assert!(matches!(e, NetError::Core(_)), "{e:?}");
}
