//! The orgzr runner: owns the SQLite database, the device identity and the plugs.

mod error;
mod migrate;
mod statement;

use std::path::Path;
use std::time::Duration;

use orgzr_kit::rusqlite::Connection;
use orgzr_kit::{Id, Manifest, Plug, PlugCtx};

pub use error::{CoreError, Result, VersionLabel};
pub use orgzr_kit as kit;
pub use orgzr_mealz as mealz;
pub use orgzr_shopz as shopz;
pub use orgzr_taskz as taskz;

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

/// The main entry point for clients.
pub struct Core {
    conn: Connection,
    device_id: Id,
    newer_schema: Vec<&'static str>,
}

impl Core {
    /// Opens (or creates) the database at `path` and brings it up to date.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::init(Connection::open(path)?, PLUGS)
    }

    /// Opens a throwaway in-memory database, mainly for tests.
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, PLUGS)
    }

    fn init(mut conn: Connection, plugs: &[&Manifest]) -> Result<Self> {
        // Wait for another process (e.g. CLI and app) instead of failing at once.
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(CORE_SCHEMA)?;
        let device_id = load_or_create_device_id(&conn)?;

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

        Ok(Self {
            conn,
            device_id,
            newer_schema,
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

#[cfg(test)]
mod tests;
