use std::collections::{BTreeSet, HashMap};

use orgzr_kit::rusqlite::{Connection, OptionalExtension, Transaction, params};
use orgzr_kit::{Id, PlugCtx, now_ms};
use rand::Rng;

use crate::generator::{self, Ideas, PlanConstraints};
use crate::model::{Card, CardPatch, Ingredient, NewCard, Plan, PlanKind};
use crate::{MealzError, Result};

/// Access to the meal cards and plans of this device's database.
pub struct Mealz<'a> {
    ctx: PlugCtx<'a>,
}

impl<'a> Mealz<'a> {
    pub fn new(ctx: PlugCtx<'a>) -> Self {
        Self { ctx }
    }

    // --- Cards ---

    pub fn add_card(&mut self, card: NewCard) -> Result<Card> {
        let name = clean_name(&card.name)?;
        check_batch(card.max_batch_size)?;
        let device = self.ctx.device_id();
        let id = Id::new();
        let tx = self.ctx.transaction()?;
        tx.execute(
            "INSERT INTO meal_card (id, updated_at, device_id, name, joker, max_batch_size)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, now_ms(), device, name, card.joker, card.max_batch_size],
        )?;
        for tag in normalize_tags(&card.tags) {
            insert_tag(&tx, device, id, &tag)?;
        }
        for (position, ingredient) in clean_ingredients(&card.ingredients)?.iter().enumerate() {
            insert_ingredient(&tx, device, id, ingredient, position)?;
        }
        tx.commit()?;
        self.get_card(id)
    }

    pub fn get_card(&self, id: Id) -> Result<Card> {
        load_card(self.ctx.conn(), id, false)?.ok_or_else(|| MealzError::CardNotFound(id.short()))
    }

    /// Live cards, sorted by name.
    pub fn list_cards(&self) -> Result<Vec<Card>> {
        let conn = self.ctx.conn();
        let mut stmt = conn.prepare(
            "SELECT id FROM meal_card WHERE deleted = 0 ORDER BY name COLLATE NOCASE, id",
        )?;
        let ids: Vec<Id> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        ids.into_iter()
            .map(|id| load_card(conn, id, false).map(|c| c.expect("listed card exists")))
            .collect()
    }

    pub fn update_card(&mut self, id: Id, patch: CardPatch) -> Result<Card> {
        self.get_card(id)?;
        let device = self.ctx.device_id();
        let tx = self.ctx.transaction()?;
        let name = patch.name.as_deref().map(clean_name).transpose()?;
        if let Some(size) = patch.max_batch_size {
            check_batch(size)?;
        }
        if name.is_some() || patch.joker.is_some() || patch.max_batch_size.is_some() {
            tx.execute(
                "UPDATE meal_card SET
                     name = COALESCE(?3, name),
                     joker = COALESCE(?4, joker),
                     max_batch_size = COALESCE(?5, max_batch_size),
                     updated_at = MAX(?2, updated_at + 1),
                     device_id = ?6
                 WHERE id = ?1",
                params![
                    id,
                    now_ms(),
                    name,
                    patch.joker,
                    patch.max_batch_size,
                    device
                ],
            )?;
        }
        if let Some(tags) = &patch.tags {
            replace_tags(&tx, device, id, &normalize_tags(tags))?;
        }
        if let Some(ingredients) = &patch.ingredients {
            replace_ingredients(&tx, device, id, &clean_ingredients(ingredients)?)?;
        }
        tx.commit()?;
        self.get_card(id)
    }

    /// Soft-deletes a card (tombstone, for sync). Its tags and ingredients are left as
    /// they are: the card's tombstone hides them, and saved plans can still show the
    /// card as it was.
    pub fn remove_card(&mut self, id: Id) -> Result<Card> {
        let card = self.get_card(id)?;
        let device = self.ctx.device_id();
        let tx = self.ctx.transaction()?;
        tombstone(&tx, "meal_card", id, device)?;
        tx.commit()?;
        Ok(card)
    }

    /// Finds a live card from the end of its ID (see [`Id::short`]) or the full ID.
    pub fn resolve_card(&self, id_or_suffix: &str) -> Result<Id> {
        resolve(self.ctx.conn(), "meal_card", id_or_suffix)
    }

    // --- Plans ---

    /// Draws meal ideas from the live cards. Nothing is saved.
    pub fn generate_ideas(
        &self,
        constraints: &PlanConstraints,
        rng: &mut impl Rng,
    ) -> Result<Ideas> {
        generator::generate_ideas(&self.list_cards()?, constraints, rng)
    }

    /// Saves a list of ideas as a plan.
    /// Fails on an empty list or a card that is no longer live.
    pub fn save_ideas(&mut self, cards: &[Card]) -> Result<Plan> {
        if cards.is_empty() {
            return Err(MealzError::InvalidInput("cannot save an empty plan".into()));
        }
        for card in cards {
            self.get_card(card.id)?;
        }
        let device = self.ctx.device_id();
        let id = Id::new();
        let tx = self.ctx.transaction()?;
        tx.execute(
            "INSERT INTO meal_plan (id, updated_at, device_id, kind) VALUES (?1, ?2, ?3, ?4)",
            params![id, now_ms(), device, PlanKind::Ideas.as_str()],
        )?;
        for (position, card) in cards.iter().enumerate() {
            tx.execute(
                "INSERT INTO meal_plan_entry
                     (id, updated_at, device_id, plan_id, card_id, position)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![Id::new(), now_ms(), device, id, card.id, position as i64],
            )?;
        }
        tx.commit()?;
        self.get_plan(id)
    }

    pub fn get_plan(&self, id: Id) -> Result<Plan> {
        let conn = self.ctx.conn();
        let kind: Option<String> = conn
            .query_row(
                "SELECT kind FROM meal_plan WHERE id = ?1 AND deleted = 0",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        let kind = kind.ok_or_else(|| MealzError::PlanNotFound(id.short()))?;
        let kind = PlanKind::parse(&kind).ok_or(MealzError::UnknownPlanKind(kind))?;
        let mut stmt = conn.prepare(
            "SELECT card_id FROM meal_plan_entry
             WHERE plan_id = ?1 AND deleted = 0 ORDER BY position, id",
        )?;
        let card_ids: Vec<Id> = stmt
            .query_map([id], |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        let cards = card_ids
            .into_iter()
            .filter_map(|card_id| load_card(conn, card_id, true).transpose())
            .collect::<Result<_>>()?;
        Ok(Plan {
            id,
            kind,
            created_at: id.created_at_ms().unwrap_or(0),
            cards,
        })
    }

    /// The most recently created live plan, if any.
    pub fn latest_plan(&self) -> Result<Option<Plan>> {
        // UUIDv7 IDs sort by creation time.
        let id: Option<Id> = self
            .ctx
            .conn()
            .query_row(
                "SELECT id FROM meal_plan WHERE deleted = 0 ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        id.map(|id| self.get_plan(id)).transpose()
    }

    pub fn resolve_plan(&self, id_or_suffix: &str) -> Result<Id> {
        resolve(self.ctx.conn(), "meal_plan", id_or_suffix)
    }
}

// --- Helpers ---

fn clean_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(MealzError::InvalidInput("name cannot be empty".into()));
    }
    Ok(name.to_string())
}

fn check_batch(size: u8) -> Result<()> {
    if size == 0 {
        return Err(MealzError::InvalidInput(
            "max batch size must be at least 1".into(),
        ));
    }
    Ok(())
}

pub(crate) fn normalize_tags(tags: &[String]) -> BTreeSet<String> {
    tags.iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect()
}

/// Trims names and quantities, drops empty quantities, rejects empty names and
/// duplicate names (case-insensitive).
fn clean_ingredients(ingredients: &[Ingredient]) -> Result<Vec<Ingredient>> {
    let mut seen = BTreeSet::new();
    let mut cleaned = Vec::new();
    for ingredient in ingredients {
        let name = ingredient.name.trim();
        if name.is_empty() {
            return Err(MealzError::InvalidInput(
                "ingredient name cannot be empty".into(),
            ));
        }
        if !seen.insert(name.to_lowercase()) {
            return Err(MealzError::InvalidInput(format!(
                "ingredient '{name}' is listed twice"
            )));
        }
        let quantity = ingredient
            .quantity
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(String::from);
        cleaned.push(Ingredient {
            name: name.to_string(),
            quantity,
        });
    }
    Ok(cleaned)
}

fn insert_tag(tx: &Transaction, device: Id, card: Id, tag: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO meal_tag (id, updated_at, device_id, card_id, tag)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![Id::new(), now_ms(), device, card, tag],
    )?;
    Ok(())
}

fn insert_ingredient(
    tx: &Transaction,
    device: Id,
    card: Id,
    ingredient: &Ingredient,
    position: usize,
) -> Result<()> {
    tx.execute(
        "INSERT INTO meal_ingredient (id, updated_at, device_id, card_id, name, quantity, position)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            Id::new(),
            now_ms(),
            device,
            card,
            ingredient.name,
            ingredient.quantity,
            position as i64
        ],
    )?;
    Ok(())
}

fn tombstone(tx: &Transaction, table: &str, id: Id, device: Id) -> Result<()> {
    tx.execute(
        &format!(
            "UPDATE {table} SET deleted = 1, updated_at = MAX(?2, updated_at + 1), device_id = ?3
             WHERE id = ?1"
        ),
        params![id, now_ms(), device],
    )?;
    Ok(())
}

/// Row-level diff, so concurrent edits on two devices merge tag by tag during sync.
fn replace_tags(tx: &Transaction, device: Id, card: Id, tags: &BTreeSet<String>) -> Result<()> {
    let mut stmt = tx.prepare("SELECT id, tag FROM meal_tag WHERE card_id = ?1 AND deleted = 0")?;
    let current: Vec<(Id, String)> = stmt
        .query_map([card], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut kept = BTreeSet::new();
    for (row_id, tag) in current {
        if tags.contains(&tag) && kept.insert(tag) {
            continue;
        }
        tombstone(tx, "meal_tag", row_id, device)?;
    }
    for tag in tags.difference(&kept) {
        insert_tag(tx, device, card, tag)?;
    }
    Ok(())
}

/// Row-level diff by ingredient name (case-insensitive): unchanged rows are untouched.
fn replace_ingredients(
    tx: &Transaction,
    device: Id,
    card: Id,
    ingredients: &[Ingredient],
) -> Result<()> {
    let mut stmt = tx.prepare(
        "SELECT id, name, quantity, position FROM meal_ingredient
         WHERE card_id = ?1 AND deleted = 0",
    )?;
    let current: Vec<(Id, String, Option<String>, i64)> = stmt
        .query_map([card], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let mut by_name: HashMap<String, (Id, String, Option<String>, i64)> = HashMap::new();
    for row in current {
        let key = row.1.to_lowercase();
        if let Some(duplicate) = by_name.insert(key, row) {
            tombstone(tx, "meal_ingredient", duplicate.0, device)?;
        }
    }
    for (position, ingredient) in ingredients.iter().enumerate() {
        let position = position as i64;
        match by_name.remove(&ingredient.name.to_lowercase()) {
            Some((row_id, name, quantity, old_position)) => {
                if name != ingredient.name
                    || quantity != ingredient.quantity
                    || old_position != position
                {
                    tx.execute(
                        "UPDATE meal_ingredient SET name = ?2, quantity = ?3, position = ?4,
                             updated_at = MAX(?5, updated_at + 1), device_id = ?6
                         WHERE id = ?1",
                        params![
                            row_id,
                            ingredient.name,
                            ingredient.quantity,
                            position,
                            now_ms(),
                            device
                        ],
                    )?;
                }
            }
            None => insert_ingredient(tx, device, card, ingredient, position as usize)?,
        }
    }
    for (row_id, ..) in by_name.into_values() {
        tombstone(tx, "meal_ingredient", row_id, device)?;
    }
    Ok(())
}

/// Loads a card. With `include_deleted`, soft-deleted cards are returned too (for plans).
fn load_card(conn: &Connection, id: Id, include_deleted: bool) -> Result<Option<Card>> {
    let row = conn
        .query_row(
            "SELECT name, joker, max_batch_size, deleted FROM meal_card WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, u8>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((name, joker, max_batch_size, deleted)) = row else {
        return Ok(None);
    };
    if deleted && !include_deleted {
        return Ok(None);
    }
    let mut stmt = conn.prepare("SELECT tag FROM meal_tag WHERE card_id = ?1 AND deleted = 0")?;
    let tags = stmt
        .query_map([id], |row| row.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    let mut stmt = conn.prepare(
        "SELECT name, quantity FROM meal_ingredient WHERE card_id = ?1 AND deleted = 0
         ORDER BY position, id",
    )?;
    let ingredients = stmt
        .query_map([id], |row| {
            Ok(Ingredient {
                name: row.get(0)?,
                quantity: row.get(1)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(Some(Card {
        id,
        name,
        joker,
        max_batch_size,
        tags,
        ingredients,
    }))
}

fn resolve(conn: &Connection, table: &str, id_or_suffix: &str) -> Result<Id> {
    let needle = id_or_suffix.trim().to_lowercase();
    if let Ok(id) = needle.parse::<Id>() {
        let live: Option<i64> = conn
            .query_row(
                &format!("SELECT 1 FROM {table} WHERE id = ?1 AND deleted = 0"),
                [id],
                |row| row.get(0),
            )
            .optional()?;
        return live
            .map(|_| id)
            .ok_or_else(|| MealzError::NotFound(id_or_suffix.to_string()));
    }
    if needle.len() < 4 || !needle.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(MealzError::InvalidInput(format!(
            "'{id_or_suffix}' is not an ID (give at least its last 4 characters)"
        )));
    }
    let mut stmt = conn.prepare(&format!(
        "SELECT id FROM {table} WHERE deleted = 0 AND replace(id, '-', '') LIKE '%' || ?1"
    ))?;
    let matches: Vec<Id> = stmt
        .query_map([&needle], |row| row.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    match matches.as_slice() {
        [id] => Ok(*id),
        [] => Err(MealzError::NotFound(id_or_suffix.to_string())),
        _ => Err(MealzError::AmbiguousId(id_or_suffix.to_string())),
    }
}
