# Architecture

Status: agreed on 2026-11-27. Replaces the implicit design of the 2025 prototype.

## Goals

- A simple, pleasant, minimalist app that reduces mental load for a household.
- Primary target: mobile, shared between household members.
- No always-on server: devices sync peer-to-peer.
- First plugs: meals, shopping, tasks; then budget.

## Overview

```
orgzr-kit      shared contract: Plug trait (manifest), IDs, versions, sync metadata, plug context
orgzr-core     runner: opens SQLite, device identity, migrations, cross-plug composition
orgzr-mealz    meal cards, meal plan generator
orgzr-shopz    shopping list
orgzr-taskz    tasks
orgzr-cli      developer tool to exercise the core (not the end-user UI)
orgzr-app      Tauri 2 app, iOS/Android (later)
orgzr-sync     peer-to-peer sync (much later)
```

## Decisions

### Headless core, multiple clients
All business logic lives in libraries. Clients (CLI, app) only call the core API.
The CLI is kept as a cheap dev harness; the real user-facing client is the Tauri app.

### Plugs are compile-time modules defined by a manifest
Each plug is a crate implementing a `Plug` trait (the manifest):
- identifier and semantic version;
- its SQL migrations (its own tables in the shared database);
- its sync policy: which tables are shared with the household, which stay local.

Plugs do not depend on each other. Cross-plug features (e.g. "turn a meal plan into a
shopping list") live in the core, which composes plugs.

Dependency graph: plugs need the contract, and the core needs the plugs, so the
contract lives in its own crate to avoid a cycle:

```
orgzr-kit  <-  orgzr-mealz / orgzr-shopz / orgzr-taskz  <-  orgzr-core  <-  clients
```

(`orgzr-core` also depends on `orgzr-kit` directly.)

Roles: the core is the runner (database lifecycle, migrations, device identity,
composition); the kit is the contract; plugs hold the business logic and own their
tables. The core does not proxy queries: plugs run their own SQL through a context
handed out by the core.

### Storage: one SQLite database owned by the core
The core opens the database, runs each plug's migrations and hands plugs access.
Library: `rusqlite` (bundled SQLite).

### Schema evolves through forward-only migrations
A migration is a numbered SQL script that moves a plug's tables from one version to the
next. The core records applied migrations and, on every open, runs the new ones in
order, each in its own transaction (a failing migration leaves the database untouched).
Migrations never go backwards: a mistake is fixed by a new migration.

Each migration declares the plug version that shipped it (`introduced_in`). The core
checks, before running anything, and the test suite enforces for every registered plug:
- statements are split by SQLite and checked one by one before they execute;
- transaction control (`BEGIN`, `COMMIT`, `END`, `ROLLBACK`, `SAVEPOINT`, `RELEASE`,
  `VACUUM`, `ATTACH`, `DETACH`) is always rejected;
- a migration introduced in a patch release is rejected;
- a migration introduced in a minor release may only add (`CREATE TABLE`,
  `CREATE [UNIQUE] INDEX`, `ALTER TABLE ... ADD`, `INSERT`);
- only a major release may drop, rename, update or delete;
- every table a migration creates must be declared, with the sync columns and `id` as
  its only primary key; foreign keys are checked before commit.

### Database newer than the app
The core records, per plug, the version that last migrated the database.
- Newer patch on disk: open normally.
- Newer minor on disk: open in compatible mode. The app uses what it knows and ignores
  the additions (safe since minor migrations are additive only); new columns take
  their defaults when the older app inserts rows. The recorded version is not
  downgraded. `Core::plugs_on_newer_schema()` lets clients suggest an update.
- Newer major on disk: refuse to open, asking for an app update.

### Concurrent access: GUI and CLI
Implemented in the core (`Core::open_app`, `Core::open_tool`).
- A GUI takes an exclusive advisory lock on `<db>.lock` for its whole lifetime (std
  file locking). The OS releases it if the process dies: no stale lock.
- A second GUI finds the lock and shows the error instead of the list.
- A CLI that finds the lock switches to debug mode: read-only SQLite connection,
  verbose output, write commands refused. It also refuses to open if a migration would
  be needed, so a CLI built from newer code never migrates under a running GUI.
  Verbose output alone is available any time with `-v`.
- A CLI opened first never takes the lock and never blocks or stops a GUI: the GUI is
  the product, the CLI a tool. The lock is checked once at open: CLI commands are
  one-shot, so a GUI started during a command is not detected (SQLite locking remains
  the last guard).
- A short busy timeout (5 s) absorbs brief SQLite lock contention in all cases.

### App (Tauri 2)
`crates/orgzr-app`: thin Tauri commands and events over `Backend`, a type without Tauri that
the tests drive. It holds the `Core` (never locked while waiting for the network) and the node,
which serves from launch to exit. Commands fail with a code, the UI translates it; every
command that changes the list returns it whole. Data rules stay in Rust; screen rules are in
`ui/logic.js` (no DOM), drawn by `ui/app.js`.
- Desktop opens the same database as the CLI (`orgzr_core::default_db_path`); mobile
  uses the app's sandboxed data directory.
- Targets validated: macOS desktop, Android emulator. iOS needs a full Xcode install.
- The UI is plain HTML/CSS/JS: no framework, no build step, texts in `ui/i18n/`. Scanning, on Android
  only: the page opens the camera (`ui/camera.js`, `ui/viewfinder.js`) and Rust reads the image
  (`reader.rs`, `rxing`), without any Google service.
- `gen/android` was generated by `cargo tauri android init`, then edited (no cloud backup): it is
  tracked. `gen/schemas` is not.

### Data model is sync-ready from day one
Sync is not built yet, but the data model must not block it:
- IDs are UUIDv7, never auto-increment counters (two offline devices must not collide);
- each row carries `updated_at` and the originating device ID;
- deletes are soft (tombstones), so they can propagate to other devices.

### Sync: peer-to-peer, no server, each device receives
Contract: `docs/specs/receive-sync.md`. To sync is to receive: a device fetches the data of another one and merges it
here. Nothing changes on the other side, so no device can modify another. By hand by default; in automatic, the app
receives when it opens, when it comes back, and when a paired device announces that it changed. Between two
receptions, each device edits offline, so merges must handle many concurrent edits.

Merge granularity is the column, so if one device renames a card while the other
toggles `joker`, both edits survive. Ingredient order is not meaningful, so concurrent
reorderings need no special care.

### Merge engine (core, `sync` module)
- **Clocks.** `_orgzr_clock` holds, per (table, row, column), the write time (row
  `updated_at`), the writing device, a local sequence number and the origin (the peer
  a merged value came from, NULL for local writes). Triggers generated by the core at
  open keep it up to date for every shared table: plugs write plain SQL. They are
  dropped before migrations (a trigger naming a column blocks `DROP COLUMN`) and
  recreated after; values without a clock get one from their row.
- **Snapshots.** A device gives a full snapshot of the chosen plugs (rows and clocks, JSON). Household data is small;
  deltas can come later.
- **The most recent write wins**, column by column: greatest (timestamp, device id, value). The rule needs nothing but
  the two writes, so devices agree whatever the order and the direction of the receptions. Marks agreed by both sides
  do not work here: a device that only gives never knows what was received.
- **Against the most recent write, write again.** When a rule keeps an older value (an edit against a deletion, a
  preferred device), the value is stamped just after the one it beats. Without this, three devices do not always agree.
- **Changed since the last reception** is only used by `prefer` and to count conflicts. It is judged by sequence numbers
  against the mark kept per (peer, plug) in `_orgzr_peers`; a value received from a peer is not a change for it.
- **Strategies, per plug**, applied by the device that receives, to itself:
  - `merge`: the rule above;
  - `prefer(device)`: same, but a column changed on both sides takes that device's value;
  - `mirror(device)`: this device becomes an exact copy, deletions included.
- **An edit beats a deletion** (merge and prefer): a row deleted on one side and edited
  on the other stays alive. A deleted card whose ingredient was edited elsewhere stays
  deleted (the card itself was not edited).
- Concurrent additions of the same thing ("milk" on both phones) give two rows: their
  ids differ. Deduplication is a UI concern, later.
- Known limit: a device whose clock is far ahead wins on the columns it touched, until they are edited again (an edit is
  always stamped after the value it replaces).

### Transport and pairing
Built (release 0.1, `orgzr-net`, used by the CLI and the app). Contract:
`docs/specs/release-0.1.md`.

- **Sync works everywhere, not only on the home Wi-Fi.** The transport is
  [iroh](https://github.com/n0-computer/iroh) (MIT/Apache): it dials a device by its public
  key, connects directly when it can and falls back to a relay. The key of a device is in
  `<db>.key`.
- **Nothing to host**, but not nothing in between: third-party servers (n0) help devices find
  each other and relay what cannot go direct. They see IP addresses, times and sizes, never the
  content (end-to-end encrypted). Their free relays are meant for development and hobby use,
  without guarantee; a self-hosted relay can replace them.
- **Pairing by invite** (QR code or text). It carries the address and public key of the device
  that shows it, and a one-time secret that expires.
- **One request, one answer** per connection, gzipped JSON, with size limits and timeouts. A
  request is at most 64 KiB; only the snapshot answered can be larger.
- Both devices must be online at the same time.

Trial of 2026-12-30 (iroh 1.7.0, throwaway program, Mac and Android emulator):
- direct: 400 kB there and back in 0.2 s once connected;
- relay only: 20 kB there and back in 0.4 to 0.8 s, 100 kB in 4 s, 400 kB not done in 18 s
  (the public relays throttle);
- hence snapshots must be compressed: 100 shopping items weigh 58 kB as JSON, 3.7 kB with
  gzip (repetitive test data, real data will compress less);
- on Android iroh needs a JNI context; `tao` (Tauri) already installs it, the app must not;
- not tried: a real phone, mobile data, a local network without internet. In the first run,
  two endpoints found no relay within 20 s; it did not happen again, cause unknown.

### Sync compatibility follows the plug's semantic version
Compared per plug, between two devices:
- same major and minor (1.1.3 vs 1.1.4): full sync;
- same major, different minor (1.1.3 vs 1.2.0): sync on common columns only;
- different major (1.1.3 vs 2.0.0): no sync for that plug.

This constrains how versions are bumped:
- patch: no schema change;
- minor: additive only (new tables, new columns with a default or nullable);
- major: anything else (renames, removals, type changes).

Consequence for the sync engine: merges must be per column, not per row, so an older
device never wipes a column it does not know about.

### Light data model, details optional
Meals and shopping follow how people actually cook and shop:
- an ingredient is a name with an optional free-text quantity ("3", "a bit", "500 g");
- a shopping item is a name, an optional quantity, a checked flag and an origin
  (manual or from a meal plan);
- jokers are a typed field, not a magic tag;
- a meal slot is a (weekday, meal kind) pair, not a fixed enum of 14 variants;
- tags and ingredients are child rows, not lists in a column, so concurrent edits on
  two devices merge row by row;
- meal ideas and weekly plans are separate features sharing the plan tables
  (`kind` = `ideas` or `weekly`); only ideas are generated so far;
- later, an ingredient quantity may get a measure: a number without unit, grams, or
  free text (today's behaviour). This is an additive change (minor version).

### Errors are typed
Each crate exposes its own error type (`thiserror`), so clients can react per error kind.

### Randomness is injected
Generators take the RNG as a parameter, so tests can use a seeded RNG and get
deterministic results.

## Roadmap

1. (done) Cleanup: green build, remove empty crates, typed errors, `.gitignore`.
2. (done) Core foundation: SQLite, `Plug` trait with migrations, UUIDs, sync-ready metadata.
3. (done) Plugs: migrate mealz to SQLite and the new model; minimal shopz and taskz;
   meal plan to shopping list. Exercised through the CLI.
4. (done) Tauri 2 spike on one screen (shopping list) to validate the mobile UX; GUI/CLI lock.
5. Peer-to-peer sync: (done) 5a merge engine and file-based CLI sync; (done) 5b local
   network transport with one-time pairing, from the CLI (replaced in release 0.1).
6. Release 0.1, macOS and Android: iroh transport, QR pairing, sync button, shopping list.
   Done when an item added on either device reaches the other, at home and on mobile data.
7. `budgetz`: a full budgeting plug that replaces Firefly III for the household, keeping only
   what is useful. Own data model, no Firefly dependency. High priority, right after 0.1;
   its spec is written while 0.1 is being tested.
   Needs stated so far (2026-12-31): stay open source, and two pillars the user misses in Firefly.
   - Rules: any combination of AND and OR, and regular expressions.
   - Forecast, as answers to real questions: "given my fixed costs, what is left to live on?",
     "at this pace, can I afford a night out this month?", "if I buy this, how long until I am
     back on my feet?".
8. Themes, low priority (user, 2026-12-31): other colour sets, a light one included. The colours
   of `docs/design.md` are CSS variables, so a theme only redefines them.
