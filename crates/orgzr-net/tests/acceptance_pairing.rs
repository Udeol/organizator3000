//! spec: docs/specs/receive-sync.md
//! release-0.1 AC-1 to AC-8, AC-40 and AC-43: pairing by invite, over loopback iroh.

mod common;

use std::time::Duration;

use common::*;
use orgzr_core::kit::Id;
use orgzr_net::{EndpointAddr, Event, Identity, Invite, NetError, Options};

async fn invite_text(device: &Device) -> String {
    within(device.node.invite())
        .await
        .unwrap_or_else(|e| panic!("invite: {e:?}"))
        .to_string()
}

fn parse(text: &str) -> Invite {
    text.parse()
        .unwrap_or_else(|e: NetError| panic!("parse {text:?}: {e:?}"))
}

async fn join(device: &Device, text: &str) -> Result<orgzr_core::TrustedPeer, NetError> {
    within(device.node.join(&parse(text))).await
}

async fn join_ok(device: &Device, text: &str) -> orgzr_core::TrustedPeer {
    join(device, text)
        .await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
}

async fn assert_refused(device: &Device, text: &str) {
    let e = err_of(join(device, text).await);
    assert!(matches!(e, NetError::InviteRefused), "{e:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_1_join_stores_each_side_and_reports_paired() {
    let mut a = device("Alice").await;
    let b = device("Bob").await;
    assert!(
        a.node
            .addr()
            .ip_addrs()
            .any(|s| s.ip().is_loopback() && s.port() != 0),
        "a loopback address as soon as start returns"
    );
    assert_eq!(*a.node.addr().id.as_bytes(), a.key);

    let text = invite_text(&a).await;
    let value = decode_invite(&text);
    let addr: EndpointAddr = serde_json::from_value(value["addr"].clone()).expect("addr");
    assert_eq!(*addr.id.as_bytes(), a.key);
    let secret = value["secret"].as_str().expect("secret");
    assert_eq!(secret.len(), 32, "{secret}");
    assert!(secret.chars().all(|c| c.is_ascii_hexdigit()), "{secret}");

    let returned = join_ok(&b, &parse(&text).to_string()).await;
    let paired = match a.event().await {
        Event::Paired(peer) => peer,
        Event::Failed(e) => panic!("Failed: {e:?}"),
        Event::Sent(_) | Event::Changed(_) => panic!("expected Paired"),
    };

    let (peers_a, peers_b) = (a.peers(), b.peers());
    assert_eq!((peers_a.len(), peers_b.len()), (1, 1));
    assert_eq!(
        (
            peers_a[0].device_id,
            peers_a[0].name.as_str(),
            peers_a[0].public_key
        ),
        (b.device_id(), "Bob", b.key)
    );
    assert_eq!(
        (
            peers_b[0].device_id,
            peers_b[0].name.as_str(),
            peers_b[0].public_key
        ),
        (a.device_id(), "Alice", a.key)
    );
    assert_eq!(paired, peers_a[0]);
    assert_eq!(returned, peers_b[0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_2_a_used_invite_is_refused() {
    let a = device("Alice").await;
    let b = device("Bob").await;
    let c = device("Carol").await;
    let text = invite_text(&a).await;
    join_ok(&b, &text).await;

    assert_refused(&c, &text).await;
    let peers = a.peers();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].device_id, b.device_id());
    assert!(c.peers().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_3_an_expired_invite_is_refused() {
    let a = device_with(
        "Alice",
        Options {
            invite_ttl: Duration::from_millis(200),
            ..opts()
        },
    )
    .await;
    let b = device("Bob").await;
    let text = invite_text(&a).await;
    // The passage of the lifetime is what is tested: there is no signal to wait for.
    tokio::time::sleep(Duration::from_millis(400)).await;

    assert_refused(&b, &text).await;
    assert!(a.peers().is_empty() && b.peers().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_3_a_cancelled_invite_is_refused() {
    let a = device("Alice").await;
    let b = device("Bob").await;
    let text = invite_text(&a).await;
    a.node.cancel_invite();

    assert_refused(&b, &text).await;
    assert!(a.peers().is_empty() && b.peers().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_3_a_replaced_invite_is_refused_and_the_new_one_works() {
    let a = device("Alice").await;
    let b = device("Bob").await;
    let first = invite_text(&a).await;
    let second = invite_text(&a).await;
    assert_ne!(secret_of(&first), secret_of(&second));

    assert_refused(&b, &first).await;
    assert!(a.peers().is_empty() && b.peers().is_empty());
    join_ok(&b, &second).await;
    assert_eq!(a.peers().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_4_a_wrong_secret_does_not_consume_the_invite() {
    let a = device("Alice").await;
    let b = device("Bob").await;
    let text = invite_text(&a).await;
    let wrong = wrong_secret(&secret_of(&text));

    // By hand, to see the wire answer.
    let stranger = raw_endpoint(ALPN, None).await;
    let answer = raw_call(
        &stranger,
        a.node.addr(),
        &pair_request(&wrong, Id::new(), "Mallory"),
    )
    .await;
    assert_eq!(answer, error_answer("invite"));
    // Through `join`, with the same invite altered.
    let mut forged = decode_invite(&text);
    forged["secret"] = wrong.into();
    assert_refused(&b, &encode_invite(&forged)).await;
    assert!(a.peers().is_empty() && b.peers().is_empty());

    join_ok(&b, &text).await;
    let peers = a.peers();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].device_id, b.device_id());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_5_texts_that_are_not_invites_are_invalid() {
    let a = device("Alice").await;
    let valid = invite_text(&a).await;
    assert!(valid.starts_with("orgzr1:"), "control: {valid:?}");
    assert!(valid.parse::<Invite>().is_ok(), "control: {valid}");
    let cut = valid[..valid.len() - 10].to_string();

    for text in ["", "hello", "orgzr1:", "orgzr1:@@", cut.as_str()] {
        let e = err_of(text.parse::<Invite>());
        assert!(matches!(e, NetError::InvalidInvite), "{text:?}: {e:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_6_joining_your_own_invite_is_refused() {
    let a = device("Alice").await;
    let text = invite_text(&a).await;

    let e = err_of(join(&a, &text).await);
    assert!(matches!(e, NetError::OwnInvite), "{e:?}");
    assert!(a.peers().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_7_an_invalid_name_is_refused_and_the_invite_stays() {
    let a = device("Alice").await;
    let b = device("Bob").await;
    let text = invite_text(&a).await;
    let secret = secret_of(&text);
    let stranger = raw_endpoint(ALPN, None).await;

    for name in [String::new(), "n".repeat(64)] {
        let request = pair_request(&secret, Id::new(), &name);
        let answer = raw_call(&stranger, a.node.addr(), &request).await;
        assert_eq!(answer, error_answer("protocol"), "name {name:?}");
        assert!(a.peers().is_empty(), "name {name:?}");
    }

    join_ok(&b, &text).await;
    assert_eq!(a.peers().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_8_pairing_again_with_a_new_key_replaces_the_entry() {
    let dir = tempfile::tempdir().unwrap();
    let key_file = dir.path().join("b.key");
    let load = || Identity::load_or_create(&key_file).unwrap();
    let a = device("Alice").await;
    let core_b = new_core("Bob");

    let first = load();
    let b = start(core_b, &first, opts()).await;
    join_ok(&b, &invite_text(&a).await).await;
    assert_eq!(a.peers()[0].public_key, first.public_key());
    let core_b = b.stop().await;

    std::fs::remove_file(&key_file).unwrap();
    let second = load();
    assert_ne!(first.public_key(), second.public_key());
    let b = start(core_b, &second, opts()).await;
    join_ok(&b, &invite_text(&a).await).await;

    let peers = a.peers();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].device_id, b.device_id());
    assert_eq!(peers[0].public_key, second.public_key());
}

/// IF-3 step 5, seen from the caller: the inviter is played by hand.
#[tokio::test(flavor = "multi_thread")]
async fn if3_join_sends_the_pair_request_and_stores_the_inviter() {
    let b = device("Bob").await;
    let inviter = raw_endpoint(ALPN, None).await;
    let inviter_device = Id::new();
    let secret = "000102030405060708090a0b0c0d0e0f";
    let text = encode_invite(&serde_json::json!({"addr": raw_addr(&inviter), "secret": secret}));

    let serve = async {
        let mut raw = Raw::accept(&inviter).await;
        let request = raw.recv_json().await;
        raw.send_json(&serde_json::json!({
            "type": "paired", "device_id": inviter_device.to_string(), "name": "Raw",
        }))
        .await;
        raw.wait_closed().await;
        request
    };
    let (request, joined) = tokio::join!(serve, join(&b, &text));

    assert_eq!(request, pair_request(secret, b.device_id(), "Bob"));
    let joined = joined.unwrap_or_else(|e| panic!("join: {e:?}"));
    assert_eq!(
        (joined.device_id, joined.name.as_str(), joined.public_key),
        (inviter_device, "Raw", raw_key(&inviter))
    );
    assert_eq!(b.peers(), vec![joined]);
}

/// IF-3 step 4: the `invite` reason seen by the caller.
#[tokio::test(flavor = "multi_thread")]
async fn if3_an_invite_error_answer_is_invite_refused() {
    let b = device("Bob").await;
    let inviter = raw_endpoint(ALPN, None).await;
    let text = encode_invite(&serde_json::json!({
        "addr": raw_addr(&inviter), "secret": "000102030405060708090a0b0c0d0e0f",
    }));

    let serve = async {
        let mut raw = Raw::accept(&inviter).await;
        raw.recv_json().await;
        raw.send_json(&error_answer("invite")).await;
        raw.wait_closed().await;
    };
    let (_, joined) = tokio::join!(serve, join(&b, &text));

    let e = err_of(joined);
    assert!(matches!(e, NetError::InviteRefused), "{e:?}");
    assert!(b.peers().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_40_a_caller_giving_the_inviter_s_own_id_is_refused_and_the_invite_stays() {
    let mut a = device("Alice").await;
    let b = device("Bob").await;
    let text = invite_text(&a).await;
    let stranger = raw_endpoint(ALPN, None).await;

    let request = pair_request(&secret_of(&text), a.device_id(), "Copy");
    let answer = raw_call(&stranger, a.node.addr(), &request).await;

    assert_eq!(answer, error_answer("protocol"));
    let e = a.failure().await;
    assert!(matches!(e, NetError::Protocol(_)), "{e:?}");
    assert!(a.peers().is_empty());
    join_ok(&b, &text).await;
    assert_eq!(a.peers().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_40_a_copied_database_cannot_join() {
    let dir = tempfile::tempdir().unwrap();
    let (a_path, copy_path) = (dir.path().join("a.db"), dir.path().join("copy.db"));
    orgzr_core::Core::open(&a_path)
        .unwrap()
        .set_device_name("Alice")
        .unwrap();
    std::fs::copy(&a_path, &copy_path).unwrap();
    let open =
        |path| std::sync::Arc::new(std::sync::Mutex::new(orgzr_core::Core::open(path).unwrap()));
    let a = start(open(&a_path), &Identity::generate(), opts()).await;
    let copy = start(open(&copy_path), &Identity::generate(), opts()).await;
    assert_eq!(a.device_id(), copy.device_id(), "control");

    let e = err_of(join(&copy, &invite_text(&a).await).await);

    assert!(matches!(e, NetError::Protocol(_)), "{e:?}");
    assert!(a.peers().is_empty() && copy.peers().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_40_a_joiner_answered_its_own_id_refuses() {
    let b = device("Bob").await;
    let inviter = raw_endpoint(ALPN, None).await;
    let text = encode_invite(&serde_json::json!({
        "addr": raw_addr(&inviter), "secret": "000102030405060708090a0b0c0d0e0f",
    }));
    let own = b.device_id();

    let serve = async {
        let mut raw = Raw::accept(&inviter).await;
        raw.recv_json().await;
        raw.send_json(&serde_json::json!({
            "type": "paired", "device_id": own.to_string(), "name": "Copy",
        }))
        .await;
        raw.wait_closed().await;
    };
    let (_, joined) = tokio::join!(serve, join(&b, &text));

    let e = err_of(joined);
    assert!(matches!(e, NetError::Protocol(_)), "{e:?}");
    assert!(b.peers().is_empty());
}

/// The peer of the `Paired` event, which must arrive within `limit`.
async fn paired_within(a: &mut Device, limit: Duration) -> orgzr_core::TrustedPeer {
    tokio::time::timeout(limit, async {
        loop {
            if let Event::Paired(peer) = a.event().await {
                return peer;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no Paired event within {limit:?}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_43_a_pairing_whose_answer_is_refused_is_still_reported() {
    let mut a = device("Alice").await;
    let secret = secret_of(&invite_text(&a).await);
    let stranger = raw_endpoint(ALPN, None).await;
    let caller_id = Id::new();
    let request = pair_request(&secret, caller_id, "Raw");
    let body = gzip(&serde_json::to_vec(&request).unwrap());

    let mut raw = Raw::connect(&stranger, a.node.addr()).await;
    raw.send_bytes(&(body.len() as u32).to_be_bytes()).await;
    let (start, last) = body.split_at(body.len() - 1);
    raw.send_bytes(start).await;
    raw.recv.stop(0u32.into()).expect("refuse the answer");
    // The refusal must be there before the request is whole.
    tokio::time::sleep(Duration::from_millis(100)).await;
    raw.send_bytes(last).await;

    let peer = paired_within(&mut a, Duration::from_secs(5)).await;
    assert_eq!(peer.device_id, caller_id);
    assert_eq!(a.peers(), vec![peer]);
    raw.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_43_a_pairing_is_reported_while_the_caller_stays_connected() {
    let mut a = device("Alice").await;
    let secret = secret_of(&invite_text(&a).await);
    let stranger = raw_endpoint(ALPN, None).await;
    let caller_id = Id::new();

    let mut raw = Raw::connect(&stranger, a.node.addr()).await;
    raw.send_json(&pair_request(&secret, caller_id, "Raw"))
        .await;
    let peer = paired_within(&mut a, Duration::from_secs(1)).await;

    assert_eq!(peer.device_id, caller_id);
    assert_eq!(raw.recv_json().await["type"], "paired");
    raw.close();
}

/// IF-1: an invite expires `invite_ttl` after it was opened.
#[tokio::test(flavor = "multi_thread")]
async fn if1_expires_at_is_now_plus_the_invite_ttl() {
    let ttl = Duration::from_secs(90);
    let a = device_with(
        "Alice",
        Options {
            invite_ttl: ttl,
            ..opts()
        },
    )
    .await;
    let now = || {
        std::time::UNIX_EPOCH
            .elapsed()
            .expect("after 1970")
            .as_millis() as i64
    };
    let ttl = ttl.as_millis() as i64;

    let before = now();
    let invite = within(a.node.invite()).await.unwrap();
    let after = now();

    let expires_at = invite.expires_at();
    assert!(
        (before + ttl - 1000..=after + ttl + 1000).contains(&expires_at),
        "expires {} ms ahead",
        expires_at - before
    );
}
