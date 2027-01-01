//! spec: docs/specs/receive-sync.md
//! AC-68 to AC-73, AC-105 and AC-108: the merge rule when a device only receives. "B receives A": B merges an export
//! of A, and A is not touched.

use std::collections::BTreeMap;

use orgzr_core::kit::rusqlite::Connection;
use orgzr_core::kit::{Id, now_ms};
use orgzr_core::shopz::{Item, NewItem, ShopzError};
use orgzr_core::sync::{Change, RowChange, SqlValue};
use orgzr_core::taskz::{NewTask, TaskPatch};
use orgzr_core::{Core, CoreError, MergeOptions, MergeReport, Strategy};

// --- Helpers ---

fn core() -> Core {
    Core::open_in_memory().unwrap()
}

fn strategies(strategy: Strategy) -> BTreeMap<String, Strategy> {
    ["mealz", "shopz", "taskz"]
        .into_iter()
        .map(|plug| (plug.to_string(), strategy))
        .collect()
}

fn receive_with(to: &mut Core, from: &Core, strategy: Strategy) -> MergeReport {
    let snapshot = from.export(&[]).unwrap();
    let options = MergeOptions {
        strategies: strategies(strategy),
    };
    to.merge(&snapshot, &options).unwrap()
}

fn receive(to: &mut Core, from: &Core) -> MergeReport {
    receive_with(to, from, Strategy::Merge)
}

fn add(core: &mut Core, name: &str) -> Id {
    core.shopz().add(NewItem::new(name, None)).unwrap().id
}

fn items(core: &mut Core) -> Vec<Item> {
    core.shopz().list().unwrap()
}

/// `(name, checked)` of the live items, by name.
fn list(core: &mut Core) -> Vec<(String, bool)> {
    let mut list: Vec<(String, bool)> = items(core)
        .into_iter()
        .map(|i| (i.name, i.checked))
        .collect();
    list.sort();
    list
}

fn entry(name: &str, checked: bool) -> (String, bool) {
    (name.to_string(), checked)
}

// --- AC-68 ---

/// `adder` adds "milk" and "eggs", the other one receives them and deletes "milk", then `adder`
/// receives: "milk" is gone there too.
fn deletion_travels_back(adder: &mut Core, deleter: &mut Core, edit_meanwhile: bool) {
    let milk = add(adder, "milk");
    let eggs = add(adder, "eggs");
    receive(deleter, adder);
    deleter.shopz().remove(milk).unwrap();
    if edit_meanwhile {
        adder.shopz().set_checked(eggs, true).unwrap();
    }

    receive(adder, deleter);

    assert_eq!(list(adder), [entry("eggs", edit_meanwhile)]);
}

#[test]
fn ac68_a_deletion_of_a_received_item_travels_back() {
    for edit_meanwhile in [false, true] {
        let (mut a, mut b) = (core(), core());
        deletion_travels_back(&mut a, &mut b, edit_meanwhile);
        let (mut a, mut b) = (core(), core());
        deletion_travels_back(&mut b, &mut a, edit_meanwhile);
    }
}

// --- AC-69 ---

#[test]
fn ac69_an_item_checked_on_one_side_and_deleted_on_the_other_stays_checked() {
    for check_first in [true, false] {
        for a_receives_first in [true, false] {
            let (mut a, mut b) = (core(), core());
            let milk = add(&mut a, "milk");
            receive(&mut b, &a);
            if check_first {
                a.shopz().set_checked(milk, true).unwrap();
                b.shopz().remove(milk).unwrap();
            } else {
                b.shopz().remove(milk).unwrap();
                a.shopz().set_checked(milk, true).unwrap();
            }

            for _ in 0..2 {
                if a_receives_first {
                    receive(&mut a, &b);
                    receive(&mut b, &a);
                } else {
                    receive(&mut b, &a);
                    receive(&mut a, &b);
                }
            }

            let case = format!("check first {check_first}, A first {a_receives_first}");
            assert_eq!(list(&mut a), [entry("milk", true)], "A, {case}");
            assert_eq!(list(&mut b), [entry("milk", true)], "B, {case}");
        }
    }
}

// --- AC-70 ---

/// SplitMix64: the same steps for the same seed.
fn next(state: &mut u64, bound: usize) -> usize {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) % bound as u64) as usize
}

/// Every task row, deleted ones included, with its data columns.
fn task_rows(core: &Core) -> Vec<(Id, Vec<SqlValue>)> {
    let snapshot = core.export(&["taskz"]).unwrap();
    let mut rows: Vec<(Id, Vec<SqlValue>)> = snapshot
        .plugs
        .into_iter()
        .flat_map(|plug| plug.tables)
        .filter(|table| table.name == "task")
        .flat_map(|table| table.rows)
        .map(|row| (row.id, row.values))
        .collect();
    rows.sort_by_key(|(id, _)| *id);
    rows
}

fn receive_between(cores: &mut [Core], to: usize, from: usize) {
    let snapshot = cores[from].export(&[]).unwrap();
    let options = MergeOptions {
        strategies: strategies(Strategy::Merge),
    };
    cores[to].merge(&snapshot, &options).unwrap();
}

/// 40 random steps on `devices` devices; returns the cores once each has received the others.
fn random_run(seed: u64, devices: usize) -> Vec<Core> {
    let mut state = seed;
    let mut cores: Vec<Core> = (0..devices).map(|_| core()).collect();
    for step in 0..40 {
        let d = next(&mut state, devices);
        let action = next(&mut state, 4);
        let live = cores[d].taskz().list().unwrap();
        match action {
            0 => {
                let task = NewTask::new(format!("added at {step}"));
                cores[d].taskz().add(task).unwrap();
            }
            1 | 2 if !live.is_empty() => {
                let id = live[next(&mut state, live.len())].id;
                if action == 1 {
                    let patch = TaskPatch {
                        title: Some(format!("renamed at {step}")),
                        ..Default::default()
                    };
                    cores[d].taskz().update(id, patch).unwrap();
                } else {
                    cores[d].taskz().remove(id).unwrap();
                }
            }
            3 => {
                let from = (d + 1 + next(&mut state, devices - 1)) % devices;
                receive_between(&mut cores, d, from);
            }
            _ => {}
        }
    }
    for _ in 0..4 {
        for to in 0..devices {
            for from in (0..devices).filter(|from| *from != to) {
                receive_between(&mut cores, to, from);
            }
        }
    }
    cores
}

fn assert_all_seeds_converge(devices: usize) {
    let mut diverged = Vec::new();
    let mut rows = 0;
    for seed in 0..50 {
        let cores = random_run(seed, devices);
        let first = task_rows(&cores[0]);
        rows += first.len();
        if cores[1..].iter().any(|core| task_rows(core) != first) {
            diverged.push(seed);
        }
    }
    assert!(rows > 100, "control: {rows} rows");
    assert!(diverged.is_empty(), "seeds that diverge: {diverged:?}");
}

#[test]
fn ac70_three_devices_converge_after_random_steps() {
    assert_all_seeds_converge(3);
}

#[test]
fn ac70_two_devices_converge_after_random_steps() {
    assert_all_seeds_converge(2);
}

// --- AC-71 ---

fn retitle(core: &mut Core, id: Id, title: &str) {
    let patch = TaskPatch {
        title: Some(title.to_string()),
        ..Default::default()
    };
    core.taskz().update(id, patch).unwrap();
}

fn title(core: &mut Core, id: Id) -> String {
    core.taskz().get(id).unwrap().title
}

#[test]
fn ac71_a_preferred_value_wins_on_both_sides_and_stays() {
    for a_had_received_b in [false, true] {
        let (mut a, mut b) = (core(), core());
        let shared = a.taskz().add(NewTask::new("original")).unwrap().id;
        let theirs = a.taskz().add(NewTask::new("only b edits")).unwrap().id;
        receive(&mut b, &a);
        if a_had_received_b {
            receive(&mut a, &b);
        }
        retitle(&mut a, shared, "from A");
        let edited_on_a = now_ms();
        // B's edit must be the more recent one.
        while now_ms() <= edited_on_a {
            std::hint::spin_loop();
        }
        retitle(&mut b, shared, "from B");
        retitle(&mut b, theirs, "edited on B");

        let prefer_a = Strategy::Prefer(a.device_id());
        receive_with(&mut a, &b, prefer_a);
        receive(&mut b, &a);

        for core in [&mut a, &mut b] {
            assert_eq!(title(core, shared), "from A");
            // Changed on one side only: `Prefer` is `Merge` there.
            assert_eq!(title(core, theirs), "edited on B");
        }
        let (rows_a, rows_b) = (task_rows(&a), task_rows(&b));
        receive_with(&mut a, &b, prefer_a);
        receive(&mut b, &a);
        assert_eq!(task_rows(&a), rows_a);
        assert_eq!(task_rows(&b), rows_b);
    }
}

// --- AC-72 ---

fn changes(report: &MergeReport) -> Vec<(String, Id, &'static str)> {
    let mut changes: Vec<(String, Id, &'static str)> = report
        .plugs
        .iter()
        .flat_map(|plug| &plug.changes)
        .map(|RowChange { table, id, change }| {
            let change = match change {
                Change::Added => "added",
                Change::Updated => "updated",
                Change::Removed => "removed",
            };
            (table.clone(), *id, change)
        })
        .collect();
    changes.sort();
    changes
}

fn expected(rows: &[(&str, Id, &'static str)]) -> Vec<(String, Id, &'static str)> {
    let mut rows: Vec<_> = rows
        .iter()
        .map(|(table, id, change)| (table.to_string(), *id, *change))
        .collect();
    rows.sort();
    rows
}

#[test]
fn ac72_a_merge_names_each_changed_row_once() {
    let (mut a, mut b) = (core(), core());
    let edited = add(&mut a, "edited");
    let removed = add(&mut a, "removed");
    let removed_on_both = add(&mut a, "removed on both");
    let checked_on_both = add(&mut a, "checked on both");
    let renamed = a.taskz().add(NewTask::new("renamed")).unwrap().id;
    receive(&mut b, &a);

    let added = add(&mut a, "added");
    a.shopz().set_checked(edited, true).unwrap();
    a.shopz().remove(removed).unwrap();
    for core in [&mut a, &mut b] {
        core.shopz().remove(removed_on_both).unwrap();
        core.shopz().set_checked(checked_on_both, true).unwrap();
    }
    // Never seen by B and already gone: nothing changes for its user.
    let short_lived = add(&mut a, "short lived");
    a.shopz().remove(short_lived).unwrap();
    // Two columns of one row: one entry.
    let patch = TaskPatch {
        title: Some("renamed twice".to_string()),
        notes: Some(Some("with notes".to_string())),
        ..Default::default()
    };
    a.taskz().update(renamed, patch).unwrap();

    let report = receive(&mut b, &a);

    assert_eq!(
        changes(&report),
        expected(&[
            ("shopping_item", added, "added"),
            ("shopping_item", edited, "updated"),
            ("shopping_item", removed, "removed"),
            ("task", renamed, "updated"),
        ])
    );
    assert_eq!(changes(&receive(&mut b, &a)), expected(&[]));
}

#[test]
fn ac72_a_row_kept_alive_against_a_deletion_is_added() {
    let (mut a, mut b) = (core(), core());
    let milk = add(&mut a, "milk");
    receive(&mut b, &a);
    b.shopz().remove(milk).unwrap();
    a.shopz().set_checked(milk, true).unwrap();

    let report = receive(&mut b, &a);

    assert_eq!(
        changes(&report),
        expected(&[("shopping_item", milk, "added")])
    );
}

// --- AC-73 ---

#[test]
fn ac73_received_at_is_the_time_of_the_last_reception() {
    let (mut a, mut b) = (core(), core());
    add(&mut a, "milk");
    assert_eq!(b.received_at(a.device_id()).unwrap(), None);

    let mut last = 0;
    for _ in 0..2 {
        while now_ms() <= last {
            std::hint::spin_loop();
        }
        let before = now_ms();
        receive(&mut b, &a);
        let after = now_ms();
        let at = b.received_at(a.device_id()).unwrap().expect("received");
        assert!((before..=after).contains(&at), "{before} {at} {after}");
        last = after;
    }
    assert_eq!(a.received_at(b.device_id()).unwrap(), None);
    assert_eq!(b.received_at(Id::new()).unwrap(), None);
}

#[test]
fn ac73_a_setting_is_kept_on_this_device_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("orgzr.db");
    {
        let mut a = Core::open(&path).unwrap();
        assert_eq!(a.setting("zz_setting_key").unwrap(), None);
        a.set_setting("zz_setting_key", "first").unwrap();
        a.set_setting("zz_setting_key", "zz_setting_value").unwrap();
    }

    let a = Core::open(&path).unwrap();
    assert_eq!(
        a.setting("zz_setting_key").unwrap().as_deref(),
        Some("zz_setting_value")
    );

    let json = a.export(&[]).unwrap().to_json().unwrap();
    assert!(!json.contains("zz_setting"), "exported: {json}");
    let mut b = core();
    receive(&mut b, &a);
    assert_eq!(b.setting("zz_setting_key").unwrap(), None);
}

// --- IF-12 ---

#[test]
fn if12_an_item_keeps_its_name_once_removed() {
    let mut a = core();
    let milk = add(&mut a, "milk");
    assert_eq!(a.shopz().name(milk).unwrap(), "milk");
    a.shopz().remove(milk).unwrap();
    assert_eq!(a.shopz().name(milk).unwrap(), "milk");

    let unknown = a.shopz().name(Id::new());
    assert!(
        matches!(unknown, Err(ShopzError::ItemNotFound(..))),
        "{unknown:?}"
    );
}

// --- AC-105 ---

/// Merges into a new device an export of another one holding "milk", with one clock at `ts`.
/// Returns the result with the receiving device's export before and after.
fn merge_with_a_clock_at(ts: i64) -> (Result<MergeReport, CoreError>, String, String, Core) {
    let (mut a, mut b) = (core(), core());
    add(&mut a, "milk");
    add(&mut b, "bread");
    let mut snapshot = a.export(&[]).unwrap();
    let row = snapshot
        .plugs
        .iter_mut()
        .flat_map(|plug| &mut plug.tables)
        .find(|table| table.name == "shopping_item")
        .and_then(|table| table.rows.first_mut())
        .expect("control: the item");
    row.clocks[0].ts = ts;
    let before = b.export(&[]).unwrap().to_json().unwrap();
    let options = MergeOptions {
        strategies: strategies(Strategy::Merge),
    };
    let result = b.merge(&snapshot, &options);
    let after = b.export(&[]).unwrap().to_json().unwrap();
    (result, before, after, b)
}

#[test]
fn ac105_a_clock_out_of_range_refuses_the_whole_snapshot() {
    for ts in [i64::MAX, (1 << 53) + 1, -1] {
        let (result, before, after, _) = merge_with_a_clock_at(ts);

        assert!(
            matches!(result, Err(CoreError::Snapshot(_))),
            "{ts}: {result:?}"
        );
        assert_eq!(after, before, "{ts}");
    }
}

#[test]
fn ac105_a_clock_at_the_limit_is_merged() {
    let (result, _, _, mut b) = merge_with_a_clock_at(1 << 53);

    result.unwrap();
    assert_eq!(list(&mut b), [entry("bread", false), entry("milk", false)]);
}

// --- AC-108 ---

/// Writes in `_orgzr_peers.local_seq` what 0.1.1 wrote: the local sequence number.
fn as_0_1_1_left_it(path: &std::path::Path) {
    let conn = Connection::open(path).unwrap();
    let changed = conn
        .execute(
            "UPDATE _orgzr_peers SET local_seq = (SELECT MAX(seq) FROM _orgzr_clock)",
            [],
        )
        .unwrap();
    assert!(changed > 0, "control: no peer row");
    let unused: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM _orgzr_peers WHERE local_seq = -1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(unused, 0, "control");
}

#[test]
fn ac108_a_database_of_0_1_1_still_receives_deletions_and_additions() {
    for a_receives_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (path_a, path_b) = (dir.path().join("a.db"), dir.path().join("b.db"));
        let milk = {
            let mut a = Core::open(&path_a).unwrap();
            let mut b = Core::open(&path_b).unwrap();
            let milk = add(&mut a, "milk");
            receive(&mut b, &a);
            receive(&mut a, &b);
            milk
        };
        as_0_1_1_left_it(&path_a);
        as_0_1_1_left_it(&path_b);
        let mut a = Core::open(&path_a).unwrap();
        let mut b = Core::open(&path_b).unwrap();
        a.shopz().remove(milk).unwrap();
        add(&mut b, "eggs");

        if a_receives_first {
            receive(&mut a, &b);
            receive(&mut b, &a);
        } else {
            receive(&mut b, &a);
            receive(&mut a, &b);
        }

        assert_eq!(list(&mut a), [entry("eggs", false)], "{a_receives_first}");
        assert_eq!(list(&mut b), [entry("eggs", false)], "{a_receives_first}");
    }
}
