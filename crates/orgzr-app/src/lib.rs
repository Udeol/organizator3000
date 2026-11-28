//! orgzr GUI: thin Tauri commands over the core. The UI lives in `ui/`.
//!
//! Spike scope: the shopping list only.

use std::path::PathBuf;
use std::sync::Mutex;

use orgzr_core::kit::Id;
use orgzr_core::shopz::{Item, NewItem, Source};
use orgzr_core::{Core, CoreError};
use serde::Serialize;
use tauri::{Manager, State};

/// The core, or why it could not be opened (shown by the UI instead of crashing, e.g.
/// when another app instance holds the lock).
struct AppState(Result<Mutex<Core>, String>);

type CmdResult<T> = Result<T, String>;

impl AppState {
    fn with<T>(&self, f: impl FnOnce(&mut Core) -> Result<T, CoreError>) -> CmdResult<T> {
        let core = self.0.as_ref().map_err(Clone::clone)?;
        let mut core = core.lock().map_err(|_| "internal error: state poisoned")?;
        f(&mut core).map_err(|e| e.to_string())
    }
}

/// An item as the UI sees it.
#[derive(Serialize)]
struct ItemView {
    id: String,
    name: String,
    quantity: Option<String>,
    checked: bool,
    from_plan: bool,
}

impl From<Item> for ItemView {
    fn from(item: Item) -> Self {
        Self {
            id: item.id.to_string(),
            name: item.name,
            quantity: item.quantity,
            checked: item.checked,
            from_plan: matches!(item.source, Source::MealPlan(_)),
        }
    }
}

#[derive(Serialize)]
struct ImportView {
    added: usize,
    skipped: Vec<String>,
    items: Vec<ItemView>,
}

fn items(core: &mut Core) -> Result<Vec<ItemView>, CoreError> {
    Ok(core.shopz().list()?.into_iter().map(Into::into).collect())
}

fn parse_id(id: &str) -> CmdResult<Id> {
    id.parse().map_err(|_| format!("invalid item id: {id}"))
}

// Every mutating command returns the whole list: the UI just re-renders it.

#[tauri::command]
fn shop_list(state: State<AppState>) -> CmdResult<Vec<ItemView>> {
    state.with(items)
}

#[tauri::command]
fn shop_add(
    state: State<AppState>,
    name: String,
    quantity: Option<String>,
) -> CmdResult<Vec<ItemView>> {
    state.with(|core| {
        core.shopz().add(NewItem::new(name, quantity))?;
        items(core)
    })
}

#[tauri::command]
fn shop_set_checked(state: State<AppState>, id: String, checked: bool) -> CmdResult<Vec<ItemView>> {
    let id = parse_id(&id)?;
    state.with(|core| {
        core.shopz().set_checked(id, checked)?;
        items(core)
    })
}

#[tauri::command]
fn shop_remove(state: State<AppState>, id: String) -> CmdResult<Vec<ItemView>> {
    let id = parse_id(&id)?;
    state.with(|core| {
        core.shopz().remove(id)?;
        items(core)
    })
}

#[tauri::command]
fn shop_clear_checked(state: State<AppState>) -> CmdResult<Vec<ItemView>> {
    state.with(|core| {
        core.shopz().clear_checked()?;
        items(core)
    })
}

/// Adds the ingredients of the latest saved meal plan.
#[tauri::command]
fn shop_from_latest_plan(state: State<AppState>) -> CmdResult<ImportView> {
    let report = state.with(|core| {
        let Some(plan) = core.mealz().latest_plan()? else {
            return Ok(None);
        };
        let report = core.plan_to_shopping(plan.id)?;
        Ok(Some((report, items(core)?)))
    })?;
    let (report, items) = report.ok_or("no saved meal plan yet")?;
    Ok(ImportView {
        added: report.added.len(),
        skipped: report.skipped,
        items,
    })
}

/// Desktop shares the CLI's database; mobile apps use their sandboxed data directory.
#[cfg(desktop)]
fn db_path(_app: &tauri::App) -> Result<PathBuf, String> {
    orgzr_core::default_db_path().map_err(|e| e.to_string())
}

#[cfg(mobile)]
fn db_path(app: &tauri::App) -> Result<PathBuf, String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.join("orgzr.db"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let core = db_path(app)
                .and_then(|path| Core::open_app(path).map_err(|e| e.to_string()))
                .map(Mutex::new);
            if let Err(e) = &core {
                eprintln!("orgzr: {e}");
            }
            app.manage(AppState(core));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            shop_list,
            shop_add,
            shop_set_checked,
            shop_remove,
            shop_clear_checked,
            shop_from_latest_plan,
        ])
        .run(tauri::generate_context!())
        .expect("error while running orgzr");
}
