//! AC-21..AC-26: the `orgzr` binary, network commands over loopback (no mDNS).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use orgzr_core::kit::Id;
use orgzr_core::{Core, TrustedPeer};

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

fn spawn(db: &Path, args: &[&str], stdin: Option<&str>) -> Proc {
    let mut cmd = Command::new(BIN);
    cmd.arg("--db")
        .arg(db)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = cmd.spawn().unwrap();
    if let Some(text) = stdin {
        let mut pipe = child.stdin.take().unwrap();
        let _ = pipe.write_all(text.as_bytes());
    }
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
    spawn(db, args, None).finish()
}

fn ok(db: &Path, args: &[&str]) -> Out {
    let out = run(db, args);
    assert_eq!(out.code, Some(0), "{args:?}: {}{}", out.stdout, out.stderr);
    out
}

fn code_of(out: &Out) -> String {
    let line = out
        .stdout
        .lines()
        .find(|l| l.contains("Code: "))
        .unwrap_or_else(|| panic!("no code line in {:?} / {:?}", out.stdout, out.stderr));
    let code: String = line
        .split("Code: ")
        .nth(1)
        .unwrap()
        .trim()
        .chars()
        .take(6)
        .collect();
    assert!(
        code.len() == 6 && code.chars().all(|c| c.is_ascii_digit()),
        "{line}"
    );
    code
}

/// Pairs `a` (listener, named Alice) with `b` (connector, named Bob) through the CLI.
fn pair_through_cli(dir: &TempDir, b_answer: &str) -> (PathBuf, PathBuf, Out, Out) {
    let (a, b) = (dir.db("a"), dir.db("b"));
    ok(&a, &["name", "set", "Alice"]);
    ok(&b, &["name", "set", "Bob"]);
    let listener = spawn(
        &a,
        &["peer", "listen", "--listen", "127.0.0.1:0", "--no-mdns"],
        Some("y\n"),
    );
    let addr = listener.listen_addr();
    let connector = spawn(
        &b,
        &["peer", "pair", "--addr", &addr, "--no-mdns"],
        Some(b_answer),
    );
    let out_b = connector.finish();
    let out_a = listener.finish();
    (a, b, out_a, out_b)
}

// --- Tests ---

#[test]
fn ac_21_pairing_prints_same_code_and_lists_each_other() {
    let dir = TempDir::new();
    let (a, b, out_a, out_b) = pair_through_cli(&dir, "y\n");
    assert_eq!(out_a.code, Some(0), "{}{}", out_a.stdout, out_a.stderr);
    assert_eq!(out_b.code, Some(0), "{}{}", out_b.stdout, out_b.stderr);
    assert_eq!(code_of(&out_a), code_of(&out_b));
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
    assert!(
        out_a
            .stdout
            .contains("Same code on the other device? [y/N]"),
        "{}",
        out_a.stdout
    );
    assert!(ok(&a, &["peer", "list"]).stdout.contains("Bob"));
    assert!(ok(&b, &["peer", "list"]).stdout.contains("Alice"));
}

#[test]
fn ac_22_sync_serve_and_sync_with_converge_without_stdin() {
    let dir = TempDir::new();
    let (a, b, ..) = pair_through_cli(&dir, "y\n");
    ok(&a, &["shop", "add", "milk"]);
    ok(&b, &["shop", "add", "bread"]);

    let server = spawn(
        &a,
        &["sync", "serve", "--listen", "127.0.0.1:0", "--no-mdns"],
        None,
    );
    let addr = server.listen_addr();
    let client = spawn(
        &b,
        &["sync", "with", "Alice", "--addr", &addr, "--no-mdns"],
        None,
    );
    let out_b = client.finish();
    let out_a = server.finish();
    assert_eq!(out_b.code, Some(0), "{}{}", out_b.stdout, out_b.stderr);
    assert_eq!(out_a.code, Some(0), "{}{}", out_a.stdout, out_a.stderr);
    assert!(
        out_b.stdout.contains("Synced with Alice."),
        "{}",
        out_b.stdout
    );
    assert!(
        out_a.stdout.contains("Synced with Bob."),
        "{}",
        out_a.stdout
    );

    let sorted = |db: &Path| {
        let mut lines: Vec<String> = ok(db, &["shop", "list"])
            .stdout
            .lines()
            .map(String::from)
            .collect();
        lines.sort();
        lines
    };
    let (la, lb) = (sorted(&a), sorted(&b));
    assert_eq!(la, lb);
    assert!(la.iter().any(|l| l.contains("milk")) && la.iter().any(|l| l.contains("bread")));
}

#[test]
fn ac_23_pairing_refused_by_one_side_stores_nothing() {
    let dir = TempDir::new();
    let (a, b, out_a, out_b) = pair_through_cli(&dir, "n\n");
    assert_eq!(out_a.code, Some(1), "{}{}", out_a.stdout, out_a.stderr);
    assert_eq!(out_b.code, Some(1), "{}{}", out_b.stdout, out_b.stderr);
    assert!(out_a.stderr.contains("Error:"), "{}", out_a.stderr);
    assert!(out_b.stderr.contains("Error:"), "{}", out_b.stderr);
    let la = ok(&a, &["peer", "list"]).stdout;
    let lb = ok(&b, &["peer", "list"]).stdout;
    assert!(!la.contains("Bob"), "{la}");
    assert!(!lb.contains("Alice"), "{lb}");
}

#[test]
fn ac_24_name_set_then_name_prints_it() {
    let dir = TempDir::new();
    let a = dir.db("a");
    ok(&a, &["name", "set", "Kitchen"]);
    assert_eq!(ok(&a, &["name"]).stdout.trim(), "Kitchen");
}

#[test]
fn ac_24_name_defaults_to_a_non_empty_hostname() {
    let dir = TempDir::new();
    let out = ok(&dir.db("fresh"), &["name"]);
    assert!(!out.stdout.trim().is_empty());
}

#[test]
fn ac_25_peer_remove_by_short_id_and_unknown_prefix() {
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
fn ac_26_network_and_name_commands_are_refused_while_the_app_runs() {
    let dir = TempDir::new();
    let a = dir.db("a");
    let _app = Core::open_app(&a).unwrap(); // holds the app lock
    let commands: [&[&str]; 6] = [
        &["peer", "pair", "--addr", "127.0.0.1:9", "--no-mdns"],
        &["sync", "with", "Bob", "--addr", "127.0.0.1:9", "--no-mdns"],
        &["name", "set", "Kitchen"],
        &["peer", "listen", "--listen", "127.0.0.1:0", "--no-mdns"],
        &["sync", "serve", "--listen", "127.0.0.1:0", "--no-mdns"],
        &["peer", "remove", "Bob"],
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
fn ac_28_peer_remove_by_full_hyphenated_id() {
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

#[test]
fn ac_29_sync_with_unknown_plug_fails_before_connecting() {
    let dir = TempDir::new();
    let a = dir.db("a");
    {
        let mut core = Core::open(&a).unwrap();
        core.trust_peer(&TrustedPeer {
            device_id: Id::new(),
            name: "Bob".to_string(),
            public_key: [7u8; 32],
            paired_at: 1_700_000_000_000,
        })
        .unwrap();
    }
    let out = run(
        &a,
        &[
            "sync",
            "with",
            "Bob",
            "--addr",
            "127.0.0.1:1",
            "--no-mdns",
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
}

#[test]
fn ac_31_listen_on_wildcard_prints_a_reachable_address() {
    let dir = TempDir::new();
    let (a, b) = (dir.db("a"), dir.db("b"));
    ok(&a, &["name", "set", "Alice"]);
    ok(&b, &["name", "set", "Bob"]);
    let listener = spawn(
        &a,
        &["peer", "listen", "--listen", "0.0.0.0:0", "--no-mdns"],
        Some("y\n"),
    );
    let addr = listener.listen_addr();
    let sock: std::net::SocketAddr = addr.parse().unwrap_or_else(|e| panic!("{addr:?}: {e}"));
    assert!(!sock.ip().is_unspecified(), "printed {addr}");
    let connector = spawn(
        &b,
        &["peer", "pair", "--addr", &addr, "--no-mdns"],
        Some("y\n"),
    );
    let out_b = connector.finish();
    let out_a = listener.finish();
    assert_eq!(out_b.code, Some(0), "{}{}", out_b.stdout, out_b.stderr);
    assert_eq!(out_a.code, Some(0), "{}{}", out_a.stdout, out_a.stderr);
}
