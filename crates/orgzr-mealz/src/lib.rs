//! Mealz plug: meal cards, meal ideas and saved plans.

mod generator;
mod model;
mod schema;
mod store;

pub use generator::{BatchMode, CardFilters, FilterMode, Ideas, PlanConstraints, generate_ideas};
pub use model::{Card, CardPatch, Ingredient, NewCard, Plan, PlanKind};
pub use store::Mealz;

use orgzr_kit::{Manifest, Plug};

/// Marker type carrying the plug manifest.
pub struct MealzPlug;

impl Plug for MealzPlug {
    const MANIFEST: Manifest = schema::MANIFEST;
}

#[derive(Debug, thiserror::Error)]
pub enum MealzError {
    #[error("card {0} not found")]
    CardNotFound(String),
    #[error("plan {0} not found")]
    PlanNotFound(String),
    #[error("nothing matches '{0}'")]
    NotFound(String),
    #[error("'{0}' matches several items: give more characters")]
    AmbiguousId(String),
    #[error("unknown plan kind '{0}'")]
    UnknownPlanKind(String),
    #[error("no cards match the specified filters")]
    NoMatchingCards,
    #[error("{0}")]
    InvalidInput(String),
    #[error("database error: {0}")]
    Db(#[from] orgzr_kit::rusqlite::Error),
}

pub type Result<T> = std::result::Result<T, MealzError>;

#[cfg(test)]
mod tests;
