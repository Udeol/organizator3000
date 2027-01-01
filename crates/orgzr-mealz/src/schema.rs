use orgzr_kit::{Manifest, Migration, SyncPolicy, TableSpec, Version};

// Foreign keys are DEFERRABLE INITIALLY DEFERRED so a future sync can insert rows of a
// transaction in any order (a child may arrive before its parent).
const V1: &str = "
CREATE TABLE meal_card (
    id             TEXT PRIMARY KEY NOT NULL,
    updated_at     INTEGER NOT NULL,
    device_id      TEXT NOT NULL,
    deleted        INTEGER NOT NULL DEFAULT 0,
    name           TEXT NOT NULL,
    joker          INTEGER NOT NULL DEFAULT 0,
    max_batch_size INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE meal_tag (
    id         TEXT PRIMARY KEY NOT NULL,
    updated_at INTEGER NOT NULL,
    device_id  TEXT NOT NULL,
    deleted    INTEGER NOT NULL DEFAULT 0,
    card_id    TEXT NOT NULL REFERENCES meal_card (id) DEFERRABLE INITIALLY DEFERRED,
    tag        TEXT NOT NULL
);
CREATE INDEX meal_tag_card ON meal_tag (card_id);

CREATE TABLE meal_ingredient (
    id         TEXT PRIMARY KEY NOT NULL,
    updated_at INTEGER NOT NULL,
    device_id  TEXT NOT NULL,
    deleted    INTEGER NOT NULL DEFAULT 0,
    card_id    TEXT NOT NULL REFERENCES meal_card (id) DEFERRABLE INITIALLY DEFERRED,
    name       TEXT NOT NULL,
    quantity   TEXT,
    position   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX meal_ingredient_card ON meal_ingredient (card_id);

CREATE TABLE meal_plan (
    id         TEXT PRIMARY KEY NOT NULL,
    updated_at INTEGER NOT NULL,
    device_id  TEXT NOT NULL,
    deleted    INTEGER NOT NULL DEFAULT 0,
    kind       TEXT NOT NULL -- 'ideas' or 'weekly'
);

CREATE TABLE meal_plan_entry (
    id         TEXT PRIMARY KEY NOT NULL,
    updated_at INTEGER NOT NULL,
    device_id  TEXT NOT NULL,
    deleted    INTEGER NOT NULL DEFAULT 0,
    plan_id    TEXT NOT NULL REFERENCES meal_plan (id) DEFERRABLE INITIALLY DEFERRED,
    card_id    TEXT NOT NULL REFERENCES meal_card (id) DEFERRABLE INITIALLY DEFERRED,
    position   INTEGER NOT NULL,
    day        INTEGER, -- weekly plans: 0 = Monday ... 6 = Sunday
    slot       TEXT     -- weekly plans: 'lunch' or 'dinner'
);
CREATE INDEX meal_plan_entry_plan ON meal_plan_entry (plan_id);
";

const fn shared(name: &'static str) -> TableSpec {
    TableSpec {
        name,
        sync: SyncPolicy::Shared,
    }
}

pub(crate) const MANIFEST: Manifest = Manifest {
    id: "mealz",
    version: Version::new(1, 0, 0),
    migrations: &[Migration {
        version: 1,
        introduced_in: Version::new(1, 0, 0),
        sql: V1,
    }],
    tables: &[
        shared("meal_card"),
        shared("meal_tag"),
        shared("meal_ingredient"),
        shared("meal_plan"),
        shared("meal_plan_entry"),
    ],
};
