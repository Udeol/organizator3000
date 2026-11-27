# Architecture

Status: agreed on 2026-11-27. Replaces the implicit design of the 2025 prototype.

## Goals

- A simple, pleasant, minimalist app that reduces mental load for a household.
- Primary target: mobile, shared between household members.
- No always-on server: devices sync peer-to-peer.
- First plugs: meals, shopping, tasks.

## Overview

```
orgzr-core     SQLite storage, migrations, Plug trait, IDs, errors, cross-plug composition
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
- identifier and version;
- its SQL migrations (its own tables in the shared database);
- its sync policy: which data is shared with the household, which stays local.

Plugs do not depend on each other. Cross-plug features (e.g. "turn a meal plan into a
shopping list") live in the core, which composes plugs.

### Storage: one SQLite database owned by the core
The core opens the database, runs each plug's migrations and hands plugs access.
Library: `rusqlite` (bundled SQLite).

### Data model is sync-ready from day one
Sync is not built yet, but the data model must not block it:
- IDs are UUIDv7, never auto-increment counters (two offline devices must not collide);
- each row carries `updated_at` and the originating device ID;
- deletes are soft (tombstones), so they can propagate to other devices.

### Sync: peer-to-peer, no server
Devices discover each other (typically on the same local network, app open on both:
mobile OSes do not allow background discovery) and exchange data for the plugs whose
policy allows it. Candidate building blocks, to be re-evaluated when we get there:
an operation log or a CRDT library (Automerge, Loro) for merging, iroh for networking.

### Light data model, details optional
Meals and shopping follow how people actually cook and shop:
- an ingredient is a name with an optional free-text quantity ("3", "a bit", "500 g");
- a shopping item is a name, an optional quantity, a checked flag and an origin
  (manual or from a meal plan);
- jokers are a typed field, not a magic tag;
- a meal slot is a (weekday, meal kind) pair, not a fixed enum of 14 variants.

### Errors are typed
Each crate exposes its own error type (`thiserror`), so clients can react per error kind.

### Randomness is injected
Generators take the RNG as a parameter, so tests can use a seeded RNG and get
deterministic results.

## Roadmap

1. Cleanup: green build, remove empty crates, typed errors, `.gitignore`.
2. Core foundation: SQLite, `Plug` trait with migrations, UUIDs, sync-ready metadata.
3. Plugs: migrate mealz to SQLite and the new model; minimal shopz and taskz;
   meal plan to shopping list. Exercised through the CLI.
4. Tauri 2 spike on one screen (shopping list) to validate the mobile UX.
5. Peer-to-peer sync spike.
