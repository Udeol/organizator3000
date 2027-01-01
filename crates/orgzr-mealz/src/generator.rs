//! Meal ideas generator. Pure: takes cards and an RNG, returns ideas.

use std::collections::{BTreeSet, HashMap, HashSet};

use rand::Rng;
use rand::seq::SliceRandom;

use crate::model::Card;
use crate::store::normalize_tags;
use crate::{MealzError, Result};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum FilterMode {
    /// The card must match every filter value.
    All,
    /// The card must match at least one filter value.
    #[default]
    Any,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum BatchMode {
    /// Batchable and single-meal cards.
    #[default]
    Allow,
    /// Only cards with max batch size > 1.
    Only,
    /// Only cards with max batch size 1.
    Prevent,
}

#[derive(Debug, Default, Clone)]
pub struct CardFilters {
    /// Case-insensitive substring of the name; empty matches all.
    pub name_contains: String,
    pub tags: Vec<String>,
    pub tag_mode: FilterMode,
    /// Ingredient names, case-insensitive.
    pub ingredients: Vec<String>,
    pub ingredient_mode: FilterMode,
    pub allow_jokers: bool,
    pub batch_mode: BatchMode,
}

#[derive(Debug, Clone)]
pub struct PlanConstraints {
    pub number_of_meals: u8,
    pub filters: CardFilters,
    /// Never the same card twice in a row.
    pub no_consecutive: bool,
    /// Max times a card appears in the raw schedule; 0 means no limit.
    pub max_repeats_per_plan: u8,
}

impl Default for PlanConstraints {
    fn default() -> Self {
        Self {
            number_of_meals: 7,
            filters: CardFilters::default(),
            no_consecutive: true,
            max_repeats_per_plan: 0,
        }
    }
}

/// Generated ideas: distinct non-joker cards, in draw order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ideas {
    pub cards: Vec<Card>,
    pub warnings: Vec<String>,
}

pub fn generate_ideas(
    cards: &[Card],
    constraints: &PlanConstraints,
    rng: &mut impl Rng,
) -> Result<Ideas> {
    let candidates: Vec<&Card> = cards
        .iter()
        .filter(|card| matches(card, &constraints.filters))
        .collect();
    if candidates.is_empty() {
        return Err(MealzError::NoMatchingCards);
    }
    let (schedule, mut warnings) = raw_schedule(&candidates, constraints, rng);

    let mut seen = HashSet::new();
    let ideas: Vec<Card> = schedule
        .iter()
        .filter(|card| !card.joker && seen.insert(card.id))
        .map(|card| (*card).clone())
        .collect();
    if ideas.len() < schedule.len() {
        warnings.push("Jokers and repeated meals are not listed as separate ideas.".into());
    }
    Ok(Ideas {
        cards: ideas,
        warnings,
    })
}

fn matches(card: &Card, filters: &CardFilters) -> bool {
    let name_ok = filters.name_contains.trim().is_empty()
        || card
            .name
            .to_lowercase()
            .contains(&filters.name_contains.trim().to_lowercase());
    let batch_ok = match filters.batch_mode {
        BatchMode::Allow => true,
        BatchMode::Only => card.max_batch_size > 1,
        BatchMode::Prevent => card.max_batch_size <= 1,
    };
    let wanted_tags = normalize_tags(&filters.tags);
    let tags_ok = set_matches(&wanted_tags, &card.tags, filters.tag_mode);
    let wanted_ingredients = lowercase_set(&filters.ingredients);
    let card_ingredients: BTreeSet<String> = card
        .ingredients
        .iter()
        .map(|i| i.name.to_lowercase())
        .collect();
    let ingredients_ok = set_matches(
        &wanted_ingredients,
        &card_ingredients,
        filters.ingredient_mode,
    );
    let joker_ok = filters.allow_jokers || !card.joker;
    name_ok && batch_ok && tags_ok && ingredients_ok && joker_ok
}

fn lowercase_set(values: &[String]) -> BTreeSet<String> {
    values
        .iter()
        .map(|v| v.trim().to_lowercase())
        .filter(|v| !v.is_empty())
        .collect()
}

fn set_matches(wanted: &BTreeSet<String>, have: &BTreeSet<String>, mode: FilterMode) -> bool {
    wanted.is_empty()
        || match mode {
            FilterMode::All => wanted.is_subset(have),
            FilterMode::Any => !wanted.is_disjoint(have),
        }
}

/// Draws a raw schedule: each card is available `max_batch_size` times, shuffled, then
/// picked in order while respecting the repetition constraints when possible.
fn raw_schedule<'c>(
    candidates: &[&'c Card],
    constraints: &PlanConstraints,
    rng: &mut impl Rng,
) -> (Vec<&'c Card>, Vec<String>) {
    let wanted = constraints.number_of_meals as usize;
    let mut schedule: Vec<&Card> = Vec::with_capacity(wanted);
    let mut warnings = Vec::new();

    let mut inventory: Vec<&Card> = candidates
        .iter()
        .flat_map(|card| std::iter::repeat_n(*card, card.max_batch_size as usize))
        .collect();
    inventory.shuffle(rng);

    let mut counts: HashMap<_, u8> = HashMap::new();
    let mut relaxed = false;
    while schedule.len() < wanted {
        if inventory.is_empty() {
            warnings.push(format!(
                "Ran out of meal portions: {} of {wanted} meals planned.",
                schedule.len()
            ));
            break;
        }
        let allowed = |card: &&Card| {
            let consecutive =
                constraints.no_consecutive && schedule.last().is_some_and(|l| l.id == card.id);
            let over_limit = constraints.max_repeats_per_plan > 0
                && counts.get(&card.id).copied().unwrap_or(0) >= constraints.max_repeats_per_plan;
            !consecutive && !over_limit
        };
        let index = match inventory.iter().position(allowed) {
            Some(index) => index,
            None => {
                relaxed = true;
                0
            }
        };
        let card = inventory.remove(index);
        *counts.entry(card.id).or_insert(0) += 1;
        schedule.push(card);
    }
    if relaxed {
        warnings
            .push("Could not satisfy all repetition constraints; some meals repeat.".to_string());
    }
    (schedule, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Ingredient;
    use orgzr_kit::Id;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    fn card(name: &str, tags: &[&str], ingredients: &[&str], batch: u8, joker: bool) -> Card {
        Card {
            id: Id::new(),
            name: name.into(),
            joker,
            max_batch_size: batch,
            tags: tags.iter().map(|t| t.to_string()).collect(),
            ingredients: ingredients.iter().map(|i| Ingredient::new(*i)).collect(),
        }
    }

    fn library() -> Vec<Card> {
        vec![
            card(
                "Ratatouille",
                &["veggie", "summer"],
                &["courgette", "tomato"],
                3,
                false,
            ),
            card("Chili", &["spicy"], &["beans", "tomato"], 4, false),
            card("Omelette", &["veggie", "quick"], &["eggs"], 1, false),
            card(
                "Pasta pesto",
                &["veggie", "quick"],
                &["pasta", "basil"],
                1,
                false,
            ),
            card("Leftovers", &[], &[], 2, true),
        ]
    }

    fn rng(seed: u64) -> StdRng {
        StdRng::seed_from_u64(seed)
    }

    fn names(cards: &[Card]) -> Vec<&str> {
        cards.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn same_seed_same_ideas() {
        let cards = library();
        let c = PlanConstraints::default();
        let a = generate_ideas(&cards, &c, &mut rng(42)).unwrap();
        let b = generate_ideas(&cards, &c, &mut rng(42)).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn ideas_are_distinct_and_never_jokers() {
        let cards = library();
        let c = PlanConstraints {
            number_of_meals: 10,
            filters: CardFilters {
                allow_jokers: true,
                ..Default::default()
            },
            ..Default::default()
        };
        for seed in 0..50 {
            let ideas = generate_ideas(&cards, &c, &mut rng(seed)).unwrap();
            let mut seen = HashSet::new();
            assert!(ideas.cards.iter().all(|card| seen.insert(card.id)));
            assert!(ideas.cards.iter().all(|card| !card.joker));
        }
    }

    #[test]
    fn jokers_excluded_unless_allowed() {
        let only_joker = vec![card("Leftovers", &[], &[], 2, true)];
        let c = PlanConstraints::default();
        assert!(matches!(
            generate_ideas(&only_joker, &c, &mut rng(1)),
            Err(MealzError::NoMatchingCards)
        ));
    }

    #[test]
    fn tag_filters_any_and_all() {
        let cards = library();
        let any = PlanConstraints {
            number_of_meals: 20,
            filters: CardFilters {
                tags: vec!["Quick".into(), "spicy".into()],
                tag_mode: FilterMode::Any,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut got = names(&generate_ideas(&cards, &any, &mut rng(3)).unwrap().cards)
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        got.sort();
        assert_eq!(got, ["Chili", "Omelette", "Pasta pesto"]);

        let all = PlanConstraints {
            filters: CardFilters {
                tags: vec!["veggie".into(), "summer".into()],
                tag_mode: FilterMode::All,
                ..Default::default()
            },
            ..any
        };
        let ideas = generate_ideas(&cards, &all, &mut rng(3)).unwrap();
        assert_eq!(names(&ideas.cards), ["Ratatouille"]);
    }

    #[test]
    fn ingredient_and_name_filters() {
        let cards = library();
        let c = PlanConstraints {
            number_of_meals: 20,
            filters: CardFilters {
                ingredients: vec!["TOMATO".into()],
                name_contains: "chi".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let ideas = generate_ideas(&cards, &c, &mut rng(5)).unwrap();
        assert_eq!(names(&ideas.cards), ["Chili"]);
    }

    #[test]
    fn batch_modes() {
        let cards = library();
        let only = PlanConstraints {
            number_of_meals: 20,
            filters: CardFilters {
                batch_mode: BatchMode::Only,
                ..Default::default()
            },
            ..Default::default()
        };
        let ideas = generate_ideas(&cards, &only, &mut rng(7)).unwrap();
        assert!(ideas.cards.iter().all(|c| c.max_batch_size > 1));

        let prevent = PlanConstraints {
            filters: CardFilters {
                batch_mode: BatchMode::Prevent,
                ..Default::default()
            },
            ..only
        };
        let ideas = generate_ideas(&cards, &prevent, &mut rng(7)).unwrap();
        assert!(ideas.cards.iter().all(|c| c.max_batch_size == 1));
    }

    #[test]
    fn raw_schedule_respects_constraints_and_portions() {
        let cards = library();
        let candidates: Vec<&Card> = cards.iter().filter(|c| !c.joker).collect();
        let c = PlanConstraints {
            number_of_meals: 6,
            no_consecutive: true,
            max_repeats_per_plan: 2,
            ..Default::default()
        };
        let mut relaxed_runs = 0;
        for seed in 0..100 {
            let (schedule, warnings) = raw_schedule(&candidates, &c, &mut rng(seed));
            assert_eq!(schedule.len(), 6);
            // The draw is greedy and may corner itself; it then says so.
            if !warnings.is_empty() {
                relaxed_runs += 1;
                continue;
            }
            assert!(schedule.windows(2).all(|w| w[0].id != w[1].id));
            let mut counts: HashMap<Id, u8> = HashMap::new();
            for card in &schedule {
                *counts.entry(card.id).or_insert(0) += 1;
            }
            for card in &schedule {
                assert!(counts[&card.id] <= 2.min(card.max_batch_size));
            }
        }
        assert!(
            relaxed_runs < 20,
            "greedy draw cornered itself {relaxed_runs}/100 times"
        );
    }

    #[test]
    fn running_out_of_portions_warns() {
        let cards = [card("Omelette", &[], &[], 1, false)];
        let refs: Vec<&Card> = cards.iter().collect();
        let c = PlanConstraints {
            number_of_meals: 3,
            ..Default::default()
        };
        let (schedule, warnings) = raw_schedule(&refs, &c, &mut rng(0));
        assert_eq!(schedule.len(), 1);
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn unsatisfiable_constraints_are_relaxed_with_warning() {
        let cards = [card("Chili", &[], &[], 4, false)];
        let refs: Vec<&Card> = cards.iter().collect();
        let c = PlanConstraints {
            number_of_meals: 3,
            no_consecutive: true,
            ..Default::default()
        };
        let (schedule, warnings) = raw_schedule(&refs, &c, &mut rng(0));
        assert_eq!(schedule.len(), 3);
        assert!(warnings.iter().any(|w| w.contains("repetition")));
    }
}
