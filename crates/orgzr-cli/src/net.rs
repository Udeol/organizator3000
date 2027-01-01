//! Network commands: device name, trusted peers, pairing and sync.

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use orgzr_core::kit::now_ms;
use orgzr_core::{Core, Strategy, TrustedPeer};
use orgzr_net::{Event, Identity, Invite, Node, Options, Reach};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::{AnyResult, parse_list, parse_strategies, print_report};

#[derive(Subcommand, Debug)]
pub enum NameCommand {
    /// Change the device name.
    Set { name: String },
}

#[derive(Subcommand, Debug)]
pub enum PeerCommand {
    /// List trusted peers.
    List,
    /// Stop trusting a peer (exact name, or the end of its device id).
    Remove { peer: String },
    /// Show an invite and wait for one device to join it (`peer join`).
    Invite {
        /// How long the invite is valid, in seconds (300 if omitted).
        #[arg(long, value_name = "SECONDS")]
        ttl: Option<u32>,
        #[command(flatten)]
        reach: ReachArgs,
    },
    /// Pair with the device that shows this invite.
    Join {
        invite: String,
        #[command(flatten)]
        reach: ReachArgs,
    },
}

#[derive(Args, Debug)]
pub struct ReachArgs {
    /// Stay on this machine (127.0.0.1): no relay, no lookup.
    #[arg(long)]
    loopback: bool,
}

impl ReachArgs {
    fn reach(&self) -> Reach {
        if self.loopback {
            Reach::Loopback
        } else {
            Reach::Internet
        }
    }
}

#[derive(Args, Debug)]
pub struct WithArgs {
    /// Trusted peer: exact name, or the end of its device id.
    pub peer: String,
    /// Reach the peer at this address of this machine (see `sync serve --loopback`).
    #[arg(long, value_name = "IP:PORT")]
    loopback: Option<SocketAddr>,
    /// Plugs to receive, comma-separated (all if omitted).
    #[arg(short, long)]
    plugs: Option<String>,
    /// Conflict strategy, as for `sync import`; it applies to this device only, so
    /// `mirror-me` is refused.
    #[arg(short, long)]
    strategy: Vec<String>,
}

pub fn name(core: &mut Core, command: Option<NameCommand>) -> AnyResult<()> {
    match command {
        Some(NameCommand::Set { name }) => core.set_device_name(&name)?,
        None => println!("{}", device_name(core)?),
    }
    Ok(())
}

fn device_name(core: &Core) -> AnyResult<String> {
    Ok(match core.device_name()? {
        Some(name) => name,
        None => default_name(&gethostname::gethostname().to_string_lossy()),
    })
}

/// The hostname if peers accept it as a device name, else "unnamed" (as `orgzr-net` sends).
fn default_name(hostname: &str) -> String {
    orgzr_core::valid_device_name(hostname)
        .unwrap_or("unnamed")
        .to_owned()
}

pub fn peer(mut core: Core, db: &Path, command: PeerCommand) -> AnyResult<()> {
    match command {
        PeerCommand::List => list(&core),
        PeerCommand::Remove { peer } => {
            let peer = resolve_peer(&core, &peer)?;
            core.remove_peer(peer.device_id)?;
            println!("Removed {}.", peer.name);
            Ok(())
        }
        PeerCommand::Invite { ttl, reach } => invite(core, db, ttl, reach.reach()),
        PeerCommand::Join { invite, reach } => join(core, db, &invite, reach.reach()),
    }
}

fn invite(mut core: Core, db: &Path, ttl: Option<u32>, reach: Reach) -> AnyResult<()> {
    keep_default_name(&mut core)?;
    let mut options = Options::default();
    if let Some(seconds) = ttl {
        options.invite_ttl = Duration::from_secs(seconds.into());
    }
    let ttl = options.invite_ttl;
    on_network(async {
        let node = start(core, db, reach, options).await?;
        let invite = node.invite().await?;
        println!("{invite}");
        let expiry = expiry(ttl, invite.expires_at());
        if serve_until(&node, |event| matches!(event, Event::Paired(_)), expiry).await {
            Ok(())
        } else {
            Err("the invite has expired".into())
        }
    })
}

/// Returns once either clock says the invite is over, as the node decides it.
async fn expiry(ttl: Duration, expires_at: i64) {
    let start = Instant::now();
    while start.elapsed() < ttl && now_ms() < expires_at {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn join(mut core: Core, db: &Path, invite: &str, reach: Reach) -> AnyResult<()> {
    let invite: Invite = invite.parse()?;
    keep_default_name(&mut core)?;
    on_network(async {
        let node = start(core, db, reach, Options::default()).await?;
        let joined = node.join(&invite).await;
        node.close().await;
        println!("Paired with {}.", joined?.name);
        Ok(())
    })
}

pub fn sync_serve(core: Core, db: &Path, args: ReachArgs) -> AnyResult<()> {
    on_network(async {
        let node = start(core, db, args.reach(), Options::default()).await?;
        if args.loopback {
            for address in node.addr().ip_addrs() {
                println!("Listening on {address}");
            }
        }
        let sent = |event: &Event| matches!(event, Event::Sent(_));
        serve_until(&node, sent, std::future::pending::<()>()).await;
        Ok(())
    })
}

pub fn sync_with(core: Core, db: &Path, args: WithArgs) -> AnyResult<()> {
    let peer = resolve_peer(&core, &args.peer)?;
    let plugs = args.plugs.as_deref().map(parse_list).unwrap_or_default();
    let plugs: Vec<&str> = plugs.iter().map(String::as_str).collect();
    let known: Vec<String> = core.export(&[])?.plugs.into_iter().map(|p| p.id).collect();
    if let Some(unknown) = plugs.iter().find(|p| !known.iter().any(|k| k == *p)) {
        return Err(format!("unknown plug: {unknown}").into());
    }
    let all: Vec<String> = known
        .into_iter()
        .filter(|k| plugs.is_empty() || plugs.contains(&k.as_str()))
        .collect();
    let strategies = parse_strategies(&args.strategy, &all, core.device_id(), peer.device_id)?;
    let mirror_me = Strategy::Mirror(core.device_id());
    if strategies.values().any(|s| *s == mirror_me) {
        return Err(
            "mirror-me would change nothing here: run mirror-them on the other device".into(),
        );
    }
    let reach = ReachArgs {
        loopback: args.loopback.is_some(),
    }
    .reach();
    on_network(async {
        let node = start(core, db, reach, Options::default()).await?;
        let report = node
            .receive_from(peer.device_id, args.loopback, &plugs, strategies)
            .await;
        node.close().await;
        let report = report?;
        println!("Received from {}.", report.peer.name);
        print_report(&report.merge);
        Ok(())
    })
}

/// The runtime exists for the network commands only; the rest of the CLI is blocking.
fn on_network(command: impl Future<Output = AnyResult<()>>) -> AnyResult<()> {
    tokio::runtime::Runtime::new()?.block_on(command)
}

async fn start(core: Core, db: &Path, reach: Reach, options: Options) -> AnyResult<Node> {
    let id = Identity::load_or_create(&orgzr_net::key_path(db))?;
    let core = Arc::new(Mutex::new(core));
    Ok(Node::start(core, &id, reach, options).await?)
}

/// Serves and prints what happens until an event ends the command or `give_up` returns, then
/// closes the node. True if such an event happened.
async fn serve_until(node: &Node, ends: fn(&Event) -> bool, give_up: impl Future) -> bool {
    let (sender, mut events) = unbounded_channel();
    let serving = node.serve(move |event| {
        let _ = sender.send(event);
    });
    let printing = async {
        let ended = tokio::select! {
            () = print_until(&mut events, ends) => true,
            _ = give_up => false,
        };
        // Still serving: a session that is answering finishes.
        node.close().await;
        // A pairing may have been stored while giving up.
        ended
            || std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
                print_event(&event);
                ends(&event)
            })
    };
    tokio::select! {
        () = serving => false,
        ended = printing => ended,
    }
}

async fn print_until(events: &mut UnboundedReceiver<Event>, ends: fn(&Event) -> bool) {
    while let Some(event) = events.recv().await {
        print_event(&event);
        if ends(&event) {
            break;
        }
    }
}

fn print_event(event: &Event) {
    match event {
        Event::Paired(peer) => println!("Paired with {}.", peer.name),
        Event::Sent(peer) => println!("Sent to {}.", peer.name),
        // Nothing to do here: `sync with` is how this device receives.
        Event::Changed(_) => {}
        Event::Failed(e) => eprintln!("Connection failed: {e}"),
    }
}

/// Peers are sent the stored name: store the one `name` shows, so that both say the same.
fn keep_default_name(core: &mut Core) -> AnyResult<()> {
    if core.device_name()?.is_none() {
        let name = device_name(core)?;
        core.set_device_name(&name)?;
    }
    Ok(())
}

fn list(core: &Core) -> AnyResult<()> {
    let peers = core.trusted_peers()?;
    if peers.is_empty() {
        println!("No trusted peers.");
    }
    for p in peers {
        println!(
            "{}  [{}]  paired {}",
            p.name,
            p.device_id.short(),
            date(p.paired_at)
        );
    }
    Ok(())
}

/// `YYYY-MM-DD` (UTC) of a millisecond timestamp.
fn date(ms: i64) -> String {
    // Civil-from-days (H. Hinnant), valid for the whole range of dates used here.
    let z = ms.div_euclid(86_400_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// An exact name wins; otherwise the end of the device id (at least 4 hex digits).
fn resolve_peer(core: &Core, input: &str) -> AnyResult<TrustedPeer> {
    let peers = core.trusted_peers()?;
    let by_name: Vec<&TrustedPeer> = peers.iter().filter(|p| p.name == input).collect();
    let needle = input.trim().to_lowercase().replace('-', "");
    let by_id: Vec<&TrustedPeer> = peers
        .iter()
        .filter(|p| {
            needle.len() >= 4
                && needle.chars().all(|c| c.is_ascii_hexdigit())
                && p.device_id.to_string().replace('-', "").ends_with(&needle)
        })
        .collect();
    let matches = if by_name.is_empty() { by_id } else { by_name };
    match matches.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(format!("no trusted peer matches '{input}'").into()),
        many => {
            let names: Vec<String> = many
                .iter()
                .map(|p| format!("{} [{}]", p.name, p.device_id.short()))
                .collect();
            Err(format!("'{input}' matches several peers: {}", names.join(", ")).into())
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unusable_hostname_becomes_unnamed() {
        assert_eq!(super::default_name(" my-mac.local "), "my-mac.local");
        assert_eq!(super::default_name(&"a".repeat(63)), "a".repeat(63));
        for unusable in ["", "  ", "a\nb", &"a".repeat(64)] {
            assert_eq!(super::default_name(unusable), "unnamed");
        }
    }

    #[test]
    fn date_formats_utc_days() {
        assert_eq!(super::date(0), "1970-01-01");
        assert_eq!(super::date(1_700_000_000_000), "2023-11-14");
        assert_eq!(super::date(1_709_164_800_000), "2024-02-29");
        assert_eq!(super::date(1_704_067_199_000), "2023-12-31");
        assert_eq!(super::date(1_709_251_200_000), "2024-03-01");
        assert_eq!(super::date(951_782_400_000), "2000-02-29");
        assert_eq!(super::date(4_102_444_800_000), "2100-01-01");
        assert_eq!(super::date(-86_400_000), "1969-12-31");
        assert_eq!(super::date(4_107_456_000_000), "2100-02-28");
        assert_eq!(super::date(4_107_542_400_000), "2100-03-01");
        assert_eq!(super::date(4_107_628_800_000), "2100-03-02");
        assert_eq!(super::date(-2_203_891_200_000), "1900-03-01");
    }

    fn core_with_peers(peers: &[(&str, &str)]) -> orgzr_core::Core {
        let mut core = orgzr_core::Core::open_in_memory().unwrap();
        for (i, (name, id)) in peers.iter().enumerate() {
            core.trust_peer(&orgzr_core::TrustedPeer {
                device_id: id.parse().unwrap(),
                name: name.to_string(),
                public_key: [i as u8 + 1; 32],
                paired_at: 1,
            })
            .unwrap();
        }
        core
    }

    const BOB: &str = "01990000-0000-7000-8000-00000000abcd";
    const EVE: &str = "01990000-0000-7000-8000-00000001abcd";

    #[test]
    fn peers_resolve_by_exact_name_or_id_suffix() {
        let core = core_with_peers(&[
            ("Bob", BOB),
            ("Eve", "01990000-0000-7000-8000-0000000012ef"),
        ]);
        let resolve = |s: &str| super::resolve_peer(&core, s).map(|p| p.name);
        assert_eq!(resolve("Bob").unwrap(), "Bob");
        assert_eq!(resolve("abcd").unwrap(), "Bob");
        assert_eq!(resolve("ABCD").unwrap(), "Bob");
        assert_eq!(
            resolve("Bo").unwrap_err().to_string(),
            "no trusted peer matches 'Bo'"
        );
        // Too short for an id suffix, and not hex.
        assert!(resolve("bcd").is_err());
        assert!(resolve("zzzz").is_err());
    }

    #[test]
    fn peers_resolve_by_full_hyphenated_id() {
        let core = core_with_peers(&[("Bob", BOB), ("Eve", EVE)]);
        assert_eq!(super::resolve_peer(&core, BOB).unwrap().name, "Bob");
        assert_eq!(super::resolve_peer(&core, EVE).unwrap().name, "Eve");
    }

    #[test]
    fn ambiguous_names_and_suffixes_list_the_matches() {
        let core = core_with_peers(&[
            ("Twin", BOB),
            ("Twin", EVE),
            ("Other", "01990000-0000-7000-8000-0000000012ef"),
        ]);
        for input in ["Twin", "abcd"] {
            let err = super::resolve_peer(&core, input).unwrap_err().to_string();
            assert!(err.contains("matches several peers"), "{err}");
        }
        assert_eq!(super::resolve_peer(&core, "12ef").unwrap().name, "Other");
    }
}
