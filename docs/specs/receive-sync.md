# Spec: receive-sync (version 0.1.2)

Status: scope approved (user, 2027-01-01); details decided by the architect during the night, to validate
(D-19 to D-33)

Follows `release-0.1.md` and `desktop-and-camera.md`; ids continue their numbering. The criteria it replaces are
listed under "Replaced criteria".

## Goal

1. Syncing means receiving: a device brings the changes of the others here, deletions included, and changes nothing
   on them.
2. The user chooses when: by hand (default) or automatically.
3. The app says what changed, and when each device was last received.
4. On a computer, the sidebar is made of icons.

## Non-goals

- NG-14: No always-on device or mailbox: both devices must be open (user, 2027-01-01).
- NG-15: No sync while the Android app is in the background.
- NG-16: No way to undo a received deletion.
- NG-17: No change to the file sync of the CLI (`sync export`, `sync import`), except the merge rule (IF-12).
- NG-18: No names for the changes of meals and tasks: the app has no screen for them.
- NG-19: No themes.

## Context

- Until 0.1.1 a sync is two-way: the caller sends its snapshot, both sides merge (`crates/orgzr-net/src/call.rs`,
  `serve.rs`; merge in `crates/orgzr-core/src/sync.rs`).
- Trial of 2027-01-01 on the current merge: A adds an item, B receives it, B deletes it, A receives B. The item comes
  back on A. Cause: A only knows what B received through its own answers, which no longer exist, so its old item counts
  as a fresh edit, and an edit beats a deletion.
- Same trial, random edits and receptions on three devices: 7 runs of 150 never agree. Cause: a value kept against a
  more recent write keeps its old clock, so the devices do not choose the same one. With IF-12: 0 of 150.

## Data and interfaces

### IF-12: Merge rule (core)

For a column written differently on the two sides, `Strategy::Merge` takes the most recent write: the
greatest (`ts`, device id, value). The value settles the case of a local edit whose stamp equals that of a value written
again (see below): without it, two of the random runs of AC-70 never agreed.
This is safe with clocks that drift: a local edit is always stamped after the value it replaces.

An edit beats a deletion, whichever came last: a row deleted on one side stays alive when the other side holds, in another
column, a write more recent than the deleting side's write of that same column.

`Strategy::Prefer(device)` takes that device's value for a column changed on both sides since the last reception;
otherwise it is `Merge`. Changed since the last reception: our write has a `seq` above the peer's mark for us
(`snapshot.marks[us][plug].remote_seq`, -1 without it) and does not come from the peer; the same the other way with our
mark for the peer. Conflicts are counted with this rule for both strategies.

When the side taken is not the most recent write (a row kept alive, a preferred value), it is written again with the
clock `{ ts: <ts of the other write> + 1, device: <device of the write taken> }`, no origin, and the row's `updated_at`
is at least that `ts`. Both sides of a two-way file sync compute the same clock.

A received clock whose `ts` is negative or above 2^53 makes the whole snapshot refused (`CoreError::Snapshot`), before
anything is written: near the limit of an integer, the next local edit would break the database.

`Strategy::Mirror` is unchanged: it copies the clocks of its reference and writes nothing again.

`PeerMarks.local_seq`, `Snapshot.ack` and `MergeOptions.acked_seq` are removed, as nothing reads them. The column
`_orgzr_peers.local_seq` stays, written as -1: no migration. `sync::FORMAT` becomes 2.

```rust
pub struct PlugReport { /* as before, plus */ pub changes: Vec<RowChange> }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowChange { pub table: String, pub id: Id, pub change: Change }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change { Added, Updated, Removed }
```

One entry per row that the merge changed for the user: `Added` when it is alive and was not (absent or deleted),
`Removed` when it was alive and is not, `Updated` when it stays alive and at least one value is different. Nothing for a
row deleted on both sides, or whose clocks alone changed. Exported from `orgzr_core` like `PlugReport`.

```rust
impl Core {
    /// When a snapshot of this device was last merged here, in milliseconds. None if never.
    pub fn received_at(&self, device_id: Id) -> Result<Option<i64>>; // latest `synced_at` of its plugs
    /// A setting of this device, never synced nor exported.
    pub fn setting(&self, key: &str) -> Result<Option<String>>;
    pub fn set_setting(&mut self, key: &str, value: &str) -> Result<()>;
}
impl Shopz<'_> {
    /// The name of an item, removed or not. `ItemNotFound` if it never existed.
    pub fn name(&self, id: Id) -> Result<String>;
}
```

### IF-13: Network (crate `orgzr-net`)

```rust
impl Node {
    /// Brings the peer's changes here. Nothing changes on the peer. Arguments as `sync_with` had them; the strategies
    /// apply to this device only.
    pub async fn receive_from(&self, peer: Id, addr: Option<SocketAddr>, plugs: &[&str],
                              strategies: BTreeMap<String, Strategy>) -> Result<SessionReport, NetError>;
    /// Tells the peer that there is something new to receive here. Carries no data.
    pub async fn announce(&self, peer: Id, addr: Option<SocketAddr>) -> Result<(), NetError>;
}
pub enum Event {
    Paired(TrustedPeer),
    /// This peer received our data.
    Sent(TrustedPeer),
    /// This peer says that it has something new.
    Changed(TrustedPeer),
    Failed(NetError),
}
```

`sync_with` and `Event::Synced` are removed. Wire protocol, version 3, differences with IF-3:

1. ALPN `orgzr/3`. With a 0.1.1 device, either way, the call fails with `IncompatibleProtocol`.
2. Request `{"type":"receive","device_id":"<uuid>","plugs":["<id>",...]}` (empty: all plugs; an unknown one is left out of
   the answer), answer `{"type":"snapshot","snapshot":<Snapshot>}`. The caller merges it, if its `device_id` is the
   peer's and its `format` is this version's, else `Protocol`.
3. Request `{"type":"changed","device_id":"<uuid>"}`, answer `{"type":"noted"}`.
4. Both are accepted only if the caller's proven key and `device_id` match one trusted peer, else `untrusted`.
   The serving side writes nothing to its database. `Sent` and `Changed` are reported as soon as the request is
   accepted, whatever becomes of the answer.
5. Every request is small: 64 KiB at most, compressed or not, from anyone. The whole of it must have arrived
   `hello_timeout` after the connection started, else `Failed(Timeout)`. Too large: a stranger is answered `untrusted`, a trusted peer `too_large`; the event is `Failed(MessageTooLarge)` for both.
   The limit of 64 MiB holds for the snapshot answered.

### IF-14: CLI

- `sync with <peer>` only receives, and prints `Received from <name>.` then the report as before. `-s` takes `merge`,
  `prefer-me`, `prefer-them` and `mirror-them`, which apply here only. `mirror-me`, alone or as `plug=mirror-me`, exits 1
  without connecting, with `Error: mirror-me would change nothing here: run mirror-them on the other device`.
- `sync serve` gives its data to one device, prints `Sent to <name>.`, then exits. An announcement does not end it. Its
  help no longer says that the caller's strategies apply here.

### IF-15: App commands and events

| Command | Answer |
|---|---|
| `peers`, `peer_remove(id)` | `[{ id, name, paired_at, received_at }]`, `received_at` null if never |
| `join(text)` | the same object |
| `sync_now(id)` | receives from that device, or from every one, in turn, when `id` is null or absent: `[{ id, name, status, received_at, changes }]` |
| `settings` | `{ auto_sync, sidebar_labels }`, two booleans, false at first |
| `set_settings(settings)` | the new `settings` |

- `changes`: `[{ id, name, change }]`, `change` being `added`, `updated` or `removed`, for shopping items only, in the order
  of the report. Empty when `status` is an error code. An `id` that is not a paired device gives `[]`.
- Rust: `async fn sync_now(&self, id: Option<&str>) -> Result<Vec<SyncView>, AppError>`;
  `settings(&self) -> Result<Settings, AppError>` and `set_settings(&self, Settings) -> Result<Settings, AppError>`, not
  async, with `pub struct Settings { pub auto_sync: bool, pub sidebar_labels: bool }` (serde both ways, `Debug`, `Clone`,
  `Copy`, `PartialEq`), exported by `orgzr_app_lib`.
- The page invokes `sync_now` with `{ id }` for one device and without `id` for all, and `set_settings` with
  `{ settings: { auto_sync, sidebar_labels } }`.
- Events: `data_changed` after a reception; `peer_changed { id }` when a paired device announces something
  (`AppEvent::PeerChanged { id: String }`).
- The app announces to every paired device, at the same time, 1 s after a `shop_*` command other than `shop_list`
  succeeded, or after a reception that changed at least one row of any plug.
  A reception is not announced to the device it came from, unless the same second also holds an edit or a reception from
  another one. Edits made during that second give one announcement. A device that
  cannot be reached is ignored. The announcement does not depend on the settings.

### IF-16: Page logic

`logic.js`: `state` gains `settings: { auto_sync, sidebar_labels }`, `received: [{ id, name, changes }]` and the screen
`"settings"`, whose parent is `devices`. New actions: `setSetting(name, value)`, `name` being
`"auto_sync"` or `"sidebar_labels"`; `returned()`, called when the page is
visible again.

- `synced` (full dot): at least one device is paired, and the last reception of each one since the start gave `ok`,
  without a later `peer_changed` or pairing. `version_skipped` is not `ok`. A local edit does not change it. In manual, `peer_changed` makes the dot hollow, and does
  nothing else.
- Manual: nothing is received without a press. Automatic: every device is received on `start`, on `returned()` and when
  `auto_sync` is turned on; after `peer_changed`, that device only. Never two receptions at a time: a
  device asked during one is received once after it, and a request for all covers them. Reloading the list after `data_changed` is the same in both.
- Pairing, as host or as guest, receives nothing, in both settings. It shows `pair.done`.
- After a reception, `received` has one entry per device that changed something, in the order of the pairings. Entries
  add up: a later change of the same item replaces the earlier one, except `updated` after `added`, which stays `added`.
  They are emptied by a press of sync and when Courses is left, not by an edit.
- `messages` after a press: one line per device that needs an action as before, then `sync.up_to_date` for the devices
  received without a shopping change. An automatic reception writes the same lines without `sync.up_to_date`.
  A reception replaces only the lines of the devices it received and `sync.up_to_date`: any other message stays. The
  same line is never there twice.
  An unreachable device already received gives `sync.unreachable_since`, with `params.received_at` in milliseconds.
- `peers` is read again after each reception.
- While the settings could not be loaded, `setSetting` loads them first, and changes nothing if that fails again.

```js
/** What a device changed. `detail` is null up to 3 changes: `summary` then names them all. */
export function describeChanges({ name, changes }, t); // -> { summary, detail }
/** The time (`Intl`, hour and minute on 2 digits: "18:02" in French) for the same local day as `now`, else the date, with
    at least the day of the month, and that time. */
export function when(ms, now, language);
```

`t(key, params)` gives a text, as `translate` with the language file. `describeChanges` groups in the order added, updated,
removed, with the words `ajouté`, `modifié`, `supprimé`: `Téléphone : ajouté Beurre, Lait ; supprimé Farine`. Above
3: `summary` is `Téléphone : 12 changements`, `detail` the groups without the device's name.

`shortcut` answers `"settings"` for Cmd or Ctrl + `,`.

### IF-17: Screens

**Sidebar on a computer.** 64 px wide, icons only: shopping cart (Courses) at the top; devices (Appareils), gear (Réglages) and
the sync dot at the bottom. The name is the accessible name and, with its shortcut, the tooltip: `Courses ⌘1`,
`Appareils ⌘2`, `Réglages ⌘,`; the sync button's tooltip is its state and `⌘S`. With `sidebar_labels`, 200 px and the name
next to each icon. Icons: inline SVG drawn for the app, 20 px, 1.5 px stroke in `currentColor`, no dependency. The current
section is in `--text`, the others in `--muted`.

**Réglages.** Title, then two groups of two radio buttons: `Synchronisation` (`Manuelle`, `Automatique`, with one muted line that
says what each does) and `Libellés de la barre` (`Masqués`, `Affichés`). The second is hidden in the phone layout. A choice
applies at once. On a phone, Appareils has a `Réglages` button in its header.

**Changes.** Under the messages, on every screen: one line per entry of `received`; with a `detail`, pressing the line shows or
hides it; a later reception leaves it as it was.

**Appareils.** Each device shows `Reçu : 18:02`, or `Rien reçu` if never, in place of the pairing date.

Texts (French; English in the same style): `sync.press` `Recevoir les changements`, `sync.done` `Tout est reçu. Recevoir à
nouveau`, `sync.running` `Réception…`, `sync.up_to_date` `Rien de nouveau : {names}`, `sync.unreachable_since` `{name}
injoignable. Dernière réception : {when}. Ouvrir l'application sur cet appareil et vérifier sa connexion.`

## Acceptance criteria

Merge (`crates/orgzr-core/tests/acceptance_receive.rs`; "B receives A": B merges an export of A, A is not touched)
- AC-68: given an item added on A and received by B, when B deletes it and A receives B, then it is gone on A. Same with
  the roles of A and B exchanged, and when A edited another item meanwhile.
- AC-69: given an item both hold, when A checks it and B deletes it, in either order, then once each has received the
  other, twice, both hold it, checked.
- AC-70: given 3 devices and 40 random steps on tasks (add, rename with `Taskz::update`, remove, receive from one other),
  for 50 fixed seeds, when each device then receives the two others 4 times, then the three hold the same task rows,
  deleted ones included, with the same value in every data column. Same with 2 devices.
- AC-71: given a title edited on A then on B, when A receives B with `Prefer(A)` and B receives A with `Merge`, then both
  hold A's title, and a further reception each way changes nothing.
- AC-72: when a merge adds, edits and deletes rows, then `changes` names each once with its table, id and change; a row
  deleted on both sides, and a second identical merge, give none.
- AC-73: `received_at` is None before any reception, then the time of the last one; `setting` returns what `set_setting`
  stored after the database is reopened, and no export contains it.

Network (`crates/orgzr-net/tests/acceptance_sync.rs`)
- AC-74: given two paired devices with different edits, when A receives from B, then A holds B's edits, the content of
  B is the same as before, and B gets `Sent` naming A. When B then receives from A, both converge.
- AC-75: when A receives again with no edit, then its report shows no change.
- AC-76: given a caller whose `device_id` is not the one paired with its key, then `receive` and `changed` are answered
  `untrusted`, and the event is `Failed(UntrustedPeer)`.
- AC-77: when B announces to A, then A gets `Changed` naming B, and neither database changes. To a device that is not
  running, `announce` fails with `Unreachable`.
- AC-78: given a request announced above 64 KiB, or that expands above it, from a trusted peer, then it is answered
  `too_large` and the event is `Failed(MessageTooLarge)`; from a stranger, `untrusted` with the same event. Given a
  `hello_timeout` of 300 ms and a trusted caller that sends a valid request in pieces over 1 s, then it is not served and
  the event is `Failed(Timeout)`. Given an
  answer announced above 64 MiB, or that expands above it, then the caller fails with `MessageTooLarge`.
- AC-79: when A and B receive from each other at the same time, then both calls succeed, and once each has received again
  both converge.
- AC-80: given an item added on A while it waits for B's answer, then adding returns before the reception ends, and the
  item is still there after it.
- AC-81: given a link of 400 kB/s and an `idle_timeout` of 1.5 s, when A receives 2 MB of incompressible notes, then it
  succeeds.
- AC-82: when a trusted caller sends a valid `receive` or `changed` and refuses the answer, or stays connected without
  closing, then the event arrives within 1 s.
- AC-83: given a peer that answers a snapshot of another format or of another `device_id`, then the caller fails
  with `Protocol` and its database is unchanged.
- AC-84: given a caller that speaks `orgzr/2` only, or a peer that does, then the connection fails, with
  `IncompatibleProtocol` on the side of this version when it calls.

CLI (`crates/orgzr-cli/tests/acceptance_cli.rs`)
- AC-85: given two paired databases with one item each, when `sync serve` runs on A and `sync with` on B, then B
  prints `Received from <A>.` and lists both items, A prints `Sent to <B>.` and lists its own item only.
- AC-86: when `sync with <peer> -s mirror-me`, or `-s shopz=mirror-me`, runs, then it exits 1 with the message of
  IF-14, without connecting. With `-s mirror-them`, an item that only B holds is removed on B and A is unchanged.

Backend (`crates/orgzr-app/tests/acceptance_backend.rs`)
- AC-87: given A that has received two items of B, when B adds a third one, checks one, removes the other, and A calls
  `sync_now`, then the view of B
  has `ok`, `received_at`, and the three changes with the items' names, the removed one included; B's list is the same as
  before; A gets `DataChanged`.
- AC-88: when B edits its list, then A gets `PeerChanged` with B's id within 5 s, and A's list has not changed. Ten edits
  in a row give at least one and fewer than four events within 5 s of the last one.
- AC-89: given three devices, B paired with A and C, when B receives a change from A, then C gets `PeerChanged`. Once it
  has, when B receives from A again with nothing new, then C gets no other one within 3 s of that call.
- AC-90: when `join` succeeds, then both lists are as before and `received_at` is null on both sides.
- AC-91: both settings are false on a new database; after `set_settings`, they are kept when the backend starts
  again. Given an unreadable key file, they still work.
- AC-92: `sync_now` with the id of one of two devices receives from that one only.

Page (`crates/orgzr-app/tests/acceptance_ui.test.mjs`)
- AC-93: in manual, neither `start`, nor `returned()`, nor `peer_changed`, nor a pairing invokes `sync_now`; `peer_changed`
  makes a full dot hollow.
- AC-94: in automatic, `start`, `returned()` and turning `auto_sync` on invoke `sync_now` for all when a device is paired;
  `peer_changed` invokes it for that device only; a pairing does not invoke it.
- AC-95: in automatic, given a reception running, when `peer_changed` arrives twice for the same device, then one more
  reception of that device starts after the first one ends.
- AC-96: in manual, the dot is full after every device was received, stays full after an edit, and is hollow after a failure, a
  `peer_changed` or a pairing.
- AC-97: after a reception with changes, `received` holds them; an edit keeps them; a second automatic reception adds to
  them as IF-16 says; a press of sync or leaving Courses empties them.
- AC-98: after an automatic reception there is no `sync.up_to_date` line; an unreachable device gives
  `sync.unreachable_since` with its time, or `sync.unreachable` if it was never received.
- AC-104: in automatic, given the line of an unreachable device A, when B is received after a `peer_changed`, then the line
  of A is still there; when A is received with `ok`, it goes. Given a reception that fails twice as a whole, its error is
  there once.
- AC-99: `describeChanges` names 3 changes, with a null `detail`, and counts 4 with their detail, in French and English.
- AC-100: `when` gives the time alone for the same day, the date and the time for the day before, in French and English.
- AC-101: `setSetting` sends both settings, shows the answer, and keeps the old ones with a message on an error;
  `start` loads them; `back()` from `settings` goes to `devices`; Cmd+`,` and Ctrl+`,` answer `"settings"`.
- AC-102: given two devices, when one is received and the other fails, then the changes of the first are shown and the
  line of the second too.

Files (`crates/orgzr-app/tests/acceptance_desktop.test.mjs`)
- AC-103: in `index.html`, each button of `nav#sidebar` contains an inline `<svg>`, or `.dot` for sync. Those with an icon
  have `data-i18n-aria-label`; the label of the sync button is written by `app.js`.

Found by the review
- AC-105: given a snapshot with one clock at `i64::MAX`, at 2^53 + 1 or at -1, when it is merged, then it fails with
  `CoreError::Snapshot` and the export is the same as before; at 2^53, it is merged.
- AC-106: given `sidebar_labels` stored as true and a `settings` command that fails at `start`, when
  `setSetting("auto_sync", true)` runs, then `set_settings` receives both as true; if `settings` fails again,
  `set_settings` is not invoked.
- AC-107: given a reception of A running, when a pairing with A is announced before its answer, then the dot is hollow
  after it.
- AC-108: given a database whose `_orgzr_peers.local_seq` is not -1, as 0.1.1 wrote it, when both devices receive each
  other, then a deletion made on one and an addition on the other are on both.
- AC-109: given B paired with A and C, when B receives a change from A, then C gets `PeerChanged` and A gets none within
  3 s.

Replaced criteria
- Of `release-0.1.md`: AC-9 by AC-74, AC-10 by AC-75, AC-12 by AC-76 and AC-83, AC-14 by AC-78, AC-18 by AC-79, AC-19 by
  AC-80, AC-20 by AC-71, AC-22 by AC-85, AC-29 by AC-87 and AC-88, AC-41 by IF-13 (5), AC-42 by AC-81, AC-43 by AC-82 for
  sync (unchanged for pairing), AC-45 by AC-83, AC-49 and AC-52 by AC-93 to AC-96 for what they say of the first sync and
  of the dot.
- Kept with `receive_from` instead of `sync_with`: AC-11, AC-13 (the receiving side holds the 2000 tasks), AC-15 to AC-17,
  AC-25 to AC-28, AC-32, AC-48.

## Edge cases and errors

| Case | Behaviour | AC |
|---|---|---|
| EC-20: deleted on one side, edited on the other | the item stays | AC-69 |
| EC-21: an announcement is lost | received at the next opening, return or press | AC-94 |
| EC-22: two devices in automatic | each receives the other; a reception without change announces nothing | AC-89 |
| EC-23: one device still in 0.1.1 | `error.incompatible_protocol`; both must be updated | AC-84 |
| EC-24: connection lost during a reception | nothing is merged; the next one starts again | AC-16 |
| EC-25: the database of a device is restored from a copy | not handled: its new edits may count as already known | none |

## Decisions

- D-18: sync is receiving, manual by default, and pairing only pairs (user, 2027-01-01). No device can change another, so no
  request to accept is needed. Replaces "`sync serve` applies the caller's strategies" (user, 2026-12-05).
- D-19: the most recent write wins (IF-12), instead of "what changed since the last sync". Found by the trial of the
  Context: the old rule needs both sides to merge at the same moment.
- D-20: a device announces that it changed; the other one fetches. Rejected: asking every few seconds, which wakes the
  phone's radio for nothing; sending the change itself, which is what the user does not want.
- D-21: announcements are sent whatever the setting, so that the dot of a device in manual goes hollow when there is
  something to receive.
- D-22: in automatic, coming back to the app counts as opening it: Android stops the app in the background.
- D-23: turning automatic on receives at once: that is what was just asked.
- D-24: the changes stay shown until a press of sync or until Courses is left, so that an edit does not erase them unread.
- D-25: names up to 3 changes, a count above. Checking an item counts as `updated`.
- D-26: an unreachable device says when it was last received: in a shop, this tells whether the list is fresh.
- D-27: Appareils shows the last reception instead of the pairing date, which helps nobody decide anything.
- D-28: settings in the database of the device (`_orgzr_meta`), not in the web view's storage, which the system may clear.
- D-29: Réglages sits behind Appareils on a phone, to keep three controls on Courses.
- D-30: a tablet gets the icon sidebar too; without a pointer there is no tooltip, and the setting shows the labels.
- D-31: `mirror-me` is refused rather than ignored: it would end well and do nothing.
- D-32: the icons are drawn in the page: three shapes do not justify an icon library.
- D-33: version 0.1.2, to install on both devices.
- D-34: a device is not told about its own changes coming back: its dot would go hollow with nothing to receive.
- D-35: a device removed while its reception runs is still merged, this last time: the user had asked for it.
- D-36: where 0.1.1 had kept an older value, a third device that holds the more recent one wins after the update. The
  devices agree in any case.

## Out of scope for tests

- OT-11: the look of the sidebar, Réglages and the change lines, checked by the architect on rendered screens (960 x 680 and
  390 x 844, labels shown and hidden).
- OT-12: on the release build in an emulator, paired with a real app or CLI: manual, automatic, deletion received, settings
  kept after a restart, return from the home screen.
- OT-13: the wording, to review with the user.

## Open questions

(none)
