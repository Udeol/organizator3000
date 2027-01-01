use std::collections::BTreeMap;
use std::thread::sleep;
use std::time::Duration;

use orgzr_kit::rusqlite::Connection;
use orgzr_kit::{Manifest, Migration, SyncPolicy, TableSpec, Version};

use super::*;
use crate::Core;
use crate::mealz::{CardPatch, Ingredient, NewCard};
use crate::shopz::NewItem;
use crate::taskz::{NewTask, TaskPatch};

// --- Helpers ---

fn all(strategy: Strategy) -> BTreeMap<String, Strategy> {
    ["mealz", "shopz", "taskz"]
        .into_iter()
        .map(|p| (p.to_string(), strategy))
        .collect()
}

/// One full sync, as the transport will run it: both sides export first, then each
/// merges the other's snapshot with the same strategies.
fn sync_with(
    a: &mut Core,
    b: &mut Core,
    strategies: BTreeMap<String, Strategy>,
) -> (MergeReport, MergeReport) {
    let sa = a.export(&[]).unwrap();
    let sb = b.export(&[]).unwrap();
    let rb = b
        .merge(
            &sa,
            &MergeOptions {
                strategies: strategies.clone(),
            },
        )
        .unwrap();
    let ra = a.merge(&sb, &MergeOptions { strategies }).unwrap();
    (ra, rb)
}

fn sync(a: &mut Core, b: &mut Core) -> (MergeReport, MergeReport) {
    sync_with(a, b, all(Strategy::Merge))
}

/// One row as compared across devices: table, id, values, write clocks (ts, device).
type RowContent = (String, Id, Vec<SqlValue>, Vec<(i64, Id)>);

/// Comparable content of a device: values and write clocks, without local bookkeeping.
fn content(core: &Core) -> Vec<RowContent> {
    let snapshot = core.export(&[]).unwrap();
    let mut out = Vec::new();
    for plug in snapshot.plugs {
        for table in plug.tables {
            for row in table.rows {
                let clocks = row.clocks.iter().map(|c| (c.ts, c.device)).collect();
                out.push((table.name.clone(), row.id, row.values, clocks));
            }
        }
    }
    out.sort_by(|x, y| (&x.0, x.1).cmp(&(&y.0, y.1)));
    out
}

fn assert_converged(a: &Core, b: &Core) {
    assert_eq!(content(a), content(b));
}

fn total(report: &MergeReport) -> PlugReport {
    report
        .plugs
        .iter()
        .fold(PlugReport::default(), |mut acc, p| {
            acc.inserted += p.inserted;
            acc.updated += p.updated;
            acc.conflicts += p.conflicts;
            acc.resurrected += p.resurrected;
            acc.removed += p.removed;
            acc
        })
}

fn pair() -> (Core, Core) {
    (
        Core::open_in_memory().unwrap(),
        Core::open_in_memory().unwrap(),
    )
}

/// Two devices sharing one task, already synced.
fn shared_task() -> (Core, Core, Id) {
    let (mut a, mut b) = pair();
    let id = a.taskz().add(NewTask::new("call plumber")).unwrap().id;
    sync(&mut a, &mut b);
    (a, b, id)
}

fn tick() {
    // Clocks are in milliseconds: make "later" unambiguous.
    sleep(Duration::from_millis(3));
}

fn titles(core: &mut Core) -> Vec<String> {
    core.taskz()
        .list()
        .unwrap()
        .into_iter()
        .map(|t| t.title)
        .collect()
}

fn item_names(core: &mut Core) -> Vec<String> {
    let mut names: Vec<String> = core
        .shopz()
        .list()
        .unwrap()
        .into_iter()
        .map(|i| i.name)
        .collect();
    names.sort();
    names
}

// --- Basics ---

#[test]
fn fresh_devices_exchange_everything() {
    let (mut a, mut b) = pair();
    a.shopz()
        .add(NewItem::new("milk", Some("2".into())))
        .unwrap();
    b.shopz().add(NewItem::new("bread", None)).unwrap();

    let (ra, rb) = sync(&mut a, &mut b);
    assert_eq!(total(&ra).inserted, 1);
    assert_eq!(total(&rb).inserted, 1);
    assert_eq!(item_names(&mut a), ["bread", "milk"]);
    assert_eq!(item_names(&mut b), ["bread", "milk"]);
    assert_converged(&a, &b);
}

#[test]
fn second_sync_changes_nothing() {
    let (mut a, mut b) = pair();
    a.shopz().add(NewItem::new("milk", None)).unwrap();
    b.taskz().add(NewTask::new("water plants")).unwrap();
    sync(&mut a, &mut b);

    let (ra, rb) = sync(&mut a, &mut b);
    assert_eq!(total(&ra), PlugReport::default());
    assert_eq!(total(&rb), PlugReport::default());
    assert_converged(&a, &b);
}

#[test]
fn changes_to_different_columns_are_both_kept() {
    let (mut a, mut b, id) = shared_task();
    a.taskz()
        .update(
            id,
            TaskPatch {
                title: Some("call the plumber".into()),
                ..Default::default()
            },
        )
        .unwrap();
    b.taskz().set_done(id, true).unwrap();

    let (ra, rb) = sync(&mut a, &mut b);
    assert_eq!(total(&ra).conflicts + total(&rb).conflicts, 0);
    for core in [&mut a, &mut b] {
        let task = core.taskz().get(id).unwrap();
        assert_eq!(task.title, "call the plumber");
        assert!(task.done);
    }
    assert_converged(&a, &b);
}

#[test]
fn chained_syncs_keep_converging() {
    let (mut a, mut b, id) = shared_task();
    for round in 0..3 {
        tick();
        let title = format!("a{round}");
        a.taskz()
            .update(
                id,
                TaskPatch {
                    title: Some(title.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        b.taskz().set_done(id, round % 2 == 0).unwrap();
        sync(&mut a, &mut b);
        assert_converged(&a, &b);
        assert_eq!(b.taskz().get(id).unwrap().title, title);
    }
}

// --- Conflicts ---

fn rename(core: &mut Core, id: Id, title: &str) {
    core.taskz()
        .update(
            id,
            TaskPatch {
                title: Some(title.into()),
                ..Default::default()
            },
        )
        .unwrap();
}

#[test]
fn merge_takes_the_most_recent_value_on_conflict() {
    let (mut a, mut b, id) = shared_task();
    rename(&mut a, id, "from a");
    tick();
    rename(&mut b, id, "from b");

    let (ra, rb) = sync(&mut a, &mut b);
    assert_eq!(total(&ra).conflicts, 1);
    assert_eq!(total(&rb).conflicts, 1);
    assert_eq!(titles(&mut a), ["from b"]);
    assert_converged(&a, &b);
}

#[test]
fn prefer_takes_that_device_on_conflict_and_keeps_other_changes() {
    let (mut a, mut b, id) = shared_task();
    rename(&mut a, id, "from a");
    tick();
    rename(&mut b, id, "from b");
    b.taskz()
        .update(
            id,
            TaskPatch {
                notes: Some(Some("ask for a quote".into())),
                ..Default::default()
            },
        )
        .unwrap();

    let prefer_a = Strategy::Prefer(a.device_id());
    sync_with(&mut a, &mut b, all(prefer_a));
    for core in [&mut a, &mut b] {
        let task = core.taskz().get(id).unwrap();
        assert_eq!(
            task.title, "from a",
            "conflict goes to the preferred device"
        );
        assert_eq!(
            task.notes.as_deref(),
            Some("ask for a quote"),
            "other changes kept"
        );
    }
    assert_converged(&a, &b);
}

#[test]
fn value_received_from_a_peer_is_not_sent_back_as_a_change() {
    // A renames, sync: B now holds A's title. B then renames again. With "prefer A", the
    // next sync must not treat B's copy of A's title as an A-side conflict.
    let (mut a, mut b, id) = shared_task();
    let prefer_a = all(Strategy::Prefer(a.device_id()));
    rename(&mut a, id, "from a");
    sync_with(&mut a, &mut b, prefer_a.clone());
    tick();
    rename(&mut b, id, "from b later");

    let (ra, _) = sync_with(&mut a, &mut b, prefer_a);
    assert_eq!(total(&ra).conflicts, 0);
    assert_eq!(titles(&mut a), ["from b later"]);
    assert_converged(&a, &b);
}

// --- Deletions ---

#[test]
fn deletion_spreads_when_the_other_side_did_not_edit() {
    let (mut a, mut b, id) = shared_task();
    a.taskz().remove(id).unwrap();
    sync(&mut a, &mut b);
    assert!(titles(&mut b).is_empty());
    assert_converged(&a, &b);
}

#[test]
fn edit_beats_deletion() {
    for strategy in ["merge", "prefer deleter"] {
        let (mut a, mut b, id) = shared_task();
        a.taskz().remove(id).unwrap();
        tick();
        rename(&mut b, id, "still needed");
        tick();
        let strategy = match strategy {
            "merge" => Strategy::Merge,
            _ => Strategy::Prefer(a.device_id()),
        };

        let (ra, rb) = sync_with(&mut a, &mut b, all(strategy));
        assert_eq!(total(&ra).resurrected, 1);
        assert_eq!(total(&rb).resurrected, 1);
        assert_eq!(titles(&mut a), ["still needed"]);
        assert_eq!(titles(&mut b), ["still needed"]);
        assert_converged(&a, &b);
        // And it stays settled.
        let (ra, rb) = sync_with(&mut a, &mut b, all(strategy));
        assert_eq!(total(&ra), PlugReport::default());
        assert_eq!(total(&rb), PlugReport::default());
    }
}

#[test]
fn edit_beats_a_more_recent_deletion() {
    let (mut a, mut b, id) = shared_task();
    rename(&mut b, id, "still needed");
    tick();
    a.taskz().remove(id).unwrap();

    sync(&mut a, &mut b);
    assert_eq!(titles(&mut a), ["still needed"]);
    assert_eq!(titles(&mut b), ["still needed"]);
    assert_converged(&a, &b);
}

// --- Mirror ---

#[test]
fn mirror_makes_the_peer_an_exact_copy() {
    let (mut a, mut b, id) = shared_task();
    a.shopz().add(NewItem::new("milk", None)).unwrap();
    b.shopz().add(NewItem::new("candy", None)).unwrap();
    rename(&mut b, id, "renamed on b");
    let before = content(&a);

    let mirror_a = all(Strategy::Mirror(a.device_id()));
    let (ra, rb) = sync_with(&mut a, &mut b, mirror_a);
    assert_eq!(
        total(&ra),
        PlugReport::default(),
        "the reference takes nothing"
    );
    assert_eq!(content(&a), before);
    assert_eq!(total(&rb).removed, 1);
    assert_eq!(item_names(&mut b), ["milk"]);
    assert_eq!(titles(&mut b), ["call plumber"]);
}

// --- Scope and safety ---

#[test]
fn only_listed_plugs_are_merged() {
    let (mut a, mut b) = pair();
    a.shopz().add(NewItem::new("milk", None)).unwrap();
    a.taskz().add(NewTask::new("water plants")).unwrap();
    let only_shopping = BTreeMap::from([("shopz".to_string(), Strategy::Merge)]);
    sync_with(&mut a, &mut b, only_shopping);
    assert_eq!(item_names(&mut b), ["milk"]);
    assert!(titles(&mut b).is_empty());
}

#[test]
fn third_device_changes_are_relayed() {
    let (mut a, mut b) = pair();
    let mut c = Core::open_in_memory().unwrap();
    c.shopz().add(NewItem::new("from c", None)).unwrap();
    sync(&mut a, &mut c);
    sync(&mut a, &mut b);
    assert_eq!(item_names(&mut b), ["from c"]);
    sync(&mut b, &mut c);
    assert_converged(&b, &c);
}

#[test]
fn meal_cards_merge_with_their_tags_and_ingredients() {
    let (mut a, mut b) = pair();
    let card = a
        .mealz()
        .add_card(NewCard {
            tags: vec!["veggie".into()],
            ingredients: vec![
                Ingredient::new("courgette"),
                Ingredient::with_quantity("tomatoes", "3"),
            ],
            ..NewCard::new("Ratatouille")
        })
        .unwrap();
    let ideas = a.mealz().list_cards().unwrap();
    a.mealz().save_ideas(&ideas).unwrap();
    sync(&mut a, &mut b);
    assert_eq!(b.mealz().get_card(card.id).unwrap().ingredients.len(), 2);
    assert!(b.mealz().latest_plan().unwrap().is_some());

    a.mealz()
        .update_card(
            card.id,
            CardPatch {
                tags: Some(vec!["veggie".into(), "summer".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    b.mealz()
        .update_card(
            card.id,
            CardPatch {
                ingredients: Some(vec![
                    Ingredient::new("courgette"),
                    Ingredient::with_quantity("tomatoes", "4"),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
    sync(&mut a, &mut b);
    for core in [&mut a, &mut b] {
        let card = core.mealz().get_card(card.id).unwrap();
        assert_eq!(card.tags.len(), 2);
        assert_eq!(card.ingredients[1].quantity.as_deref(), Some("4"));
    }
    assert_converged(&a, &b);
}

#[test]
fn snapshot_round_trips_through_json() {
    let (mut a, mut b) = pair();
    a.shopz()
        .add(NewItem::new("milk \"2%\"", Some("1 L".into())))
        .unwrap();
    sync(&mut a, &mut b);
    let mut snapshot = a.export(&[]).unwrap();
    assert!(snapshot.marks.contains_key(&b.device_id()));
    snapshot.strategies = all(Strategy::Prefer(a.device_id()));
    let json = snapshot.to_json().unwrap();
    assert_eq!(Snapshot::from_json(&json).unwrap(), snapshot);

    let wrong = json.replacen("\"format\":2", "\"format\":99", 1);
    assert!(matches!(
        Snapshot::from_json(&wrong),
        Err(CoreError::Snapshot(_))
    ));
}

#[test]
fn own_snapshot_is_refused() {
    let mut a = Core::open_in_memory().unwrap();
    let snapshot = a.export(&[]).unwrap();
    let options = MergeOptions {
        strategies: all(Strategy::Merge),
    };
    assert!(matches!(
        a.merge(&snapshot, &options),
        Err(CoreError::Snapshot(_))
    ));
}

#[test]
fn strategy_naming_an_outsider_is_skipped() {
    let (mut a, mut b) = pair();
    a.shopz().add(NewItem::new("milk", None)).unwrap();
    let (_, rb) = sync_with(&mut a, &mut b, all(Strategy::Prefer(Id::new())));
    assert!(rb.plugs.iter().all(|p| p.skipped.is_some()));
    assert!(item_names(&mut b).is_empty());
}

// --- Versions ---

const NOTE_V1: &str = "
CREATE TABLE note (
    id TEXT PRIMARY KEY NOT NULL, updated_at INTEGER NOT NULL,
    device_id TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0,
    body TEXT NOT NULL
);";
const NOTE_PINNED: &str = "ALTER TABLE note ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;";
const NOTE_TABLES: &[TableSpec] = &[TableSpec {
    name: "note",
    sync: SyncPolicy::Shared,
}];
const M1: Migration = Migration {
    version: 1,
    introduced_in: Version::new(1, 0, 0),
    sql: NOTE_V1,
};
const M2: Migration = Migration {
    version: 2,
    introduced_in: Version::new(1, 1, 0),
    sql: NOTE_PINNED,
};
const NOTES_1_0: Manifest = Manifest {
    id: "notes",
    version: Version::new(1, 0, 0),
    migrations: &[M1],
    tables: NOTE_TABLES,
};
const NOTES_1_1: Manifest = Manifest {
    id: "notes",
    version: Version::new(1, 1, 0),
    migrations: &[M1, M2],
    tables: NOTE_TABLES,
};
const NOTES_2_0: Manifest = Manifest {
    id: "notes",
    version: Version::new(2, 0, 0),
    migrations: &[M1, M2],
    tables: NOTE_TABLES,
};

fn notes_core(manifest: &Manifest) -> Core {
    Core::init(Connection::open_in_memory().unwrap(), &[manifest]).unwrap()
}

fn add_note(core: &Core, body: &str, pinned: Option<i64>) -> Id {
    let id = Id::new();
    let (sql, has_pin) = match pinned {
        Some(_) => (
            "INSERT INTO note (id, updated_at, device_id, body, pinned) VALUES (?1, ?2, ?3, ?4, ?5)",
            true,
        ),
        None => (
            "INSERT INTO note (id, updated_at, device_id, body) VALUES (?1, ?2, ?3, ?4)",
            false,
        ),
    };
    let mut values: Vec<Value> = vec![
        Value::Text(id.to_string()),
        Value::Integer(now_ms()),
        Value::Text(core.device_id().to_string()),
        Value::Text(body.into()),
    ];
    if has_pin {
        values.push(Value::Integer(pinned.unwrap()));
    }
    core.conn.execute(sql, params_from_iter(values)).unwrap();
    id
}

fn note(core: &Core, id: Id, column: &str) -> Value {
    core.conn
        .query_row(
            &format!("SELECT {column} FROM note WHERE id = ?1"),
            [id],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn different_minor_versions_sync_their_common_columns() {
    let mut newer = notes_core(&NOTES_1_1);
    let mut older = notes_core(&NOTES_1_0);
    let id = add_note(&newer, "hello", Some(1));
    let notes = BTreeMap::from([("notes".to_string(), Strategy::Merge)]);
    sync_with(&mut newer, &mut older, notes.clone());
    assert_eq!(note(&older, id, "body"), Value::Text("hello".into()));

    tick();
    older
        .conn
        .execute(
            "UPDATE note SET body = 'edited', updated_at = ?2, device_id = ?3 WHERE id = ?1",
            params![id, now_ms(), older.device_id()],
        )
        .unwrap();
    sync_with(&mut newer, &mut older, notes);
    assert_eq!(note(&newer, id, "body"), Value::Text("edited".into()));
    assert_eq!(
        note(&newer, id, "pinned"),
        Value::Integer(1),
        "newer column kept"
    );
}

#[test]
fn different_major_versions_do_not_sync() {
    let mut a = notes_core(&NOTES_2_0);
    let mut b = notes_core(&NOTES_1_1);
    add_note(&a, "hello", Some(0));
    let notes = BTreeMap::from([("notes".to_string(), Strategy::Merge)]);
    let (ra, rb) = sync_with(&mut a, &mut b, notes);
    assert!(
        ra.plugs[0]
            .skipped
            .as_deref()
            .unwrap()
            .contains("incompatible")
    );
    assert!(rb.plugs[0].skipped.is_some());
    assert_eq!(total(&rb).inserted, 0);
}

#[test]
fn rows_written_before_sync_existed_get_clocks_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("orgzr.db");
    let id = {
        let mut core = Core::open(&path).unwrap();
        core.shopz().add(NewItem::new("milk", None)).unwrap().id
    };
    // Simulate a database from before sync: no clocks, no triggers.
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("DELETE FROM _orgzr_clock").unwrap();
    drop_triggers(&conn).unwrap();
    drop(conn);

    let core = Core::open(&path).unwrap();
    let count: i64 = core
        .conn
        .query_row(
            "SELECT COUNT(*) FROM _orgzr_clock WHERE row_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(count >= 2, "one clock per data column");
}

// --- Marks that disagree (lost replies, one-way imports, partial syncs) ---

#[test]
fn lost_reply_does_not_make_devices_diverge() {
    let (mut a, mut b, id) = shared_task();
    let sa = a.export(&[]).unwrap();
    tick();
    rename(&mut a, id, "a");
    tick();
    rename(&mut b, id, "b");
    // B imports A's file; A never receives anything from that import.
    let options = MergeOptions {
        strategies: all(Strategy::Merge),
    };
    b.merge(&sa, &options).unwrap();

    sync(&mut a, &mut b);
    assert_eq!(titles(&mut a), titles(&mut b));
    assert_converged(&a, &b);
}

#[test]
fn one_way_import_does_not_break_prefer() {
    let (mut a, mut b, id) = shared_task();
    rename(&mut b, id, "b");
    let sb = b.export(&[]).unwrap();
    let options = MergeOptions {
        strategies: all(Strategy::Merge),
    };
    a.merge(&sb, &options).unwrap();
    tick();
    rename(&mut a, id, "a");

    let prefer_b = all(Strategy::Prefer(b.device_id()));
    sync_with(&mut a, &mut b, prefer_b);
    // A had received B's title before editing it: B did not change since, so no conflict.
    assert_eq!(titles(&mut a), ["a"]);
    assert_converged(&a, &b);
}

#[test]
fn partial_sync_keeps_other_plugs_pending() {
    let (mut a, mut b, id) = shared_task();
    rename(&mut b, id, "still needed");
    tick();
    a.taskz().remove(id).unwrap();
    // Sync only shopping: tasks must still count as changed afterwards.
    sync_with(
        &mut a,
        &mut b,
        BTreeMap::from([("shopz".to_string(), Strategy::Merge)]),
    );
    sync(&mut a, &mut b);
    assert_eq!(titles(&mut a), ["still needed"]);
    assert_converged(&a, &b);
}

// --- Reception only ---

fn receive(to: &mut Core, from: &Core) -> MergeReport {
    let snapshot = from.export(&[]).unwrap();
    let options = MergeOptions {
        strategies: all(Strategy::Merge),
    };
    to.merge(&snapshot, &options).unwrap()
}

/// The clock of one column of a task.
fn task_clock(core: &Core, id: Id, column: &str) -> Clock {
    let snapshot = core.export(&["taskz"]).unwrap();
    let table = &snapshot.plugs[0].tables[0];
    let index = table.columns.iter().position(|c| c == column).unwrap();
    table.rows.iter().find(|r| r.id == id).unwrap().clocks[index]
}

#[test]
fn a_row_kept_alive_is_written_again_after_the_deletion() {
    let (mut b, mut a, id) = shared_task();
    rename(&mut a, id, "edited");
    tick();
    b.taskz().remove(id).unwrap();
    let deletion = task_clock(&b, id, "deleted");

    let report = receive(&mut a, &b);

    let kept = task_clock(&a, id, "deleted");
    // The device of the write taken: B, which created the row.
    assert_eq!((kept.ts, kept.device), (deletion.ts + 1, b.device_id()));
    assert_eq!(kept.origin, None);
    assert_eq!(total(&report).resurrected, 1);
    // Nothing changed for A's user.
    assert!(report.plugs.iter().all(|p| p.changes.is_empty()));
    assert_eq!(
        receive(&mut b, &a).plugs[2].changes[0].change,
        Change::Added
    );
}

#[test]
fn the_merge_of_a_preferred_value_outdates_the_other_write() {
    let (mut a, mut b, id) = shared_task();
    rename(&mut a, id, "a");
    tick();
    rename(&mut b, id, "b");
    let newer = task_clock(&b, id, "title");

    let snapshot = b.export(&[]).unwrap();
    let options = MergeOptions {
        strategies: all(Strategy::Prefer(a.device_id())),
    };
    let report = a.merge(&snapshot, &options).unwrap();

    // Written again here, but nothing was taken from the peer.
    assert_eq!(total(&report).updated, 0);
    let kept = task_clock(&a, id, "title");
    assert_eq!((kept.ts, kept.device), (newer.ts + 1, a.device_id()));
}

#[test]
fn settings_cannot_overwrite_the_device_identity() {
    let mut a = Core::open_in_memory().unwrap();
    a.set_setting("device_id", "spoilt").unwrap();
    let stored: String = a
        .conn
        .query_row(
            "SELECT value FROM _orgzr_meta WHERE key = 'device_id'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, a.device_id().to_string());
}

/// A device with a slow clock stamps its next edit one past what it received: the stamp a
/// merge gives to a value it writes again.
#[test]
fn two_values_under_the_same_clock_end_the_same_everywhere() {
    let (a, b, id) = shared_task();
    let mut from_a = a.export(&[]).unwrap();
    let mut from_b = a.export(&[]).unwrap();
    from_b.device_id = b.device_id();
    for (snapshot, title) in [(&mut from_a, "a"), (&mut from_b, "b")] {
        let table = &mut snapshot.plugs[2].tables[0];
        let index = table.columns.iter().position(|c| c == "title").unwrap();
        let row = table.rows.iter_mut().find(|r| r.id == id).unwrap();
        row.values[index] = SqlValue::Text(title.into());
        row.clocks[index].ts += 1;
    }
    let mut c = Core::open_in_memory().unwrap();
    let mut d = Core::open_in_memory().unwrap();
    let options = MergeOptions {
        strategies: all(Strategy::Merge),
    };
    for (core, order) in [(&mut c, [&from_a, &from_b]), (&mut d, [&from_b, &from_a])] {
        for snapshot in order {
            core.merge(snapshot, &options).unwrap();
        }
    }
    assert_eq!(titles(&mut c), ["b"]);
    assert_eq!(titles(&mut d), ["b"]);
}

#[test]
fn a_mirrored_value_keeps_the_clock_of_the_reference() {
    let (mut a, mut b, id) = shared_task();
    rename(&mut a, id, "a");
    let reference = task_clock(&a, id, "title");
    tick();
    rename(&mut b, id, "b");

    let snapshot = a.export(&[]).unwrap();
    let options = MergeOptions {
        strategies: all(Strategy::Mirror(a.device_id())),
    };
    b.merge(&snapshot, &options).unwrap();

    let copied = task_clock(&b, id, "title");
    assert_eq!((copied.ts, copied.device), (reference.ts, reference.device));
}

#[test]
fn a_value_received_from_a_peer_is_not_its_change_when_it_comes_back() {
    let (mut a, mut b, id) = shared_task();
    rename(&mut b, id, "first");
    let taken = receive(&mut a, &b);
    assert_eq!(total(&taken).updated, 1);
    assert_eq!(total(&taken).conflicts, 0);
    tick();
    rename(&mut b, id, "second");

    assert_eq!(total(&receive(&mut b, &a)).conflicts, 0);
}

#[test]
fn a_mirror_takes_the_deletion_of_a_row_edited_here() {
    let (mut a, mut b, id) = shared_task();
    b.taskz().remove(id).unwrap();
    tick();
    rename(&mut a, id, "edited");
    let snapshot = b.export(&[]).unwrap();
    let options = MergeOptions {
        strategies: all(Strategy::Mirror(b.device_id())),
    };

    let report = a.merge(&snapshot, &options).unwrap();

    assert_eq!(titles(&mut a), Vec::<String>::new());
    assert_eq!(total(&report).resurrected, 0);
}

#[test]
fn a_mirror_does_not_remove_again_a_row_already_removed() {
    let (a, mut b) = pair();
    let id = b.taskz().add(NewTask::new("mine")).unwrap().id;
    b.taskz().remove(id).unwrap();
    let snapshot = a.export(&[]).unwrap();
    let options = MergeOptions {
        strategies: all(Strategy::Mirror(a.device_id())),
    };

    let report = b.merge(&snapshot, &options).unwrap();

    assert_eq!(total(&report).removed, 0);
    assert!(report.plugs.iter().all(|p| p.changes.is_empty()));
}

#[test]
fn a_row_with_a_missing_value_is_refused() {
    let (a, mut b, _) = shared_task();
    for clocks_too in [false, true] {
        let mut snapshot = a.export(&[]).unwrap();
        let row = &mut snapshot.plugs[2].tables[0].rows[0];
        if clocks_too {
            row.clocks.pop();
        } else {
            row.values.pop();
        }
        let options = MergeOptions {
            strategies: all(Strategy::Merge),
        };
        let refused = b.merge(&snapshot, &options);
        assert!(matches!(refused, Err(CoreError::Snapshot(_))));
    }
}

#[test]
fn received_at_is_the_time_of_the_last_merge() {
    let (mut a, b) = pair();
    assert_eq!(a.received_at(b.device_id()).unwrap(), None);
    let before = orgzr_kit::now_ms();

    receive(&mut a, &b);

    let at = a.received_at(b.device_id()).unwrap().unwrap();
    assert!((before..=orgzr_kit::now_ms()).contains(&at), "{at}");
}

#[test]
fn settings_are_kept_apart() {
    let mut a = Core::open_in_memory().unwrap();
    assert_eq!(a.setting("one").unwrap(), None);
    a.set_setting("one", "1").unwrap();
    a.set_setting("two", "2").unwrap();
    a.set_setting("one", "3").unwrap();

    assert_eq!(a.setting("one").unwrap().as_deref(), Some("3"));
    assert_eq!(a.setting("two").unwrap().as_deref(), Some("2"));
}

#[test]
fn a_file_of_another_format_says_what_to_do() {
    let mut snapshot = Core::open_in_memory().unwrap().export(&[]).unwrap();
    snapshot.format = FORMAT - 1;
    let refused = Snapshot::from_json(&snapshot.to_json().unwrap()).unwrap_err();
    assert_eq!(
        refused.to_string(),
        format!(
            "invalid sync snapshot: unsupported format {} (expected {FORMAT}): update orgzr on \
             both devices, then export the file again",
            FORMAT - 1
        )
    );
}
