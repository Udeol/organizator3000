![organizator3000](logo.jpg)
# orgzr-3000

A headless, modular assistant written in Rust for organizing daily life.

`orgzr-3000` is built on the principle of separating business logic from the user interface. The core engine is a UI-agnostic library, designed to be controlled by various clients such as a Command-Line Interface (CLI) or a Terminal User Interface (TUI).

## Use Cases

`orgzr-3000` is intended to help with a variety of personal organization tasks, including but not limited to:
-   Managing daily tasks and to-do lists.
-   Planning weekly meals and generating shopping lists.
-   Tracking personal budgets and expenses.
-   Scripting and automating personal routines through the CLI.

## Features

-   **Headless Core:** All application logic is contained within the `orgzr-core` library, with no knowledge of how it is presented.
-   **Modular Architecture:** Functionality is divided into independent modules (`plugs`) that are known at compile time, ensuring a robust and maintainable codebase.
-   **Multiple Clients:** The core API is designed to be consumed by different clients. The primary client is `orgzr-cli` for direct, scriptable interaction.
-   **Local-First Data:** All data is intended to be stored locally, giving you full control and privacy. (SQLite storage is planned).

## Architecture

Design decisions and roadmap: [docs/architecture.md](docs/architecture.md).

## Usage

The CLI (`orgzr`) is a developer tool to exercise the core, not the end-user app.
Data lives in a SQLite file: `--db <path>`, else `$ORGZR_DB`, else the platform data
directory (`~/Library/Application Support/orgzr/orgzr.db` on macOS).

```bash
cargo run -p orgzr-cli -- mealz add "Ratatouille" -t veggie,summer -i "courgette, tomatoes:3" -b 3
cargo run -p orgzr-cli -- mealz list
cargo run -p orgzr-cli -- mealz ideas -n 5 --save
cargo run -p orgzr-cli -- mealz plan
cargo run -p orgzr-cli -- shop from-plan          # ingredients of the latest plan
cargo run -p orgzr-cli -- shop add milk -q "2 L"
cargo run -p orgzr-cli -- shop list
cargo run -p orgzr-cli -- task add "Call the plumber" --due 2026-12-01
cargo run -p orgzr-cli -- task list
```

IDs are shown by their last 8 characters; commands accept any unique ending (4+ chars).
Add `-v` for diagnostics.
While the app is open, the CLI runs in read-only debug mode.

Sync two databases through files:

```bash
orgzr --db a.db sync export -o a.json                       # device A
orgzr --db b.db sync import a.json --reply b.json -s merge  # device B
orgzr --db a.db sync import b.json                          # device A
```

Strategies: `merge` (default), `prefer-me`, `prefer-them`, `mirror-me`, `mirror-them`;
per plug with `-s shopz=mirror-them`.

Sync over the network (both devices need internet access). Pair once with an invite, then receive
the other device's changes with no input:

```bash
orgzr name set "Kitchen laptop"       # this device's name (defaults to the hostname)
orgzr peer invite                     # device A: prints an invite and waits for one pairing (--ttl <s>)
orgzr peer join <invite>              # device B: pairs with A (the invite works once, 5 minutes)
orgzr peer list                       # trusted devices; `peer remove <name or id end>` to forget one
orgzr sync serve                      # device A: gives its data to one device, then exits
orgzr sync with "Kitchen laptop"      # device B: receives from A (-p plugs, -s strategy)
```

The transport is [iroh](https://github.com/n0-computer/iroh): each device is known by its public
key, traffic is end-to-end encrypted, and public n0 servers help the devices find each other (they
see IP addresses, times and sizes, not the content). Anyone holding a fresh invite can pair: send
it only to the device to add. `--loopback` stays on one machine, for trials: `sync serve
--loopback` prints its address, to give to `sync with <peer> --loopback <ip:port>`.

The key of each device is `<db>.key` next to the database. A session changes the receiving device
only: run `sync with` on each side to bring both up to date. `-s` takes the same strategies as
`sync import`, except `mirror-me`. Pair only devices you trust: each can read all your data.

### App

Tauri 2, in `crates/orgzr-app`: the shopping list and pairing (by QR code or link), then receiving the
changes of the other devices. In French if the system language is French, else in English. It syncs only
while it is open.
Needs `cargo install tauri-cli --locked`; Android also needs `JAVA_HOME`, `ANDROID_HOME` and
`NDK_HOME` (see the local `.envrc`).

```bash
cd crates/orgzr-app
cargo tauri build --debug --no-bundle  # desktop binary, same database as the CLI
cargo tauri android build --debug --target aarch64 --apk
adb install -r gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk
node --test tests/*.mjs                # screen logic (ui/logic.js)
```

`scripts/release.sh` runs every test, then writes `dist/orgzr-<version>.dmg` (Apple silicon) and
`dist/orgzr-<version>.apk` (arm64). Neither is signed with a paid certificate: on another Mac, the first
launch is refused until it is allowed in System Settings, Privacy & Security.
To try a release on real devices: `docs/test-release-0.1.md`.

Type `milk:2` to add an item with a quantity; tap an item to check it. The dot receives the changes of
the other devices, deletions included, and changes nothing on them: hollow while there may be something to
receive, full once everything was received. The app names what each device changed. Settings (behind
Devices on a phone) turn on automatic receiving and, on a computer, show the names in the icon sidebar.
