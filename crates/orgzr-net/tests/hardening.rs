//! Checks the initiator makes on a raw responder: key, device id, snapshot owner and shape.

mod common;

use std::thread;

use common::*;
use orgzr_core::Core;
use orgzr_core::TrustedPeer;
use orgzr_core::kit::Id;
use orgzr_net::{NetError, sync_connect};
use serde_json::{Value, json};

/// A raw responder says `hello_id` in its hello, then (if `after_hello` is set) reads the client's
/// snapshot and sends `reply`. Returns the client's result and the last frame the raw side read.
fn against_raw(
    core: &mut Core,
    peer: Id,
    keys: &RawKeys,
    hello_id: Id,
    reply: Option<Value>,
) -> (Result<(), NetError>, Value) {
    let (listener, addr) = loopback();
    let id = orgzr_net::Identity::generate();
    thread::scope(|s| {
        let raw = s.spawn(|| {
            let mut raw = Raw::accept(&listener, keys);
            raw.recv().unwrap();
            raw.hello(1, "sync", hello_id, "Raw");
            if let Some(reply) = reply {
                raw.recv().unwrap();
                raw.send(&reply);
            }
            raw.recv().unwrap()
        });
        let result = sync_connect(addr, core, &id, peer, &[], all_merge(), &opts()).map(|_| ());
        (result, raw.join().unwrap())
    })
}

fn untrusted(result: Result<(), NetError>, frame: Value) {
    assert!(matches!(result, Err(NetError::UntrustedPeer)));
    assert_eq!(frame, json!({"type": "error", "reason": "untrusted"}));
}

#[test]
fn responder_with_another_key_than_the_stored_one_is_refused() {
    let (mut core, _) = device();
    let (keys, raw_id) = (raw_keys(), Id::new());
    core.trust_peer(&TrustedPeer {
        device_id: raw_id,
        name: "Raw".into(),
        public_key: raw_keys().public,
        paired_at: 1,
    })
    .unwrap();
    let (result, frame) = against_raw(&mut core, raw_id, &keys, raw_id, None);
    untrusted(result, frame);
}

#[test]
fn responder_whose_hello_names_another_device_is_refused() {
    let (mut core, _) = device();
    let (keys, raw_id) = (raw_keys(), Id::new());
    trust_raw(&mut core, &keys, raw_id);
    let (result, frame) = against_raw(&mut core, raw_id, &keys, Id::new(), None);
    untrusted(result, frame);
}

fn protocol_refused(reply: impl FnOnce(Id, Value) -> Value) {
    let (mut core, _) = device();
    let (keys, raw_id) = (raw_keys(), Id::new());
    trust_raw(&mut core, &keys, raw_id);
    let (other, _) = device();
    let snapshot = serde_json::to_value(other.export(&[]).unwrap()).unwrap();
    let reply = reply(raw_id, snapshot);
    let (result, frame) = against_raw(&mut core, raw_id, &keys, raw_id, Some(reply));
    assert!(matches!(result, Err(NetError::Protocol(_))));
    assert_eq!(frame, json!({"type": "error", "reason": "protocol"}));
}

#[test]
fn snapshot_from_another_device_is_a_protocol_error() {
    // `other`'s snapshot carries its own device id, not the raw peer's.
    protocol_refused(|_, snapshot| json!({"type": "snapshot", "snapshot": snapshot}));
}

#[test]
fn snapshot_of_an_unknown_format_is_a_protocol_error() {
    protocol_refused(|raw_id, mut snapshot| {
        snapshot["device_id"] = json!(raw_id.to_string());
        snapshot["format"] = json!(99);
        json!({"type": "snapshot", "snapshot": snapshot})
    });
}

#[test]
fn a_message_other_than_a_snapshot_is_a_protocol_error() {
    protocol_refused(|_, _| json!({"type": "confirm", "accepted": true}));
}
