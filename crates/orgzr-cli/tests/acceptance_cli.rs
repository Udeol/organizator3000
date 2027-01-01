//! spec: docs/specs/receive-sync.md
//! The `orgzr` binary: receive-sync AC-85 and AC-86, release-0.1 AC-21, AC-23 to AC-25 and AC-46
//! (network commands over loopback) and the
//! sync-network criteria it keeps (`sn_ac_*`).

use std::io::{BufRead, BufReader, Read};
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use orgzr_core::kit::Id;
use orgzr_core::{Core, TrustedPeer};
use orgzr_net::{Identity, Node, Options, Reach, key_path};

const BIN: &str = env!("CARGO_BIN_EXE_orgzr");
const LIMIT: Duration = Duration::from_secs(10);

// --- Helpers ---

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "orgzr-accept-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
    fn db(&self, name: &str) -> PathBuf {
        self.0.join(format!("{name}.db"))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// A running `orgzr` process; killed on drop, and by `finish` after the time limit.
struct Proc {
    child: Child,
    stdout: Arc<Mutex<String>>,
    stderr: Arc<Mutex<String>>,
    readers: Vec<JoinHandle<()>>,
    closed: Arc<AtomicBool>,
}

fn spawn(db: &Path, args: &[&str]) -> Proc {
    let mut cmd = Command::new(BIN);
    cmd.arg("--db")
        .arg(db)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let mut child = cmd.spawn().unwrap();
    let stdout = Arc::new(Mutex::new(String::new()));
    let stderr = Arc::new(Mutex::new(String::new()));
    let closed = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    {
        let (buf, flag) = (stdout.clone(), closed.clone());
        let out = child.stdout.take().unwrap();
        readers.push(thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let mut b = buf.lock().unwrap();
                b.push_str(&line);
                b.push('\n');
            }
            flag.store(true, Ordering::SeqCst);
        }));
    }
    {
        let buf = stderr.clone();
        let mut err = child.stderr.take().unwrap();
        readers.push(thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            buf.lock().unwrap().push_str(&s);
        }));
    }
    Proc {
        child,
        stdout,
        stderr,
        readers,
        closed,
    }
}

impl Proc {
    /// Waits for a stdout line starting with `prefix`; stops early if the process closed stdout.
    fn wait_line(&self, prefix: &str) -> Option<String> {
        let start = Instant::now();
        loop {
            let found = self
                .stdout
                .lock()
                .unwrap()
                .lines()
                .find(|l| l.starts_with(prefix))
                .map(str::to_string);
            if found.is_some() {
                return found;
            }
            if self.closed.load(Ordering::SeqCst) || start.elapsed() > LIMIT {
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// The `<ip:port>` of the `Listening on` line.
    fn listen_addr(&self) -> String {
        let line = self.wait_line("Listening on ").unwrap_or_else(|| {
            panic!(
                "no 'Listening on' line; stderr: {}",
                self.stderr.lock().unwrap()
            )
        });
        line.trim_start_matches("Listening on ").trim().to_string()
    }

    fn finish(mut self) -> Out {
        let start = Instant::now();
        let status = loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                break s.code();
            }
            if start.elapsed() > LIMIT {
                let _ = self.child.kill();
                let _ = self.child.wait();
                self.stderr
                    .lock()
                    .unwrap()
                    .push_str("[test: killed after timeout]");
                break None;
            }
            thread::sleep(Duration::from_millis(20));
        };
        for r in self.readers.drain(..) {
            let _ = r.join();
        }
        let stdout = self.stdout.lock().unwrap().clone();
        let stderr = self.stderr.lock().unwrap().clone();
        Out {
            code: status,
            stdout,
            stderr,
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn run(db: &Path, args: &[&str]) -> Out {
    spawn(db, args).finish()
}

fn ok(db: &Path, args: &[&str]) -> Out {
    let out = run(db, args);
    assert_eq!(out.code, Some(0), "{args:?}: {}{}", out.stdout, out.stderr);
    out
}

/// The invite text printed by `peer invite`.
fn invite_text(inviter: &Proc) -> String {
    let line = inviter.wait_line("orgzr1:").unwrap_or_else(|| {
        panic!(
            "no invite printed; stderr: {}",
            inviter.stderr.lock().unwrap()
        )
    });
    line.trim().to_string()
}

/// Two named databases, `a` (Alice, invites) and `b` (Bob, joins), paired through the CLI.
fn pair_through_cli(dir: &TempDir) -> (PathBuf, PathBuf, Out, Out) {
    let (a, b) = (dir.db("a"), dir.db("b"));
    ok(&a, &["name", "set", "Alice"]);
    ok(&b, &["name", "set", "Bob"]);
    let inviter = spawn(&a, &["peer", "invite", "--loopback"]);
    let text = invite_text(&inviter);
    let out_b = run(&b, &["peer", "join", &text, "--loopback"]);
    let out_a = inviter.finish();
    (a, b, out_a, out_b)
}

fn assert_success(out: &Out) {
    assert_eq!(out.code, Some(0), "{}{}", out.stdout, out.stderr);
}

fn sorted_shop_list(db: &Path) -> Vec<String> {
    let mut lines: Vec<String> = ok(db, &["shop", "list"])
        .stdout
        .lines()
        .map(String::from)
        .collect();
    lines.sort();
    lines
}

/// A database holding one trusted peer named Bob, added without the network.
fn with_peer_bob(dir: &TempDir, key: u8) -> (PathBuf, Id) {
    let db = dir.db("a");
    let peer_id = Id::new();
    let mut core = Core::open(&db).unwrap();
    core.trust_peer(&TrustedPeer {
        device_id: peer_id,
        name: "Bob".to_string(),
        public_key: [key; 32],
        paired_at: 1_700_000_000_000,
    })
    .unwrap();
    (db, peer_id)
}

// --- release-0.1 ---

#[test]
fn ac_21_invite_and_join_pair_both_databases() {
    let dir = TempDir::new();
    let (a, b, out_a, out_b) = pair_through_cli(&dir);
    assert_success(&out_a);
    assert_success(&out_b);
    assert!(
        out_a.stdout.contains("Paired with Bob."),
        "{}",
        out_a.stdout
    );
    assert!(
        out_b.stdout.contains("Paired with Alice."),
        "{}",
        out_b.stdout
    );
    assert!(ok(&a, &["peer", "list"]).stdout.contains("Bob"));
    assert!(ok(&b, &["peer", "list"]).stdout.contains("Alice"));
}

/// Two paired databases: Alice with "milk", Bob with "bread".
fn paired_with_one_item_each(dir: &TempDir) -> (PathBuf, PathBuf) {
    let (a, b, out_a, out_b) = pair_through_cli(dir);
    assert_success(&out_a);
    assert_success(&out_b);
    ok(&a, &["shop", "add", "milk"]);
    ok(&b, &["shop", "add", "bread"]);
    (a, b)
}

/// `sync serve` on `server` and `sync with <peer> <args>` on `caller`.
fn serve_and_call(server: &Path, caller: &Path, peer: &str, args: &[&str]) -> (Out, Out) {
    let serving = spawn(server, &["sync", "serve", "--loopback"]);
    let addr = serving.listen_addr();
    assert!(addr.starts_with("127.0.0.1:"), "{addr}");
    let mut call = vec!["sync", "with", peer, "--loopback", &addr];
    call.extend_from_slice(args);
    let out_caller = run(caller, &call);
    (serving.finish(), out_caller)
}

fn holds(db: &Path, names: &[&str]) {
    let lines = sorted_shop_list(db);
    assert_eq!(lines.len(), names.len(), "{lines:?}");
    for name in names {
        assert!(lines.iter().any(|l| l.contains(name)), "{name}: {lines:?}");
    }
}

#[test]
fn ac85_sync_with_receives_and_sync_serve_only_sends() {
    let dir = TempDir::new();
    let (a, b) = paired_with_one_item_each(&dir);

    let (out_a, out_b) = serve_and_call(&a, &b, "Alice", &[]);

    assert_success(&out_b);
    assert_success(&out_a);
    assert!(
        out_b.stdout.contains("Received from Alice."),
        "{}",
        out_b.stdout
    );
    assert!(out_a.stdout.contains("Sent to Bob."), "{}", out_a.stdout);
    holds(&b, &["milk", "bread"]);
    holds(&a, &["milk"]);
}

#[test]
fn ac86_mirror_me_is_refused_without_connecting() {
    let dir = TempDir::new();
    let (a, _) = with_peer_bob(&dir, 7);
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let addr = socket.local_addr().unwrap().to_string();

    for strategy in ["mirror-me", "shopz=mirror-me"] {
        let out = run(
            &a,
            &["sync", "with", "Bob", "--loopback", &addr, "-s", strategy],
        );

        assert_eq!(out.code, Some(1), "{}{}", out.stdout, out.stderr);
        assert!(
            out.stderr.contains(
                "Error: mirror-me would change nothing here: run mirror-them on the other device"
            ),
            "{strategy}: {}",
            out.stderr
        );
        assert!(
            socket.recv_from(&mut [0u8; 2048]).is_err(),
            "{strategy}: it connected"
        );
    }
}

#[test]
fn ac86_mirror_them_applies_here_only() {
    let dir = TempDir::new();
    let (a, b) = paired_with_one_item_each(&dir);

    let (out_a, out_b) = serve_and_call(&a, &b, "Alice", &["-s", "mirror-them"]);

    assert_success(&out_b);
    assert_success(&out_a);
    holds(&b, &["milk"]);
    holds(&a, &["milk"]);
}

#[test]
fn if14_an_announcement_does_not_end_sync_serve() {
    let dir = TempDir::new();
    let (a, b) = paired_with_one_item_each(&dir);
    let server = spawn(&a, &["sync", "serve", "--loopback"]);
    let addr = server.listen_addr();

    // Bob announces, through the library: the CLI has no command for it.
    let core = Core::open(&b).unwrap();
    let alice = core.trusted_peers().unwrap().remove(0).device_id;
    let identity = Identity::load_or_create(&key_path(&b)).unwrap();
    let core = Arc::new(Mutex::new(core));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let node = Node::start(core, &identity, Reach::Loopback, Options::default())
            .await
            .unwrap();
        tokio::time::timeout(LIMIT, node.announce(alice, Some(addr.parse().unwrap())))
            .await
            .expect("announce")
            .unwrap();
        node.close().await;
    });
    drop(runtime);

    let out_b = run(&b, &["sync", "with", "Alice", "--loopback", &addr]);
    let out_a = server.finish();

    assert_success(&out_b);
    assert_success(&out_a);
    assert!(out_a.stdout.contains("Sent to Bob."), "{}", out_a.stdout);
    holds(&b, &["milk", "bread"]);
}

/// IF-4: a failed connection from a stranger is reported and the command keeps waiting.
#[test]
fn if4_a_stranger_does_not_end_sync_serve() {
    let dir = TempDir::new();
    let (a, b, out_a, out_b) = pair_through_cli(&dir);
    assert_success(&out_a);
    assert_success(&out_b);
    // `c` believes it is paired with Alice; Alice does not know it.
    let c = dir.db("c");
    ok(&c, &["name", "set", "Carol"]);
    let alice = Core::open(&b).unwrap().trusted_peers().unwrap().remove(0);
    Core::open(&c).unwrap().trust_peer(&alice).unwrap();

    let server = spawn(&a, &["sync", "serve", "--loopback"]);
    let addr = server.listen_addr();
    let out_c = run(&c, &["sync", "with", "Alice", "--loopback", &addr]);
    assert_eq!(out_c.code, Some(1), "{}{}", out_c.stdout, out_c.stderr);
    let out_b = run(&b, &["sync", "with", "Alice", "--loopback", &addr]);
    let out_a = server.finish();

    assert_success(&out_b);
    assert_success(&out_a);
    assert!(out_a.stdout.contains("Sent to Bob."), "{}", out_a.stdout);
    assert!(!out_a.stderr.trim().is_empty(), "the failure is printed");
}

#[test]
fn ac_23_join_with_a_text_that_is_not_an_invite() {
    let dir = TempDir::new();
    let a = dir.db("a");
    let out = run(&a, &["peer", "join", "hello", "--loopback"]);
    assert_eq!(out.code, Some(1), "{}{}", out.stdout, out.stderr);
    assert!(
        out.stderr.contains("Error: not an orgzr invite"),
        "{}",
        out.stderr
    );
    assert!(!ok(&a, &["peer", "list"]).stdout.contains("paired"));
}

#[test]
fn ac_24_network_commands_are_refused_while_the_app_runs() {
    let dir = TempDir::new();
    let a = dir.db("a");
    let _app = Core::open_app(&a).unwrap(); // holds the app lock
    let commands: [&[&str]; 4] = [
        &["peer", "invite", "--loopback"],
        &["peer", "join", "orgzr1:x", "--loopback"],
        &["sync", "serve", "--loopback"],
        &["sync", "with", "Bob", "--loopback", "127.0.0.1:9"],
    ];
    for args in commands {
        let out = run(&a, args);
        assert_eq!(out.code, Some(1), "{args:?}: {}{}", out.stdout, out.stderr);
        assert!(
            out.stderr
                .contains("this command writes; close the app first"),
            "{args:?}: {}",
            out.stderr
        );
    }
}

#[test]
fn ac_25_sync_with_unknown_plug_fails_without_connecting() {
    let dir = TempDir::new();
    let (a, _) = with_peer_bob(&dir, 7);
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap().to_string();

    let out = run(
        &a,
        &[
            "sync",
            "with",
            "Bob",
            "--loopback",
            &addr,
            "-p",
            "nosuchplug",
        ],
    );

    assert_eq!(out.code, Some(1), "{}{}", out.stdout, out.stderr);
    assert!(
        out.stderr.contains("Error: unknown plug: nosuchplug"),
        "{}",
        out.stderr
    );
    socket.set_nonblocking(true).unwrap();
    assert!(socket.recv_from(&mut [0u8; 2048]).is_err(), "it connected");
}

/// IF-4: the commands and flags of the former transport are gone.
#[test]
fn if4_former_commands_and_flags_are_rejected() {
    let dir = TempDir::new();
    let a = dir.db("a");
    // Loopback only and no mDNS: harmless if a binary still accepts them.
    let commands: [&[&str]; 3] = [
        &["peer", "listen", "--listen", "127.0.0.1:0", "--no-mdns"],
        &["peer", "pair", "--addr", "127.0.0.1:9", "--no-mdns"],
        &["sync", "serve", "--listen", "127.0.0.1:0", "--no-mdns"],
    ];
    for args in commands {
        let out = run(&a, args);
        assert_eq!(out.code, Some(2), "{args:?}: {}{}", out.stdout, out.stderr);
    }
}

#[test]
fn ac_46_an_invite_nobody_joins_expires() {
    let dir = TempDir::new();
    let a = dir.db("a");
    let start = Instant::now();
    let inviter = spawn(&a, &["peer", "invite", "--ttl", "1", "--loopback"]);
    let out = inviter.finish();
    let elapsed = start.elapsed();

    assert_eq!(out.code, Some(1), "{}{}", out.stdout, out.stderr);
    assert!(out.stdout.contains("orgzr1:"), "{}", out.stdout);
    assert!(
        out.stderr.contains("Error: the invite has expired"),
        "{}",
        out.stderr
    );
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    assert!(
        elapsed >= Duration::from_secs(1),
        "expired early: {elapsed:?}"
    );
}

// --- kept from sync-network ---

#[test]
fn sn_ac_24_name_set_then_name_prints_it() {
    let dir = TempDir::new();
    let a = dir.db("a");
    ok(&a, &["name", "set", "Kitchen"]);
    assert_eq!(ok(&a, &["name"]).stdout.trim(), "Kitchen");
}

#[test]
fn sn_ac_24_name_defaults_to_a_non_empty_hostname() {
    let dir = TempDir::new();
    let out = ok(&dir.db("fresh"), &["name"]);
    assert!(!out.stdout.trim().is_empty());
}

#[test]
fn sn_ac_25_peer_remove_by_short_id_and_unknown_prefix() {
    let dir = TempDir::new();
    let a = dir.db("a");
    let peer_id = Id::new();
    {
        let mut core = Core::open(&a).unwrap();
        core.trust_peer(&TrustedPeer {
            device_id: peer_id,
            name: "Bob".to_string(),
            public_key: [5u8; 32],
            paired_at: 1_700_000_000_000,
        })
        .unwrap();
    }
    let short = peer_id.short();
    assert_eq!(short.len(), 8);
    let listed = ok(&a, &["peer", "list"]).stdout;
    assert!(
        listed.contains("Bob") && listed.contains(&short),
        "{listed}"
    );

    let missing = run(&a, &["peer", "remove", "zzzzzzzz"]);
    assert_eq!(missing.code, Some(1));
    assert!(
        missing.stderr.contains("Error: no trusted peer matches"),
        "{}",
        missing.stderr
    );
    assert!(
        ok(&a, &["peer", "list"]).stdout.contains("Bob"),
        "failed remove must keep the peer"
    );

    ok(&a, &["peer", "remove", &short]);
    assert!(!ok(&a, &["peer", "list"]).stdout.contains("Bob"));
}

#[test]
fn sn_ac_28_peer_remove_by_full_hyphenated_id() {
    let dir = TempDir::new();
    let a = dir.db("a");
    let peer_id = Id::new();
    {
        let mut core = Core::open(&a).unwrap();
        core.trust_peer(&TrustedPeer {
            device_id: peer_id,
            name: "Bob".to_string(),
            public_key: [6u8; 32],
            paired_at: 1_700_000_000_000,
        })
        .unwrap();
    }
    let full = peer_id.to_string();
    assert_eq!(full.matches('-').count(), 4, "{full}");
    assert!(ok(&a, &["peer", "list"]).stdout.contains("Bob"));
    ok(&a, &["peer", "remove", &full]);
    assert!(!ok(&a, &["peer", "list"]).stdout.contains("Bob"));
}
