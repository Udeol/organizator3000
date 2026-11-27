use clap::{Parser, Subcommand};
use orgzr_core::Core;
use std::collections::HashSet;

/// A modular assistant to organize your daily chaos.
#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Commands for the Mealz plug.
    Mealz(MealzArgs),
}

#[derive(Parser, Debug)]
struct MealzArgs {
    #[command(subcommand)]
    command: MealzCommands,
}

#[derive(Subcommand, Debug)]
enum MealzCommands {
    /// Add a new meal card.
    Add {
        /// The name of the meal.
        name: String,

        /// A comma-separated list of tags.
        #[arg(short, long)]
        tags: Option<String>,

        /// A comma-separated list of ingredients.
        #[arg(short, long)]
        ingredients: Option<String>,

        /// How many meals one cooking session can cover (default: 1).
        #[arg(short, long)]
        batch: Option<u8>,
    },
    /// List all existing meal cards.
    List,
}

/// Splits a comma-separated list, trimming whitespace and dropping empty items.
fn parse_list(s: &str) -> HashSet<String> {
    s.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(String::from)
        .collect()
}

fn main() {
    let cli = Cli::parse();
    // Meal cards are still in memory: nothing is persisted between runs yet.
    let mut core = match Core::open_in_memory() {
        Ok(core) => core,
        Err(e) => {
            eprintln!("❌ Error: {}", e);
            std::process::exit(1);
        }
    };

    match cli.command {
        Commands::Mealz(args) => match args.command {
            MealzCommands::Add {
                name,
                tags,
                ingredients,
                batch,
            } => {
                // Parse comma-separated strings into HashSets
                let tags_set = tags.as_deref().map(parse_list).unwrap_or_default();
                let ingredients_set = ingredients.as_deref().map(parse_list).unwrap_or_default();

                match core.mealz.add_card(name, tags_set, ingredients_set, batch) {
                    Ok(card) => println!(
                        "✅ Card '{}' (ID: {}) created successfully.",
                        card.name, card.id
                    ),
                    Err(e) => eprintln!("❌ Error: {}", e),
                }
                // In a real application, we would save the state of the core to a database here.
            }
            MealzCommands::List => {
                let cards = core.mealz.list_cards();
                if cards.is_empty() {
                    println!("No meal cards found.");
                } else {
                    println!("--- Meal Card Library ---");
                    for card in cards {
                        println!("[{}] {}", card.id, card.name);
                        // To display HashSet content nicely, we can iterate and join
                        let tags_str: Vec<String> = card.tags.iter().cloned().collect();
                        let ingredients_str: Vec<String> =
                            card.ingredients.iter().cloned().collect();
                        println!("  Tags: {}", tags_str.join(", "));
                        println!("  Ingredients: {}", ingredients_str.join(", "));
                        println!("-------------------------");
                    }
                }
            }
        },
    }
}
