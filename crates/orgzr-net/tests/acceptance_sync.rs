//! AC-11..AC-20: sync sessions over loopback TCP.

mod common;

use std::collections::BTreeMap;
use std::net::TcpStream;
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use orgzr_core::kit::Id;
use orgzr_core::shopz::NewItem;
use orgzr_core::taskz::{NewTask, TaskPatch};
use orgzr_core::{Core, MergeOptions, Strategy};
use orgzr_net::{Identity, NetError, Options, SessionReport, sync_connect, sync_serve};

type Session = (
    Result<SessionReport, NetError>,
    Result<SessionReport, NetError>,
);

/// Runs `sync_serve` on `server` and `sync_connect` (to `peer`) on `client`.
fn run_sync(
    server: (&mut Core, &Identity),
    client: (&mut Core, &Identity),
    peer: Id,
    strategies: BTreeMap<String, Strategy>,
    o: &Options,
) -> Session {
    let (listener, addr) = loopback();
    thread::scope(|s| {
        let h = s.spawn(|| sync_serve(&listener, server.0, server.1, o));
        let rc = sync_connect(addr, client.0, client.1, peer, &[], strategies, o);
        (h.join().unwrap(), rc)
    })
}

fn add_data(core: &mut Core, item: &str, task: &str) {
    core.shopz().add(NewItem::new(item, None)).unwrap();
    core.taskz().add(NewTask::new(task)).unwrap();
}

fn titles(core: &mut Core) -> Vec<String> {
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

#[test]
fn ac_11_paired_cores_converge_and_report_received_rows() {
    let ((mut a, ida), (mut b, idb)) = paired();
    add_data(&mut a, "milk", "call plumber");
    add_data(&mut b, "bread", "water plants");
    let a_dev = a.device_id();
    let b_dev = b.device_id();

    let (rs, rc) = run_sync((&mut a, &ida), (&mut b, &idb), a_dev, all_merge(), &opts());
    let rs = rs.unwrap_or_else(|e| panic!("server: {e:?}"));
    let rc = rc.unwrap_or_else(|e| panic!("client: {e:?}"));

    assert_converged(&a, &b);
    assert_eq!(a.shopz().list().unwrap().len(), 2);
    assert_eq!(b.shopz().list().unwrap().len(), 2);
    assert_eq!(titles(&mut a), vec!["call plumber", "water plants"]);
    assert_eq!(titles(&mut b), vec!["call plumber", "water plants"]);
    assert_eq!(rs.peer.device_id, b_dev);
    assert_eq!(rc.peer.device_id, a_dev);
    // Each side received one shop row and one task row.
    assert_eq!(total(&rs.merge).inserted, 2);
    assert_eq!(total(&rc.merge).inserted, 2);
}

#[test]
fn ac_12_second_sync_without_edits_reports_nothing() {
    let ((mut a, ida), (mut b, idb)) = paired();
    add_data(&mut a, "milk", "call plumber");
    add_data(&mut b, "bread", "water plants");
    let a_dev = a.device_id();
    let (rs, rc) = run_sync((&mut a, &ida), (&mut b, &idb), a_dev, all_merge(), &opts());
    rs.unwrap_or_else(|e| panic!("first server: {e:?}"));
    rc.unwrap_or_else(|e| panic!("first client: {e:?}"));

    let (rs, rc) = run_sync((&mut a, &ida), (&mut b, &idb), a_dev, all_merge(), &opts());
    let rs = rs.unwrap_or_else(|e| panic!("second server: {e:?}"));
    let rc = rc.unwrap_or_else(|e| panic!("second client: {e:?}"));
    for report in [&rs.merge, &rc.merge] {
        let t = total(report);
        assert_eq!(
            (t.inserted, t.updated, t.conflicts, t.resurrected, t.removed),
            (0, 0, 0, 0, 0)
        );
    }
    assert_converged(&a, &b);
}

#[test]
fn ac_13_unpaired_client_is_refused_and_nothing_changes() {
    let (mut a, ida) = device();
    let (mut b, idb) = device();
    add_data(&mut a, "milk", "call plumber");
    add_data(&mut b, "bread", "water plants");
    let a_dev = a.device_id();
    let (before_a, before_b) = (state(&a), state(&b));

    let (rs, rc) = run_sync((&mut a, &ida), (&mut b, &idb), a_dev, all_merge(), &opts());
    assert!(matches!(err_of(rs), NetError::UntrustedPeer), "server");
    assert!(matches!(err_of(rc), NetError::UntrustedPeer), "client");
    assert_eq!(state(&a), before_a);
    assert_eq!(state(&b), before_b);
}

#[test]
fn ac_14_spoofed_device_id_with_other_key_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (mut a, ida) = device();
    let a_dev = a.device_id();
    let idb = Identity::generate();
    let b_path = dir.path().join("b.db");
    let c_path = dir.path().join("c.db");
    {
        let mut b = Core::open(&b_path).unwrap();
        trust(&mut b, &a, &ida, "Alice");
        add_data(&mut b, "bread", "water plants");
        trust(&mut a, &b, &idb, "Bob");
    }
    std::fs::copy(&b_path, &c_path).unwrap();
    let mut c = Core::open(&c_path).unwrap();
    let idc = Identity::generate(); // its own key, not B's
    add_data(&mut a, "milk", "call plumber");
    let before_a = state(&a);

    let (rs, rc) = run_sync((&mut a, &ida), (&mut c, &idc), a_dev, all_merge(), &opts());
    assert!(matches!(err_of(rs), NetError::UntrustedPeer), "server");
    assert!(matches!(err_of(rc), NetError::UntrustedPeer), "client");
    assert_eq!(state(&a), before_a);
}

#[test]
fn ac_15_connecting_to_an_impostor_listener_is_refused() {
    let (mut a, ida) = device();
    let (b, idb) = device();
    let (mut i, idi) = device(); // impostor: own key, trusts A
    trust(&mut a, &b, &idb, "Bob");
    trust(&mut i, &a, &ida, "Alice");
    add_data(&mut a, "milk", "call plumber");
    add_data(&mut i, "bread", "water plants");
    let b_dev = b.device_id();
    let (before_a, before_i) = (state(&a), state(&i));

    // I listens; A connects asking for B.
    let (rs, rc) = run_sync((&mut i, &idi), (&mut a, &ida), b_dev, all_merge(), &opts());
    assert!(matches!(err_of(rc), NetError::UntrustedPeer), "A");
    assert!(rs.is_err(), "impostor's sync_serve must fail");
    assert_eq!(state(&a), before_a);
    assert_eq!(state(&i), before_i, "impostor must not receive a snapshot");
}

#[test]
fn ac_16_snapshot_over_one_mib_converges() {
    let ((mut a, ida), (mut b, idb)) = paired();
    for n in 0..2000 {
        a.taskz()
            .add(NewTask {
                notes: Some(format!("{n}:{}", "long note ".repeat(80))),
                ..NewTask::new(format!("task {n}"))
            })
            .unwrap();
    }
    b.taskz().add(NewTask::new("only on b")).unwrap();
    assert!(a.export(&[]).unwrap().to_json().unwrap().len() > 1024 * 1024);
    let a_dev = a.device_id();
    let o = Options {
        io_timeout: Duration::from_secs(30),
        ..opts()
    };

    let (rs, rc) = run_sync((&mut a, &ida), (&mut b, &idb), a_dev, all_merge(), &o);
    rs.unwrap_or_else(|e| panic!("server: {e:?}"));
    rc.unwrap_or_else(|e| panic!("client: {e:?}"));
    assert_converged(&a, &b);
    assert_eq!(b.taskz().list().unwrap().len(), 2001);
    assert_eq!(a.taskz().list().unwrap().len(), 2001);
}

#[test]
fn ac_17_announced_length_above_64_mib_is_refused() {
    for announced in [64u32 * 1024 * 1024 + 1, u32::MAX] {
        let (mut a, ida) = device();
        let keys = raw_keys();
        let raw_id = Id::new();
        trust_raw(&mut a, &keys, raw_id);
        add_data(&mut a, "milk", "call plumber");
        let before = state(&a);
        let (listener, addr) = loopback();
        let o = opts();
        let (result, raw) = thread::scope(|s| {
            let h = s.spawn(|| sync_serve(&listener, &mut a, &ida, &o));
            let mut raw = trusted_raw_client(addr, &keys, raw_id);
            raw.send_length(announced);
            // Keep the socket open until the listener has answered.
            (h.join().unwrap(), raw)
        });
        drop(raw);
        match err_of(result) {
            NetError::MessageTooLarge { size } => assert!(size > 64 * 1024 * 1024, "{size}"),
            other => panic!("expected MessageTooLarge, got {other:?}"),
        }
        assert_eq!(state(&a), before);
    }
}

#[test]
fn ac_18_silent_client_times_out() {
    let (mut a, ida) = device();
    let (listener, addr) = loopback();
    let _silent = TcpStream::connect(addr).unwrap();
    let o = Options {
        io_timeout: Duration::from_millis(200),
        confirm_timeout: Duration::from_secs(5),
    };
    let start = Instant::now();
    let result = sync_serve(&listener, &mut a, &ida, &o);
    assert!(matches!(err_of(result), NetError::Timeout));
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
}

/// Two cores sharing one task, already merged without the network, then edited on both
/// sides (B's edit being the more recent one).
fn diverged_task() -> ((Core, Identity), (Core, Identity)) {
    let ((mut a, ida), (mut b, idb)) = paired();
    let id = a.taskz().add(NewTask::new("original")).unwrap().id;
    let (sa, sb) = (a.export(&[]).unwrap(), b.export(&[]).unwrap());
    let manual = |ack| MergeOptions {
        strategies: all_merge(),
        acked_seq: Some(ack),
    };
    b.merge(&sa, &manual(sb.seq)).unwrap();
    a.merge(&sb, &manual(sa.seq)).unwrap();
    assert_eq!(titles(&mut b), vec!["original"]);

    thread::sleep(Duration::from_millis(5));
    let edit = |title: &str| TaskPatch {
        title: Some(title.to_string()),
        ..Default::default()
    };
    a.taskz().update(id, edit("from a")).unwrap();
    thread::sleep(Duration::from_millis(5));
    b.taskz().update(id, edit("from b")).unwrap();
    ((a, ida), (b, idb))
}

fn strategies(task: Strategy) -> BTreeMap<String, Strategy> {
    let mut s = all_merge();
    s.insert("taskz".to_string(), task);
    s
}

#[test]
fn ac_19_initiator_prefers_itself_over_a_more_recent_responder_edit() {
    // A is the initiator (client) and B the responder (server); B's edit is more recent.
    let ((mut a, ida), (mut b, idb)) = diverged_task();
    let (a_dev, b_dev) = (a.device_id(), b.device_id());
    let (rs, rc) = run_sync(
        (&mut b, &idb),
        (&mut a, &ida),
        b_dev,
        strategies(Strategy::Prefer(a_dev)),
        &opts(),
    );
    rs.unwrap_or_else(|e| panic!("server: {e:?}"));
    rc.unwrap_or_else(|e| panic!("client: {e:?}"));
    assert_eq!(titles(&mut a), vec!["from a"]);
    assert_eq!(titles(&mut b), vec!["from a"]);
}

#[test]
fn ac_19_responder_uses_the_initiators_strategies_not_its_own_defaults() {
    // B is now the initiator and prefers A's value: both end with A's title.
    let ((mut a, ida), (mut b, idb)) = diverged_task();
    let a_dev = a.device_id();
    let (rs, rc) = run_sync(
        (&mut a, &ida),
        (&mut b, &idb),
        a_dev,
        strategies(Strategy::Prefer(a_dev)),
        &opts(),
    );
    rs.unwrap_or_else(|e| panic!("server: {e:?}"));
    rc.unwrap_or_else(|e| panic!("client: {e:?}"));
    assert_eq!(titles(&mut a), vec!["from a"]);
    assert_eq!(titles(&mut b), vec!["from a"]);
}

#[test]
fn ac_20_initiator_gone_before_snapshot_changes_nothing() {
    let (mut a, ida) = device();
    let keys = raw_keys();
    let raw_id = Id::new();
    trust_raw(&mut a, &keys, raw_id);
    add_data(&mut a, "milk", "call plumber");
    let before = state(&a);
    let (listener, addr) = loopback();
    let o = opts();
    let result = thread::scope(|s| {
        let h = s.spawn(|| sync_serve(&listener, &mut a, &ida, &o));
        let raw = trusted_raw_client(addr, &keys, raw_id);
        drop(raw); // close without sending the snapshot
        h.join().unwrap()
    });
    assert!(result.is_err());
    assert_eq!(state(&a), before);
}

#[test]
fn ac_27_trickled_frame_times_out_as_a_whole() {
    use std::io::Write;
    let (mut a, ida) = device();
    let (listener, addr) = loopback();
    let o = Options {
        io_timeout: Duration::from_millis(200),
        confirm_timeout: Duration::from_secs(5),
    };
    let (result, elapsed) = thread::scope(|s| {
        let h = s.spawn(|| {
            let start = Instant::now();
            let r = sync_serve(&listener, &mut a, &ida, &o);
            (r, start.elapsed())
        });
        let mut stream = TcpStream::connect(addr).unwrap();
        // Announce a 48-byte frame, then trickle one byte every 150 ms (each read() is
        // under 200 ms, but the whole frame takes ~7 s).
        let _ = stream.write_all(&48u16.to_be_bytes());
        for _ in 0..48 {
            if h.is_finished() {
                break;
            }
            thread::sleep(Duration::from_millis(150));
            if stream.write_all(&[0u8]).is_err() {
                break;
            }
        }
        h.join().unwrap()
    });
    assert!(matches!(err_of(result), NetError::Timeout));
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}
