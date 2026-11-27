//! Store tests on an in-memory database. The core's own tests check that the schema
//! passes every migration rule; here the migrations are simply executed.

use orgzr_kit::rusqlite::Connection;
use orgzr_kit::{Id, PlugCtx};
use rand::SeedableRng;
use rand::rngs::StdRng;

use super::*;

fn db() -> (Connection, Id) {
    let conn = Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    for migration in MealzPlug::MANIFEST.migrations {
        conn.execute_batch(migration.sql).unwrap();
    }
    (conn, Id::new())
}

fn ratatouille() -> NewCard {
    NewCard {
        tags: vec![" Veggie".into(), "summer".into(), "VEGGIE".into()],
        ingredients: vec![
            Ingredient::new("courgette"),
            Ingredient::with_quantity("tomato", " 3 "),
            Ingredient::with_quantity("garlic", "  "),
        ],
        max_batch_size: 3,
        ..NewCard::new("  Ratatouille ")
    }
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn add_and_get_card_normalizes_input() {
    let (mut conn, device) = db();
    let mut mealz = Mealz::new(PlugCtx::new(&mut conn, device));
    let card = mealz.add_card(ratatouille()).unwrap();

    assert_eq!(card.name, "Ratatouille");
    assert_eq!(card.max_batch_size, 3);
    assert_eq!(
        card.tags.iter().map(String::as_str).collect::<Vec<_>>(),
        ["summer", "veggie"]
    );
    assert_eq!(
        card.ingredients,
        vec![
            Ingredient::new("courgette"),
            Ingredient::with_quantity("tomato", "3"),
            Ingredient::new("garlic"),
        ]
    );
    assert_eq!(mealz.get_card(card.id).unwrap(), card);
}

#[test]
fn invalid_input_is_rejected() {
    let (mut conn, device) = db();
    let mut mealz = Mealz::new(PlugCtx::new(&mut conn, device));
    for bad in [
        NewCard::new("   "),
        NewCard {
            max_batch_size: 0,
            ..NewCard::new("x")
        },
        NewCard {
            ingredients: vec![Ingredient::new("egg"), Ingredient::new("EGG")],
            ..NewCard::new("x")
        },
    ] {
        assert!(matches!(
            mealz.add_card(bad),
            Err(MealzError::InvalidInput(_))
        ));
    }
    assert!(mealz.list_cards().unwrap().is_empty());
}

#[test]
fn list_is_sorted_and_hides_deleted() {
    let (mut conn, device) = db();
    let mut mealz = Mealz::new(PlugCtx::new(&mut conn, device));
    mealz.add_card(NewCard::new("pasta")).unwrap();
    let chili = mealz.add_card(NewCard::new("Chili")).unwrap();
    mealz.add_card(NewCard::new("omelette")).unwrap();
    mealz.remove_card(chili.id).unwrap();

    let names: Vec<String> = mealz
        .list_cards()
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(names, ["omelette", "pasta"]);
    assert!(matches!(
        mealz.get_card(chili.id),
        Err(MealzError::CardNotFound(_))
    ));
}

#[test]
fn remove_tombstones_only_the_card() {
    let (mut conn, device) = db();
    {
        let mut mealz = Mealz::new(PlugCtx::new(&mut conn, device));
        let card = mealz.add_card(ratatouille()).unwrap();
        mealz.remove_card(card.id).unwrap();
    }
    // The card row stays (for sync), marked deleted; children are hidden through it.
    assert_eq!(
        count(&conn, "SELECT COUNT(*) FROM meal_card WHERE deleted = 1"),
        1
    );
    assert_eq!(
        count(&conn, "SELECT COUNT(*) FROM meal_tag WHERE deleted = 0"),
        2
    );
    let mealz = Mealz::new(PlugCtx::new(&mut conn, device));
    assert!(mealz.list_cards().unwrap().is_empty());
}

#[test]
fn update_changes_fields_and_diffs_children() {
    let (mut conn, device) = db();
    let card = Mealz::new(PlugCtx::new(&mut conn, device))
        .add_card(ratatouille())
        .unwrap();
    let courgette_id: String = conn
        .query_row(
            "SELECT id FROM meal_ingredient WHERE name = 'courgette'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let veggie_id: String = conn
        .query_row("SELECT id FROM meal_tag WHERE tag = 'veggie'", [], |row| {
            row.get(0)
        })
        .unwrap();

    let other_device = Id::new();
    let updated = {
        let mut mealz = Mealz::new(PlugCtx::new(&mut conn, other_device));
        mealz
            .update_card(
                card.id,
                CardPatch {
                    name: Some("Ratatouille niçoise".into()),
                    joker: Some(false),
                    tags: Some(vec!["veggie".into(), "provence".into()]),
                    ingredients: Some(vec![
                        Ingredient::new("courgette"),
                        Ingredient::with_quantity("Tomato", "4"),
                        Ingredient::new("pepper"),
                    ]),
                    ..Default::default()
                },
            )
            .unwrap()
    };

    assert_eq!(updated.name, "Ratatouille niçoise");
    assert_eq!(updated.max_batch_size, 3, "untouched field kept");
    assert_eq!(
        updated.tags.iter().map(String::as_str).collect::<Vec<_>>(),
        ["provence", "veggie"]
    );
    assert_eq!(
        updated.ingredients,
        vec![
            Ingredient::new("courgette"),
            Ingredient::with_quantity("Tomato", "4"),
            Ingredient::new("pepper"),
        ]
    );

    // Unchanged child rows are kept as is (same id, untouched device), so a concurrent
    // edit on another device does not conflict with them.
    let (same_courgette, courgette_device): (String, String) = conn
        .query_row(
            "SELECT id, device_id FROM meal_ingredient WHERE name = 'courgette' AND deleted = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(same_courgette, courgette_id);
    assert_eq!(courgette_device, device.to_string());
    let same_veggie: String = conn
        .query_row(
            "SELECT id FROM meal_tag WHERE tag = 'veggie' AND deleted = 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(same_veggie, veggie_id);
    // Removed ones are tombstoned by the editing device.
    let garlic: (bool, String) = conn
        .query_row(
            "SELECT deleted, device_id FROM meal_ingredient WHERE name = 'garlic'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(garlic, (true, other_device.to_string()));
}

#[test]
fn update_bumps_updated_at_monotonically() {
    let (mut conn, device) = db();
    let card = Mealz::new(PlugCtx::new(&mut conn, device))
        .add_card(NewCard::new("Chili"))
        .unwrap();
    // Pretend the last change happened in the future (clock skew).
    conn.execute("UPDATE meal_card SET updated_at = 9999999999999", [])
        .unwrap();
    Mealz::new(PlugCtx::new(&mut conn, device))
        .update_card(
            card.id,
            CardPatch {
                joker: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        count(&conn, "SELECT updated_at FROM meal_card"),
        10_000_000_000_000
    );
}

#[test]
fn resolve_by_suffix() {
    let (mut conn, device) = db();
    let mut mealz = Mealz::new(PlugCtx::new(&mut conn, device));
    let card = mealz.add_card(NewCard::new("Chili")).unwrap();
    assert_eq!(mealz.resolve_card(&card.id.short()).unwrap(), card.id);
    assert_eq!(
        mealz.resolve_card(&card.id.short().to_uppercase()).unwrap(),
        card.id
    );
    assert_eq!(mealz.resolve_card(&card.id.to_string()).unwrap(), card.id);
    assert!(matches!(
        mealz.resolve_card("zz"),
        Err(MealzError::InvalidInput(_))
    ));
    assert!(matches!(
        mealz.resolve_card("0000000000"),
        Err(MealzError::NotFound(_)) | Err(MealzError::AmbiguousId(_))
    ));
}

#[test]
fn generate_save_and_reload_plan() {
    let (mut conn, device) = db();
    let mut mealz = Mealz::new(PlugCtx::new(&mut conn, device));
    mealz.add_card(ratatouille()).unwrap();
    mealz.add_card(NewCard::new("Omelette")).unwrap();
    mealz
        .add_card(NewCard {
            joker: true,
            ..NewCard::new("Leftovers")
        })
        .unwrap();

    let ideas = mealz
        .generate_ideas(&PlanConstraints::default(), &mut StdRng::seed_from_u64(1))
        .unwrap();
    assert!(!ideas.cards.is_empty());
    assert!(ideas.cards.iter().all(|c| !c.joker));

    let plan = mealz.save_ideas(&ideas.cards).unwrap();
    assert_eq!(plan.kind, PlanKind::Ideas);
    assert_eq!(plan.cards, ideas.cards);
    assert!(plan.created_at > 0);
    assert_eq!(mealz.latest_plan().unwrap().unwrap(), plan);
    assert_eq!(mealz.resolve_plan(&plan.id.short()).unwrap(), plan.id);
}

#[test]
fn saved_plan_keeps_deleted_cards() {
    let (mut conn, device) = db();
    let mut mealz = Mealz::new(PlugCtx::new(&mut conn, device));
    let card = mealz.add_card(ratatouille()).unwrap();
    let plan = mealz.save_ideas(std::slice::from_ref(&card)).unwrap();
    mealz.remove_card(card.id).unwrap();

    let reloaded = mealz.get_plan(plan.id).unwrap();
    assert_eq!(reloaded.cards, vec![card]);
}

#[test]
fn latest_plan_is_none_without_plans() {
    let (mut conn, device) = db();
    let mealz = Mealz::new(PlugCtx::new(&mut conn, device));
    assert!(mealz.latest_plan().unwrap().is_none());
}

#[test]
fn plan_shows_deleted_card_as_last_edited() {
    let (mut conn, device) = db();
    let mut mealz = Mealz::new(PlugCtx::new(&mut conn, device));
    let card = mealz.add_card(ratatouille()).unwrap();
    let edited = mealz
        .update_card(
            card.id,
            CardPatch {
                tags: Some(vec!["veggie".into()]),
                ingredients: Some(vec![
                    Ingredient::new("courgette"),
                    Ingredient::new("tomatoes"),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
    let plan = mealz.save_ideas(std::slice::from_ref(&edited)).unwrap();
    mealz.remove_card(card.id).unwrap();

    // Tags and ingredients removed by the edit must not come back.
    assert_eq!(mealz.get_plan(plan.id).unwrap().cards, vec![edited]);
}

#[test]
fn ingredient_reorder_and_case_rename_update_rows_in_place() {
    let (mut conn, device) = db();
    let card = Mealz::new(PlugCtx::new(&mut conn, device))
        .add_card(ratatouille())
        .unwrap();
    let rows_before = count(&conn, "SELECT COUNT(*) FROM meal_ingredient");
    let updated = Mealz::new(PlugCtx::new(&mut conn, device))
        .update_card(
            card.id,
            CardPatch {
                ingredients: Some(vec![
                    Ingredient::with_quantity("Tomato", "3"),
                    Ingredient::new("garlic"),
                    Ingredient::new("courgette"),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        updated.ingredients,
        vec![
            Ingredient::with_quantity("Tomato", "3"),
            Ingredient::new("garlic"),
            Ingredient::new("courgette"),
        ]
    );
    // Same rows, updated in place: no tombstone, no new row.
    assert_eq!(
        count(&conn, "SELECT COUNT(*) FROM meal_ingredient"),
        rows_before
    );
    assert_eq!(
        count(
            &conn,
            "SELECT COUNT(*) FROM meal_ingredient WHERE deleted = 1"
        ),
        0
    );
}

#[test]
fn duplicate_child_rows_from_concurrent_edits_collapse_on_next_edit() {
    let (mut conn, device) = db();
    let card = Mealz::new(PlugCtx::new(&mut conn, device))
        .add_card(ratatouille())
        .unwrap();
    // Simulate a sync that brought the same tag and ingredient from another device.
    conn.execute(
        "INSERT INTO meal_tag (id, updated_at, device_id, card_id, tag)
         VALUES (?1, 1, 'other', ?2, 'veggie')",
        orgzr_kit::rusqlite::params![Id::new(), card.id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO meal_ingredient (id, updated_at, device_id, card_id, name, position)
         VALUES (?1, 1, 'other', ?2, 'Courgette', 9)",
        orgzr_kit::rusqlite::params![Id::new(), card.id],
    )
    .unwrap();

    let updated = Mealz::new(PlugCtx::new(&mut conn, device))
        .update_card(
            card.id,
            CardPatch {
                tags: Some(vec!["veggie".into(), "summer".into()]),
                ingredients: Some(card.ingredients.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(updated.tags.len(), 2);
    assert_eq!(updated.ingredients, card.ingredients);
    assert_eq!(
        count(
            &conn,
            "SELECT COUNT(*) FROM meal_tag WHERE deleted = 0 AND tag = 'veggie'"
        ),
        1
    );
    assert_eq!(
        count(
            &conn,
            "SELECT COUNT(*) FROM meal_ingredient WHERE deleted = 0 AND lower(name) = 'courgette'"
        ),
        1
    );
}

#[test]
fn saving_empty_or_deleted_ideas_is_rejected() {
    let (mut conn, device) = db();
    let mut mealz = Mealz::new(PlugCtx::new(&mut conn, device));
    assert!(matches!(
        mealz.save_ideas(&[]),
        Err(MealzError::InvalidInput(_))
    ));
    let card = mealz.add_card(NewCard::new("Chili")).unwrap();
    mealz.remove_card(card.id).unwrap();
    assert!(matches!(
        mealz.save_ideas(&[card]),
        Err(MealzError::CardNotFound(_))
    ));
}

#[test]
fn full_id_of_deleted_card_does_not_resolve() {
    let (mut conn, device) = db();
    let mut mealz = Mealz::new(PlugCtx::new(&mut conn, device));
    let card = mealz.add_card(NewCard::new("Chili")).unwrap();
    mealz.remove_card(card.id).unwrap();
    assert!(matches!(
        mealz.resolve_card(&card.id.to_string()),
        Err(MealzError::NotFound(_))
    ));
}
