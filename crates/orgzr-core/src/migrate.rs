//! Applies plugs' forward-only migrations and enforces the sync column convention.

use std::collections::HashSet;

use orgzr_kit::rusqlite::fallible_iterator::FallibleIterator;
use orgzr_kit::rusqlite::{
    Batch, Connection, OptionalExtension, Transaction, TransactionBehavior, params,
};
use orgzr_kit::{META_COLUMNS, Manifest, Migration, Version, now_ms};

use crate::error::{CoreError, Result, VersionLabel};
use crate::statement::{self, Kind};

/// Checks the plug list as a whole: unique plug ids and unique table names.
pub(crate) fn validate_all(plugs: &[&Manifest]) -> Result<()> {
    let mut ids = HashSet::new();
    let mut tables = HashSet::new();
    for manifest in plugs {
        validate(manifest)?;
        if !ids.insert(manifest.id) {
            return Err(invalid(manifest, "plug id is used by another plug".into()));
        }
        for table in manifest.tables {
            if !tables.insert(table.name.to_lowercase()) {
                return Err(invalid(
                    manifest,
                    format!("table '{}' is declared by another plug", table.name),
                ));
            }
        }
    }
    Ok(())
}

/// Result of bringing one plug's schema up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The database matches this app's version of the plug.
    UpToDate,
    /// The database was migrated by a newer minor version of the plug: this app uses the
    /// parts it knows and ignores the additions (safe because minor migrations are
    /// additive only).
    NewerMinor,
}

/// Applies every pending migration of `manifest`, each in its own immediate transaction.
///
/// Foreign keys must be disabled on `conn` by the caller (SQLite ignores that pragma
/// inside a transaction, and table rebuilds need it off); integrity is checked with
/// `foreign_key_check` before each commit instead.
///
/// Statements are checked one by one before they run (no transaction control; additive
/// only in minor releases). After each migration, every table it created must be
/// declared and every declared table must have the sync columns. Any violation rolls the
/// migration back. Once all migrations ran, every declared table must exist.
pub(crate) fn apply(conn: &mut Connection, manifest: &Manifest) -> Result<Outcome> {
    let app = manifest.version;

    loop {
        // Immediate: takes the write lock up front, so two processes opening the same
        // database for the first time cannot both run the same migration.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let applied = applied_migration(&tx, manifest)?;
        let stored = stored_version(&tx, manifest)?;
        match state(manifest, stored, applied)? {
            // Nothing written: dropping `tx` rolls back. Still check the tables below.
            State::Current => break,
            State::NewerMinor => return Ok(Outcome::NewerMinor),
            State::Pending => {}
        }

        let Some(migration) = manifest.migrations.get(applied as usize) else {
            if stored.is_none_or(|db| db < app) {
                record_version(&tx, manifest)?;
            }
            tx.commit()?;
            break;
        };

        let before = table_names(&tx)?;
        // A savepoint marks our transaction. Statements are pre-checked, so nothing should
        // end it; if something still does, RELEASE fails and we stop loudly.
        let control_error = || CoreError::TransactionControlInMigration {
            plug: manifest.id,
            version: migration.version,
        };
        tx.execute_batch("SAVEPOINT orgzr_migration")?;
        run_checked(&tx, manifest, migration)?;
        if tx.is_autocommit() {
            return Err(control_error());
        }
        tx.execute_batch("RELEASE orgzr_migration")
            .map_err(|_| control_error())?;
        check_new_tables_declared(&tx, manifest, &before)?;
        check_meta_columns(&tx, manifest)?;
        check_foreign_keys(&tx, manifest, migration.version)?;
        tx.execute(
            "INSERT INTO _orgzr_migrations (plug, version, applied_at) VALUES (?1, ?2, ?3)",
            params![manifest.id, migration.version, now_ms()],
        )?;
        tx.commit()?;
    }

    for table in manifest.tables {
        if !table_exists(conn, table.name)? {
            return Err(invalid(
                manifest,
                format!("declared table '{}' is never created", table.name),
            ));
        }
    }
    Ok(Outcome::UpToDate)
}

/// Where a plug's schema stands compared with this app's version of the plug.
enum State {
    /// Same version, nothing to do.
    Current,
    /// Migrated by a newer minor (or patch) release; see [`Outcome::NewerMinor`].
    NewerMinor,
    /// Migrations to run or a version to record.
    Pending,
}

fn state(manifest: &Manifest, stored: Option<Version>, applied: u32) -> Result<State> {
    let known = manifest.migrations.len() as u32;
    let app = manifest.version;
    let too_new = || CoreError::DatabaseTooNew {
        plug: manifest.id,
        db_version: VersionLabel(stored),
        app_version: app,
    };

    if let Some(db) = stored {
        if db.major > app.major {
            return Err(too_new());
        }
        if db.major == app.major && db >= app {
            // Newer minor or patch on disk. A newer patch has no extra migrations;
            // a newer minor may, and they are additive.
            if applied > known && db.minor == app.minor {
                return Err(too_new());
            }
            if db.minor > app.minor {
                return Ok(State::NewerMinor);
            }
            if applied == known || db > app {
                return Ok(State::Current);
            }
        }
    }
    if applied > known {
        return Err(too_new());
    }
    Ok(State::Pending)
}

/// Read-only counterpart of [`apply`]: checks that `manifest` can be used without
/// writing, and fails with [`CoreError::ReadOnlyNeedsMigration`] if it would need a
/// migration first.
pub(crate) fn check_read_only(conn: &Connection, manifest: &Manifest) -> Result<Outcome> {
    let applied = applied_migration(conn, manifest)?;
    let stored = stored_version(conn, manifest)?;
    match state(manifest, stored, applied)? {
        State::Current => Ok(Outcome::UpToDate),
        State::NewerMinor => Ok(Outcome::NewerMinor),
        State::Pending => Err(CoreError::ReadOnlyNeedsMigration { plug: manifest.id }),
    }
}

/// Runs a migration statement by statement, checking each one before it executes.
fn run_checked(tx: &Transaction, manifest: &Manifest, migration: &Migration) -> Result<()> {
    let migration_error = |source| CoreError::Migration {
        plug: manifest.id,
        version: migration.version,
        source,
    };
    let additive_only = migration.introduced_in.minor > 0;
    let mut batch = Batch::new(tx, migration.sql);
    while let Some(mut stmt) = batch.next().map_err(migration_error)? {
        let sql = stmt.expanded_sql().unwrap_or_default();
        let forbidden = |reason| CoreError::ForbiddenStatement {
            plug: manifest.id,
            version: migration.version,
            reason,
            statement: sql.trim().to_string(),
        };
        match statement::classify(&sql) {
            Kind::TransactionControl => return Err(forbidden("transaction control")),
            Kind::Breaking if additive_only => {
                return Err(forbidden(
                    "minor releases may only add (breaking changes need a major release)",
                ));
            }
            Kind::Breaking | Kind::Additive => {}
        }
        stmt.raw_execute().map_err(migration_error)?;
    }
    Ok(())
}

fn invalid(manifest: &Manifest, reason: String) -> CoreError {
    CoreError::InvalidManifest {
        plug: manifest.id,
        reason,
    }
}

/// Static checks on a manifest, before touching the database:
/// - the plug id is set;
/// - migrations are numbered 1, 2, 3... with no gaps;
/// - `introduced_in` never decreases, never exceeds the plug version, and is never a
///   patch release (patch releases do not change the schema).
fn validate(manifest: &Manifest) -> Result<()> {
    if manifest.id.is_empty() {
        return Err(invalid(manifest, "plug id is empty".into()));
    }
    let mut previous = Version::new(0, 0, 0);
    for (index, migration) in manifest.migrations.iter().enumerate() {
        let expected = index as u32 + 1;
        let since = migration.introduced_in;
        let problem = if migration.version != expected {
            Some(format!(
                "has number {}, expected {expected}",
                migration.version
            ))
        } else if since.patch != 0 {
            Some(format!(
                "is introduced in patch release {since}: patches cannot change the schema"
            ))
        } else if since < previous {
            Some(format!(
                "is introduced in {since}, before the previous migration ({previous})"
            ))
        } else if since > manifest.version {
            Some(format!(
                "is introduced in {since}, after the plug version {}",
                manifest.version
            ))
        } else {
            None
        };
        if let Some(problem) = problem {
            return Err(invalid(
                manifest,
                format!("migration #{expected} {problem}"),
            ));
        }
        previous = since;
    }
    Ok(())
}

fn applied_migration(tx: &Connection, manifest: &Manifest) -> Result<u32> {
    Ok(tx
        .query_row(
            "SELECT MAX(version) FROM _orgzr_migrations WHERE plug = ?1",
            [manifest.id],
            |row| row.get::<_, Option<u32>>(0),
        )?
        .unwrap_or(0))
}

fn stored_version(tx: &Connection, manifest: &Manifest) -> Result<Option<Version>> {
    Ok(tx
        .query_row(
            "SELECT major, minor, patch FROM _orgzr_plugs WHERE plug = ?1",
            [manifest.id],
            |row| Ok(Version::new(row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?)
}

fn record_version(tx: &Transaction, manifest: &Manifest) -> Result<()> {
    let v = manifest.version;
    tx.execute(
        "INSERT INTO _orgzr_plugs (plug, major, minor, patch, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (plug) DO UPDATE SET
             major = excluded.major, minor = excluded.minor, patch = excluded.patch,
             updated_at = excluded.updated_at",
        params![manifest.id, v.major, v.minor, v.patch, now_ms()],
    )?;
    Ok(())
}

/// Lowercased names of user tables (SQLite table names are case-insensitive).
fn table_names(conn: &Connection) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare(
        "SELECT lower(name) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    )?;
    let names = stmt
        .query_map([], |row| row.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(names)
}

fn check_new_tables_declared(
    conn: &Connection,
    manifest: &Manifest,
    before: &HashSet<String>,
) -> Result<()> {
    let declared: HashSet<String> = manifest
        .tables
        .iter()
        .map(|t| t.name.to_lowercase())
        .collect();
    let mut created: Vec<String> = table_names(conn)?
        .into_iter()
        .filter(|name| !before.contains(name) && !declared.contains(name))
        .collect();
    created.sort();
    match created.first() {
        Some(name) => Err(invalid(
            manifest,
            format!("migration creates undeclared table '{name}'"),
        )),
        None => Ok(()),
    }
}

fn check_meta_columns(conn: &Connection, manifest: &Manifest) -> Result<()> {
    for table in manifest.tables {
        if !table_exists(conn, table.name)? {
            continue;
        }
        let mut stmt = conn.prepare("SELECT name, pk FROM pragma_table_info(?1)")?;
        let columns: Vec<(String, i64)> = stmt
            .query_map([table.name], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let missing = |column: &'static str| CoreError::MissingMetaColumn {
            plug: manifest.id,
            table: table.name,
            column,
        };
        for column in META_COLUMNS {
            if !columns
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(column))
            {
                return Err(missing(column));
            }
        }
        // `id` must be the (sole) primary key: rows are identified by it during sync.
        let pk: Vec<&str> = columns
            .iter()
            .filter(|(_, pk)| *pk > 0)
            .map(|(name, _)| name.as_str())
            .collect();
        if pk.len() != 1 || !pk[0].eq_ignore_ascii_case("id") {
            return Err(invalid(
                manifest,
                format!(
                    "table '{}' must have `id` as its only primary key",
                    table.name
                ),
            ));
        }
    }
    Ok(())
}

fn check_foreign_keys(conn: &Connection, manifest: &Manifest, version: u32) -> Result<()> {
    let violation: Option<String> = conn
        .query_row(
            "SELECT \"table\" FROM pragma_foreign_key_check",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match violation {
        Some(table) => Err(CoreError::ForeignKeyViolation {
            plug: manifest.id,
            version,
            table,
        }),
        None => Ok(()),
    }
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 COLLATE NOCASE",
            [name],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}
