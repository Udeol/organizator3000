//! orgzr GUI: thin Tauri commands and events over [`Backend`]. The UI lives in `ui/`.

mod backend;
mod error;
mod reader;

use std::path::PathBuf;

use orgzr_net::{Options, Reach};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindowBuilder};

pub use backend::{
    AppEvent, Backend, DeviceView, ImportView, InviteView, ItemView, PeerView, Settings, SyncView,
};
pub use error::{AppError, error_code};
pub use reader::read_code;

/// The backend, or why it could not start (every command then answers so, and the UI says it).
struct AppState(Result<Backend, AppError>);

impl AppState {
    fn backend(&self) -> Result<&Backend, AppError> {
        self.0.as_ref().map_err(|e| *e)
    }
}

type CmdResult<T> = Result<T, AppError>;

// `async` keeps the blocking commands off the main thread: a merge may hold the core a while.

#[tauri::command(async)]
fn shop_list(state: State<AppState>) -> CmdResult<Vec<ItemView>> {
    state.backend()?.shop_list()
}

#[tauri::command(async)]
fn shop_add(
    state: State<AppState>,
    name: String,
    quantity: Option<String>,
) -> CmdResult<Vec<ItemView>> {
    state.backend()?.shop_add(&name, quantity)
}

#[tauri::command(async)]
fn shop_set_checked(state: State<AppState>, id: String, checked: bool) -> CmdResult<Vec<ItemView>> {
    state.backend()?.shop_set_checked(&id, checked)
}

#[tauri::command(async)]
fn shop_remove(state: State<AppState>, id: String) -> CmdResult<Vec<ItemView>> {
    state.backend()?.shop_remove(&id)
}

#[tauri::command(async)]
fn shop_clear_checked(state: State<AppState>) -> CmdResult<Vec<ItemView>> {
    state.backend()?.shop_clear_checked()
}

#[tauri::command(async)]
fn shop_from_latest_plan(state: State<AppState>) -> CmdResult<ImportView> {
    state.backend()?.shop_from_latest_plan()
}

#[tauri::command(async)]
fn peers(state: State<AppState>) -> CmdResult<Vec<PeerView>> {
    state.backend()?.peers()
}

#[tauri::command(async)]
fn peer_remove(state: State<AppState>, id: String) -> CmdResult<Vec<PeerView>> {
    state.backend()?.peer_remove(&id)
}

#[tauri::command(async)]
fn device(state: State<AppState>) -> CmdResult<DeviceView> {
    state.backend()?.device()
}

#[tauri::command(async)]
fn set_device_name(state: State<AppState>, name: String) -> CmdResult<DeviceView> {
    state.backend()?.set_device_name(&name)
}

#[tauri::command]
async fn invite_start(state: State<'_, AppState>) -> CmdResult<InviteView> {
    state.backend()?.invite_start().await
}

#[tauri::command(async)]
fn invite_cancel(state: State<AppState>) -> CmdResult<()> {
    state.backend()?.invite_cancel();
    Ok(())
}

#[tauri::command]
async fn join(state: State<'_, AppState>, text: String) -> CmdResult<PeerView> {
    state.backend()?.join(&text).await
}

#[tauri::command]
async fn sync_now(state: State<'_, AppState>, id: Option<String>) -> CmdResult<Vec<SyncView>> {
    state.backend()?.sync_now(id.as_deref()).await
}

#[tauri::command(async)]
fn settings(state: State<AppState>) -> CmdResult<Settings> {
    state.backend()?.settings()
}

#[tauri::command(async)]
fn set_settings(state: State<AppState>, settings: Settings) -> CmdResult<Settings> {
    state.backend()?.set_settings(settings)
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

#[cfg(target_os = "android")]
fn default_name() -> String {
    "Téléphone Android".into()
}

#[cfg(not(target_os = "android"))]
fn default_name() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

fn emit(app: &AppHandle, event: AppEvent) {
    let sent = match event {
        AppEvent::Paired { name } => app.emit("paired", serde_json::json!({ "name": name })),
        AppEvent::DataChanged => app.emit("data_changed", ()),
        AppEvent::PeerChanged { id } => app.emit("peer_changed", serde_json::json!({ "id": id })),
    };
    if let Err(e) = sent {
        eprintln!("orgzr: {e}");
    }
}

fn start_backend(app: &tauri::App) -> Result<Backend, AppError> {
    let path = db_path(app).map_err(|e| {
        eprintln!("orgzr: {e}");
        AppError::new("database")
    })?;
    let handle = app.handle().clone();
    tauri::async_runtime::block_on(Backend::start(
        &path,
        &default_name(),
        Reach::Internet,
        Options::default(),
        move |event| emit(&handle, event),
    ))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let backend = start_backend(app);
            app.manage(AppState(backend));
            // Built here, not by Tauri before `setup`: on Android a command from the page
            // could arrive before the state is there.
            for window in &app.config().app.windows {
                WebviewWindowBuilder::from_config(app.handle(), window)?.build()?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            shop_list,
            shop_add,
            shop_set_checked,
            shop_remove,
            shop_clear_checked,
            shop_from_latest_plan,
            peers,
            peer_remove,
            device,
            set_device_name,
            invite_start,
            invite_cancel,
            join,
            sync_now,
            settings,
            set_settings,
            reader::command::read_code,
        ])
        .run(tauri::generate_context!())
        .expect("error while running orgzr");
}
