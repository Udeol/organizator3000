//! Shopz plug: the household shopping list.

use orgzr_kit::rows::{self, LookupError, tombstone};
use orgzr_kit::rusqlite::types::Value;
use orgzr_kit::rusqlite::{Connection, OptionalExtension, params};
use orgzr_kit::{Id, Manifest, Migration, Plug, PlugCtx, SyncPolicy, TableSpec, Version, now_ms};

const V1: &str = "
CREATE TABLE shopping_item (
    id             TEXT PRIMARY KEY NOT NULL,
    updated_at     INTEGER NOT NULL,
    device_id      TEXT NOT NULL,
    deleted        INTEGER NOT NULL DEFAULT 0,
    name           TEXT NOT NULL,
    quantity       TEXT,
    checked        INTEGER NOT NULL DEFAULT 0,
    source         TEXT NOT NULL DEFAULT 'manual', -- 'manual' or 'meal_plan'
    source_ref     TEXT                            -- e.g. the meal plan id
);
";

/// Marker type carrying the plug manifest.
pub struct ShopzPlug;

impl Plug for ShopzPlug {
    const MANIFEST: Manifest = Manifest {
        id: "shopz",
        version: Version::new(1, 0, 0),
        migrations: &[Migration {
            version: 1,
            introduced_in: Version::new(1, 0, 0),
            sql: V1,
        }],
        tables: &[TableSpec {
            name: "shopping_item",
            sync: SyncPolicy::Shared,
        }],
    };
}

#[derive(Debug, thiserror::Error)]
pub enum ShopzError {
    #[error("item {0} not found")]
    ItemNotFound(String),
    #[error(transparent)]
    Lookup(#[from] LookupError),
    #[error("{0}")]
    InvalidInput(String),
    #[error("database error: {0}")]
    Db(#[from] orgzr_kit::rusqlite::Error),
}

pub type Result<T> = std::result::Result<T, ShopzError>;

/// Where an item comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Manual,
    /// Imported from a saved meal plan.
    MealPlan(Id),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: Id,
    pub name: String,
    /// Free text, optional ("3", "500 g", "a bit").
    pub quantity: Option<String>,
    pub checked: bool,
    pub source: Source,
}

/// Something to buy, before it is on the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewItem {
    pub name: String,
    pub quantity: Option<String>,
}

impl NewItem {
    pub fn new(name: impl Into<String>, quantity: Option<String>) -> Self {
        Self {
            name: name.into(),
            quantity,
        }
    }
}

/// Outcome of adding several items at once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub added: Vec<Item>,
    /// Names already on the list (unchecked), left as they were.
    pub skipped: Vec<String>,
}

/// Access to the shopping list of this device's database.
pub struct Shopz<'a> {
    ctx: PlugCtx<'a>,
}

impl<'a> Shopz<'a> {
    pub fn new(ctx: PlugCtx<'a>) -> Self {
        Self { ctx }
    }

    /// Adds one item by hand. Duplicates are allowed: the user asked for it.
    pub fn add(&mut self, item: NewItem) -> Result<Item> {
        let item = clean(item)?;
        let id = Id::new();
        insert(
            self.ctx.conn(),
            self.ctx.device_id(),
            id,
            &item,
            &Source::Manual,
        )?;
        self.get(id)
    }

    /// Adds items from another feature (e.g. a meal plan). An item whose name is already
    /// on the list and not checked yet is skipped (case-insensitive), keeping the
    /// existing quantity: free-text quantities cannot be added up.
    pub fn import(&mut self, items: &[NewItem], source: Source) -> Result<ImportReport> {
        let device = self.ctx.device_id();
        let tx = self.ctx.transaction()?;
        let mut report = ImportReport::default();
        let mut added_ids = Vec::new();
        for item in items {
            let item = clean(item.clone())?;
            let on_list: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM shopping_item
                     WHERE deleted = 0 AND checked = 0 AND lower(name) = lower(?1)",
                    [&item.name],
                    |row| row.get(0),
                )
                .optional()?;
            if on_list.is_some() {
                report.skipped.push(item.name);
                continue;
            }
            let id = Id::new();
            insert(&tx, device, id, &item, &source)?;
            added_ids.push(id);
        }
        tx.commit()?;
        for id in added_ids {
            report.added.push(self.get(id)?);
        }
        Ok(report)
    }

    pub fn get(&self, id: Id) -> Result<Item> {
        self.ctx
            .conn()
            .query_row(
                &format!("SELECT {COLUMNS} FROM shopping_item WHERE id = ?1 AND deleted = 0"),
                [id],
                read_item,
            )
            .optional()?
            .ok_or_else(|| ShopzError::ItemNotFound(id.short()))
    }

    /// The name of an item, removed or not.
    pub fn name(&self, id: Id) -> Result<String> {
        self.ctx
            .conn()
            .query_row(
                "SELECT name FROM shopping_item WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| ShopzError::ItemNotFound(id.short()))
    }

    /// Unchecked items first, then checked ones; each group in the order added.
    pub fn list(&self) -> Result<Vec<Item>> {
        let conn = self.ctx.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM shopping_item WHERE deleted = 0 ORDER BY checked, id"
        ))?;
        let items = stmt
            .query_map([], read_item)?
            .collect::<std::result::Result<_, _>>()?;
        Ok(items)
    }

    pub fn set_checked(&mut self, id: Id, checked: bool) -> Result<Item> {
        self.get(id)?;
        self.ctx.conn().execute(
            "UPDATE shopping_item SET checked = ?2,
                 updated_at = MAX(?3, updated_at + 1), device_id = ?4
             WHERE id = ?1 AND checked != ?2",
            params![id, checked, now_ms(), self.ctx.device_id()],
        )?;
        self.get(id)
    }

    pub fn remove(&mut self, id: Id) -> Result<Item> {
        let item = self.get(id)?;
        tombstone(self.ctx.conn(), "shopping_item", id, self.ctx.device_id())?;
        Ok(item)
    }

    /// Removes every checked item; returns how many.
    pub fn clear_checked(&mut self) -> Result<usize> {
        let device = self.ctx.device_id();
        let tx = self.ctx.transaction()?;
        let ids: Vec<Id> = {
            let mut stmt =
                tx.prepare("SELECT id FROM shopping_item WHERE deleted = 0 AND checked = 1")?;
            stmt.query_map([], |row| row.get(0))?
                .collect::<std::result::Result<_, _>>()?
        };
        for id in &ids {
            tombstone(&tx, "shopping_item", *id, device)?;
        }
        tx.commit()?;
        Ok(ids.len())
    }

    /// Finds a live item from the end of its ID or the full ID.
    pub fn resolve(&self, id_or_suffix: &str) -> Result<Id> {
        Ok(rows::resolve_id(
            self.ctx.conn(),
            "shopping_item",
            id_or_suffix,
        )?)
    }
}

const COLUMNS: &str = "id, name, quantity, checked, source, source_ref";

fn read_item(row: &orgzr_kit::rusqlite::Row) -> orgzr_kit::rusqlite::Result<Item> {
    let source: String = row.get(4)?;
    // A merged row holds what the peer sent: what only a newer version understands must not
    // make the list unreadable.
    let source_ref: Option<String> = row.get(5)?;
    let checked: Value = row.get(3)?;
    Ok(Item {
        id: row.get(0)?,
        name: row.get(1)?,
        quantity: row.get(2)?,
        checked: matches!(checked, Value::Integer(n) if n != 0),
        source: match (source.as_str(), source_ref.and_then(|id| id.parse().ok())) {
            ("meal_plan", Some(plan)) => Source::MealPlan(plan),
            // Unknown sources (from a newer version) read as manual.
            _ => Source::Manual,
        },
    })
}

fn clean(item: NewItem) -> Result<NewItem> {
    let name = item.name.trim();
    if name.is_empty() {
        return Err(ShopzError::InvalidInput("item name cannot be empty".into()));
    }
    let quantity = item
        .quantity
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(String::from);
    Ok(NewItem {
        name: name.to_string(),
        quantity,
    })
}

fn insert(conn: &Connection, device: Id, id: Id, item: &NewItem, source: &Source) -> Result<()> {
    let (source, source_ref) = match source {
        Source::Manual => ("manual", None),
        Source::MealPlan(plan) => ("meal_plan", Some(*plan)),
    };
    conn.execute(
        "INSERT INTO shopping_item
             (id, updated_at, device_id, name, quantity, source, source_ref)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id,
            now_ms(),
            device,
            item.name,
            item.quantity,
            source,
            source_ref
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> (Connection, Id) {
        let conn = Connection::open_in_memory().unwrap();
        for migration in ShopzPlug::MANIFEST.migrations {
            conn.execute_batch(migration.sql).unwrap();
        }
        (conn, Id::new())
    }

    fn item(name: &str, quantity: Option<&str>) -> NewItem {
        NewItem::new(name, quantity.map(String::from))
    }

    #[test]
    fn add_cleans_input_and_allows_manual_duplicates() {
        let (mut conn, device) = db();
        let mut shop = Shopz::new(PlugCtx::new(&mut conn, device));
        let a = shop.add(item("  carrots ", Some("  "))).unwrap();
        assert_eq!(a.name, "carrots");
        assert_eq!(a.quantity, None);
        assert_eq!(a.source, Source::Manual);
        assert!(!a.checked);
        shop.add(item("Carrots", Some("1 kg"))).unwrap();
        assert_eq!(shop.list().unwrap().len(), 2);
        assert!(matches!(
            shop.add(item(" ", None)),
            Err(ShopzError::InvalidInput(_))
        ));
    }

    #[test]
    fn the_name_of_a_removed_item_is_still_known() {
        let (mut conn, device) = db();
        let mut shop = Shopz::new(PlugCtx::new(&mut conn, device));
        let id = shop.add(item("carrots", None)).unwrap().id;
        shop.remove(id).unwrap();
        assert_eq!(shop.name(id).unwrap(), "carrots");
        assert!(matches!(
            shop.name(Id::new()),
            Err(ShopzError::ItemNotFound(_))
        ));
    }

    #[test]
    fn import_skips_unchecked_duplicates_only() {
        let (mut conn, device) = db();
        let mut shop = Shopz::new(PlugCtx::new(&mut conn, device));
        shop.add(item("Carrots", Some("2"))).unwrap();
        let milk = shop.add(item("milk", None)).unwrap();
        shop.set_checked(milk.id, true).unwrap();

        let plan = Id::new();
        let report = shop
            .import(
                &[
                    item("carrots", Some("3")),
                    item("milk", None),
                    item("eggs", Some("6")),
                    item("Eggs", None),
                ],
                Source::MealPlan(plan),
            )
            .unwrap();

        // Carrots already wanted: kept with its quantity. Milk was bought (checked):
        // needed again. The second "Eggs" duplicates the first one of this import.
        assert_eq!(report.skipped, ["carrots", "Eggs"]);
        let added: Vec<(&str, Option<&str>)> = report
            .added
            .iter()
            .map(|i| (i.name.as_str(), i.quantity.as_deref()))
            .collect();
        assert_eq!(added, [("milk", None), ("eggs", Some("6"))]);
        assert!(
            report
                .added
                .iter()
                .all(|i| i.source == Source::MealPlan(plan))
        );
        let carrots = shop
            .list()
            .unwrap()
            .into_iter()
            .find(|i| i.name == "Carrots");
        assert_eq!(carrots.unwrap().quantity.as_deref(), Some("2"));
    }

    #[test]
    fn import_with_invalid_item_adds_nothing() {
        let (mut conn, device) = db();
        let mut shop = Shopz::new(PlugCtx::new(&mut conn, device));
        assert!(
            shop.import(&[item("eggs", None), item("", None)], Source::Manual)
                .is_err()
        );
        assert!(shop.list().unwrap().is_empty());
    }

    #[test]
    fn list_puts_checked_last_in_added_order() {
        let (mut conn, device) = db();
        let mut shop = Shopz::new(PlugCtx::new(&mut conn, device));
        let a = shop.add(item("a", None)).unwrap();
        shop.add(item("b", None)).unwrap();
        shop.add(item("c", None)).unwrap();
        shop.set_checked(a.id, true).unwrap();
        let names: Vec<String> = shop.list().unwrap().into_iter().map(|i| i.name).collect();
        assert_eq!(names, ["b", "c", "a"]);
    }

    #[test]
    fn check_uncheck_remove_and_clear() {
        let (mut conn, device) = db();
        let mut shop = Shopz::new(PlugCtx::new(&mut conn, device));
        let a = shop.add(item("a", None)).unwrap();
        let b = shop.add(item("b", None)).unwrap();
        let c = shop.add(item("c", None)).unwrap();

        assert!(shop.set_checked(a.id, true).unwrap().checked);
        assert!(!shop.set_checked(a.id, false).unwrap().checked);
        shop.set_checked(a.id, true).unwrap();
        shop.set_checked(b.id, true).unwrap();
        shop.remove(c.id).unwrap();
        assert!(matches!(shop.get(c.id), Err(ShopzError::ItemNotFound(_))));

        assert_eq!(shop.clear_checked().unwrap(), 2);
        assert!(shop.list().unwrap().is_empty());
        // Tombstones stay for sync.
        let rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM shopping_item WHERE deleted = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 3);
    }

    #[test]
    fn checking_twice_does_not_touch_the_row() {
        let (mut conn, device) = db();
        let id = {
            let mut shop = Shopz::new(PlugCtx::new(&mut conn, device));
            let a = shop.add(item("a", None)).unwrap();
            shop.set_checked(a.id, true).unwrap();
            a.id
        };
        let before: i64 = conn
            .query_row("SELECT updated_at FROM shopping_item", [], |r| r.get(0))
            .unwrap();
        Shopz::new(PlugCtx::new(&mut conn, Id::new()))
            .set_checked(id, true)
            .unwrap();
        let (after, device_after): (i64, String) = conn
            .query_row("SELECT updated_at, device_id FROM shopping_item", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(after, before);
        assert_eq!(device_after, device.to_string());
    }

    #[test]
    fn resolve_by_suffix() {
        let (mut conn, device) = db();
        let mut shop = Shopz::new(PlugCtx::new(&mut conn, device));
        let a = shop.add(item("a", None)).unwrap();
        assert_eq!(shop.resolve(&a.id.short()).unwrap(), a.id);
    }
}
