use std::collections::BTreeSet;

use orgzr_kit::Id;

/// An ingredient of a meal. The quantity is optional free text ("3", "500 g", "a bit").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ingredient {
    pub name: String,
    pub quantity: Option<String>,
}

impl Ingredient {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            quantity: None,
        }
    }

    pub fn with_quantity(name: impl Into<String>, quantity: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            quantity: Some(quantity.into()),
        }
    }
}

/// A meal card, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub id: Id,
    pub name: String,
    /// A placeholder meal (leftovers, eating out...): fills a slot in a plan but never
    /// shows up in the ideas list.
    pub joker: bool,
    /// How many meals one cooking session covers.
    pub max_batch_size: u8,
    /// Lowercased, trimmed.
    pub tags: BTreeSet<String>,
    pub ingredients: Vec<Ingredient>,
}

/// Input to create a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCard {
    pub name: String,
    pub joker: bool,
    pub max_batch_size: u8,
    pub tags: Vec<String>,
    pub ingredients: Vec<Ingredient>,
}

impl NewCard {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            joker: false,
            max_batch_size: 1,
            tags: Vec::new(),
            ingredients: Vec::new(),
        }
    }
}

/// Changes to apply to a card; `None` leaves a field as is. Tags and ingredients are
/// replaced as a whole when given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CardPatch {
    pub name: Option<String>,
    pub joker: Option<bool>,
    pub max_batch_size: Option<u8>,
    pub tags: Option<Vec<String>>,
    pub ingredients: Option<Vec<Ingredient>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanKind {
    /// A list of meal ideas for the coming days, no schedule.
    Ideas,
    /// Meals placed on (day, lunch/dinner) slots. Not generated yet.
    Weekly,
}

impl PlanKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            PlanKind::Ideas => "ideas",
            PlanKind::Weekly => "weekly",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "ideas" => Some(PlanKind::Ideas),
            "weekly" => Some(PlanKind::Weekly),
            _ => None,
        }
    }
}

/// A saved meal plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub id: Id,
    pub kind: PlanKind,
    /// Unix time in milliseconds.
    pub created_at: i64,
    /// Cards in plan order. A card deleted after the plan was saved still appears.
    pub cards: Vec<Card>,
}
