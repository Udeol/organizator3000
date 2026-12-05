//! AC-7..AC-10: pairing over loopback TCP.

mod common;

use std::sync::Mutex;
use std::thread;

use common::*;
use orgzr_core::kit::Id;
use orgzr_net::{NetError, pair_connect, pair_listen, sync_connect, sync_serve};

type Seen = Mutex<Option<(String, String, Id)>>;

fn assert_code(code: &str) {
    assert_eq!(code.len(), 6, "code {code:?}");
    assert!(code.chars().all(|c| c.is_ascii_digit()), "code {code:?}");
}

#[test]
fn ac_7_pairing_both_confirm_same_code_and_peers_stored() {
    let (mut a, ida) = device();
    let (mut b, idb) = device();
    let (a_dev, b_dev) = (a.device_id(), b.device_id());
    let (listener, addr) = loopback();
    let (seen_a, seen_b): (Seen, Seen) = (Mutex::new(None), Mutex::new(None));
    let o = opts();

    let (ra, rb) = thread::scope(|s| {
        let h = s.spawn(|| {
            pair_listen(&listener, &mut a, &ida, "Alice", &o, |req| {
                *seen_a.lock().unwrap() =
                    Some((req.code.clone(), req.peer_name.clone(), req.peer_id));
                true
            })
        });
        let rb = pair_connect(addr, &mut b, &idb, "Bob", &o, |req| {
            *seen_b.lock().unwrap() = Some((req.code.clone(), req.peer_name.clone(), req.peer_id));
            true
        });
        (h.join().unwrap(), rb)
    });
    let pa = ra.unwrap_or_else(|e| panic!("listener: {e:?}"));
    let pb = rb.unwrap_or_else(|e| panic!("connector: {e:?}"));

    let req_a = seen_a.lock().unwrap().clone().expect("listener callback");
    let req_b = seen_b.lock().unwrap().clone().expect("connector callback");
    assert_code(&req_a.0);
    assert_eq!(req_a.0, req_b.0);
    assert_eq!((req_a.1.as_str(), req_a.2), ("Bob", b_dev));
    assert_eq!((req_b.1.as_str(), req_b.2), ("Alice", a_dev));

    assert_eq!(pa.device_id, b_dev);
    assert_eq!(pb.device_id, a_dev);
    let peers_a = a.trusted_peers().unwrap();
    let peers_b = b.trusted_peers().unwrap();
    assert_eq!(peers_a.len(), 1);
    assert_eq!(peers_b.len(), 1);
    assert_eq!(peers_a[0].device_id, b_dev);
    assert_eq!(peers_a[0].name, "Bob");
    assert_eq!(peers_a[0].public_key, idb.public_key());
    assert_eq!(peers_b[0].device_id, a_dev);
    assert_eq!(peers_b[0].name, "Alice");
    assert_eq!(peers_b[0].public_key, ida.public_key());
}

fn rejected(listener_says: bool, connector_says: bool) {
    let (mut a, ida) = device();
    let (mut b, idb) = device();
    let (listener, addr) = loopback();
    let o = opts();
    let (ra, rb) = thread::scope(|s| {
        let h = s.spawn(|| pair_listen(&listener, &mut a, &ida, "Alice", &o, |_| listener_says));
        let rb = pair_connect(addr, &mut b, &idb, "Bob", &o, |_| connector_says);
        (h.join().unwrap(), rb)
    });
    assert!(matches!(err_of(ra), NetError::PairingRejected));
    assert!(matches!(err_of(rb), NetError::PairingRejected));
    assert!(a.trusted_peers().unwrap().is_empty());
    assert!(b.trusted_peers().unwrap().is_empty());
}

#[test]
fn ac_8_pairing_rejected_by_connector() {
    rejected(true, false);
}

#[test]
fn ac_8_pairing_rejected_by_listener() {
    rejected(false, true);
}

#[test]
fn ac_9_sync_client_on_pairing_listener_is_wrong_mode() {
    let ((mut a, ida), (mut b, idb)) = paired();
    let a_dev = a.device_id();
    let (listener, addr) = loopback();
    let o = opts();
    let (ra, rb) = thread::scope(|s| {
        let h = s.spawn(|| pair_listen(&listener, &mut a, &ida, "Alice", &o, |_| true));
        let rb = sync_connect(addr, &mut b, &idb, a_dev, &[], all_merge(), &o);
        (h.join().unwrap(), rb)
    });
    assert!(matches!(err_of(ra), NetError::WrongMode), "listener");
    assert!(matches!(err_of(rb), NetError::WrongMode), "client");
}

#[test]
fn ac_9_pair_client_on_sync_listener_is_wrong_mode() {
    let ((mut a, ida), (mut b, idb)) = paired();
    let (listener, addr) = loopback();
    let o = opts();
    let (ra, rb) = thread::scope(|s| {
        let h = s.spawn(|| sync_serve(&listener, &mut a, &ida, &o));
        let rb = pair_connect(addr, &mut b, &idb, "Bob", &o, |_| true);
        (h.join().unwrap(), rb)
    });
    assert!(matches!(err_of(ra), NetError::WrongMode), "listener");
    assert!(matches!(err_of(rb), NetError::WrongMode), "client");
}

fn expect_incompatible(e: NetError) {
    assert!(
        matches!(e, NetError::IncompatibleProtocol { ours: 1, theirs: 2 }),
        "got {e:?}"
    );
}

#[test]
fn ac_10_raw_initiator_proto_2_on_pairing_listener() {
    let (mut a, ida) = device();
    let (listener, addr) = loopback();
    let o = opts();
    let keys = raw_keys();
    let result = thread::scope(|s| {
        let h = s.spawn(|| pair_listen(&listener, &mut a, &ida, "Alice", &o, |_| true));
        let mut raw = Raw::connect(addr, &keys);
        raw.hello(2, "pair", Id::new(), "Raw");
        let reply = raw.recv().unwrap();
        assert_eq!(reply["type"], "error");
        assert_eq!(reply["reason"], "incompatible");
        h.join().unwrap()
    });
    expect_incompatible(err_of(result));
    assert!(a.trusted_peers().unwrap().is_empty());
}

#[test]
fn ac_10_raw_initiator_proto_2_on_sync_listener() {
    let (mut a, ida) = device();
    let (listener, addr) = loopback();
    let o = opts();
    let keys = raw_keys();
    let before = state(&a);
    let result = thread::scope(|s| {
        let h = s.spawn(|| sync_serve(&listener, &mut a, &ida, &o));
        let mut raw = Raw::connect(addr, &keys);
        raw.hello(2, "sync", Id::new(), "Raw");
        let reply = raw.recv().unwrap();
        assert_eq!(reply["type"], "error");
        assert_eq!(reply["reason"], "incompatible");
        h.join().unwrap()
    });
    expect_incompatible(err_of(result));
    assert_eq!(state(&a), before);
}

#[test]
fn ac_10_raw_responder_proto_2_for_pairing_client() {
    let (mut b, idb) = device();
    let (listener, addr) = loopback();
    let o = opts();
    let keys = raw_keys();
    let result = thread::scope(|s| {
        let h = s.spawn(|| pair_connect(addr, &mut b, &idb, "Bob", &o, |_| true));
        let mut raw = Raw::accept(&listener, &keys);
        let hello = raw.recv().unwrap();
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["proto"], 1);
        assert_eq!(hello["mode"], "pair");
        raw.hello(2, "pair", Id::new(), "Raw");
        h.join().unwrap()
    });
    expect_incompatible(err_of(result));
    assert!(b.trusted_peers().unwrap().is_empty());
}

/// Runs a pairing listener against a raw client whose hello carries `name`.
/// Returns the listener result, the raw reply (if any), whether `confirm` ran, and the
/// listener's trusted peers.
fn pair_with_raw_name(
    name: &str,
) -> (
    Result<orgzr_core::TrustedPeer, NetError>,
    Option<serde_json::Value>,
    bool,
    usize,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (mut a, ida) = device();
    let (listener, addr) = loopback();
    let o = opts();
    let keys = raw_keys();
    let called = AtomicBool::new(false);
    let (result, reply) = thread::scope(|s| {
        let h = s.spawn(|| {
            pair_listen(&listener, &mut a, &ida, "Alice", &o, |_| {
                called.store(true, Ordering::SeqCst);
                false
            })
        });
        let mut raw = Raw::connect(addr, &keys);
        raw.hello(1, "pair", Id::new(), name);
        let reply = raw.recv().ok();
        (h.join().unwrap(), reply)
    });
    let n = a.trusted_peers().unwrap().len();
    (result, reply, called.load(Ordering::SeqCst), n)
}

#[test]
fn ac_30_invalid_peer_names_are_refused_with_protocol_error() {
    for name in [
        "a".repeat(64),
        String::new(),
        "   ".to_string(),
        "a\u{7}b".to_string(),
    ] {
        let (result, reply, called, stored) = pair_with_raw_name(&name);
        let reply = reply.unwrap_or_else(|| panic!("no reply for {name:?}"));
        assert_eq!(reply["type"], "error", "{name:?}: {reply}");
        assert_eq!(reply["reason"], "protocol", "{name:?}: {reply}");
        assert!(matches!(err_of(result), NetError::Protocol(_)), "{name:?}");
        assert!(!called, "confirm must not be called for {name:?}");
        assert_eq!(stored, 0, "{name:?}");
    }
}

#[test]
fn ac_30_name_of_63_bytes_is_accepted() {
    let (result, reply, called, _) = pair_with_raw_name(&"a".repeat(63));
    assert!(called, "confirm must be called for a 63-byte name");
    if let Some(r) = reply {
        assert_ne!(r["reason"], "protocol", "{r}");
    }
    assert!(!matches!(err_of(result), NetError::Protocol(_)));
}
