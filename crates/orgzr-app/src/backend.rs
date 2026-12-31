//! The app without its window: one method per command of the UI (IF-6), no Tauri type.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use orgzr_core::kit::Id;
use orgzr_core::shopz::{Item, NewItem, ShopzError, Source};
use orgzr_core::{Core, CoreError, MergeReport, Strategy, TrustedPeer, valid_device_name};
use orgzr_net::{Event, Identity, Invite, Node, Options, Reach, SharedCore, key_path};
use qrcode::render::svg;
use qrcode::{EcLevel, QrCode};
use serde::Serialize;
use tokio::task::JoinHandle;

use crate::AppError;

/// What happens without the UI asking.
pub enum AppEvent {
    Paired { name: String },
    DataChanged,
}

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
}

impl From<TrustedPeer> for PeerView {
    fn from(peer: TrustedPeer) -> Self {
        Self {
            id: peer.device_id.to_string(),
            name: peer.name,
            paired_at: peer.paired_at,
        }
    }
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
}

/// This device on the network and the task that answers the others.
struct Network {
    node: Arc<Node>,
    serving: JoinHandle<()>,
}

impl Drop for Network {
    fn drop(&mut self) {
        self.serving.abort();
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
        items(&mut core)
    }

    pub fn shop_set_checked(&self, id: &str, checked: bool) -> Result<Vec<ItemView>, AppError> {
        let id = parse_id(id)?;
        let mut core = self.core();
        core.shopz().set_checked(id, checked).map_err(item_error)?;
        items(&mut core)
    }

    pub fn shop_remove(&self, id: &str) -> Result<Vec<ItemView>, AppError> {
        let id = parse_id(id)?;
        let mut core = self.core();
        core.shopz().remove(id).map_err(item_error)?;
        items(&mut core)
    }

    pub fn shop_clear_checked(&self) -> Result<Vec<ItemView>, AppError> {
        let mut core = self.core();
        core.shopz().clear_checked().map_err(CoreError::from)?;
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
        Ok(ImportView {
            added: report.added.len(),
            skipped: report.skipped,
            items: items(&mut core)?,
        })
    }

    /// Oldest pairing first.
    pub fn peers(&self) -> Result<Vec<PeerView>, AppError> {
        Ok(trusted(&self.core())?.into_iter().map(Into::into).collect())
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
        Ok(node.join(&invite).await?.into())
    }

    /// Syncs with every paired device, one after the other.
    pub async fn sync_now(&self) -> Result<Vec<SyncView>, AppError> {
        let node = self.node()?;
        let peers = trusted(&self.core())?;
        let strategies = merge_everything(&self.core())?;
        let mut views = Vec::new();
        for peer in peers {
            let synced = node
                .sync_with(peer.device_id, None, &[], strategies.clone())
                .await;
            let status = match synced {
                Ok(report) => {
                    (self.on_event)(AppEvent::DataChanged);
                    status_of(&report.merge)
                }
                Err(e) => AppError::from(e).code(),
            };
            views.push(SyncView {
                id: peer.device_id.to_string(),
                name: peer.name,
                status,
            });
        }
        Ok(views)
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
    let node = Arc::new(Node::start(core, &id, reach, options).await?);
    let serving = node.clone();
    let serving = tokio::spawn(async move {
        serving
            .serve(move |event| match event {
                Event::Paired(peer) => on_event(AppEvent::Paired { name: peer.name }),
                Event::Synced(_) => on_event(AppEvent::DataChanged),
                Event::Failed(e) => eprintln!("orgzr: connection failed: {e}"),
            })
            .await
    });
    Ok(Network { node, serving })
}

fn items(core: &mut Core) -> Result<Vec<ItemView>, AppError> {
    let items = core.shopz().list().map_err(CoreError::from)?;
    Ok(items.into_iter().map(Into::into).collect())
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
fn merge_everything(core: &Core) -> Result<BTreeMap<String, Strategy>, AppError> {
    let plugs = core.export(&[])?.plugs;
    Ok(plugs.into_iter().map(|p| (p.id, Strategy::Merge)).collect())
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
            strategies: merge_everything(&ours).unwrap(),
            acked_seq: None,
        };
        let same = ours.merge(&snapshot, &options).unwrap();
        assert_eq!(status_of(&same), "ok");

        snapshot.plugs[0].version.major += 1;
        let newer = ours.merge(&snapshot, &options).unwrap();
        assert_eq!(status_of(&newer), "version_skipped");
    }
}
