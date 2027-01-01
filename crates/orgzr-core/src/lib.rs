//! The orgzr runner: owns the SQLite database, the device identity and the plugs.

mod error;
mod migrate;
mod statement;
pub mod sync;

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::Duration;

use orgzr_kit::rusqlite::{Connection, OpenFlags, OptionalExtension};
use orgzr_kit::{Id, Manifest, Plug, PlugCtx};

pub use error::{CoreError, Result, VersionLabel};
pub use orgzr_kit as kit;
pub use orgzr_mealz as mealz;
pub use orgzr_shopz as shopz;
pub use orgzr_taskz as taskz;
pub use sync::{MergeOptions, MergeReport, Snapshot, Strategy};

use mealz::{Mealz, MealzPlug};
use shopz::{ImportReport, NewItem, Shopz, ShopzPlug, Source};
use taskz::{Taskz, TaskzPlug};

/// Every plug of the app. The test suite runs all migration rules on each of them.
const PLUGS: &[&Manifest] = &[
    &MealzPlug::MANIFEST,
    &ShopzPlug::MANIFEST,
    &TaskzPlug::MANIFEST,
];

/// Internal tables of the core, created before any plug migration.
const CORE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS _orgzr_meta (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS _orgzr_trusted (
    device_id  TEXT PRIMARY KEY NOT NULL,
    name       TEXT NOT NULL,
    public_key BLOB NOT NULL UNIQUE,
    paired_at  INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS _orgzr_plugs (
    plug       TEXT PRIMARY KEY NOT NULL,
    major      INTEGER NOT NULL,
    minor      INTEGER NOT NULL,
    patch      INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS _orgzr_migrations (
    plug       TEXT NOT NULL,
    version    INTEGER NOT NULL,
    applied_at INTEGER NOT NULL,
    PRIMARY KEY (plug, version)
);
";

/// Default database location: `$ORGZR_DB`, then the platform data directory
/// (`~/Library/Application Support/orgzr/orgzr.db` on macOS). Creates the directory.
/// Shared by the CLI and the desktop app so both see the same data. Mobile apps use
/// their own sandboxed data directory instead.
pub fn default_db_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("ORGZR_DB") {
        return Ok(PathBuf::from(path));
    }
    let dirs = directories::ProjectDirs::from("", "", "orgzr").ok_or(CoreError::NoDataDir)?;
    std::fs::create_dir_all(dirs.data_dir()).map_err(|source| CoreError::DataDir {
        dir: dirs.data_dir().to_path_buf(),
        source,
    })?;
    Ok(dirs.data_dir().join("orgzr.db"))
}

/// Lock file of the app for the database at `db`: `<db>.lock`.
pub fn lock_path(db: &Path) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// The device name rule, trimmed: 1 to 63 bytes, no control characters. Also applied to
/// names received from other devices.
pub fn valid_device_name(name: &str) -> Option<&str> {
    let name = name.trim();
    (!name.is_empty() && name.len() <= 63 && !name.chars().any(char::is_control)).then_some(name)
}

/// A device paired with this one. Local data, never synced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedPeer {
    pub device_id: Id,
    pub name: String,
    pub public_key: [u8; 32],
    pub paired_at: i64,
}

/// The main entry point for clients.
pub struct Core {
    conn: Connection,
    device_id: Id,
    newer_schema: Vec<&'static str>,
    /// Plugs this core was opened with.
    plugs: Vec<Manifest>,
    read_only: bool,
    /// Held for the lifetime of an app instance; the OS releases it if the process dies.
    _app_lock: Option<File>,
}

impl Core {
    /// Opens (or creates) the database at `path` and brings it up to date, without any
    /// app lock. Clients use [`Core::open_app`] or [`Core::open_tool`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::init(Connection::open(path)?, PLUGS)
    }

    /// Opens the database for a GUI. Takes the app lock for as long as the `Core` lives,
    /// so a second app instance fails with [`CoreError::AlreadyOpen`].
    pub fn open_app(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let lock = lock_path(path);
        let file = open_lock_file(&lock)?;
        // A tool checking the lock holds a shared lock for an instant: retry briefly so
        // that never looks like another app instance.
        let mut attempts = 0;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if attempts < 10 => {
                    attempts += 1;
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(TryLockError::WouldBlock) => return Err(CoreError::AlreadyOpen { lock }),
                Err(TryLockError::Error(source)) => return Err(CoreError::Lock { lock, source }),
            }
        }
        let mut core = Self::open(path)?;
        core._app_lock = Some(file);
        Ok(core)
    }

    /// Opens the database for a one-shot tool such as the CLI. Never takes the app lock,
    /// so it never blocks the app. If the app is running, opens the database read-only
    /// (see [`Core::read_only`]) and fails if a migration would be needed.
    ///
    /// The lock is only checked here: an app started while the tool runs is not detected.
    /// Fine for one-shot commands, which keep SQLite's own locking as the last guard.
    pub fn open_tool(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if app_running(path)? {
            Self::open_read_only(path, PLUGS)
        } else {
            Self::open(path)
        }
    }

    fn open_read_only(path: &Path, plugs: &[&Manifest]) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Duration::from_secs(5))?;
        migrate::validate_all(plugs)?;
        let not_ready = || CoreError::ReadOnlyNeedsMigration { plug: "core" };
        let device_id: Option<String> = conn
            .query_row(
                "SELECT value FROM _orgzr_meta WHERE key = 'device_id'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| {
                if is_missing_table(&e) {
                    not_ready()
                } else {
                    e.into()
                }
            })?;
        let value = device_id.ok_or_else(not_ready)?;
        let device_id = value
            .parse()
            .map_err(|_| CoreError::InvalidDeviceId(value))?;

        let mut newer_schema = Vec::new();
        for manifest in plugs {
            if migrate::check_read_only(&conn, manifest)? == migrate::Outcome::NewerMinor {
                newer_schema.push(manifest.id);
            }
        }
        Ok(Self {
            conn,
            device_id,
            newer_schema,
            plugs: plugs.iter().map(|m| **m).collect(),
            read_only: true,
            _app_lock: None,
        })
    }

    /// True when the app was running at open time: writes fail, reads work.
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// Opens a throwaway in-memory database, mainly for tests.
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, PLUGS)
    }

    fn init(mut conn: Connection, plugs: &[&Manifest]) -> Result<Self> {
        // Wait for another process (e.g. CLI and app) instead of failing at once.
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(CORE_SCHEMA)?;
        conn.execute_batch(sync::SCHEMA)?;
        let device_id = load_or_create_device_id(&conn)?;
        sync::drop_triggers(&conn)?;

        migrate::validate_all(plugs)?;
        // SQLite ignores this pragma inside a transaction, and table rebuilds in
        // migrations need it off; integrity is checked before each migration commits.
        conn.pragma_update(None, "foreign_keys", "OFF")?;
        let mut newer_schema = Vec::new();
        let migrated: Result<()> = plugs.iter().try_for_each(|manifest| {
            if migrate::apply(&mut conn, manifest)? == migrate::Outcome::NewerMinor {
                newer_schema.push(manifest.id);
            }
            Ok(())
        });
        conn.pragma_update(None, "foreign_keys", "ON")?;
        migrated?;
        sync::install(&mut conn, plugs)?;

        Ok(Self {
            conn,
            device_id,
            newer_schema,
            plugs: plugs.iter().map(|m| **m).collect(),
            read_only: false,
            _app_lock: None,
        })
    }

    /// Identity of this device, generated on first open and stable afterwards.
    pub fn device_id(&self) -> Id {
        self.device_id
    }

    /// Plugs whose database was migrated by a newer minor version of the app. They work
    /// normally but ignore the newer additions; clients may suggest updating.
    pub fn plugs_on_newer_schema(&self) -> &[&'static str] {
        &self.newer_schema
    }

    /// The plugs of this database, as `export` and the merge strategies name them.
    pub fn plug_ids(&self) -> impl Iterator<Item = &'static str> {
        self.plugs.iter().map(|manifest| manifest.id)
    }

    /// Snapshot of the shared tables of `plugs` (all plugs if empty), to send to a peer.
    pub fn export(&self, plugs: &[&str]) -> Result<Snapshot> {
        let manifests: Vec<&Manifest> = self.plugs.iter().collect();
        sync::export(&self.conn, self.device_id, &manifests, plugs)
    }

    /// Merges a peer's snapshot. Both devices must merge each other's snapshot with the
    /// same options to converge.
    pub fn merge(&mut self, remote: &Snapshot, options: &MergeOptions) -> Result<MergeReport> {
        if self.read_only {
            return Err(CoreError::ReadOnly);
        }
        let manifests: Vec<&Manifest> = self.plugs.iter().collect();
        sync::merge(&mut self.conn, self.device_id, &manifests, remote, options)
    }

    /// Stored device name, if any.
    pub fn device_name(&self) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM _orgzr_meta WHERE key = 'device_name'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Trimmed, 1 to 63 bytes, no control characters; else `CoreError::InvalidName`.
    pub fn set_device_name(&mut self, name: &str) -> Result<()> {
        let name = valid_device_name(name).ok_or_else(|| {
            CoreError::InvalidName("1 to 63 bytes, no control characters".to_string())
        })?;
        self.conn.execute(
            "INSERT OR REPLACE INTO _orgzr_meta (key, value) VALUES ('device_name', ?1)",
            [name],
        )?;
        Ok(())
    }

    /// When a snapshot of this device was last merged here, in milliseconds. None if never.
    pub fn received_at(&self, device_id: Id) -> Result<Option<i64>> {
        sync::received_at(&self.conn, device_id)
    }

    /// A setting of this device, never synced nor exported.
    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM _orgzr_meta WHERE key = ?1",
                [setting_key(key)],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn set_setting(&mut self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO _orgzr_meta (key, value) VALUES (?1, ?2)",
            [setting_key(key).as_str(), value],
        )?;
        Ok(())
    }

    pub fn trusted_peers(&self) -> Result<Vec<TrustedPeer>> {
        let mut stmt = self.conn.prepare(
            "SELECT device_id, name, public_key, paired_at FROM _orgzr_trusted
             ORDER BY paired_at, device_id",
        )?;
        let rows = stmt.query_map([], |row| {
            let key: Vec<u8> = row.get(2)?;
            Ok(TrustedPeer {
                device_id: row.get(0)?,
                name: row.get(1)?,
                public_key: key.try_into().map_err(|_| {
                    orgzr_kit::rusqlite::Error::InvalidColumnType(
                        2,
                        "public_key".to_string(),
                        orgzr_kit::rusqlite::types::Type::Blob,
                    )
                })?,
                paired_at: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Inserts, or replaces the entry with the same `device_id`.
    pub fn trust_peer(&mut self, peer: &TrustedPeer) -> Result<()> {
        // One statement: OR REPLACE also drops the row that conflicts on the UNIQUE key.
        self.conn.execute(
            "INSERT OR REPLACE INTO _orgzr_trusted (device_id, name, public_key, paired_at)
             VALUES (?1, ?2, ?3, ?4)",
            (
                peer.device_id,
                &peer.name,
                &peer.public_key[..],
                peer.paired_at,
            ),
        )?;
        Ok(())
    }

    /// Returns false if the peer was not trusted.
    pub fn remove_peer(&mut self, device_id: Id) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM _orgzr_trusted WHERE device_id = ?1",
            [device_id],
        )? > 0)
    }

    /// Meal cards, ideas and plans.
    pub fn mealz(&mut self) -> Mealz<'_> {
        Mealz::new(self.ctx())
    }

    /// The shopping list.
    pub fn shopz(&mut self) -> Shopz<'_> {
        Shopz::new(self.ctx())
    }

    /// Household tasks.
    pub fn taskz(&mut self) -> Taskz<'_> {
        Taskz::new(self.ctx())
    }

    /// Adds the ingredients of a saved meal plan to the shopping list, skipping those
    /// already on it and not yet checked.
    pub fn plan_to_shopping(&mut self, plan_id: Id) -> Result<ImportReport> {
        let plan = self.mealz().get_plan(plan_id)?;
        let items: Vec<NewItem> = plan
            .cards
            .iter()
            .flat_map(|card| &card.ingredients)
            .map(|i| NewItem::new(i.name.clone(), i.quantity.clone()))
            .collect();
        Ok(self.shopz().import(&items, Source::MealPlan(plan.id))?)
    }

    /// Context handed to plugs.
    pub fn ctx(&mut self) -> PlugCtx<'_> {
        PlugCtx::new(&mut self.conn, self.device_id)
    }
}

/// A database never opened writable lacks the core tables.
fn is_missing_table(error: &orgzr_kit::rusqlite::Error) -> bool {
    matches!(error, orgzr_kit::rusqlite::Error::SqliteFailure(_, Some(msg))
        if msg.starts_with("no such table"))
}

fn open_lock_file(lock: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock)
        .map_err(|source| CoreError::Lock {
            lock: lock.to_path_buf(),
            source,
        })
}

/// Whether an app instance holds the lock of the database at `db`.
fn app_running(db: &Path) -> Result<bool> {
    let lock = lock_path(db);
    let file = match File::open(&lock) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(source) => return Err(CoreError::Lock { lock, source }),
    };
    // A shared lock conflicts only with the app's exclusive one. Released on drop, so a
    // tool never holds anything the app could wait on.
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(source)) => Err(CoreError::Lock { lock, source }),
    }
}

fn load_or_create_device_id(conn: &Connection) -> Result<Id> {
    // INSERT OR IGNORE then read back: if two processes race on first open, both end up
    // with the id that won.
    conn.execute(
        "INSERT OR IGNORE INTO _orgzr_meta (key, value) VALUES ('device_id', ?1)",
        [Id::new().to_string()],
    )?;
    let value: String = conn.query_row(
        "SELECT value FROM _orgzr_meta WHERE key = 'device_id'",
        [],
        |row| row.get(0),
    )?;
    value.parse().map_err(|_| CoreError::InvalidDeviceId(value))
}

/// Settings share a table with the identity of the device: they cannot take its keys.
fn setting_key(key: &str) -> String {
    format!("setting.{key}")
}

#[cfg(test)]
mod tests;
