# Spec: release-0.1

Status: approved (user, 2026-12-31)

Amended by `receive-sync.md` (0.1.2): sync only receives. It lists the criteria it replaces; where the two differ, it wins.

## Goal

The shopping list, shared between a Mac and an Android phone, on any network. Pair once, by QR code or by link,
then press one button to sync. This is the first version used for real by the household.

## Non-goals

- NG-1: No meals or tasks screens. They stay in the CLI; their data syncs too.
- NG-2: No sync while the app is closed or in the background. Both apps must be open.
- NG-3: No sync without internet access, even with both devices on the same Wi-Fi (D-4).
- NG-4: No iOS, Windows or Linux build. The code stays free of macOS-only parts, so that one can be added.
  No app store, no notarization, no automatic update.
- NG-5: No choice of strategy in the app: it always merges. The CLI keeps `-s`.
- NG-6: No change to the merge engine (`crates/orgzr-core/src/sync.rs`).
- NG-7: No OS keychain or Android Keystore: the key stays in a file.
- NG-8: No self-hosted relay and no relay setting.
- NG-9: The visual identity is decided in `docs/design.md`, not here. This spec fixes what the screens contain
  and do.

## Context

- The network layer of step 5b (`docs/specs/sync-network.md`) is TCP + Noise + mDNS, used by the CLI only. No
  device is paired with it, so there is nothing to migrate.
- `crates/orgzr-net/src/lib.rs`: `Identity`, `key_path`, `pair_*`, `sync_*`. `Identity::load_or_create` and
  `key_path` stay. `channel.rs` and `discovery.rs` are removed, with `snow` and `mdns-sd`.
- `crates/orgzr-core/src/lib.rs`: `export`, `merge`, `trusted_peers`, `trust_peer`, `remove_peer`,
  `device_name`, `set_device_name`, `valid_device_name`. Unchanged. `TrustedPeer.public_key` now holds the iroh
  endpoint id (Ed25519, 32 bytes).
- `crates/orgzr-cli/src/net.rs`: the network commands. `crates/orgzr-app`: shopping list screen, one
  `Mutex<Core>`.
- Transport: [iroh](https://github.com/n0-computer/iroh) 1.7. An endpoint dials another by its public key over
  QUIC; TLS proves both keys. Trial results: `docs/architecture.md`, "Transport and pairing".
- On Android, `tao` already installs the JNI context iroh needs (`ndk_glue.rs`). The app must not install it a
  second time.
- What stays from `sync-network.md`: AC-1 to AC-6 (key file, core storage), AC-24, AC-25 and AC-28 (`name`,
  `peer remove`). Every other criterion there is replaced by this spec, and its test removed or rewritten,
  `tests/hardening.rs` included. The kept tests are renamed `sn_ac_<n>_...`, so that a number always means a
  criterion of this spec.

## Lots

1. Transport: `orgzr-net` and the CLI (AC-1 to AC-25, AC-40 to AC-46, AC-53).
2. App: screens and commands (AC-26 to AC-35, AC-37 to AC-39). Starts once `docs/design.md` is approved.
3. Builds and test on the real devices (AC-36, OT-1 to OT-6).

## Data and interfaces

### IF-1: `orgzr-net`

Async, on `tokio` (iroh needs it; Tauri already runs it). The core is locked only while exporting, merging or
reading and writing peers, never while waiting for the network.

```rust
pub type SharedCore = Arc<std::sync::Mutex<Core>>;
pub use iroh::EndpointAddr;

pub enum Reach {
    /// iroh with n0's address lookup and public relays.
    Internet,
    /// 127.0.0.1 only: no relay, no lookup, no outside server. For tests and the CLI's `--loopback`.
    Loopback,
}

pub struct Options {
    pub connect_timeout: Duration, // default 15 s
    /// For the connection and the first 4 bytes; for a stranger, for its whole first message.
    pub hello_timeout: Duration,   // default 10 s
    /// Longest silence allowed afterwards, snapshots of a trusted peer included.
    pub idle_timeout: Duration,    // default 30 s
    pub invite_ttl: Duration,      // default 5 min
}

/// This device on the network. Dropping it closes every session.
pub struct Node { /* private */ }
impl Node {
    pub async fn start(core: SharedCore, id: &Identity, reach: Reach, options: Options) -> Result<Node, NetError>;
    /// Where this device can be reached now. With `Loopback`, holds `127.0.0.1:<port>` as soon as `start` returns.
    pub fn addr(&self) -> EndpointAddr;
    /// Opens pairing and returns what the QR code carries. Replaces any previous invite.
    pub async fn invite(&self) -> Result<Invite, NetError>;
    pub fn cancel_invite(&self);
    pub async fn join(&self, invite: &Invite) -> Result<TrustedPeer, NetError>;
    /// `plugs` empty means all plugs. `addr` is for `Reach::Loopback`, which looks nothing up: without it, the
    /// node uses the address of a device it paired with since it started, else fails with `Unreachable`.
    pub async fn sync_with(&self, peer: Id, addr: Option<SocketAddr>, plugs: &[&str],
                           strategies: BTreeMap<String, Strategy>) -> Result<SessionReport, NetError>;
    /// Accepts connections until the future is dropped; one task per connection. Never returns by itself.
    /// `Paired` and `Synced` are sent as soon as the change is stored, whatever becomes of the answer.
    pub async fn serve(&self, on_event: impl Fn(Event) + Send + Sync + 'static);
    /// Lets the sessions that are answering finish, at most `idle_timeout`, then closes. For the CLI, which exits
    /// once served. `serve` must still be running.
    pub async fn close(&self);
}

pub enum Event { Paired(TrustedPeer), Synced(SessionReport), Failed(NetError) }

/// `Display` writes the QR text, `FromStr` reads it.
pub struct Invite { /* addr: EndpointAddr, secret: [u8; 16], expires_at: i64 (ms) */ }
```

`Node` is `Send + Sync`, and so are its futures `Send`: `serve`, `sync_with`, `invite` and `join` can run at the
same time on one `Arc<Node>`. `Node::start` needs no network: offline, it succeeds. `Identity::generate`,
`load_or_create`, `public_key` stay; the key file holds the 32 bytes of the iroh `SecretKey`, `public_key` is the
endpoint id. `SessionReport { peer, merge }` stays.
A device without a stored name sends `unnamed`, as in 5b. With `Loopback`, both sides of a pairing remember the
address of the other. Another key than the dialled one at an address is `Unreachable`. Every refusal by the
serving side, pairing or sync, is also a `Failed` event there.

An invite expires after `invite_ttl` of either clock: the system one or the monotonic one, which stops while the
device sleeps. The core is not locked while packing or unpacking a message, except the answer of the serving side,
packed before the merge so that a failure leaves the database unchanged.

Limits against a hostile caller: one bidirectional stream per connection, no unidirectional one, a receive window
of 1.25 MB per connection, 16 connections served at once, the next ones refused. Send window of 256 kB, so that
`idle_timeout` measures real progress on a slow link.

`NetError` keeps `Io`, `Timeout`, `KeyFile`, `UntrustedPeer`, `MessageTooLarge`, `Protocol`, `Remote`, `Core`.
It gains `Unreachable` (no connection within `connect_timeout`), `InvalidInvite` (text that is not an invite),
`InviteRefused` (wrong, used, expired or cancelled), `OwnInvite` (this device's own invite) and
`UnknownPeer(Id)`. It loses `Handshake`, `PairingRejected` and `WrongMode`. `IncompatibleProtocol` keeps no
number.

### IF-2: Invite text

`orgzr1:` followed by the base64url (no padding) of the JSON
`{"addr":<EndpointAddr as iroh serializes it>,"secret":"<32 hex digits>"}`. The secret is 16 random bytes from
the OS. The expiry is checked by the inviting device, so it is not in the text.

### IF-3: Wire protocol (version 2)

1. ALPN `orgzr/2`. A device that does not speak it makes the connection fail with `IncompatibleProtocol`.
2. The calling side opens one bidirectional stream. One request, one answer, then the caller closes.
3. A message is a 4-byte big-endian length, then that many bytes: the gzip of a JSON object. A first message
   above 64 KiB from a key that is not a trusted peer, a length above 64 MiB, or more than 64 MiB once
   decompressed is refused with `MessageTooLarge`. The 64 KiB limit also holds for both sizes; the
   stranger is answered `untrusted`, as it may be a device that was removed (EC-4). Decompression
   stops at the limit.
4. Messages (`type` field, snake_case):
   - request `{"type":"pair","secret":"<hex>","device_id":"<uuid>","name":"<name>"}`,
     answer `{"type":"paired","device_id":"<uuid>","name":"<name>"}`;
   - request `{"type":"sync","device_id":"<uuid>","snapshot":<Snapshot>}`, answer
     `{"type":"synced","snapshot":<Snapshot>}`;
   - answer `{"type":"error","reason":"untrusted"|"invite"|"protocol"|"too_large"|"internal"}`.
     The caller returns, in that order: `UntrustedPeer`, `InviteRefused`, `Protocol`, `MessageTooLarge`, `Remote`.
5. Pairing: the caller dials the key in the invite, so it knows whom it talks to before it sends the secret.
   The inviter compares the secret in constant time, consumes the invite, stores the caller with the key proven
   by TLS, then answers. The caller stores the inviter on `paired`. A wrong secret does not consume the invite.
   A `device_id` equal to this device's own (a copied database) is refused with `protocol` by both sides, and does
   not consume the invite.
6. A snapshot whose `format` is not this version's is refused with `protocol` by both sides, before any merge.
7. Sync: the caller dials the stored key of the peer and sends its snapshot. The serving side accepts it only
   if the caller's proven key and `device_id` match one trusted peer, and if the snapshot's `device_id` is that
   peer's. It then exports the same plugs with `ack` and `strategies` set as in 5b, answers, and merges. The
   caller merges the answer.
8. The side that sends last waits for the other to close, at most `idle_timeout`.

### IF-4: CLI

```
orgzr peer invite [--ttl <seconds>] [--loopback]    # prints the invite text, waits for one pairing
orgzr peer join <invite> [--loopback]
orgzr sync serve [--loopback]                       # serves one sync, then exits
orgzr sync with <peer> [--loopback <ip:port>] [-p plugs] [-s strategy]...
```

`peer listen`, `peer pair`, `--listen`, `--addr` and `--no-mdns` are removed. With `--loopback`, `sync serve`
prints `Listening on <ip:port>`. `Paired with <name>.` and `Synced with <name>.` stay as they are. All four are
write commands. `peer join` with a text that is not an invite prints `Error: not an orgzr invite`. `peer invite`
exits 1 with `Error: the invite has expired` once it has (default 300 s). A failed
connection from a stranger is printed on stderr and the command keeps waiting.

### IF-5: App screens

Texts in French and English (D-6): `ui/i18n/fr.json` and `ui/i18n/en.json`, same keys. The app follows the
system language: French if it is French, else English. No setting. Dates and numbers follow the same language.
Rust returns error codes, never sentences. The texts below are the French ones.

**Courses** (opening screen): the list as today (add, check, remove, clear checked, add from the plan), plus a
sync button and an access to Appareils. The sync button shows one of:

| State | Text |
|---|---|
| no paired device | button opens Appareils |
| running | `Synchronisation…`, button disabled, list still usable |
| all reached | `À jour avec <noms>` |
| a device refused (it removed this one) | `<nom> ne reconnaît plus cet appareil. Le retirer ici, puis appairer à nouveau.` |
| any other error | `<nom> : ` then the message of the error code |
| some not reached | `<nom> injoignable. Ouvrir l'application sur cet appareil et vérifier sa connexion.` |
| a plug skipped for its version | `Versions différentes : mettre à jour l'application sur les deux appareils.` |

One line per device that needs an action (a single one for all the versions that differ), in the order of the
pairing dates; then, if any, one line `À jour avec <noms>` for the others, names separated by commas.
A device with a plug skipped for its version counts among those that need an action.

**Appareils**: this device's name (editable), the paired devices (name, pairing date, remove with a
confirmation), and two ways to pair:
- `Ajouter un appareil` opens the QR code screen;
- `Rejoindre un appareil` opens the camera on Android, with `Coller un lien` below; on a computer, only the
  field to paste the link.

**QR code**: the code, `Copier le lien` (the same invite text), the time left, `Annuler`. Closing the screen
cancels the invite. Once paired, both devices show `Appairé avec <nom>` and run a first sync, started by the
device that joined.

Default device name: the hostname on macOS (5b rule), `Téléphone Android` on Android.

### IF-6: App commands and events

| Command | Answer |
|---|---|
| `peers` | `[{ id, name, paired_at }]`, oldest pairing first |
| `peer_remove(id)` | the new `peers` |
| `device` | `{ name, sync_error }`: `sync_error` is null, or the code that says why sync is off |
| `set_device_name(name)` | the new `device` |
| `invite_start` | `{ svg, text, expires_at }` |
| `invite_cancel` | nothing |
| `join(text)` | `{ id, name, paired_at }` |
| `sync_now` | `[{ id, name, status }]`, `status` being `ok`, `version_skipped` or an error code |

Dates are milliseconds since 1970. Events: `paired { name }`, and `data_changed` after any merge, which makes the
open screen reload its list. `sync_now` calls the peers one after the other. The app serves from launch to exit.

A command fails with `{ code }`. `orgzr_app_lib::error_code(&NetError) -> &'static str` gives the variant's name in
snake_case (`key_file`, `invite_refused`...). The other codes: `database`, `invalid_name`, `invalid_id`, `no_plan`.
The key file error comes from `device`; `invite_start`, `join` and `sync_now` then fail with the same code.

The commands are thin: all of them, shopping ones included, call one method of the same name on a public type
without any Tauri type, which the Rust tests drive:

```rust
pub enum AppEvent { Paired { name: String }, DataChanged }
impl Backend {
    /// Fails only if the database cannot be opened. An unreadable key file turns sync off, nothing else.
    pub async fn start(db: &Path, default_name: &str, reach: Reach, options: Options,
                       on_event: impl Fn(AppEvent) + Send + Sync + 'static) -> Result<Backend, AppError>;
}
/// `code()` gives the code above.
pub struct AppError { /* private */ }
```

The screen logic is in `ui/logic.js`, an ES module that never touches the DOM; `ui/app.js` draws its state.

```js
export function pickLanguage(tag);                      // "fr" or "en"
export function translate(texts, key, params);          // "{name}" in a text is replaced by params.name
export function createApp({ invoke, listen, confirm }); // confirm(key, params) -> Promise<boolean>
// app.state: { screen: "list"|"devices"|"invite"|"join", items, peers, device, invite, syncing,
//              synced, joining, messages: [{ key, params }] }
// app.onChange(callback); all actions are async: start, pressSync, add(text), check(id, checked), remove(id),
// clearChecked, addFromPlan, back, open(screen), removePeer(id), setName(name), join(text)
```

A message about one device has its name in `params.name`; for an `error.<code>` key, `app.js` then writes
`<name> : ` before the text. A command refused by `invoke` rejects with `{ code }`. After `join`, `logic.js` starts
the first sync.

Text keys: `error.<code>` for each code. The UI names its keys only as literals: `t("key")`, `key: "key"` in
`logic.js` and `data-i18n="key"` in `index.html`; `error.` plus a code is the only computed key.

QR code drawn by the `qrcode` crate as SVG. Scanning by `tauri-plugin-barcode-scanner`, compiled and allowed on
mobile only.
(Replaced: see `docs/specs/desktop-and-camera.md`, IF-8 and IF-9.)

### IF-7: Builds

`scripts/release.sh` runs the tests, then writes to `dist/` (git-ignored): `orgzr-0.1.0.dmg` (Apple silicon,
ad hoc signature) and `orgzr-0.1.0.apk` (arm64, release build, signed with `~/.android/debug.keystore`).
`gen/android` becomes tracked in git, as its manifest is now edited: `android:allowBackup="false"`, so that the
key and the database never go to a cloud backup. `Info.plist` gets `NSLocalNetworkUsageDescription`.

## Acceptance criteria

Lot 1 tests use `Reach::Loopback` and two databases in a temporary directory: no internet, no system prompt.
"Converge" and "database unchanged" are defined as in `sync-network.md`.

Pairing (`crates/orgzr-net/tests/acceptance_pairing.rs`)
- AC-1: given A serving with an open invite, when B joins with `invite.to_string().parse()`, then each side's
  `trusted_peers()` holds the other with its name, device id and public key, and A gets `Event::Paired`.
- AC-2: given an invite already used by B, when C joins with it, then C fails with `InviteRefused` and A trusts
  only B.
- AC-3: given an `invite_ttl` of 200 ms, when B joins after 400 ms, then it fails with `InviteRefused` and
  neither side trusts the other. Same result after `cancel_invite`, and with the first of two successive
  invites.
- AC-4: given an open invite, when a caller sends a wrong secret, then it is refused, and B can still join with
  the right one.
- AC-5: given the texts `""`, `"hello"`, `"orgzr1:"`, `"orgzr1:@@"` and an invite cut by 10 characters, when
  parsed, then each gives `InvalidInvite`.
- AC-6: when A joins its own invite, then it fails with `OwnInvite` and trusts nobody.
- AC-7: given an open invite, when a caller sends an empty or 64-byte name with the right secret, then it is
  refused with `Protocol`, A stores nothing, and the invite is still usable.
- AC-8: given A and B paired, when they pair again after B's key file was replaced, then A holds one entry for
  B, with the new key.

Sync (`crates/orgzr-net/tests/acceptance_sync.rs`)
- AC-9: given two paired devices with different edits on shopping and tasks, when one calls `sync_with`, then
  both converge and each side reports the rows it received.
- AC-10: when they sync again with no edit, then both reports show no change.
- AC-11: given a device A does not trust, when it calls `sync_with` on A, then it fails with `UntrustedPeer`
  and A's database is unchanged. Same result with a copy of B's database and another
  key, and with 200 shopping items on the caller's side.
- AC-12: given a trusted caller whose snapshot carries another `device_id`, then A answers `protocol` and its
  database is unchanged.
- AC-13: given 2000 tasks with 1 kB notes on one side, when they sync, then both converge.
- AC-14: given an announced length above 64 MiB, or a gzip body that expands above 64 MiB, then A refuses with
  `MessageTooLarge` (`Failed` event on A, `too_large` for the caller) and its database is unchanged. Given an
  untrusted caller, the limit is 64 KiB: same event on A, but the caller fails with `UntrustedPeer`.
- AC-15: given a `hello_timeout` of 200 ms and a caller that sends nothing, or one byte every 150 ms, then A
  reports `Failed(Timeout)` within 2 s. Meanwhile B can sync with A.
- AC-16: given an `idle_timeout` of 200 ms and a serving side that stops after receiving the request, then
  `sync_with` fails with `Timeout` within 2 s and the caller's database is unchanged.
- AC-17: given a peer that is not running, and a `connect_timeout` of 500 ms, then `sync_with` fails with
  `Unreachable` within 2 s.
- AC-18: given two paired devices that call `sync_with` on each other at the same time, then both calls succeed
  and both converge after at most one more sync.
- AC-19: given an item added on the caller's side once the other device has received the whole request and not
  answered yet, then adding returns
  before the session ends, and the item reaches the other device at the next sync.
- AC-20: given a task title edited on both sides, when the caller syncs with `Prefer(<caller id>)`, then both
  hold the caller's title, even when the other edit is more recent.

- AC-40: given an open invite, when a caller with the right secret gives A's own `device_id`, then it is refused
  with `Protocol`, A stores nothing, and the invite is still usable. Same for a joiner answered its own id.
- AC-41: given a `hello_timeout` of 300 ms, when a trusted caller sends a valid request in pieces over 1 s, then it
  is served.
- AC-42: given a link of 400 kB/s and an `idle_timeout` of 1.5 s, when two devices sync 2 MB of incompressible
  notes, in either direction, then both converge.
- AC-43: when a caller sends a valid pair request, or a valid sync request, and refuses the answer, then A still
  gets `Paired`, or `Synced`. When it stays connected without closing, A gets it within 1 s.
- AC-44: given a connected stranger, when it opens a second stream, or a unidirectional one, then it does not get
  it.
- AC-45: given a trusted peer whose snapshot has `format` 2, as caller or as serving side, then the other fails
  with `Protocol` and its database is unchanged.

CLI (`crates/orgzr-cli/tests/acceptance_cli.rs`)
- AC-21: when `peer invite --loopback` runs and `peer join <printed text> --loopback` runs on another database,
  then both exit 0 with `Paired with <name>.` and `peer list` shows the other on each.
- AC-22: given that pairing and one `shop add` on each side, when `sync serve --loopback` and
  `sync with <name> --loopback <printed address>` run, then both exit 0 with `Synced with`, and `shop list`
  prints the same items on both.
- AC-23: when `peer join hello` runs, then it exits 1 with `Error: not an orgzr invite`.
- AC-24: given the app lock held on the database, when `peer invite`, `peer join`, `sync serve` or `sync with`
  runs, then it exits 1 with `this command writes; close the app first`.
- AC-25: when `sync with <peer> -p nosuchplug` runs, then it exits 1 with `unknown plug: nosuchplug` without
  connecting.

- AC-46: when `peer invite --ttl 1 --loopback` runs and nobody joins, then it exits 1 with
  `Error: the invite has expired` within 5 s.

App (`crates/orgzr-app/tests/acceptance_ui.test.mjs`, run with `node --test`, no npm dependency, with a fake
`invoke`; `crates/orgzr-app/tests/acceptance_backend.rs`, with `Reach::Loopback`)
- AC-26: given no paired device, when the sync button is pressed, then Appareils opens and nothing is sent.
- AC-27: given one reachable and one unreachable device, when syncing, then the first one's data is merged and
  the message names the second one.
- AC-28: given a sync running, then the button is disabled and an item can be added and checked.
- AC-29: given the list open on A, when B syncs with A, then A's list shows B's items without any action on A.
- AC-30: when `invite_start` runs, then it returns an SVG, the invite text and an expiry 5 min ahead; when the QR
  screen closes, then joining with that invite is refused.
- AC-31: when `join` receives any other text, scanned or pasted, then the message is
  `Ce code ne vient pas d'orgzr.` and nothing is stored. Spaces and line breaks around a valid text are ignored.
- AC-32: when a device is removed, then it leaves the list after a confirmation, and its next sync is refused.
- AC-33: when the device name is set to an empty or 64-byte text, then a message says why and the old
  name stays.
- AC-34: given an unreadable key file, when the app starts, then the shopping list works and Appareils says
  that sync is off and why.
- AC-35: every `NetError` variant has a message in both languages, and none shows the Rust text.
- AC-37: `fr.json` and `en.json` have the same keys, none empty, and every key used by the UI exists.
- AC-38: given a system language of `fr-FR`, `fr-CA`, `en-US` and `de-DE`, then the app shows French, French,
  English and English.
- AC-39: given two devices, when one copies its link and the other pastes it, then they are paired as by QR code.
- AC-47: when a command names an item that no longer exists, then it fails with `invalid_id` and the list is
  reloaded.
- AC-48: given a trusted peer whose snapshot has an item with an unknown `source` and a `source_ref` that is not an
  id, or a `checked` that is not a boolean, when it is merged, then the list still opens and that item can be
  removed.
- AC-49: given a join in progress, when the user leaves the screen and the join then succeeds, then the screen shown
  stays, the pairing is announced there and the first sync runs. An invite opened meanwhile stays valid.
- AC-50: given an `invite_start` still running, when the QR code screen is closed and opened again, then the next
  `invite_start` is sent only once the first has answered and its invite is cancelled.
- AC-51: given two list commands sent one after the other, then the second is sent only once the first has
  answered, reloads after `data_changed` included.
- AC-52: given a sync running, when another device is paired, then the pairing message stays and the dot does not
  say "up to date" at the end of that sync.
- AC-53: given a stranger that was refused, when it stays connected, then the server drops it within 2 s.
- AC-54: `back()` on `createApp` goes to the parent screen (invite and join to Appareils, Appareils to Courses) and
  answers true; on Courses it answers false and does nothing.
- AC-55: when several devices have another version, then `Versions différentes…` is shown once.

Builds (checked by hand after the build, not in the test suite, since the script runs the suite)
- AC-36: when `scripts/release.sh` runs on this Mac, then `dist/` holds the `.dmg` and the `.apk`, `apksigner
  verify` accepts the APK, and its merged manifest has `allowBackup="false"`.

## Edge cases and errors

| Case | Behaviour | AC |
|---|---|---|
| EC-1: invite reused, expired or cancelled | refused, nothing stored | AC-2, AC-3 |
| EC-2: another app's QR code | refused before any connection | AC-5, AC-31 |
| EC-3: `paired` answer lost | the inviter trusts the caller, not the reverse; pairing again repairs it | AC-8 |
| EC-4: one device removed the other | sync refused; the message proposes to pair again | AC-11, AC-32 |
| EC-5: connection lost before the answer | caller unchanged; the next sync converges (5a guarantee) | AC-16 |
| EC-6: both press the button together | both succeed | AC-18 |
| EC-7: edit during a sync | kept, sent at the next one | AC-19 |
| EC-8: stranger connects and stalls | dropped, others are still served | AC-15 |
| EC-9: camera permission refused | message says where to allow it in Android settings | OT-2 |
| EC-10: Local Network refused on macOS | sync still works through a relay, more slowly | OT-3 |
| EC-12: Android back button | parent screen; leaves the app from Courses | AC-54 |
| EC-11: phone changes network, or the app returns from the background | next sync works without a restart | OT-4 |

## Decisions

- D-1: iroh replaces TCP, Noise and mDNS (user, 2026-12-30: sync must work everywhere). Rejected: keeping both,
  two transports to maintain for one need.
- D-2: n0's public lookup and relays. They see IP addresses, times and sizes, not the content. Free, hobby use,
  no guarantee. A self-hosted relay can replace them later without changing the protocol. Two devices behind
  home routers cannot reliably find each other without some server. Bramble has some too: its own meeting server
  (`relay.bramble.sh`, a Nostr relay) and Cloudflare's relays. Rejected: running ours now, for two devices.
- D-3: whoever has the QR code or the link is paired, without a second confirmation (user, 2026-12-31). It lasts
  5 minutes, works once, and the paired device's name appears at once. Rejected: comparing a 6-digit code (one
  more step, and the 5b code can be ground by an attacker).
- D-4: internet needed on both sides in 0.1 (user, 2026-12-31). Local discovery on Android needs a multicast
  lock and one more dependency. To reconsider if it is missed in real use.
- D-5: snapshots are compressed, not turned into deltas. Relay trial: 100 kB took 4 s; 100 items are 3.7 kB
  compressed. Deltas wait for a measured need, probably with budgetz.
- D-6: French and English from the start (user, 2026-12-31). Two JSON files and one lookup function, no i18n
  library: the app has a few dozen short texts.
- D-7: APK signed with this Mac's Android debug key: no password to manage. If the key is lost, the app must be
  reinstalled, and a sync with the Mac brings the data back. A real key comes before giving the app to others.
- D-8: any device can invite and any device can join. A phone scans; a computer pastes the link, sent by any
  means (AirDrop, message, mail). Whoever intercepts it within 5 minutes and uses it first would be paired, but
  shows up by name on the inviting screen, and the real device is then refused. Rejected for 0.1: a short code
  to type, which needs a password-authenticated exchange (Bramble does it with CPace); a webcam scanner.
- D-9: leaving the join screen does not undo a pairing that succeeds: the other device has already stored this one.
  It is announced, and can be removed in Appareils.

## Out of scope for tests

Checked by hand on the user's Mac and phone, with the steps written in the lot 3 report.

- OT-1: the success criterion. An item added on each device reaches the other, on Wi-Fi, then with the phone on
  mobile data.
- OT-2: scanning with the camera, and refusing the camera permission.
- OT-3: the macOS Local Network prompt, accepted and refused. The user is warned before the first launch.
- OT-4: sync after switching from Wi-Fi to mobile data, and after 10 minutes in the background.
- OT-5: installing the `.apk` over a previous one keeps the data.
- OT-8: on Android, the keyboard does not cover the add field; the back button; leaving the camera within a second
  turns it off; a real QR code (it lists every address of the Mac, so it is dense) is read at once.
- OT-7: the language on macOS and Android: the web view may not report the system language as is.
- OT-6: the look of the screens, against `docs/design.md`.

## Open questions

(none)
