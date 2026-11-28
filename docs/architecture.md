# Architecture

Status: agreed on 2026-11-27. Replaces the implicit design of the 2025 prototype.

## Goals

- A simple, pleasant, minimalist app that reduces mental load for a household.
- Primary target: mobile, shared between household members.
- No always-on server: devices sync peer-to-peer.
- First plugs: meals, shopping, tasks.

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
`crates/orgzr-app`: thin Tauri commands over a `Core` held in a mutex; every mutating
command returns the whole list and the UI re-renders it. All logic stays in Rust.
- Desktop opens the same database as the CLI (`orgzr_core::default_db_path`); mobile
  uses the app's sandboxed data directory.
- Targets validated: macOS desktop, Android emulator. iOS needs a full Xcode install.
- The spike UI is plain HTML/CSS/JS with no build step. The final UI should avoid
  hand-written JS: candidates are Rust-to-WASM frameworks (Leptos inside Tauri, or
  Dioxus), to decide when a second screen comes.
- `gen/` (Android project) is generated by `cargo tauri android init` and not tracked.

### Data model is sync-ready from day one
Sync is not built yet, but the data model must not block it:
- IDs are UUIDv7, never auto-increment counters (two offline devices must not collide);
- each row carries `updated_at` and the originating device ID;
- deletes are soft (tombstones), so they can propagate to other devices.

### Sync: peer-to-peer, no server, on demand
Sync is a deliberate snapshot reconciliation, not a continuous stream: household
members decide to reconcile some plugs (typically meals and shopping) and press a
button on both devices. Between two syncs, each device edits offline, so merges must
handle many concurrent edits.

Merge granularity is the column: the kit will maintain a per-column clock table
(table, row id, column, `updated_at`, device id), so if one device renames a card
while the other toggles `joker`, both edits survive. Adding it is additive (minor
version) and is part of the sync work.

Ingredient order is not meaningful, so concurrent reorderings need no special care
(last writer wins on `position`).

Devices discover each other (typically on the same local network, app open on both:
mobile OSes do not allow background discovery) and exchange data for the plugs whose
policy allows it. Candidate building blocks, to be re-evaluated when we get there:
an operation log or a CRDT library (Automerge, Loro) for merging, iroh for networking.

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
5. Peer-to-peer sync spike.
