//! The app without its window: one method per command of the UI (IF-6), no Tauri type.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use orgzr_core::kit::Id;
use orgzr_core::shopz::{Item, NewItem, ShopzError, Source};
use orgzr_core::sync::Change;
use orgzr_core::{Core, CoreError, MergeReport, Strategy, TrustedPeer, valid_device_name};
use orgzr_net::{Event, Identity, Invite, Node, Options, Reach, SharedCore, key_path};
use qrcode::render::svg;
use qrcode::{EcLevel, QrCode};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

use crate::AppError;

/// What happens without the UI asking.
pub enum AppEvent {
    Paired {
        name: String,
    },
    DataChanged,
    /// This paired device says that it has something new.
    PeerChanged {
        id: String,
    },
}

/// How long after an edit the other devices are told: edits made meanwhile go with it.
const QUIET: Duration = Duration::from_secs(1);
/// The table whose changes the screen names.
const ITEMS: &str = "shopping_item";

type OnEvent = Arc<dyn Fn(AppEvent) + Send + Sync>;

/// An item as the UI sees it.
#[derive(Serialize)]
pub struct ItemView {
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
pub struct ImportView {
    added: usize,
    skipped: Vec<String>,
    items: Vec<ItemView>,
}

#[derive(Serialize)]
pub struct PeerView {
    id: String,
    name: String,
    paired_at: i64,
    /// When this device last received from that one.
    received_at: Option<i64>,
}

#[derive(Serialize)]
pub struct DeviceView {
    name: String,
    /// Why sync is off, if it is.
    sync_error: Option<&'static str>,
}

#[derive(Serialize)]
pub struct InviteView {
    svg: String,
    text: String,
    expires_at: i64,
}

#[derive(Serialize)]
pub struct SyncView {
    id: String,
    name: String,
    /// `ok`, `version_skipped` or an error code.
    status: &'static str,
    received_at: Option<i64>,
    /// The shopping items the reception changed.
    changes: Vec<ChangeView>,
}

#[derive(Serialize)]
struct ChangeView {
    id: String,
    name: String,
    change: &'static str,
}

/// What this device does by itself and shows, both off at first.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    pub auto_sync: bool,
    pub sidebar_labels: bool,
}

/// This device on the network, the task that answers the others and the one that tells them.
struct Network {
    node: Arc<Node>,
    serving: JoinHandle<()>,
    /// Sent to when there is something new to announce: the device it was received from, or
    /// `None` for an edit made here.
    news: mpsc::UnboundedSender<Option<Id>>,
    announcing: JoinHandle<()>,
}

impl Drop for Network {
    fn drop(&mut self) {
        self.serving.abort();
        self.announcing.abort();
    }
}

pub struct Backend {
    core: SharedCore,
    /// Or why sync is off.
    network: Result<Network, AppError>,
    on_event: OnEvent,
}

impl Backend {
    /// Fails only if the database cannot be opened. An unreadable key file turns sync off,
    /// nothing else.
    pub async fn start(
        db: &Path,
        default_name: &str,
        reach: Reach,
        options: Options,
        on_event: impl Fn(AppEvent) + Send + Sync + 'static,
    ) -> Result<Backend, AppError> {
        let core = Arc::new(Mutex::new(open(db, default_name)?));
        let on_event: OnEvent = Arc::new(on_event);
        let network = serve(core.clone(), db, reach, options, on_event.clone()).await;
        Ok(Backend {
            core,
            network,
            on_event,
        })
    }

    // Every shopping command that changes the list returns the whole of it.

    pub fn shop_list(&self) -> Result<Vec<ItemView>, AppError> {
        items(&mut self.core())
    }

    pub fn shop_add(
        &self,
        name: &str,
        quantity: Option<String>,
    ) -> Result<Vec<ItemView>, AppError> {
        let mut core = self.core();
        core.shopz()
            .add(NewItem::new(name, quantity))
            .map_err(CoreError::from)?;
        self.announce(None);
        items(&mut core)
    }

    pub fn shop_set_checked(&self, id: &str, checked: bool) -> Result<Vec<ItemView>, AppError> {
        let id = parse_id(id)?;
        let mut core = self.core();
        core.shopz().set_checked(id, checked).map_err(item_error)?;
        self.announce(None);
        items(&mut core)
    }

    pub fn shop_remove(&self, id: &str) -> Result<Vec<ItemView>, AppError> {
        let id = parse_id(id)?;
        let mut core = self.core();
        core.shopz().remove(id).map_err(item_error)?;
        self.announce(None);
        items(&mut core)
    }

    pub fn shop_clear_checked(&self) -> Result<Vec<ItemView>, AppError> {
        let mut core = self.core();
        core.shopz().clear_checked().map_err(CoreError::from)?;
        self.announce(None);
        items(&mut core)
    }

    /// Adds the ingredients of the latest saved meal plan.
    pub fn shop_from_latest_plan(&self) -> Result<ImportView, AppError> {
        let mut core = self.core();
        let plan = core
            .mealz()
            .latest_plan()
            .map_err(CoreError::from)?
            .ok_or(AppError::new("no_plan"))?;
        let report = core.plan_to_shopping(plan.id)?;
        self.announce(None);
        Ok(ImportView {
            added: report.added.len(),
            skipped: report.skipped,
            items: items(&mut core)?,
        })
    }

    /// Oldest pairing first.
    pub fn peers(&self) -> Result<Vec<PeerView>, AppError> {
        let core = self.core();
        trusted(&core)?
            .into_iter()
            .map(|p| peer_view(&core, p))
            .collect()
    }

    pub fn peer_remove(&self, id: &str) -> Result<Vec<PeerView>, AppError> {
        let id = parse_id(id)?;
        self.core().remove_peer(id)?;
        self.peers()
    }

    pub fn device(&self) -> Result<DeviceView, AppError> {
        let name = self.core().device_name()?;
        Ok(DeviceView {
            name: name.unwrap_or_else(|| "unnamed".into()),
            sync_error: self.network.as_ref().err().map(AppError::code),
        })
    }

    pub fn set_device_name(&self, name: &str) -> Result<DeviceView, AppError> {
        self.core().set_device_name(name)?;
        self.device()
    }

    pub async fn invite_start(&self) -> Result<InviteView, AppError> {
        let invite = self.node()?.invite().await?;
        let text = invite.to_string();
        // Read from a screen, nothing hides part of it: the lowest correction, for bigger dots.
        let code = QrCode::with_error_correction_level(&text, EcLevel::L).map_err(|e| {
            eprintln!("orgzr: {e}");
            AppError::new("io")
        })?;
        Ok(InviteView {
            svg: code.render::<svg::Color>().build(),
            text,
            expires_at: invite.expires_at(),
        })
    }

    pub fn invite_cancel(&self) {
        if let Ok(node) = self.node() {
            node.cancel_invite();
        }
    }

    /// `text` is what was scanned or pasted.
    pub async fn join(&self, text: &str) -> Result<PeerView, AppError> {
        let node = self.node()?;
        let invite: Invite = text.trim().parse()?;
        let peer = node.join(&invite).await?;
        peer_view(&self.core(), peer)
    }

    /// Receives from the device `id`, or from every paired one in turn when there is none.
    pub async fn sync_now(&self, id: Option<&str>) -> Result<Vec<SyncView>, AppError> {
        let node = self.node()?;
        let mut peers = trusted(&self.core())?;
        peers.retain(|p| id.is_none_or(|id| p.device_id.to_string() == id));
        let strategies = merge_everything(&self.core());
        let mut views = Vec::new();
        for peer in peers {
            let received = node
                .receive_from(peer.device_id, None, &[], strategies.clone())
                .await;
            let (status, changes) = match received {
                Ok(report) => (
                    status_of(&report.merge),
                    self.received(peer.device_id, &report.merge)?,
                ),
                Err(e) => (AppError::from(e).code(), Vec::new()),
            };
            views.push(SyncView {
                id: peer.device_id.to_string(),
                name: peer.name,
                status,
                received_at: self.core().received_at(peer.device_id)?,
                changes,
            });
        }
        Ok(views)
    }

    /// Tells the screen, and the other devices if anything changed; names the changed items.
    fn received(&self, source: Id, merge: &MergeReport) -> Result<Vec<ChangeView>, AppError> {
        (self.on_event)(AppEvent::DataChanged);
        if merge.plugs.iter().any(|p| !p.changes.is_empty()) {
            self.announce(Some(source));
        }
        let mut core = self.core();
        merge
            .plugs
            .iter()
            .flat_map(|p| &p.changes)
            .filter(|c| c.table == ITEMS)
            .map(|c| {
                Ok(ChangeView {
                    id: c.id.to_string(),
                    name: core.shopz().name(c.id).map_err(CoreError::from)?,
                    change: match c.change {
                        Change::Added => "added",
                        Change::Updated => "updated",
                        Change::Removed => "removed",
                    },
                })
            })
            .collect()
    }

    pub fn settings(&self) -> Result<Settings, AppError> {
        let core = self.core();
        let on = |key| Ok::<_, AppError>(core.setting(key)?.as_deref() == Some("true"));
        Ok(Settings {
            auto_sync: on("auto_sync")?,
            sidebar_labels: on("sidebar_labels")?,
        })
    }

    pub fn set_settings(&self, settings: Settings) -> Result<Settings, AppError> {
        {
            let mut core = self.core();
            core.set_setting("auto_sync", &settings.auto_sync.to_string())?;
            core.set_setting("sidebar_labels", &settings.sidebar_labels.to_string())?;
        }
        self.settings()
    }

    /// Never waits: the announcement is made by its own task.
    fn announce(&self, source: Option<Id>) {
        if let Ok(network) = &self.network {
            // Only refused once the announcing task is gone, with the backend.
            let _ = network.news.send(source);
        }
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        // A poisoned lock is still usable: the core's writes are transactions.
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn node(&self) -> Result<&Node, AppError> {
        match &self.network {
            Ok(network) => Ok(&network.node),
            Err(e) => Err(*e),
        }
    }
}

/// Opens the database and stores a name if it has none: peers are sent the stored one.
fn open(db: &Path, default_name: &str) -> Result<Core, AppError> {
    let mut core = Core::open_app(db).map_err(|e| {
        eprintln!("orgzr: {e}");
        AppError::new("database")
    })?;
    if core.device_name()?.is_none() {
        core.set_device_name(valid_device_name(default_name).unwrap_or("unnamed"))?;
    }
    Ok(core)
}

async fn serve(
    core: SharedCore,
    db: &Path,
    reach: Reach,
    options: Options,
    on_event: OnEvent,
) -> Result<Network, AppError> {
    let id = Identity::load_or_create(&key_path(db))?;
    let node = Arc::new(Node::start(core.clone(), &id, reach, options).await?);
    let (news, seen) = mpsc::unbounded_channel();
    let announcing = tokio::spawn(announcing(node.clone(), core, seen));
    let serving = node.clone();
    let serving = tokio::spawn(async move {
        serving
            .serve(move |event| match event {
                Event::Paired(peer) => on_event(AppEvent::Paired { name: peer.name }),
                Event::Changed(peer) => on_event(AppEvent::PeerChanged {
                    id: peer.device_id.to_string(),
                }),
                // Giving our data changes nothing here.
                Event::Sent(_) => {}
                Event::Failed(e) => eprintln!("orgzr: connection failed: {e}"),
            })
            .await
    });
    Ok(Network {
        node,
        serving,
        news,
        announcing,
    })
}

/// Tells the paired devices, all at once, each time there is something new. A device that
/// cannot be reached is ignored.
async fn announcing(
    node: Arc<Node>,
    core: SharedCore,
    mut news: mpsc::UnboundedReceiver<Option<Id>>,
) {
    let mut calls = JoinSet::new();
    while let Some(spared) = burst(&mut news).await {
        let core = core.clone();
        let peers = tokio::task::spawn_blocking(move || {
            trusted(&core.lock().unwrap_or_else(PoisonError::into_inner))
        });
        let peers = peers.await.ok().and_then(Result::ok).unwrap_or_default();
        for peer in peers.into_iter().filter(|p| Some(p.device_id) != spared) {
            let node = node.clone();
            calls.spawn(async move { node.announce(peer.device_id, None).await });
        }
        while calls.try_join_next().is_some() {}
    }
}

/// Resolves `QUIET` after the next news, what came meanwhile included. Gives the device not to
/// tell: the one everything was received from, if one alone. `None` when no more can come.
async fn burst(news: &mut mpsc::UnboundedReceiver<Option<Id>>) -> Option<Option<Id>> {
    let mut spared = news.recv().await?;
    tokio::time::sleep(QUIET).await;
    while let Ok(source) = news.try_recv() {
        spared = spared.filter(|&id| source == Some(id));
    }
    Some(spared)
}

fn items(core: &mut Core) -> Result<Vec<ItemView>, AppError> {
    let items = core.shopz().list().map_err(CoreError::from)?;
    Ok(items.into_iter().map(Into::into).collect())
}

fn peer_view(core: &Core, peer: TrustedPeer) -> Result<PeerView, AppError> {
    Ok(PeerView {
        id: peer.device_id.to_string(),
        name: peer.name,
        paired_at: peer.paired_at,
        received_at: core.received_at(peer.device_id)?,
    })
}

fn trusted(core: &Core) -> Result<Vec<TrustedPeer>, AppError> {
    let mut peers = core.trusted_peers()?;
    peers.sort_by_key(|p| p.paired_at);
    Ok(peers)
}

/// An item that is gone is a wrong id, not a broken database.
fn item_error(error: ShopzError) -> AppError {
    match error {
        ShopzError::ItemNotFound(_) => AppError::new("invalid_id"),
        other => CoreError::from(other).into(),
    }
}

fn parse_id(id: &str) -> Result<Id, AppError> {
    id.parse().map_err(|_| AppError::new("invalid_id"))
}

/// The core merges only the plugs that have a strategy, so each one is named.
fn merge_everything(core: &Core) -> BTreeMap<String, Strategy> {
    core.plug_ids()
        .map(|id| (id.to_owned(), Strategy::Merge))
        .collect()
}

/// The core only says why a plug was skipped in words.
fn status_of(merge: &MergeReport) -> &'static str {
    let outdated = merge.plugs.iter().any(|plug| {
        plug.skipped
            .as_deref()
            .is_some_and(|why| why.starts_with("incompatible versions"))
    });
    if outdated { "version_skipped" } else { "ok" }
}

#[cfg(test)]
mod tests {
    use orgzr_core::MergeOptions;

    use super::*;

    /// Pins the wording of the core that `status_of` reads.
    #[test]
    fn a_plug_of_another_major_version_is_reported_as_skipped() {
        let mut ours = Core::open_in_memory().unwrap();
        let theirs = Core::open_in_memory().unwrap();
        let mut snapshot = theirs.export(&["shopz"]).unwrap();
        let options = MergeOptions {
            strategies: merge_everything(&ours),
        };
        let same = ours.merge(&snapshot, &options).unwrap();
        assert_eq!(status_of(&same), "ok");

        snapshot.plugs[0].version.major += 1;
        let newer = ours.merge(&snapshot, &options).unwrap();
        assert_eq!(status_of(&newer), "version_skipped");
    }

    #[tokio::test]
    async fn news_within_a_second_are_one_burst() {
        let (news, mut seen) = mpsc::unbounded_channel();
        news.send(None).unwrap();
        news.send(None).unwrap();
        let start = tokio::time::Instant::now();
        assert_eq!(burst(&mut seen).await, Some(None));
        assert!(start.elapsed() >= QUIET);

        let again = tokio::time::timeout(2 * QUIET, burst(&mut seen)).await;
        assert!(again.is_err(), "the second news was announced on its own");

        drop(news);
        assert_eq!(burst(&mut seen).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn the_source_is_spared_only_if_the_burst_holds_nothing_else() {
        let (a, b) = (Id::new(), Id::new());
        for (burst_of, spared) in [
            (vec![Some(a)], Some(a)),
            (vec![Some(a), Some(a)], Some(a)),
            (vec![Some(a), None], None),
            (vec![None, Some(a)], None),
            (vec![Some(a), Some(b)], None),
        ] {
            let (news, mut seen) = mpsc::unbounded_channel();
            for source in &burst_of {
                news.send(*source).unwrap();
            }
            assert_eq!(burst(&mut seen).await, Some(spared), "{burst_of:?}");
        }
    }
}
