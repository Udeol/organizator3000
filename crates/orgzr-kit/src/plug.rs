use crate::Version;

/// A plug: a compile-time module of the app, described by its manifest.
pub trait Plug {
    const MANIFEST: Manifest;
}

/// What a plug declares to the core.
#[derive(Debug, Clone, Copy)]
pub struct Manifest {
    /// Stable identifier, also used to record applied migrations. Never rename it.
    pub id: &'static str,
    pub version: Version,
    /// Forward-only schema migrations, numbered 1, 2, 3... with no gaps.
    pub migrations: &'static [Migration],
    /// Every table the plug owns, with its sync policy.
    /// Each table must have the [`META_COLUMNS`](crate::META_COLUMNS).
    pub tables: &'static [TableSpec],
}

/// One step of schema evolution. Once released, a migration must never be edited:
/// fix mistakes with a new migration.
///
/// The core runs each migration in its own transaction with foreign keys disabled, so
/// table rebuilds are safe. The SQL must not contain transaction control
/// (`BEGIN`, `COMMIT`, `ROLLBACK`, `VACUUM`...) and may only create declared tables.
///
/// Rules tied to `introduced_in` (the plug version that shipped the migration), checked
/// by the core before anything runs:
/// - its patch number must be 0: patch releases never change the schema;
/// - if it is a minor release (minor > 0), every statement must be additive
///   (`CREATE TABLE`, `CREATE [UNIQUE] INDEX`, `ALTER TABLE ... ADD`, `INSERT`), so
///   older apps of the same major version keep working on the newer database;
/// - only a major release (`x.0.0`) may drop, rename, update or delete.
#[derive(Debug)]
pub struct Migration {
    pub version: u32,
    pub introduced_in: Version,
    pub sql: &'static str,
}

#[derive(Debug)]
pub struct TableSpec {
    pub name: &'static str,
    pub sync: SyncPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncPolicy {
    /// Shared with the household's other devices.
    Shared,
    /// Stays on this device.
    Local,
}
