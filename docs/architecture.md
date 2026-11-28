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
Planned for the app step (step 4), not implemented yet.
- A GUI takes an application-level lock when it opens the database.
- A second GUI finds the lock and stops with a message.
- A CLI that finds the lock switches to debug mode: read-only and verbose. This keeps
  a CLI built from newer code from migrating the database under a running GUI. Debug
  mode stays available on its own (CLI alone) through a flag.
- A CLI opened first never takes the lock and never blocks or stops a GUI: the GUI is
  the product, the CLI a tool. The CLI checks for the lock before each write, so a GUI
  started meanwhile turns it read-only from that point.
- A short busy timeout (5 s) absorbs brief SQLite lock contention in all cases.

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
4. Tauri 2 spike on one screen (shopping list) to validate the mobile UX; GUI/CLI lock.
5. Peer-to-peer sync spike.
