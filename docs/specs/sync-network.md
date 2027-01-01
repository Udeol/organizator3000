# Spec: sync-network

**Replaced by `release-0.1.md`** (TCP, Noise and mDNS were removed). Only AC-1 to AC-6, AC-24,
AC-25 and AC-28 below still hold.

Status: approved (2026-12-05, by the user)

## Goal

Two devices of a household pair once over the local network, by comparing a 6-digit code, and afterwards sync
their data over the network without any input. Step 5b delivers it for the developer CLI; the app button is
step 5c.

## Non-goals

- No app UI (pairing screen, sync button): step 5c.
- No Bluetooth, no internet relay, no transport other than TCP on the local network.
- No continuous or background sync: one session per command.
- No OS keychain or Android Keystore for the private key: later, before distributing the app.
- No change to the merge engine (`crates/orgzr-core/src/sync.rs`) beyond what the session needs.
- No concurrent sessions on one listener: it serves one session, then the command exits.

## Context

- Merge engine (step 5a): `Core::export(&[&str]) -> Snapshot` and `Core::merge(&Snapshot, &MergeOptions)` in
  `crates/orgzr-core/src/lib.rs:234-247`; types in `crates/orgzr-core/src/sync.rs:55-195`. The network layer only
  moves `Snapshot` JSON and calls these two functions. Marks are agreed from both sides' beliefs, so a session
  interrupted after one side merged converges on the next sync (5a, tested in `sync_tests.rs`).
- File-based sync in the CLI: `crates/orgzr-cli/src/main.rs:446-520` (`sync export`, `sync import --reply`).
  Strategy parsing `parse_strategies` (`main.rs:523`) is reused for `sync with -s`.
- Device id: `_orgzr_meta` key `device_id` (`crates/orgzr-core/src/lib.rs:319`). Device name goes to the same
  table.
- CLI open: `Core::open_tool`; in read-only debug mode (app running) write commands are refused through
  `Command::writes` (`main.rs:283`).
- Test helpers to reuse: `crates/orgzr-core/src/sync_tests.rs` (`sync_with`, `assert_converged`).

## Data and interfaces

### New crate `crates/orgzr-net`

Depends on `orgzr-core`, `snow` (Noise), `mdns-sd` (discovery), `serde`, `serde_json`, `thiserror`. Blocking
`std::net` TCP, no async runtime. Added to the workspace members.

```rust
/// Static X25519 key pair of this device.
pub struct Identity { /* private */ }
impl Identity {
    pub fn generate() -> Identity;
    /// Reads the key file, or creates it (32 raw bytes, mode 0600) if missing.
    pub fn load_or_create(path: &Path) -> Result<Identity, NetError>;
    pub fn public_key(&self) -> [u8; 32];
}
/// `<db>.key`, next to the database (same rule as `orgzr_core::lock_path`).
pub fn key_path(db: &Path) -> PathBuf;

pub struct Options {
    /// Read/write timeout for every network step except waiting for the user. Default 30 s.
    pub io_timeout: Duration,
    /// How long pairing waits for the other side's confirmation. Default 120 s.
    pub confirm_timeout: Duration,
}

/// What the user compares during pairing.
pub struct PairingRequest { pub code: String, pub peer_name: String, pub peer_id: Id }

pub fn pair_listen(listener: &TcpListener, core: &mut Core, id: &Identity, name: &str,
                   options: &Options, confirm: impl FnOnce(&PairingRequest) -> bool)
                   -> Result<TrustedPeer, NetError>;
pub fn pair_connect(addr: SocketAddr, core: &mut Core, id: &Identity, name: &str,
                    options: &Options, confirm: impl FnOnce(&PairingRequest) -> bool)
                    -> Result<TrustedPeer, NetError>;

pub struct SessionReport { pub peer: TrustedPeer, pub merge: MergeReport }

pub fn sync_serve(listener: &TcpListener, core: &mut Core, id: &Identity, options: &Options)
                  -> Result<SessionReport, NetError>;
/// `plugs` empty means all plugs. `strategies` as in `MergeOptions::strategies`.
pub fn sync_connect(addr: SocketAddr, core: &mut Core, id: &Identity, peer: Id, plugs: &[&str],
                    strategies: BTreeMap<String, Strategy>, options: &Options)
                    -> Result<SessionReport, NetError>;

pub enum Mode { Pair, Sync }
/// Advertises `_orgzr._tcp.local.` until dropped. Instance name = device name;
/// TXT records: `id=<device id>`, `mode=pair|sync`, `proto=1`.
pub fn advertise(name: &str, device_id: Id, mode: Mode, port: u16) -> Result<Advertisement, NetError>;
/// Listeners in `mode` seen within `wait`.
pub fn browse(mode: Mode, wait: Duration) -> Result<Vec<Found>, NetError>;
pub struct Found { pub name: String, pub device_id: Id, pub addr: SocketAddr }

#[derive(thiserror::Error)]
pub enum NetError {
    Io(std::io::Error),
    Timeout,
    KeyFile { path: PathBuf, reason: String },
    Handshake(String),
    /// The other side's key is not in the trusted peers (sync) or not the expected one.
    UntrustedPeer,
    /// One side answered no during pairing.
    PairingRejected,
    /// The other side is listening in the other mode (pair vs sync).
    WrongMode,
    IncompatibleProtocol { ours: u32, theirs: u32 },
    MessageTooLarge { size: usize },
    Protocol(String),
    /// The other side reported an error; its reason as text.
    Remote(String),
    Core(CoreError),
}
```

### Core additions (`crates/orgzr-core`)

```rust
pub struct TrustedPeer { pub device_id: Id, pub name: String, pub public_key: [u8; 32], pub paired_at: i64 }
impl Core {
    pub fn device_name(&self) -> Result<Option<String>>;
    /// Trimmed, 1 to 63 bytes, no control characters; else `CoreError::InvalidName`.
    pub fn set_device_name(&mut self, name: &str) -> Result<()>;
    pub fn trusted_peers(&self) -> Result<Vec<TrustedPeer>>;
    /// Inserts, or replaces the entry with the same `device_id`.
    pub fn trust_peer(&mut self, peer: &TrustedPeer) -> Result<()>;
    /// Returns false if the peer was not trusted.
    pub fn remove_peer(&mut self, device_id: Id) -> Result<bool>;
}
```

Storage: device name in `_orgzr_meta` key `device_name`; trusted peers in a new local table
`_orgzr_trusted (device_id TEXT PRIMARY KEY, name TEXT NOT NULL, public_key BLOB NOT NULL UNIQUE,
paired_at INTEGER NOT NULL)`, created by the core schema like `_orgzr_meta`. Neither is ever part of a
`Snapshot`. The private key is never stored in the database.

### Wire protocol (version 1)

1. TCP connection. Every frame: 2-byte big-endian length, then that many bytes (at most 65535).
2. Noise handshake `Noise_XX_25519_ChaChaPoly_BLAKE2s`, prologue `orgzr/1`, initiator = the connecting side.
   All three handshake messages carry an empty payload.
3. Every application message, whatever its size, is sent the same way: one frame holding its plaintext
   length (4-byte big-endian `u32`, encrypted), then the UTF-8 JSON in chunks of at most 65519 plaintext
   bytes, each encrypted in its own frame (an empty message has no chunk). A length above 64 MiB is refused
   with `MessageTooLarge` before any chunk is read.
4. Messages are JSON objects with a `type` field (`serde` internally tagged, snake_case). `Id` is the
   hyphenated UUID string. Exact shapes:
   - `{"type":"hello","proto":1,"mode":"pair"|"sync","device_id":"<uuid>","name":"<name>"}`
   - `{"type":"confirm","accepted":true|false}`: pairing only.
   - `{"type":"snapshot","snapshot":<Snapshot JSON as Snapshot::to_json writes it>}`: sync only.
   - `{"type":"error","reason":"wrong_mode"|"untrusted"|"protocol"|"incompatible"|"rejected"|"internal"}`:
     either side, then it closes.

   Order after the handshake: the initiator sends its `hello`. The responder checks, in this order, `proto`
   (else `incompatible`), `mode` (else `wrong_mode`), and in sync mode trust (step 7, else `untrusted`); on
   failure it sends `error` and closes, else it sends its own `hello`. The initiator runs the same checks on
   the responder's `hello`, and on failure sends `error` and closes. A malformed or unexpected message gives
   `error { protocol }`.

   Each side returns the typed error matching what it detected or received:

   | Wire reason / local check | `NetError`                                   |
   |---------------------------|----------------------------------------------|
   | `incompatible`            | `IncompatibleProtocol { ours, theirs }` (the side receiving the error reports `theirs: 0` if unknown) |
   | `wrong_mode`              | `WrongMode`                                  |
   | `untrusted`               | `UntrustedPeer`                              |
   | `rejected` / a `confirm { accepted: false }` | `PairingRejected`        |
   | `protocol`                | `Protocol(..)`                               |
   | `internal`                | `Remote("internal")`                         |
5. Pairing code: first 4 bytes of the Noise handshake hash as a big-endian `u32`, modulo 1 000 000, written as
   6 digits with leading zeros. Both sides compute it from the same hash.
6. Pairing: hellos exchanged; each side calls `confirm` with the code and the other's name and id; each sends
   `confirm`; a side stores the other (`trust_peer`) only if both answers are yes.
7. Sync: after the handshake, the responder checks that the initiator's static key is a trusted peer's key and
   that the `device_id` in its hello matches that peer; the initiator checks that the responder's static key
   is the stored key of `peer`. Any mismatch: `error { untrusted }`, close, no snapshot sent, no merge.
   Then: initiator sends `snapshot` (its export of `plugs`, with `strategies` set); responder exports the same
   plugs, sets `ack = initiator snapshot seq` and `strategies` = the initiator's, sends it, then merges the
   initiator's snapshot with `acked_seq = Some(own snapshot seq)`; the initiator merges the responder's
   snapshot with `acked_seq = Some(responder snapshot ack)`. Each side returns its own `MergeReport`.

### CLI (`crates/orgzr-cli`)

All commands accept the global `--db` and `-v`. The key file is `orgzr_net::key_path(db)`.

```
orgzr name                     # prints the device name (stored, else the hostname)
orgzr name set <name>
orgzr peer list                # one line per trusted peer: name, short id (`Id::short()`, last 8 hex), paired date
orgzr peer remove <peer>       # <peer> = exact name, or device id suffix as `taskz resolve` matches (unique match required)
orgzr peer listen [--listen <ip:port>] [--no-mdns]
orgzr peer pair   [--addr <ip:port>] [--no-mdns]
orgzr sync serve  [--listen <ip:port>] [--no-mdns]
orgzr sync with <peer> [--addr <ip:port>] [--no-mdns] [-p plugs] [-s strategy]...
```

- `--listen` defaults to `0.0.0.0:0`. Listeners print `Listening on <ip:port>` on stdout once bound, then
  advertise over mDNS unless `--no-mdns`.
- `peer pair` without `--addr` browses 5 s for pairing listeners: exactly one found, it connects; none found,
  error `no device in pairing mode found`; several, error listing their names, asking for `--addr`.
- `sync with` without `--addr` browses 5 s for the sync listener whose `id` is the peer's device id.
- Pairing prints `Pairing with <name>. Code: <6 digits>`, then asks `Same code on the other device? [y/N]` on
  stdin; only `y` or `yes` (any case) means yes. Success prints `Paired with <name>.`
- `sync serve` / `sync with` print the merge report like `sync import` (`print_report`), prefixed by
  `Synced with <name>.`
- `name set`, `peer remove`, `peer listen`, `peer pair`, `sync serve`, `sync with` are write commands
  (refused in read-only debug mode).
- Errors exit with status 1 and `Error: <message>` on stderr, as today.

## Acceptance criteria

Tests run over loopback TCP (`127.0.0.1:0`), without mDNS, with two databases in a temp directory.
Library-level tests live in `crates/orgzr-net/tests/acceptance_*.rs`, CLI-level tests in
`crates/orgzr-cli/tests/acceptance_*.rs` (binary `orgzr`, `CARGO_BIN_EXE_orgzr`). Test conventions:
- Data is written through the public plug APIs (`core.shopz().add(NewItem::new(..))`, `core.taskz().add(..)`)
  or the CLI (`shop add <name>`, `shop list`).
- "Converge" means: `export(&[])` on both cores gives, for every plug and table, the same set of
  `(row id, values)`; clocks and `seq` are ignored. Tests write this helper themselves (the 5a helpers are
  private to `orgzr-core`).
- "Database unchanged" means: `export(&[])` before and after is equal in full (rows, clocks, `seq`, marks),
  and `trusted_peers()` is equal.
- Raw-protocol tests (AC-10, AC-17, AC-20) build their own client with `snow` as a dev-dependency, following
  the wire protocol above; a raw client that must be trusted generates its key with `snow` and is registered
  with `trust_peer`.
- The app lock (AC-26) is held by the test calling `Core::open_app` on the database and keeping it alive.
- CLI tests run `name set` on each database first (both default to the same hostname).

Identity and core storage
- AC-1: given no key file, when `Identity::load_or_create(path)` runs, then the file exists, holds 32 bytes,
  has mode 0600 (unix), and a second call returns the same public key.
- AC-2: given a key file of a size other than 32 bytes, when `load_or_create` runs, then it fails with
  `NetError::KeyFile` and the file is unchanged.
- AC-3: given a key file readable by group or others (e.g. mode 0644), when `load_or_create` runs, then it
  fails with `NetError::KeyFile` whose reason contains "permission" (any case), and the file is unchanged.
- AC-4: given a core, when `set_device_name("  Kitchen phone ")` then `device_name()`, then it returns
  `Some("Kitchen phone")`; `set_device_name` with an empty, blank, 64-byte or control-character name fails
  with `CoreError::InvalidName(reason)` (a `String`) and leaves the name unchanged.
- AC-5: given a trusted peer, when `trust_peer` is called again with the same `device_id` and a new name and
  key, then `trusted_peers()` holds one entry with the new values; `remove_peer` returns true then false.
- AC-6: given trusted peers and a device name, when `export` runs, then the snapshot JSON contains neither the
  peers' public keys nor the device name, and the database file does not contain the private key bytes.

Pairing
- AC-7: given two cores that do not know each other, when one runs `pair_listen` and the other `pair_connect`
  and both confirm callbacks return true, then both callbacks received the same 6-digit code, each received
  the other's name and device id, and each core's `trusted_peers()` holds the other with its public key.
- AC-8: given a pairing where one confirm callback returns false, then both calls fail with
  `NetError::PairingRejected` and neither core stores a trusted peer.
- AC-9: given a pairing listener, when a client connects in sync mode, then the client fails with
  `NetError::WrongMode` and the listener fails with `NetError::WrongMode`; given a sync listener and a client
  in pair mode, the same.
- AC-10: given a peer whose hello carries `proto: 2`, then the other side fails with
  `NetError::IncompatibleProtocol { ours: 1, theirs: 2 }`.

Sync
- AC-11: given two paired cores with different edits on shops and tasks, when one runs `sync_serve` and the
  other `sync_connect` with `merge`, then both databases converge (same rows and values for every shared
  table, as `assert_converged` checks) and each returns a report counting the rows it received.
- AC-12: given two paired cores that just synced, when they sync again with no edits, then both reports show
  no inserted, updated, conflicting, resurrected or removed values.
- AC-13: given a core that never paired with the listener, when it runs `sync_connect`, then both sides fail
  with `NetError::UntrustedPeer` and neither database changes (as defined above).
- AC-14: given A paired with B, and C holding a copy of B's database but its own key (spoofed device id), when
  C connects to A's sync listener, then both fail with `NetError::UntrustedPeer` and A's database is unchanged.
- AC-15: given A paired with B, and an impostor I with its own key that trusts A's key, when A runs
  `sync_connect` with `peer = B` to I's `sync_serve`, then A fails with `NetError::UntrustedPeer`, I's
  `sync_serve` fails without having received a snapshot (I's database is unchanged), and A's database is
  unchanged.
- AC-16: given two paired cores where one holds a snapshot larger than 1 MiB (e.g. 2000 tasks with long
  notes), when they sync, then both converge.
- AC-17: given a sync listener and a trusted raw client that completes the handshake and exchanges valid
  hellos, when the client announces a snapshot message length above 64 MiB, then the listener fails with
  `NetError::MessageTooLarge` and its database is unchanged.
- AC-18: given a sync listener with `io_timeout` of 200 ms, when a client connects and sends nothing, then
  `sync_serve` fails with `NetError::Timeout` within 2 s.
- AC-27: given a sync listener with `io_timeout` of 200 ms, when a client connects, sends a 2-byte Noise frame
  length announcing 48 bytes, then one byte every 150 ms, then `sync_serve` fails with `NetError::Timeout`
  within 2 s (`io_timeout` bounds each whole frame, not each `read()` call).
- AC-30: given a pairing listener, when a raw client completes the handshake and sends a `hello` whose name is
  64 bytes long (or empty after trimming), then the listener sends `error { protocol }`, fails with
  `NetError::Protocol(..)`, calls `confirm` never, and stores nothing. A name of 63 bytes is accepted. The rule is
  the one `set_device_name` applies (trimmed, 1 to 63 bytes, no control characters), in one shared function.
- AC-19: given two paired cores that synced one task, and its title then set to different values on each
  side (`taskz().update` with a `TaskPatch`), when the initiator runs `sync_connect` with
  `strategies = {"taskz": Strategy::Prefer(<initiator device id>), "shopz": Strategy::Merge,
  "mealz": Strategy::Merge}`, then both databases hold the initiator's title, even when the responder's
  edit is the more recent one.
- AC-20: given a trusted raw client that completes the handshake and exchanges valid hellos, then closes the
  connection without sending its snapshot, then `sync_serve` returns an error (any variant) and the
  listener's database is unchanged.

CLI
- AC-21: given two databases, when `orgzr --db a peer listen --listen 127.0.0.1:0 --no-mdns` runs and
  `orgzr --db b peer pair --addr <printed addr> --no-mdns` runs, both answering `y`, then both print the same
  `Code: <6 digits>` and `Paired with <name>.`, and `peer list` on each shows the other.
- AC-22: given that pairing, when `orgzr --db a sync serve --listen 127.0.0.1:0 --no-mdns` and
  `orgzr --db b sync with <a's name> --addr <addr> --no-mdns` run after a `shop add` on each side, then both
  exit 0 printing `Synced with`, and `shop list` prints the same items on both; neither command read stdin.
- AC-23: given a pairing where B answers `n`, then both commands exit 1 and `peer list` is empty on both.
- AC-24: when `orgzr --db a name set Kitchen` then `orgzr --db a name`, then it prints `Kitchen`; on a fresh
  database `orgzr name` prints a non-empty name (the hostname).
- AC-25: given a peer, when `orgzr peer remove <short id as peer list prints it>` runs, then `peer list` no longer shows it;
  with an id matching no peer it exits 1 with `Error: no trusted peer matches`.
- AC-28: given a peer, when `orgzr peer remove <its full hyphenated device id>` runs, then `peer list` no longer
  shows it (full ids match, as `taskz resolve` accepts them).
- AC-29: given a peer, when `orgzr sync with <peer> --addr 127.0.0.1:1 --no-mdns -p nosuchplug` runs, then it
  exits 1 with `Error: unknown plug: nosuchplug` before connecting (no listener needed).
- AC-31: when `orgzr peer listen --listen 0.0.0.0:0 --no-mdns` runs, then the printed `Listening on <ip:port>`
  has an IP other than `0.0.0.0` (the local address the OS would use to reach outside, else `127.0.0.1`), and
  `orgzr --db b peer pair --addr <printed addr> --no-mdns` reaches it.
- AC-26: given the app lock held on the database (read-only debug mode), when `peer pair`, `sync with` or
  `name set` runs, then it exits 1 with `this command writes; close the app first`.

## Edge cases and errors

- Missing key file: created on first use (AC-1). Corrupt or too-open key file: error, never overwritten (AC-2,
  AC-3). Key file lost or DB copied to another machine without it: a new key is created; peers refuse it
  (AC-14) until re-paired; re-pairing replaces the entry (AC-5).
- Same device paired twice: entry replaced (AC-5).
- User says no on either side: nothing stored on both (AC-8, AC-23).
- Wrong mode, wrong protocol version: typed errors (AC-9, AC-10).
- Unknown or spoofed key, either direction: refused before any snapshot is sent or merged (AC-13 to AC-15).
- Snapshot above one Noise frame: chunked (AC-16). Absurd announced size: refused (AC-17).
- Silent or stalled peer: timeout (AC-18, AC-27). Waiting for the user's answer uses `confirm_timeout`, not
  `io_timeout`.
- Peer gone mid-session before the responder received the initiator's snapshot: no merge on the responder
  (AC-20). Gone after the responder merged: the next sync converges thanks to agreed marks (5a guarantee, not
  re-tested here).
- Strategies: the initiator's apply on both sides (AC-19).
- App running: network commands refused by the CLI (AC-26).
- `peer remove` / `sync with` with an ambiguous name or prefix: error listing the matches, exit 1.
- Plugs with incompatible versions: skipped by the merge engine as today, shown in the report.
- `sync with -p` naming a plug this device does not have: error before connecting (AC-29).
- Received peer name invalid (empty, over 63 bytes, control characters): `error { protocol }` (AC-30).
- `trust_peer` replaces in one atomic statement (SQLite `INSERT OR REPLACE` drops rows conflicting on the id or
  the key): a failed write never loses the previous entry.
- One-sided pairing at the edge of `confirm_timeout` (one side reads the other's yes just as the other times
  out): one side trusts, the other does not; syncs fail with `UntrustedPeer` until the users pair again.
  Accepted (fixing it needs a third message).

## Decisions

- Noise XX for both pairing and sync, trust checked right after the handshake: one handshake code path; the
  handoff's KK needs the responder to know the caller's key before the first message, which a listener with
  several peers does not. IK was the alternative (one round trip less), rejected for the second code path.
- Private key in `<db>.key` (0600), never in the database or snapshots: a key cannot be hashed since the
  handshake uses it; the user agreed on 2026-12-05. OS keychain later.
- Trusted peers and device name are local core data (`_orgzr_trusted`, `_orgzr_meta`), never synced: each
  device decides whom it trusts.
- Pairing code from the handshake hash: a passive or naive man in the middle gets a different hash, so the
  codes differ. Known limit (reviewer, 2026-12-05): the code is only 20 bits with no commitment, so an active
  attacker on the LAN can grind static keys (~10^6 tries) until the codes match. User decision 2026-12-05:
  accepted for 5b (CLI, home use); a commit-reveal step (initiator sends H(n_i), responder sends n_r,
  initiator reveals n_i, code = H(handshake_hash || n_i || n_r) mod 10^6) is required before 5c ships pairing
  in the app.
- `sync serve` applies the initiator's strategies, `mirror-*` included: any paired device can make the serving
  device drop rows only it holds. Intended (user decision 2026-12-05); stated in the README and in
  `sync serve --help`.
- Blocking std TCP, one session per command: a CLI session is one exchange; no async runtime to carry into the
  Tauri app later. Rejected: tokio.
- `--no-mdns` and `--addr`/`--listen`: tests and networks where multicast is blocked work without discovery,
  and tests trigger no macOS "Local Network" prompt.
- Device name defaults to the hostname (CLI side); `name set` overrides it (user decision 2026-12-05).
  A hostname that peers would refuse (AC-30 rule) is replaced by "unnamed".
- Acceptance tests live under `crates/*/tests/acceptance_*.rs` (Rust integration-test layout); the gate globs
  use that path instead of `tests/acceptance*`.

## Out of scope for tests

- mDNS discovery (`advertise`, `browse`, `peer pair` / `sync with` without `--addr`): checked by hand with two
  processes on the Mac, after warning the user about the macOS "Local Network" permission prompt.
- Real phone over Wi-Fi: step 5c.
- Mode 0600 on Windows: not checked (unix only).

## Open questions

(none)
