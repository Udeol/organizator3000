//! Developer CLI to exercise the orgzr core. Not the end-user interface.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod net;

use clap::{Args, Parser, Subcommand, ValueEnum};
use std::collections::BTreeMap;

use orgzr_core::kit::Id;
use orgzr_core::mealz::{
    BatchMode, Card, CardFilters, CardPatch, FilterMode, Ingredient, NewCard, Plan,
    PlanConstraints, PlanKind,
};
use orgzr_core::shopz::{Item, NewItem};
use orgzr_core::taskz::{NewTask, Task, TaskPatch};
use orgzr_core::{Core, MergeOptions, MergeReport, Snapshot, Strategy};
use rand::SeedableRng;
use rand::rngs::StdRng;

/// A modular assistant to organize your daily chaos (developer CLI).
#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Cli {
    /// Database file. Defaults to $ORGZR_DB, then the platform data directory.
    /// If the orgzr app is running, the CLI switches to read-only debug mode.
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    /// Print diagnostics (database path, device, schema state) to stderr.
    #[arg(short, long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Meal cards, ideas and plans.
    #[command(subcommand)]
    Mealz(MealzCommand),
    /// The shopping list.
    #[command(subcommand)]
    Shop(ShopCommand),
    /// Household tasks.
    #[command(subcommand)]
    Task(TaskCommand),
    /// Sync with another device: over the local network (pair once, then `serve` / `with`), or
    /// through snapshot files.
    #[command(subcommand)]
    Sync(SyncCommand),
    /// Show or set this device's name (shown to the devices it pairs with).
    Name {
        #[command(subcommand)]
        command: Option<net::NameCommand>,
    },
    /// Trusted devices and pairing over the local network.
    #[command(subcommand)]
    Peer(net::PeerCommand),
}

/// File-based sync. On device A: `sync export -o a.json`. On device B:
/// `sync import a.json --reply b.json`. Back on A: `sync import b.json`.
#[derive(Subcommand, Debug)]
enum SyncCommand {
    /// Write this device's snapshot.
    Export {
        /// Output file (stdout if omitted).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Plugs to include, comma-separated (all if omitted).
        #[arg(short, long)]
        plugs: Option<String>,
    },
    /// Merge a peer's snapshot.
    Import {
        file: PathBuf,
        /// Write our snapshot for the peer here first (needed unless the file is a reply).
        #[arg(short, long)]
        reply: Option<PathBuf>,
        /// Conflict strategy: merge, prefer-me, prefer-them, mirror-me, mirror-them.
        /// Repeat as `plug=strategy` to override one plug. Defaults to merge, or to the
        /// strategies written in a reply.
        #[arg(short, long)]
        strategy: Vec<String>,
    },
    /// Wait for a paired device and sync with it over the local network.
    ///
    /// The calling device chooses the strategies, and they apply here too: `mirror-*` makes
    /// this device an exact copy of the caller (deletions included) or the reverse. Pair
    /// only devices you trust with all your data.
    Serve(net::ListenArgs),
    /// Sync with a paired device that runs `sync serve`.
    With(net::WithArgs),
}

#[derive(Subcommand, Debug)]
enum TaskCommand {
    /// Add a task.
    Add {
        title: String,
        /// Due date, YYYY-MM-DD.
        #[arg(short, long)]
        due: Option<String>,
        #[arg(short, long)]
        notes: Option<String>,
    },
    /// Show tasks (open first, by due date; done last).
    List,
    /// Change a task.
    Edit {
        id: String,
        #[arg(long)]
        title: Option<String>,
        /// Due date, YYYY-MM-DD.
        #[arg(short, long, conflicts_with = "no_due")]
        due: Option<String>,
        /// Remove the due date.
        #[arg(long)]
        no_due: bool,
        #[arg(short, long, conflicts_with = "no_notes")]
        notes: Option<String>,
        /// Remove the notes.
        #[arg(long)]
        no_notes: bool,
    },
    /// Mark a task as done.
    Done { id: String },
    /// Mark a task as open again.
    Undo { id: String },
    /// Delete a task.
    Rm { id: String },
    /// Delete all done tasks.
    Clear,
}

#[derive(Subcommand, Debug)]
enum ShopCommand {
    /// Add an item.
    Add {
        name: String,
        /// Free-text quantity ("3", "500 g", "a bit").
        #[arg(short, long)]
        quantity: Option<String>,
    },
    /// Show the list (checked items last).
    List,
    /// Mark an item as bought.
    Check { id: String },
    /// Mark an item as not bought.
    Uncheck { id: String },
    /// Delete an item.
    Rm { id: String },
    /// Delete all checked items.
    Clear,
    /// Add the ingredients of a saved meal plan (latest by default).
    FromPlan { plan: Option<String> },
}

#[derive(Subcommand, Debug)]
enum MealzCommand {
    /// Add a meal card.
    Add {
        name: String,
        #[command(flatten)]
        fields: CardFields,
        /// Mark as joker (leftovers, eating out...): fills plans, never listed as idea.
        #[arg(long)]
        joker: bool,
    },
    /// List meal cards.
    List,
    /// Show one card (ID or its last characters).
    Show { id: String },
    /// Change a card. Tags and ingredients, when given, replace the current ones.
    Edit {
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        fields: CardFields,
        #[arg(long)]
        joker: Option<bool>,
    },
    /// Delete a card.
    Rm { id: String },
    /// Draw meal ideas from the cards.
    Ideas(IdeasArgs),
    /// Show a saved plan (latest by default).
    Plan { id: Option<String> },
}

#[derive(Args, Debug)]
struct CardFields {
    /// Comma-separated tags.
    #[arg(short, long)]
    tags: Option<String>,
    /// Comma-separated ingredients, each optionally `name:quantity`
    /// (e.g. "carrots, tomatoes:3, flour:500 g").
    #[arg(short, long)]
    ingredients: Option<String>,
    /// How many meals one cooking session covers.
    #[arg(short, long)]
    batch: Option<u8>,
}

#[derive(Args, Debug)]
struct IdeasArgs {
    /// Number of meals to plan for.
    #[arg(short = 'n', long, default_value_t = 7)]
    meals: u8,
    /// Only cards with these tags (comma-separated).
    #[arg(short, long)]
    tags: Option<String>,
    /// Require all tags instead of any.
    #[arg(long)]
    all_tags: bool,
    /// Only cards with these ingredients (comma-separated).
    #[arg(short, long)]
    ingredients: Option<String>,
    /// Require all ingredients instead of any.
    #[arg(long)]
    all_ingredients: bool,
    /// Only cards whose name contains this text.
    #[arg(long)]
    name: Option<String>,
    /// Let jokers take slots (they are still not listed as ideas).
    #[arg(long)]
    jokers: bool,
    #[arg(long, value_enum, default_value_t = Batch::Allow)]
    batch: Batch,
    /// Allow the same meal twice in a row.
    #[arg(long)]
    allow_consecutive: bool,
    /// Max times one card may be drawn (0 = no limit).
    #[arg(long, default_value_t = 0)]
    max_repeats: u8,
    /// Seed for a reproducible draw.
    #[arg(long)]
    seed: Option<u64>,
    /// Save the ideas as a plan.
    #[arg(long)]
    save: bool,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
enum Batch {
    Allow,
    Only,
    Prevent,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}

type AnyResult<T> = Result<T, Box<dyn std::error::Error>>;

fn run(cli: Cli) -> AnyResult<()> {
    let path = match cli.db.clone() {
        Some(path) => path,
        None => orgzr_core::default_db_path()?,
    };
    let mut core = Core::open_tool(&path)?;
    // Debug mode: the app holds the database, so the CLI only inspects it, verbosely.
    let verbose = cli.verbose || core.read_only();
    if core.read_only() {
        eprintln!("[debug] the orgzr app is running: read-only debug mode");
        if cli.command.writes() {
            return Err("this command writes; close the app first".into());
        }
    }
    if verbose {
        eprintln!("[debug] database: {}", path.display());
        eprintln!("[debug] device: {}", core.device_id());
    }
    for plug in core.plugs_on_newer_schema() {
        eprintln!(
            "Warning: plug '{plug}' was migrated by a newer app version; newer data is ignored."
        );
    }
    match cli.command {
        Command::Mealz(command) => mealz(&mut core, command),
        Command::Shop(command) => shop(&mut core, command),
        Command::Task(command) => task(&mut core, command),
        Command::Sync(command) => sync(&mut core, &path, command),
        Command::Name { command } => net::name(&mut core, command),
        Command::Peer(command) => net::peer(&mut core, &path, command),
    }
}

impl Command {
    /// Whether the command changes the database (refused in debug mode).
    fn writes(&self) -> bool {
        match self {
            Command::Mealz(c) => match c {
                MealzCommand::List | MealzCommand::Show { .. } | MealzCommand::Plan { .. } => false,
                MealzCommand::Ideas(args) => args.save,
                _ => true,
            },
            Command::Shop(c) => !matches!(c, ShopCommand::List),
            Command::Task(c) => !matches!(c, TaskCommand::List),
            Command::Sync(c) => !matches!(c, SyncCommand::Export { .. }),
            Command::Name { command } => command.is_some(),
            Command::Peer(c) => !matches!(c, net::PeerCommand::List),
        }
    }
}

fn mealz(core: &mut Core, command: MealzCommand) -> AnyResult<()> {
    let mut mealz = core.mealz();
    match command {
        MealzCommand::Add {
            name,
            fields,
            joker,
        } => {
            let card = mealz.add_card(NewCard {
                joker,
                max_batch_size: fields.batch.unwrap_or(1),
                tags: fields.tags.as_deref().map(parse_list).unwrap_or_default(),
                ingredients: fields
                    .ingredients
                    .as_deref()
                    .map(parse_ingredients)
                    .unwrap_or_default(),
                ..NewCard::new(name)
            })?;
            println!("Added [{}] {}", card.id.short(), card.name);
        }
        MealzCommand::List => {
            let cards = mealz.list_cards()?;
            if cards.is_empty() {
                println!("No meal cards yet.");
            }
            for card in cards {
                println!("{}", card_line(&card));
            }
        }
        MealzCommand::Show { id } => {
            let card = mealz.get_card(mealz.resolve_card(&id)?)?;
            print_card(&card);
        }
        MealzCommand::Edit {
            id,
            name,
            fields,
            joker,
        } => {
            let id = mealz.resolve_card(&id)?;
            let card = mealz.update_card(
                id,
                CardPatch {
                    name,
                    joker,
                    max_batch_size: fields.batch,
                    tags: fields.tags.as_deref().map(parse_list),
                    ingredients: fields.ingredients.as_deref().map(parse_ingredients),
                },
            )?;
            print_card(&card);
        }
        MealzCommand::Rm { id } => {
            let card = mealz.remove_card(mealz.resolve_card(&id)?)?;
            println!("Deleted [{}] {}", card.id.short(), card.name);
        }
        MealzCommand::Ideas(args) => {
            let constraints = constraints(&args);
            let mut rng = match args.seed {
                Some(seed) => StdRng::seed_from_u64(seed),
                None => StdRng::from_os_rng(),
            };
            let ideas = mealz.generate_ideas(&constraints, &mut rng)?;
            for warning in &ideas.warnings {
                eprintln!("Note: {warning}");
            }
            for card in &ideas.cards {
                println!("{}", card_line(card));
            }
            if ideas.cards.is_empty() {
                println!("No ideas (only jokers were drawn).");
            } else if args.save {
                let plan = mealz.save_ideas(&ideas.cards)?;
                println!("Saved as plan [{}]", plan.id.short());
            }
        }
        MealzCommand::Plan { id } => {
            let plan = match id {
                Some(id) => Some(mealz.get_plan(mealz.resolve_plan(&id)?)?),
                None => mealz.latest_plan()?,
            };
            match plan {
                Some(plan) => print_plan(&plan),
                None => println!("No saved plan yet (use `mealz ideas --save`)."),
            }
        }
    }
    Ok(())
}

fn shop(core: &mut Core, command: ShopCommand) -> AnyResult<()> {
    match command {
        ShopCommand::Add { name, quantity } => {
            let item = core.shopz().add(NewItem::new(name, quantity))?;
            println!("Added {}", item_line(&item));
        }
        ShopCommand::List => {
            let items = core.shopz().list()?;
            if items.is_empty() {
                println!("The shopping list is empty.");
            }
            for item in items {
                println!("{}", item_line(&item));
            }
        }
        ShopCommand::Check { id } => {
            let mut shopz = core.shopz();
            let item = shopz.set_checked(shopz.resolve(&id)?, true)?;
            println!("{}", item_line(&item));
        }
        ShopCommand::Uncheck { id } => {
            let mut shopz = core.shopz();
            let item = shopz.set_checked(shopz.resolve(&id)?, false)?;
            println!("{}", item_line(&item));
        }
        ShopCommand::Rm { id } => {
            let mut shopz = core.shopz();
            let item = shopz.remove(shopz.resolve(&id)?)?;
            println!("Deleted {}", item_line(&item));
        }
        ShopCommand::Clear => {
            let removed = core.shopz().clear_checked()?;
            println!("Removed {removed} checked item(s).");
        }
        ShopCommand::FromPlan { plan } => {
            let plan_id = {
                let mealz = core.mealz();
                match plan {
                    Some(plan) => mealz.resolve_plan(&plan)?,
                    None => {
                        mealz
                            .latest_plan()?
                            .ok_or("no saved plan yet (use `mealz ideas --save`)")?
                            .id
                    }
                }
            };
            let report = core.plan_to_shopping(plan_id)?;
            for item in &report.added {
                println!("Added {}", item_line(item));
            }
            if !report.skipped.is_empty() {
                println!("Already on the list: {}", report.skipped.join(", "));
            }
        }
    }
    Ok(())
}

fn sync(core: &mut Core, db: &Path, command: SyncCommand) -> AnyResult<()> {
    match command {
        SyncCommand::Export { output, plugs } => {
            let plugs = plugs.as_deref().map(parse_list).unwrap_or_default();
            let plugs: Vec<&str> = plugs.iter().map(String::as_str).collect();
            let json = core.export(&plugs)?.to_json()?;
            match output {
                Some(path) => std::fs::write(path, json)?,
                None => println!("{json}"),
            }
        }
        SyncCommand::Import {
            file,
            reply,
            strategy,
        } => {
            let remote = Snapshot::from_json(&std::fs::read_to_string(file)?)?;
            let plugs: Vec<String> = remote.plugs.iter().map(|p| p.id.clone()).collect();
            let mut strategies = if strategy.is_empty() && !remote.strategies.is_empty() {
                remote.strategies.clone()
            } else {
                parse_strategies(&strategy, &plugs, core.device_id(), remote.device_id)?
            };
            strategies.retain(|plug, _| plugs.contains(plug));

            let acked_seq = match (&reply, remote.ack) {
                (Some(path), _) => {
                    let names: Vec<&str> = plugs.iter().map(String::as_str).collect();
                    let mut ours = core.export(&names)?;
                    ours.ack = Some(remote.seq);
                    ours.strategies = strategies.clone();
                    std::fs::write(path, ours.to_json()?)?;
                    println!(
                        "Reply written to {}: import it on the other device.",
                        path.display()
                    );
                    Some(ours.seq)
                }
                (None, Some(ack)) => Some(ack),
                (None, None) => {
                    eprintln!(
                        "Warning: the other device has not received this device's data; \
                         use --reply to send it."
                    );
                    None
                }
            };
            let report = core.merge(
                &remote,
                &MergeOptions {
                    strategies,
                    acked_seq,
                },
            )?;
            print_report(&report);
        }
        SyncCommand::Serve(args) => net::sync_serve(core, db, &args)?,
        SyncCommand::With(args) => net::sync_with(core, db, args)?,
    }
    Ok(())
}

/// `merge`, `prefer-me`, ... for every plug, then `plug=strategy` overrides.
fn parse_strategies(
    args: &[String],
    plugs: &[String],
    me: Id,
    them: Id,
) -> AnyResult<BTreeMap<String, Strategy>> {
    let parse = |name: &str| -> AnyResult<Strategy> {
        Ok(match name.trim() {
            "merge" => Strategy::Merge,
            "prefer-me" => Strategy::Prefer(me),
            "prefer-them" => Strategy::Prefer(them),
            "mirror-me" => Strategy::Mirror(me),
            "mirror-them" => Strategy::Mirror(them),
            other => return Err(format!("unknown strategy '{other}'").into()),
        })
    };
    let mut default = Strategy::Merge;
    let mut overrides = BTreeMap::new();
    for arg in args {
        match arg.split_once('=') {
            Some((plug, name)) => {
                overrides.insert(plug.trim().to_string(), parse(name)?);
            }
            None => default = parse(arg)?,
        }
    }
    let mut strategies: BTreeMap<String, Strategy> =
        plugs.iter().map(|p| (p.clone(), default)).collect();
    for (plug, strategy) in overrides {
        if !plugs.contains(&plug) {
            return Err(format!("plug '{plug}' is not in the snapshot").into());
        }
        strategies.insert(plug, strategy);
    }
    Ok(strategies)
}

fn print_report(report: &MergeReport) {
    let mut changed = false;
    for plug in &report.plugs {
        if let Some(reason) = &plug.skipped {
            println!("{}: skipped ({reason})", plug.plug);
            continue;
        }
        let parts: Vec<String> = [
            (plug.inserted, "new"),
            (plug.updated, "updated"),
            (plug.conflicts, "conflicts"),
            (plug.resurrected, "kept despite deletion"),
            (plug.removed, "removed"),
        ]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, label)| format!("{n} {label}"))
        .collect();
        if !parts.is_empty() {
            changed = true;
            println!("{}: {}", plug.plug, parts.join(", "));
        }
    }
    if !changed {
        println!("Already in sync.");
    }
}

fn task(core: &mut Core, command: TaskCommand) -> AnyResult<()> {
    let mut taskz = core.taskz();
    match command {
        TaskCommand::Add { title, due, notes } => {
            let task = taskz.add(NewTask { title, notes, due })?;
            println!("Added {}", task_line(&task));
        }
        TaskCommand::List => {
            let tasks = taskz.list()?;
            if tasks.is_empty() {
                println!("No tasks.");
            }
            for task in tasks {
                println!("{}", task_line(&task));
                if let Some(notes) = &task.notes {
                    println!("      {notes}");
                }
            }
        }
        TaskCommand::Edit {
            id,
            title,
            due,
            no_due,
            notes,
            no_notes,
        } => {
            let id = taskz.resolve(&id)?;
            let task = taskz.update(
                id,
                TaskPatch {
                    title,
                    notes: if no_notes {
                        Some(None)
                    } else {
                        notes.map(Some)
                    },
                    due: if no_due { Some(None) } else { due.map(Some) },
                },
            )?;
            println!("{}", task_line(&task));
        }
        TaskCommand::Done { id } => {
            let task = taskz.set_done(taskz.resolve(&id)?, true)?;
            println!("{}", task_line(&task));
        }
        TaskCommand::Undo { id } => {
            let task = taskz.set_done(taskz.resolve(&id)?, false)?;
            println!("{}", task_line(&task));
        }
        TaskCommand::Rm { id } => {
            let task = taskz.remove(taskz.resolve(&id)?)?;
            println!("Deleted {}", task_line(&task));
        }
        TaskCommand::Clear => {
            let removed = taskz.clear_done()?;
            println!("Removed {removed} done task(s).");
        }
    }
    Ok(())
}

fn task_line(task: &Task) -> String {
    let mut line = format!(
        "[{}] {} {}",
        task.id.short(),
        if task.done { "[x]" } else { "[ ]" },
        task.title
    );
    if let Some(due) = &task.due {
        line.push_str(&format!("  (due {due})"));
    }
    line
}

fn item_line(item: &Item) -> String {
    let mut line = format!(
        "[{}] {} {}",
        item.id.short(),
        if item.checked { "[x]" } else { "[ ]" },
        item.name
    );
    if let Some(quantity) = &item.quantity {
        line.push_str(&format!(" ({quantity})"));
    }
    line
}

fn constraints(args: &IdeasArgs) -> PlanConstraints {
    let mode = |all: bool| {
        if all {
            FilterMode::All
        } else {
            FilterMode::Any
        }
    };
    PlanConstraints {
        number_of_meals: args.meals,
        filters: CardFilters {
            name_contains: args.name.clone().unwrap_or_default(),
            tags: args.tags.as_deref().map(parse_list).unwrap_or_default(),
            tag_mode: mode(args.all_tags),
            ingredients: args
                .ingredients
                .as_deref()
                .map(parse_list)
                .unwrap_or_default(),
            ingredient_mode: mode(args.all_ingredients),
            allow_jokers: args.jokers,
            batch_mode: match args.batch {
                Batch::Allow => BatchMode::Allow,
                Batch::Only => BatchMode::Only,
                Batch::Prevent => BatchMode::Prevent,
            },
        },
        no_consecutive: !args.allow_consecutive,
        max_repeats_per_plan: args.max_repeats,
    }
}

fn card_line(card: &Card) -> String {
    let mut line = format!("[{}] {}", card.id.short(), card.name);
    if card.joker {
        line.push_str(" (joker)");
    }
    if card.max_batch_size > 1 {
        line.push_str(&format!(" x{}", card.max_batch_size));
    }
    if !card.tags.is_empty() {
        let tags: Vec<&str> = card.tags.iter().map(String::as_str).collect();
        line.push_str(&format!("  #{}", tags.join(" #")));
    }
    line
}

fn print_card(card: &Card) {
    println!("{}", card_line(card));
    for ingredient in &card.ingredients {
        match &ingredient.quantity {
            Some(quantity) => println!("  - {} ({quantity})", ingredient.name),
            None => println!("  - {}", ingredient.name),
        }
    }
}

fn print_plan(plan: &Plan) {
    let what = match plan.kind {
        PlanKind::Ideas => "ideas",
        PlanKind::Weekly => "weekly plan",
    };
    println!("Plan [{}]: {} {what}", plan.id.short(), plan.cards.len());
    for card in &plan.cards {
        println!("  {}", card_line(card));
    }
}

/// Splits a comma-separated list, trimming whitespace and dropping empty items.
fn parse_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(String::from)
        .collect()
}

/// Parses "carrots, tomatoes:3, flour:500 g" (quantity after the first colon).
fn parse_ingredients(s: &str) -> Vec<Ingredient> {
    parse_list(s)
        .into_iter()
        .map(|item| match item.split_once(':') {
            Some((name, quantity)) if !quantity.trim().is_empty() => {
                Ingredient::with_quantity(name.trim(), quantity.trim())
            }
            Some((name, _)) => Ingredient::new(name.trim()),
            None => Ingredient::new(item),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reading_commands_run_in_debug_mode() {
        let writes = |args: &str| {
            Cli::try_parse_from(format!("orgzr {args}").split(' '))
                .unwrap()
                .command
                .writes()
        };
        for read in [
            "shop list",
            "task list",
            "mealz list",
            "mealz show ab12",
            "mealz plan",
            "mealz ideas",
        ] {
            assert!(!writes(read), "{read}");
        }
        assert!(!writes("sync export"));
        assert!(writes("sync import a.json"));
        for write in [
            "shop add milk",
            "shop clear",
            "task done ab12",
            "mealz rm ab12",
            "mealz ideas --save",
        ] {
            assert!(writes(write), "{write}");
        }
    }

    #[test]
    fn parses_lists() {
        assert_eq!(parse_list(" a, b ,,c "), ["a", "b", "c"]);
        assert!(parse_list("").is_empty());
    }

    #[test]
    fn parses_ingredients_with_optional_quantity() {
        assert_eq!(
            parse_ingredients("carrots, tomatoes:3, flour: 500 g, salt:"),
            vec![
                Ingredient::new("carrots"),
                Ingredient::with_quantity("tomatoes", "3"),
                Ingredient::with_quantity("flour", "500 g"),
                Ingredient::new("salt"),
            ]
        );
    }

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
