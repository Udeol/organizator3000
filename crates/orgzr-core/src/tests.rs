use orgzr_kit::rusqlite::{Connection, params};
use orgzr_kit::{Manifest, Migration, SyncPolicy, TableSpec, Version};

use super::*;

// --- Fixtures ---

const NOTE_TABLE: &str = "
CREATE TABLE note (
    id         TEXT PRIMARY KEY NOT NULL,
    updated_at INTEGER NOT NULL,
    device_id  TEXT NOT NULL,
    deleted    INTEGER NOT NULL DEFAULT 0,
    body       TEXT NOT NULL
);";

const NOTE_TABLES: &[TableSpec] = &[TableSpec {
    name: "note",
    sync: SyncPolicy::Shared,
}];

const V1_0_0: Version = Version::new(1, 0, 0);
const V1_1_0: Version = Version::new(1, 1, 0);

const M1_NOTE: Migration = Migration {
    version: 1,
    introduced_in: V1_0_0,
    sql: NOTE_TABLE,
};

const M2_PINNED: Migration = Migration {
    version: 2,
    introduced_in: V1_1_0,
    sql: "ALTER TABLE note ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;",
};

const NOTES_V1: Manifest = Manifest {
    id: "notes",
    version: V1_0_0,
    migrations: &[M1_NOTE],
    tables: NOTE_TABLES,
};

const NOTES_V1_1: Manifest = Manifest {
    id: "notes",
    version: V1_1_0,
    migrations: &[M1_NOTE, M2_PINNED],
    tables: NOTE_TABLES,
};

/// Manifest built at runtime. Leaking is fine in tests: manifests need `'static` data.
fn manifest(
    id: &'static str,
    version: Version,
    migrations: &[(Version, &str)],
    tables: &'static [TableSpec],
) -> Manifest {
    let migrations: Vec<Migration> = migrations
        .iter()
        .enumerate()
        .map(|(i, (introduced_in, sql))| Migration {
            version: i as u32 + 1,
            introduced_in: *introduced_in,
            sql: sql.to_string().leak(),
        })
        .collect();
    Manifest {
        id,
        version,
        migrations: migrations.leak(),
        tables,
    }
}

/// One migration introduced in 1.0.0 (a major release: anything allowed).
fn single(id: &'static str, sql: &str, tables: &'static [TableSpec]) -> Manifest {
    manifest(id, V1_0_0, &[(V1_0_0, sql)], tables)
}

fn temp_db() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("orgzr.db");
    (dir, path)
}

fn open_with(path: &std::path::Path, plugs: &[&Manifest]) -> Result<Core> {
    Core::init(Connection::open(path).unwrap(), plugs)
}

fn open_err(plugs: &[&Manifest]) -> CoreError {
    Core::init(Connection::open_in_memory().unwrap(), plugs)
        .err()
        .unwrap()
}

fn applied_migrations(core: &Core, plug: &str) -> Vec<u32> {
    let mut stmt = core
        .conn
        .prepare("SELECT version FROM _orgzr_migrations WHERE plug = ?1 ORDER BY version")
        .unwrap();
    stmt.query_map([plug], |row| row.get(0))
        .unwrap()
        .map(|v| v.unwrap())
        .collect()
}

fn stored_version(core: &Core, plug: &str) -> Version {
    core.conn
        .query_row(
            "SELECT major, minor, patch FROM _orgzr_plugs WHERE plug = ?1",
            [plug],
            |row| Ok(Version::new(row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

fn table_exists(core: &Core, name: &str) -> bool {
    core.conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
        == 1
}

fn has_column(core: &Core, table: &str, column: &str) -> bool {
    core.conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
            [table, column],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
        == 1
}

// --- Registered plugs (keeps the build red if a real plug breaks the rules) ---

#[test]
fn registered_plugs_pass_all_rules() {
    // Runs every rule (manifest checks, statement checks, sync columns, foreign keys)
    // on every plug in PLUGS against a fresh database.
    let core = Core::open_in_memory().unwrap();
    assert!(table_exists(&core, "_orgzr_meta"));
    assert!(table_exists(&core, "_orgzr_plugs"));
    assert!(table_exists(&core, "_orgzr_migrations"));
    for table in ["meal_card", "shopping_item", "task"] {
        assert!(table_exists(&core, table), "{table}");
    }
}

// --- Device identity ---

#[test]
fn device_id_is_stable_across_reopen() {
    let (_dir, path) = temp_db();
    let first = Core::open(&path).unwrap().device_id();
    let second = Core::open(&path).unwrap().device_id();
    assert_eq!(first, second);
}

#[test]
fn corrupt_device_id_is_reported() {
    let (_dir, path) = temp_db();
    drop(Core::open(&path).unwrap());
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE _orgzr_meta SET value = 'garbage' WHERE key = 'device_id'",
            [],
        )
        .unwrap();
    assert!(matches!(
        Core::open(&path).err().unwrap(),
        CoreError::InvalidDeviceId(_)
    ));
}

#[test]
fn ctx_exposes_device_and_transactions() {
    let mut core = Core::open_in_memory().unwrap();
    let device = core.device_id();
    let mut ctx = core.ctx();
    assert_eq!(ctx.device_id(), device);
    assert_eq!(ctx.new_meta().device_id, device);
    let tx = ctx.transaction().unwrap();
    tx.execute_batch("CREATE TABLE scratch (x INTEGER)")
        .unwrap();
    drop(tx); // rolled back
    assert!(!table_exists(&core, "scratch"));
}

// --- Migration lifecycle ---

#[test]
fn migrations_are_applied_once_across_reopen() {
    let (_dir, path) = temp_db();
    let core = open_with(&path, &[&NOTES_V1]).unwrap();
    core.conn
        .execute(
            "INSERT INTO note (id, updated_at, device_id, body) VALUES (?1, 0, ?2, 'hi')",
            params![Id::new(), core.device_id()],
        )
        .unwrap();
    drop(core);

    // Reopening runs nothing again (re-running CREATE TABLE would fail) and keeps data.
    let core = open_with(&path, &[&NOTES_V1]).unwrap();
    assert_eq!(applied_migrations(&core, "notes"), vec![1]);
    let count: i64 = core
        .conn
        .query_row("SELECT COUNT(*) FROM note", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn upgrade_runs_new_migrations_and_records_version() {
    let (_dir, path) = temp_db();
    let core = open_with(&path, &[&NOTES_V1]).unwrap();
    assert_eq!(stored_version(&core, "notes"), V1_0_0);
    drop(core);

    let core = open_with(&path, &[&NOTES_V1_1]).unwrap();
    assert_eq!(applied_migrations(&core, "notes"), vec![1, 2]);
    assert!(has_column(&core, "note", "pinned"));
    assert_eq!(stored_version(&core, "notes"), V1_1_0);
    assert!(core.plugs_on_newer_schema().is_empty());
}

#[test]
fn patch_upgrade_records_version_without_migration() {
    let (_dir, path) = temp_db();
    drop(open_with(&path, &[&NOTES_V1]).unwrap());
    let patched = Manifest {
        version: Version::new(1, 0, 1),
        ..NOTES_V1
    };
    let core = open_with(&path, &[&patched]).unwrap();
    assert_eq!(stored_version(&core, "notes"), Version::new(1, 0, 1));
}

#[test]
fn two_plugs_migrate_independently() {
    const TASK_TABLES: &[TableSpec] = &[TableSpec {
        name: "task",
        sync: SyncPolicy::Shared,
    }];
    let tasks = single(
        "tasks",
        "CREATE TABLE task (id TEXT PRIMARY KEY NOT NULL, updated_at INTEGER NOT NULL,
                            device_id TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0);",
        TASK_TABLES,
    );
    let core = Core::init(
        Connection::open_in_memory().unwrap(),
        &[&NOTES_V1_1, &tasks],
    )
    .unwrap();
    assert_eq!(applied_migrations(&core, "notes"), vec![1, 2]);
    assert_eq!(applied_migrations(&core, "tasks"), vec![1]);
}

// --- Database newer than the app (rule 2) ---

#[test]
fn newer_minor_database_opens_in_compatible_mode() {
    let (_dir, path) = temp_db();
    drop(open_with(&path, &[&NOTES_V1_1]).unwrap());

    // An older app (1.0.0) opens a database migrated by 1.1.0.
    let core = open_with(&path, &[&NOTES_V1]).unwrap();
    assert_eq!(core.plugs_on_newer_schema(), ["notes"]);
    // It does not downgrade the recorded version...
    assert_eq!(stored_version(&core, "notes"), V1_1_0);
    // ...and can still write with the columns it knows (new ones take their default).
    core.conn
        .execute(
            "INSERT INTO note (id, updated_at, device_id, body) VALUES (?1, 0, ?2, 'old app')",
            params![Id::new(), core.device_id()],
        )
        .unwrap();
    let pinned: i64 = core
        .conn
        .query_row("SELECT pinned FROM note", [], |row| row.get(0))
        .unwrap();
    assert_eq!(pinned, 0);
    drop(core);

    // The newer app reopens normally afterwards.
    let core = open_with(&path, &[&NOTES_V1_1]).unwrap();
    assert!(core.plugs_on_newer_schema().is_empty());
}

#[test]
fn newer_patch_database_opens_normally() {
    let (_dir, path) = temp_db();
    let patched = Manifest {
        version: Version::new(1, 0, 4),
        ..NOTES_V1
    };
    drop(open_with(&path, &[&patched]).unwrap());
    let core = open_with(&path, &[&NOTES_V1]).unwrap();
    assert!(core.plugs_on_newer_schema().is_empty());
}

#[test]
fn newer_major_database_is_rejected() {
    let (_dir, path) = temp_db();
    let v2 = manifest(
        "notes",
        Version::new(2, 0, 0),
        &[
            (V1_0_0, NOTE_TABLE),
            (Version::new(2, 0, 0), "ALTER TABLE note DROP COLUMN body;"),
        ],
        NOTE_TABLES,
    );
    drop(open_with(&path, &[&v2]).unwrap());

    let err = open_with(&path, &[&NOTES_V1_1]).err().unwrap();
    assert!(matches!(
        err,
        CoreError::DatabaseTooNew {
            db_version: VersionLabel(Some(Version { major: 2, .. })),
            ..
        }
    ));
}

#[test]
fn extra_migrations_without_recorded_version_are_rejected() {
    let (_dir, path) = temp_db();
    drop(open_with(&path, &[&NOTES_V1_1]).unwrap());
    Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM _orgzr_plugs", [])
        .unwrap();
    let err = open_with(&path, &[&NOTES_V1]).err().unwrap();
    assert!(matches!(
        err,
        CoreError::DatabaseTooNew {
            db_version: VersionLabel(None),
            ..
        }
    ));
}

// --- Version rules on migrations (rule 2, enforced) ---

#[test]
fn migration_in_patch_release_is_rejected() {
    let m = manifest(
        "notes",
        Version::new(1, 0, 1),
        &[
            (V1_0_0, NOTE_TABLE),
            (Version::new(1, 0, 1), "CREATE INDEX i ON note (body);"),
        ],
        NOTE_TABLES,
    );
    assert!(matches!(open_err(&[&m]), CoreError::InvalidManifest { .. }));
}

#[test]
fn migration_after_plug_version_is_rejected() {
    let m = manifest("notes", V1_0_0, &[(V1_1_0, NOTE_TABLE)], NOTE_TABLES);
    assert!(matches!(open_err(&[&m]), CoreError::InvalidManifest { .. }));
}

#[test]
fn migration_versions_must_not_decrease() {
    let m = manifest(
        "notes",
        V1_1_0,
        &[
            (V1_1_0, NOTE_TABLE),
            (V1_0_0, "CREATE INDEX i ON note (body);"),
        ],
        NOTE_TABLES,
    );
    assert!(matches!(open_err(&[&m]), CoreError::InvalidManifest { .. }));
}

#[test]
fn migration_numbering_gap_is_rejected() {
    const GAP: Manifest = Manifest {
        id: "gap",
        version: V1_0_0,
        migrations: &[Migration {
            version: 2,
            introduced_in: V1_0_0,
            sql: NOTE_TABLE,
        }],
        tables: NOTE_TABLES,
    };
    assert!(matches!(
        open_err(&[&GAP]),
        CoreError::InvalidManifest { .. }
    ));
}

#[test]
fn breaking_statements_in_minor_release_are_rejected_before_running() {
    for breaking in [
        "DROP TABLE note;",
        "ALTER TABLE note RENAME COLUMN body TO text;",
        "ALTER TABLE note DROP COLUMN body;",
        "UPDATE note SET body = '';",
        "DELETE FROM note;",
        "INSERT OR REPLACE INTO note (id, updated_at, device_id, body) VALUES ('a', 0, 'd', '');",
    ] {
        let (_dir, path) = temp_db();
        drop(open_with(&path, &[&NOTES_V1]).unwrap());

        // An additive statement first, to prove it is rolled back too.
        let sql = format!("CREATE INDEX idx_body ON note (body); {breaking}");
        let m = manifest(
            "notes",
            V1_1_0,
            &[(V1_0_0, NOTE_TABLE), (V1_1_0, &sql)],
            NOTE_TABLES,
        );
        let err = open_with(&path, &[&m]).err().unwrap();
        assert!(
            matches!(err, CoreError::ForbiddenStatement { version: 2, .. }),
            "{breaking}: {err}"
        );

        let core = open_with(&path, &[&NOTES_V1]).unwrap();
        assert_eq!(applied_migrations(&core, "notes"), vec![1], "{breaking}");
        assert!(has_column(&core, "note", "body"), "{breaking}");
        let index: i64 = core
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'idx_body'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(index, 0, "{breaking}");
    }
}

#[test]
fn breaking_statements_are_allowed_in_major_release() {
    let (_dir, path) = temp_db();
    drop(open_with(&path, &[&NOTES_V1_1]).unwrap());
    let v2 = manifest(
        "notes",
        Version::new(2, 0, 0),
        &[
            (V1_0_0, NOTE_TABLE),
            (V1_1_0, M2_PINNED.sql),
            (
                Version::new(2, 0, 0),
                "ALTER TABLE note RENAME COLUMN body TO text;",
            ),
        ],
        NOTE_TABLES,
    );
    let core = open_with(&path, &[&v2]).unwrap();
    assert!(has_column(&core, "note", "text"));
    assert_eq!(stored_version(&core, "notes"), Version::new(2, 0, 0));
}

// --- Transaction control (rule 3, enforced) ---

#[test]
fn transaction_control_is_rejected_before_running() {
    for control in [
        "COMMIT;",
        "COMMIT; BEGIN;",
        "END;",
        "ROLLBACK;",
        "BEGIN;",
        "SAVEPOINT x;",
        "VACUUM;",
        "ATTACH ':memory:' AS other;",
    ] {
        let (_dir, path) = temp_db();
        let m = single("notes", &format!("{NOTE_TABLE} {control}"), NOTE_TABLES);
        let err = open_with(&path, &[&m]).err().unwrap();
        assert!(
            matches!(err, CoreError::ForbiddenStatement { version: 1, .. }),
            "{control}: {err}"
        );
        // Nothing reached the disk: the CREATE TABLE before it was rolled back.
        let core = Core::open(&path).unwrap();
        assert!(!table_exists(&core, "note"), "{control}");
        assert!(applied_migrations(&core, "notes").is_empty(), "{control}");
    }
}

// --- Schema convention ---

#[test]
fn failing_migration_is_rolled_back() {
    let (_dir, path) = temp_db();
    let m = manifest(
        "notes",
        V1_1_0,
        &[
            (V1_0_0, NOTE_TABLE),
            // First statement succeeds, second fails: both must be undone.
            (
                V1_1_0,
                "CREATE INDEX idx_body ON note (body); THIS IS NOT SQL;",
            ),
        ],
        NOTE_TABLES,
    );
    let err = open_with(&path, &[&m]).err().unwrap();
    assert!(matches!(err, CoreError::Migration { version: 2, .. }));

    let core = Core::open(&path).unwrap();
    assert_eq!(applied_migrations(&core, "notes"), vec![1]);
    assert!(table_exists(&core, "note"));
}

#[test]
fn missing_sync_column_rolls_back_the_migration() {
    let (_dir, path) = temp_db();
    let m = single(
        "notes",
        "CREATE TABLE note (id TEXT PRIMARY KEY NOT NULL, body TEXT);",
        NOTE_TABLES,
    );
    let err = open_with(&path, &[&m]).err().unwrap();
    assert!(matches!(
        err,
        CoreError::MissingMetaColumn {
            column: "updated_at",
            ..
        }
    ));
    let core = Core::open(&path).unwrap();
    assert!(applied_migrations(&core, "notes").is_empty());
    assert!(!table_exists(&core, "note"));
}

#[test]
fn id_must_be_the_primary_key() {
    let m = single(
        "notes",
        "CREATE TABLE note (rowkey INTEGER PRIMARY KEY, id TEXT NOT NULL,
                            updated_at INTEGER NOT NULL, device_id TEXT NOT NULL,
                            deleted INTEGER NOT NULL DEFAULT 0);",
        NOTE_TABLES,
    );
    assert!(matches!(open_err(&[&m]), CoreError::InvalidManifest { .. }));
}

#[test]
fn undeclared_table_is_rejected() {
    let m = single(
        "notes",
        &format!("{NOTE_TABLE} CREATE TABLE extra (x INTEGER);"),
        NOTE_TABLES,
    );
    assert!(matches!(open_err(&[&m]), CoreError::InvalidManifest { .. }));
}

#[test]
fn declared_table_must_be_created() {
    let m = manifest("missing", V1_0_0, &[], NOTE_TABLES);
    assert!(matches!(open_err(&[&m]), CoreError::InvalidManifest { .. }));
}

#[test]
fn table_name_check_is_case_insensitive() {
    let sql = NOTE_TABLE.replacen("CREATE TABLE note", "CREATE TABLE Note", 1);
    let m = single("notes", &sql, NOTE_TABLES);
    Core::init(Connection::open_in_memory().unwrap(), &[&m]).unwrap();
}

#[test]
fn duplicate_plug_id_is_rejected() {
    assert!(matches!(
        open_err(&[&NOTES_V1, &NOTES_V1]),
        CoreError::InvalidManifest { .. }
    ));
}

#[test]
fn table_declared_by_two_plugs_is_rejected() {
    let other = Manifest {
        id: "other",
        ..NOTES_V1
    };
    assert!(matches!(
        open_err(&[&NOTES_V1, &other]),
        CoreError::InvalidManifest { .. }
    ));
}

// --- Foreign keys ---

const FK_TABLES: &[TableSpec] = &[
    TableSpec {
        name: "parent",
        sync: SyncPolicy::Shared,
    },
    TableSpec {
        name: "child",
        sync: SyncPolicy::Shared,
    },
];

#[test]
fn table_rebuild_with_foreign_keys_keeps_children() {
    let m = manifest(
        "fk",
        Version::new(2, 0, 0),
        &[
            (
                V1_0_0,
                "CREATE TABLE parent (id TEXT PRIMARY KEY NOT NULL, updated_at INTEGER NOT NULL,
                                      device_id TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0,
                                      name TEXT);
                 CREATE TABLE child (id TEXT PRIMARY KEY NOT NULL, updated_at INTEGER NOT NULL,
                                     device_id TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0,
                                     parent_id TEXT NOT NULL REFERENCES parent(id) ON DELETE CASCADE);
                 INSERT INTO parent VALUES ('p', 0, 'd', 0, 'old');
                 INSERT INTO child VALUES ('c', 0, 'd', 0, 'p');",
            ),
            (
                // Classic SQLite rebuild: would cascade-delete children if FKs were on.
                Version::new(2, 0, 0),
                "CREATE TABLE parent_new (id TEXT PRIMARY KEY NOT NULL, updated_at INTEGER NOT NULL,
                                          device_id TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0,
                                          title TEXT);
                 INSERT INTO parent_new SELECT id, updated_at, device_id, deleted, name FROM parent;
                 DROP TABLE parent;
                 ALTER TABLE parent_new RENAME TO parent;",
            ),
        ],
        FK_TABLES,
    );
    // parent_new only exists during the migration, so it needs no declaration.
    let core = Core::init(Connection::open_in_memory().unwrap(), &[&m]).unwrap();
    let (title, children): (String, i64) = core
        .conn
        .query_row(
            "SELECT p.title, (SELECT COUNT(*) FROM child) FROM parent p",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(title, "old");
    assert_eq!(children, 1, "rebuild must not cascade-delete children");
}

#[test]
fn foreign_key_violation_rolls_back_the_migration() {
    const TABLES: &[TableSpec] = &[TableSpec {
        name: "child",
        sync: SyncPolicy::Shared,
    }];
    let m = single(
        "fk",
        "CREATE TABLE child (id TEXT PRIMARY KEY NOT NULL, updated_at INTEGER NOT NULL,
                             device_id TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0,
                             parent_id TEXT REFERENCES child(id));
         INSERT INTO child VALUES ('c', 0, 'd', 0, 'nobody');",
        TABLES,
    );
    assert!(matches!(
        open_err(&[&m]),
        CoreError::ForeignKeyViolation { .. }
    ));
}

// --- Cross-plug features ---

#[test]
fn plan_ingredients_go_to_the_shopping_list() {
    use crate::mealz::{Ingredient, NewCard};
    use crate::shopz::{NewItem, Source};

    let mut core = Core::open_in_memory().unwrap();
    let chili = core
        .mealz()
        .add_card(NewCard {
            ingredients: vec![
                Ingredient::new("beans"),
                Ingredient::with_quantity("tomatoes", "2"),
            ],
            ..NewCard::new("Chili")
        })
        .unwrap();
    let salad = core
        .mealz()
        .add_card(NewCard {
            ingredients: vec![
                Ingredient::with_quantity("Tomatoes", "3"),
                Ingredient::new("lettuce"),
            ],
            ..NewCard::new("Salad")
        })
        .unwrap();
    core.shopz()
        .add(NewItem::new("lettuce", Some("1".into())))
        .unwrap();
    let plan = core.mealz().save_ideas(&[chili, salad]).unwrap();

    let report = core.plan_to_shopping(plan.id).unwrap();
    let added: Vec<&str> = report.added.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(added, ["beans", "tomatoes"]);
    assert_eq!(report.skipped, ["Tomatoes", "lettuce"]);
    assert!(
        report
            .added
            .iter()
            .all(|i| i.source == Source::MealPlan(plan.id))
    );
    assert_eq!(core.shopz().list().unwrap().len(), 3);

    // Importing again adds nothing.
    assert!(core.plan_to_shopping(plan.id).unwrap().added.is_empty());
}

#[test]
fn unknown_plan_is_an_error() {
    let mut core = Core::open_in_memory().unwrap();
    assert!(matches!(
        core.plan_to_shopping(Id::new()),
        Err(CoreError::Mealz(_))
    ));
}

#[test]
fn data_persists_across_reopen() {
    use crate::mealz::NewCard;
    let (_dir, path) = temp_db();
    Core::open(&path)
        .unwrap()
        .mealz()
        .add_card(NewCard::new("Chili"))
        .unwrap();
    let cards = Core::open(&path).unwrap().mealz().list_cards().unwrap();
    assert_eq!(cards.len(), 1);
}

// --- App lock and read-only tool access ---

#[test]
fn second_app_instance_is_refused_until_the_first_closes() {
    let (_dir, path) = temp_db();
    let app = Core::open_app(&path).unwrap();
    assert!(matches!(
        Core::open_app(&path).err().unwrap(),
        CoreError::AlreadyOpen { .. }
    ));
    drop(app);
    assert!(Core::open_app(&path).is_ok());
}

#[test]
fn tool_is_read_only_while_the_app_runs() {
    let (_dir, path) = temp_db();
    let mut app = Core::open_app(&path).unwrap();
    app.shopz().add(shopz::NewItem::new("milk", None)).unwrap();

    let mut tool = Core::open_tool(&path).unwrap();
    assert!(tool.read_only());
    assert_eq!(tool.device_id(), app.device_id());
    let items = tool.shopz().list().unwrap();
    assert_eq!(items.len(), 1);
    assert!(tool.shopz().add(shopz::NewItem::new("eggs", None)).is_err());

    // The app keeps writing while the tool is open.
    app.shopz().add(shopz::NewItem::new("bread", None)).unwrap();
    assert_eq!(tool.shopz().list().unwrap().len(), 2);
}

#[test]
fn tool_opened_first_is_writable_and_does_not_block_the_app() {
    let (_dir, path) = temp_db();
    let mut tool = Core::open_tool(&path).unwrap();
    assert!(!tool.read_only());
    tool.shopz().add(shopz::NewItem::new("milk", None)).unwrap();

    let mut app = Core::open_app(&path).unwrap();
    assert_eq!(app.shopz().list().unwrap().len(), 1);
}

#[test]
fn tool_is_writable_again_after_the_app_closes() {
    let (_dir, path) = temp_db();
    drop(Core::open_app(&path).unwrap());
    // The stale lock file is left behind; only a held lock counts.
    assert!(lock_path(&path).exists());
    assert!(!Core::open_tool(&path).unwrap().read_only());
}

#[test]
fn read_only_open_refuses_pending_migrations() {
    let (_dir, path) = temp_db();
    drop(open_with(&path, &[&NOTES_V1]).unwrap());
    assert!(matches!(
        Core::open_read_only(&path, &[&NOTES_V1_1]).err().unwrap(),
        CoreError::ReadOnlyNeedsMigration { plug: "notes" }
    ));
    // Missing core tables (never opened writable) are refused too.
    let (_dir2, empty) = temp_db();
    Connection::open(&empty).unwrap();
    assert!(matches!(
        Core::open_read_only(&empty, &[&NOTES_V1]).err().unwrap(),
        CoreError::ReadOnlyNeedsMigration { plug: "core" }
    ));
}

#[test]
fn read_only_open_reports_newer_minor_and_rejects_newer_major() {
    let (_dir, path) = temp_db();
    drop(open_with(&path, &[&NOTES_V1_1]).unwrap());
    let core = Core::open_read_only(&path, &[&NOTES_V1]).unwrap();
    assert_eq!(core.plugs_on_newer_schema(), ["notes"]);

    let v2 = Manifest {
        version: Version::new(2, 0, 0),
        ..NOTES_V1_1
    };
    let (_dir2, newer) = temp_db();
    drop(open_with(&newer, &[&v2]).unwrap());
    assert!(matches!(
        Core::open_read_only(&newer, &[&NOTES_V1_1]).err().unwrap(),
        CoreError::DatabaseTooNew { .. }
    ));
}

#[test]
fn lock_path_appends_suffix() {
    assert_eq!(
        lock_path(std::path::Path::new("/x/orgzr.db")),
        std::path::PathBuf::from("/x/orgzr.db.lock")
    );
}

#[test]
fn device_name_is_trimmed_and_validated() {
    let mut core = Core::open_in_memory().unwrap();
    assert_eq!(core.device_name().unwrap(), None);
    core.set_device_name("  Kitchen phone ").unwrap();
    assert_eq!(
        core.device_name().unwrap().as_deref(),
        Some("Kitchen phone")
    );
    core.set_device_name(&"x".repeat(63)).unwrap();
    core.set_device_name("  Kitchen phone ").unwrap();
    for bad in ["", "   ", &"x".repeat(64), "a\nb"] {
        assert!(matches!(
            core.set_device_name(bad),
            Err(CoreError::InvalidName(_))
        ));
    }
    assert_eq!(
        core.device_name().unwrap().as_deref(),
        Some("Kitchen phone")
    );
}

#[test]
fn trusted_peers_are_replaced_by_device_id_or_key() {
    let mut core = Core::open_in_memory().unwrap();
    let id = Id::new();
    let peer = |device_id, name: &str, key| TrustedPeer {
        device_id,
        name: name.to_string(),
        public_key: [key; 32],
        paired_at: 1,
    };
    core.trust_peer(&peer(id, "Bob", 1)).unwrap();
    core.trust_peer(&peer(id, "Bobby", 2)).unwrap();
    assert_eq!(core.trusted_peers().unwrap(), vec![peer(id, "Bobby", 2)]);
    let other = Id::new();
    core.trust_peer(&peer(other, "New id", 2)).unwrap();
    assert_eq!(
        core.trusted_peers().unwrap(),
        vec![peer(other, "New id", 2)]
    );
    assert!(core.remove_peer(other).unwrap());
    assert!(!core.remove_peer(other).unwrap());
}

#[test]
fn plug_ids_name_every_plug_of_an_export() {
    let core = Core::open_in_memory().unwrap();
    let exported: Vec<String> = core
        .export(&[])
        .unwrap()
        .plugs
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(core.plug_ids().collect::<Vec<_>>(), exported);
}
