//! Acceptance tests of the app commands (docs/specs/release-0.1.md, IF-6): `Backend` without
//! Tauri, on loopback. Answers are read as the JSON the UI receives.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use orgzr_app_lib::{AppError, AppEvent, Backend, error_code};
use orgzr_core::kit::Id;
use orgzr_core::shopz::NewItem;
use orgzr_core::{Core, CoreError, TrustedPeer};
use orgzr_net::{Identity, Invite, NetError, Node, Options, Reach, key_path};
use serde::Serialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

const LIMIT: Duration = Duration::from_secs(30);

fn opts() -> Options {
    Options {
        connect_timeout: Duration::from_secs(5),
        hello_timeout: Duration::from_secs(10),
        idle_timeout: Duration::from_secs(10),
        invite_ttl: Duration::from_secs(60),
    }
}

async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(LIMIT, future)
        .await
        .expect("test wait exceeded its limit")
}

#[derive(Debug, PartialEq)]
enum Seen {
    Paired(String),
    DataChanged,
}

/// One app: its database in a temporary directory, its backend and the events it sent.
struct App {
    backend: Arc<Backend>,
    events: UnboundedReceiver<Seen>,
    _dir: TempDir,
}

fn new_db() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("orgzr.db");
    (dir, db)
}

async fn start_on(db: &Path, name: &str, options: Options) -> (Backend, UnboundedReceiver<Seen>) {
    let (tx, events) = unbounded_channel();
    let started = within(Backend::start(
        db,
        name,
        Reach::Loopback,
        options,
        move |event| {
            let _ = tx.send(match event {
                AppEvent::Paired { name } => Seen::Paired(name),
                AppEvent::DataChanged => Seen::DataChanged,
            });
        },
    ))
    .await;
    match started {
        Ok(backend) => (backend, events),
        Err(e) => panic!("start: {}", e.code()),
    }
}

/// Starts an app on a database that `seed` filled beforehand.
async fn app_seeded(name: &str, options: Options, seed: impl FnOnce(&mut Core, &Path)) -> App {
    let (dir, db) = new_db();
    seed(&mut Core::open(&db).unwrap(), &db);
    let (backend, events) = start_on(&db, name, options).await;
    App {
        backend: Arc::new(backend),
        events,
        _dir: dir,
    }
}

async fn app(name: &str) -> App {
    app_seeded(name, opts(), |_, _| {}).await
}

impl App {
    async fn event(&mut self) -> Seen {
        within(self.events.recv()).await.expect("event channel")
    }

    async fn wait_for(&mut self, wanted: Seen) {
        while self.event().await != wanted {}
    }

    fn peers(&self) -> Vec<Value> {
        list(ok(self.backend.peers()))
    }

    fn peer_names(&self) -> Vec<String> {
        strings(&self.peers(), "name")
    }

    fn items(&self) -> Vec<String> {
        let mut names = strings(&list(ok(self.backend.shop_list())), "name");
        names.sort();
        names
    }

    fn add(&self, name: &str) {
        ok(self.backend.shop_add(name, None));
    }

    fn name(&self) -> Value {
        ok(self.backend.device())["name"].clone()
    }

    async fn invite_text(&self) -> String {
        ok(within(self.backend.invite_start()).await)["text"]
            .as_str()
            .expect("invite text")
            .to_string()
    }

    /// The `[name, status]` pairs of one sync.
    async fn sync(&self) -> Vec<(String, String)> {
        statuses(ok(within(self.backend.sync_now()).await))
    }
}

fn ok<T: Serialize>(result: Result<T, AppError>) -> Value {
    match result {
        Ok(value) => serde_json::to_value(value).unwrap(),
        Err(e) => panic!("command failed: {}", e.code()),
    }
}

/// The code of a command that must fail, checked against what the UI receives (IF-6: `{ code }`).
fn code<T>(result: Result<T, AppError>) -> String {
    let Err(error) = result else {
        panic!("the command should have failed");
    };
    let code = error.code().to_string();
    assert_eq!(
        serde_json::to_value(error).unwrap(),
        json!({ "code": code })
    );
    code
}

fn list(value: Value) -> Vec<Value> {
    value.as_array().expect("a list").clone()
}

fn strings(values: &[Value], field: &str) -> Vec<String> {
    values
        .iter()
        .map(|v| v[field].as_str().expect("a text field").to_string())
        .collect()
}

fn statuses(value: Value) -> Vec<(String, String)> {
    let values = list(value);
    strings(&values, "name")
        .into_iter()
        .zip(strings(&values, "status"))
        .collect()
}

fn status(name: &str, status: &str) -> (String, String) {
    (name.to_string(), status.to_string())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Pairs `joiner` to `inviter` as the two screens would.
async fn pair(inviter: &mut App, joiner: &App) -> Value {
    let text = inviter.invite_text().await;
    let answer = ok(within(joiner.backend.join(&text)).await);
    let name = joiner.name().as_str().unwrap().to_string();
    inviter.wait_for(Seen::Paired(name)).await;
    answer
}

// --- AC-26 and AC-27 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac_26_sync_without_a_paired_device_reaches_nobody() {
    let a = app("Alice").await;
    assert!(a.peers().is_empty());
    assert!(a.sync().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_27_one_unreachable_device_does_not_stop_the_others() {
    // A device paired long ago that is not running: it comes first in the pairing order.
    let mut a = app_seeded("Alice", opts(), |core, _| {
        core.trust_peer(&TrustedPeer {
            device_id: Id::new(),
            name: "Phone".to_string(),
            public_key: Identity::generate().public_key(),
            paired_at: 1,
        })
        .unwrap();
    })
    .await;
    let b = app("Bob").await;
    pair(&mut a, &b).await;
    a.add("bread");
    b.add("eggs");

    assert_eq!(
        a.sync().await,
        [status("Phone", "unreachable"), status("Bob", "ok")]
    );
    assert_eq!(a.items(), ["bread", "eggs"]);
    assert_eq!(b.items(), ["bread", "eggs"]);
    a.wait_for(Seen::DataChanged).await;
}

// --- AC-28 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac_28_an_item_can_be_added_and_checked_while_a_sync_runs() {
    // The other device is a bare node whose database is held busy, so that it does not answer.
    let core = Arc::new(Mutex::new(Core::open_in_memory().unwrap()));
    {
        let mut core = core.lock().unwrap();
        core.set_device_name("Slow").unwrap();
        core.shopz().add(NewItem::new("eggs", None)).unwrap();
    }
    let id = Identity::generate();
    let node = Arc::new(
        within(Node::start(core.clone(), &id, Reach::Loopback, opts()))
            .await
            .unwrap(),
    );
    let serving = node.clone();
    tokio::spawn(async move { serving.serve(|_| {}).await });
    let a = app("Alice").await;
    let text = node.invite().await.unwrap().to_string();
    ok(within(a.backend.join(&text)).await);

    let (release, released) = mpsc::channel::<()>();
    let (held, holding) = mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _busy = core.lock().unwrap();
        held.send(()).unwrap();
        let _ = released.recv_timeout(LIMIT);
    });
    holding.recv_timeout(LIMIT).unwrap();

    let backend = a.backend.clone();
    let syncing = tokio::spawn(async move { statuses(ok(backend.sync_now().await)) });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!syncing.is_finished(), "the sync should still be running");

    let backend = a.backend.clone();
    let (done, added) = mpsc::channel();
    std::thread::spawn(move || {
        let items = list(ok(backend.shop_add("milk", Some("2".to_string()))));
        let id = items[0]["id"].as_str().unwrap().to_string();
        let checked = list(ok(backend.shop_set_checked(&id, true)));
        done.send(checked).unwrap();
    });
    let items = added
        .recv_timeout(Duration::from_secs(5))
        .expect("the list is blocked by the running sync");
    assert_eq!(items[0]["name"], "milk");
    assert_eq!(items[0]["quantity"], "2");
    assert_eq!(items[0]["checked"], true);
    assert!(!syncing.is_finished());

    release.send(()).unwrap();
    holder.join().unwrap();
    assert_eq!(within(syncing).await.unwrap(), [status("Slow", "ok")]);
    assert_eq!(a.items(), ["eggs", "milk"]);
}

// --- AC-29 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac_29_a_sync_from_the_other_device_announces_the_new_data() {
    let mut a = app("Alice").await;
    let b = app("Bob").await;
    pair(&mut a, &b).await;
    b.add("eggs");
    assert!(a.items().is_empty());

    assert_eq!(b.sync().await, [status("Alice", "ok")]);

    a.wait_for(Seen::DataChanged).await;
    assert_eq!(a.items(), ["eggs"]);
}

// --- AC-30 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac_30_an_invite_has_a_qr_code_a_text_and_five_minutes() {
    let a = app_seeded("Alice", Options::default(), |_, _| {}).await;
    let before = now_ms();
    let invite = ok(within(a.backend.invite_start()).await);
    let after = now_ms();

    assert!(invite["svg"].as_str().unwrap().contains("<svg"));
    let text = invite["text"].as_str().unwrap();
    assert!(text.starts_with("orgzr1:"));
    assert!(text.parse::<Invite>().is_ok());
    let expires_at = invite["expires_at"].as_i64().unwrap();
    assert!(
        (before + 299_000..=after + 301_000).contains(&expires_at),
        "expires {} ms ahead",
        expires_at - before
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_30_a_cancelled_invite_is_refused() {
    let a = app("Alice").await;
    let b = app("Bob").await;
    let text = a.invite_text().await;
    a.backend.invite_cancel();

    assert_eq!(code(within(b.backend.join(&text)).await), "invite_refused");
    assert!(a.peers().is_empty());
    assert!(b.peers().is_empty());
}

// --- AC-31 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac_31_any_other_text_is_refused_and_nothing_is_stored() {
    let a = app("Alice").await;
    for text in [
        "",
        "hello",
        "https://example.org/menu",
        "WIFI:S:home;T:WPA;P:secret;;",
        "orgzr1:",
        "orgzr1:@@",
    ] {
        assert_eq!(
            code(within(a.backend.join(text)).await),
            "invalid_invite",
            "{text:?}"
        );
    }
    assert!(a.peers().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_31_spaces_and_line_breaks_around_an_invite_are_ignored() {
    let mut a = app("Alice").await;
    let b = app("Bob").await;
    let text = format!(" \r\n\t{}  \n\n", a.invite_text().await);

    let joined = ok(within(b.backend.join(&text)).await);

    assert_eq!(joined["name"], "Alice");
    a.wait_for(Seen::Paired("Bob".to_string())).await;
    assert_eq!(a.peer_names(), ["Bob"]);
}

// --- AC-32 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac_32_a_removed_device_is_gone_and_its_next_sync_is_refused() {
    let mut a = app("Alice").await;
    let b = app("Bob").await;
    pair(&mut a, &b).await;
    let id = a.peers()[0]["id"].as_str().unwrap().to_string();

    let left = list(ok(a.backend.peer_remove(&id)));

    assert!(left.is_empty());
    assert!(a.peers().is_empty());
    b.add("eggs");
    assert_eq!(b.sync().await, [status("Alice", "untrusted_peer")]);
    assert!(a.items().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_32_removing_an_id_that_is_not_one_is_refused() {
    let a = app("Alice").await;
    assert_eq!(code(a.backend.peer_remove("not-an-id")), "invalid_id");
}

// --- AC-33 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac_33_an_empty_or_64_byte_name_is_refused_and_the_old_one_stays() {
    let a = app("Alice").await;
    for name in [String::new(), "x".repeat(64)] {
        assert_eq!(code(a.backend.set_device_name(&name)), "invalid_name");
        assert_eq!(a.name(), "Alice");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_33_the_default_name_never_replaces_a_chosen_one() {
    let (_dir, db) = new_db();
    Core::open(&db).unwrap().set_device_name("Kitchen").unwrap();
    let (backend, _events) = start_on(&db, "Android phone", opts()).await;
    assert_eq!(ok(backend.device())["name"], "Kitchen");

    let renamed = ok(backend.set_device_name("Hall"));

    assert_eq!(renamed, json!({ "name": "Hall", "sync_error": null }));
    assert_eq!(ok(backend.device())["name"], "Hall");
}

// --- AC-34 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac_34_an_unreadable_key_file_turns_sync_off_and_nothing_else() {
    let a = app_seeded("Alice", opts(), |_, db| {
        std::fs::write(key_path(db), b"short").unwrap();
    })
    .await;

    assert_eq!(
        ok(a.backend.device()),
        json!({ "name": "Alice", "sync_error": "key_file" })
    );
    a.add("bread");
    assert_eq!(a.items(), ["bread"]);
    assert!(a.peers().is_empty());
    assert_eq!(code(within(a.backend.invite_start()).await), "key_file");
    assert_eq!(code(within(a.backend.join("orgzr1:")).await), "key_file");
    assert_eq!(code(within(a.backend.sync_now()).await), "key_file");
}

// --- AC-35 ---

/// Does not compile when `NetError` gains a variant that `every_net_error` lacks.
fn _exhaustive(error: NetError) {
    match error {
        NetError::Io(_)
        | NetError::Timeout
        | NetError::KeyFile { .. }
        | NetError::Unreachable
        | NetError::InvalidInvite
        | NetError::InviteRefused
        | NetError::OwnInvite
        | NetError::UnknownPeer(_)
        | NetError::UntrustedPeer
        | NetError::IncompatibleProtocol
        | NetError::MessageTooLarge { .. }
        | NetError::Protocol(_)
        | NetError::Remote(_)
        | NetError::Core(_) => {}
    }
}

fn every_net_error() -> Vec<(NetError, &'static str)> {
    let errors = vec![
        NetError::Io(std::io::Error::other("cause")),
        NetError::Timeout,
        NetError::KeyFile {
            path: PathBuf::from("orgzr.db.key"),
            reason: "cause".to_string(),
        },
        NetError::Unreachable,
        NetError::InvalidInvite,
        NetError::InviteRefused,
        NetError::OwnInvite,
        NetError::UnknownPeer(Id::new()),
        NetError::UntrustedPeer,
        NetError::IncompatibleProtocol,
        NetError::MessageTooLarge { size: 1 },
        NetError::Protocol("cause".to_string()),
        NetError::Remote("cause".to_string()),
        NetError::Core(CoreError::InvalidName("cause".to_string())),
    ];
    let codes = [
        "io",
        "timeout",
        "key_file",
        "unreachable",
        "invalid_invite",
        "invite_refused",
        "own_invite",
        "unknown_peer",
        "untrusted_peer",
        "incompatible_protocol",
        "message_too_large",
        "protocol",
        "remote",
        "core",
    ];
    assert_eq!(errors.len(), codes.len());
    errors.into_iter().zip(codes).collect()
}

fn texts(language: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("ui/i18n/{language}.json"));
    let json = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_slice(&json).unwrap()
}

#[test]
fn ac_35_every_net_error_has_its_code() {
    for (error, code) in every_net_error() {
        assert_eq!(error_code(&error), code, "{error:?}");
    }
}

#[test]
fn ac_35_every_code_has_a_message_in_both_languages_that_is_not_the_rust_text() {
    for language in ["fr", "en"] {
        let texts = texts(language);
        for (error, code) in every_net_error() {
            let message = texts[format!("error.{code}")].as_str().unwrap_or_default();
            assert!(!message.is_empty(), "{language}: no message for {code}");
            assert_ne!(message, error.to_string(), "{language} {code}");
        }
        for code in ["database", "invalid_name", "invalid_id", "no_plan"] {
            let message = texts[format!("error.{code}")].as_str().unwrap_or_default();
            assert!(!message.is_empty(), "{language}: no message for {code}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_35_shopping_commands_fail_with_a_code() {
    let a = app("Alice").await;
    assert_eq!(code(a.backend.shop_remove("not-an-id")), "invalid_id");
    assert_eq!(
        code(a.backend.shop_set_checked("not-an-id", true)),
        "invalid_id"
    );
    assert_eq!(code(a.backend.shop_from_latest_plan()), "no_plan");
}

#[tokio::test(flavor = "multi_thread")]
async fn ac_35_a_database_that_cannot_be_opened_fails_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let started = within(Backend::start(
        dir.path(),
        "Alice",
        Reach::Loopback,
        opts(),
        |_| {},
    ))
    .await;
    assert_eq!(code(started), "database");
}

// --- AC-39 ---

#[tokio::test(flavor = "multi_thread")]
async fn ac_39_a_pasted_link_pairs_both_devices() {
    let mut a = app("Alice").await;
    let b = app("Bob").await;
    let before = now_ms();

    let joined = pair(&mut a, &b).await;

    assert_eq!(joined["name"], "Alice");
    assert!(joined["paired_at"].as_i64().unwrap() >= before);
    assert_eq!(a.peer_names(), ["Bob"]);
    assert_eq!(b.peer_names(), ["Alice"]);
    assert_eq!(b.peers()[0]["id"], joined["id"]);
    b.add("eggs");
    assert_eq!(b.sync().await, [status("Alice", "ok")]);
    assert_eq!(a.items(), ["eggs"]);
}

// --- AC-47 ---

#[tokio::test(flavor = "multi_thread")]
async fn test_ac47_a_command_on_an_item_that_no_longer_exists_is_an_invalid_id() {
    let a = app("Alice").await;
    let items = list(ok(a.backend.shop_add("bread", None)));
    let id = items[0]["id"].as_str().unwrap().to_string();
    ok(a.backend.shop_remove(&id));

    assert_eq!(code(a.backend.shop_remove(&id)), "invalid_id");
    assert_eq!(code(a.backend.shop_set_checked(&id, true)), "invalid_id");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_ac47_a_well_formed_id_that_names_no_item_is_an_invalid_id() {
    let a = app("Alice").await;
    let unknown = Id::new().to_string();

    assert_eq!(code(a.backend.shop_remove(&unknown)), "invalid_id");
    assert_eq!(
        code(a.backend.shop_set_checked(&unknown, true)),
        "invalid_id"
    );
}

// --- AC-48 ---

/// Pairs an app with a bare node whose list holds "eggs" and "odd", syncs, and returns the app.
/// `damage` is the SQL assignment that spoils "odd" before it is sent.
async fn synced_with_a_peer_holding(damage: &str) -> App {
    let core = Arc::new(Mutex::new(Core::open_in_memory().unwrap()));
    {
        let mut core = core.lock().unwrap();
        core.set_device_name("Other").unwrap();
        core.shopz().add(NewItem::new("eggs", None)).unwrap();
        core.shopz().add(NewItem::new("odd", None)).unwrap();
        let changed = core
            .ctx()
            .conn()
            .execute(
                &format!("UPDATE shopping_item SET {damage} WHERE name = 'odd'"),
                [],
            )
            .unwrap();
        assert_eq!(changed, 1, "control");
    }
    let id = Identity::generate();
    let node = Arc::new(
        within(Node::start(core, &id, Reach::Loopback, opts()))
            .await
            .unwrap(),
    );
    let serving = node.clone();
    tokio::spawn(async move { serving.serve(|_| {}).await });
    let a = app("Alice").await;
    let text = node.invite().await.unwrap().to_string();
    ok(within(a.backend.join(&text)).await);
    assert_eq!(a.sync().await, [status("Other", "ok")]);
    a
}

/// The list opens with both items, and the spoilt one can be removed.
fn assert_opens_and_removes_the_odd_item(a: &App) {
    assert_eq!(a.items(), ["eggs", "odd"]);
    let items = list(ok(a.backend.shop_list()));
    let odd = items.iter().find(|i| i["name"] == "odd").unwrap();

    ok(a.backend.shop_remove(odd["id"].as_str().unwrap()));

    assert_eq!(a.items(), ["eggs"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn test_ac48_an_unknown_source_with_a_ref_that_is_not_an_id_is_listed_and_removable() {
    let a = synced_with_a_peer_holding("source = 'recipe', source_ref = 'page 12'").await;
    assert_opens_and_removes_the_odd_item(&a);
}

#[tokio::test(flavor = "multi_thread")]
async fn test_ac48_a_checked_that_is_not_a_boolean_is_listed_and_removable() {
    let a = synced_with_a_peer_holding("checked = 'yes'").await;
    assert_opens_and_removes_the_odd_item(&a);
}

#[tokio::test(flavor = "multi_thread")]
async fn test_ac48_an_unknown_source_with_a_valid_ref_is_listed_and_removable() {
    let damage = format!("source = 'recipe', source_ref = '{}'", Id::new());
    let a = synced_with_a_peer_holding(&damage).await;
    assert_opens_and_removes_the_odd_item(&a);
}
