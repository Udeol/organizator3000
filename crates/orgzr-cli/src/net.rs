//! Network commands: device name, trusted peers, pairing and sync over the local network.

use std::io::{BufRead, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::time::Duration;

use clap::{Args, Subcommand};
use orgzr_core::{Core, TrustedPeer};
use orgzr_net::{Advertisement, Identity, Mode, Options, PairingRequest};

use crate::{AnyResult, parse_list, parse_strategies, print_report};

const BROWSE_WAIT: Duration = Duration::from_secs(5);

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
    /// Wait for another device to pair with this one.
    Listen(ListenArgs),
    /// Pair with a device that is waiting (`peer listen`).
    Pair(ConnectArgs),
}

#[derive(Args, Debug)]
pub struct ListenArgs {
    /// Address to listen on.
    #[arg(long, default_value = "0.0.0.0:0")]
    listen: SocketAddr,
    /// Do not advertise on the local network.
    #[arg(long)]
    no_mdns: bool,
}

#[derive(Args, Debug)]
pub struct ConnectArgs {
    /// Address of the other device (found through mDNS if omitted).
    #[arg(long)]
    addr: Option<SocketAddr>,
    /// Do not browse the local network.
    #[arg(long)]
    no_mdns: bool,
}

#[derive(Args, Debug)]
pub struct WithArgs {
    /// Trusted peer: exact name, or the end of its device id.
    pub peer: String,
    #[command(flatten)]
    connect: ConnectArgs,
    /// Plugs to sync, comma-separated (all if omitted).
    #[arg(short, long)]
    plugs: Option<String>,
    /// Conflict strategy, as for `sync import`.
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

/// The hostname if peers accept it as a device name, else "unnamed" (as in `orgzr-net` hellos).
fn default_name(hostname: &str) -> String {
    orgzr_core::valid_device_name(hostname)
        .unwrap_or("unnamed")
        .to_owned()
}

pub fn peer(core: &mut Core, db: &Path, command: PeerCommand) -> AnyResult<()> {
    match command {
        PeerCommand::List => list(core)?,
        PeerCommand::Remove { peer } => {
            let peer = resolve_peer(core, &peer)?;
            core.remove_peer(peer.device_id)?;
            println!("Removed {}.", peer.name);
        }
        PeerCommand::Listen(args) => {
            let (listener, _advert) = listen(core, &args, Mode::Pair)?;
            let id = Identity::load_or_create(&orgzr_net::key_path(db))?;
            let name = device_name(core)?;
            let peer =
                orgzr_net::pair_listen(&listener, core, &id, &name, &Options::default(), ask)?;
            println!("Paired with {}.", peer.name);
        }
        PeerCommand::Pair(args) => {
            let id = Identity::load_or_create(&orgzr_net::key_path(db))?;
            let addr = match args.addr {
                Some(addr) => addr,
                None => find_pairing_listener(core, &args)?,
            };
            let name = device_name(core)?;
            let peer = orgzr_net::pair_connect(addr, core, &id, &name, &Options::default(), ask)?;
            println!("Paired with {}.", peer.name);
        }
    }
    Ok(())
}

pub fn sync_serve(core: &mut Core, db: &Path, args: &ListenArgs) -> AnyResult<()> {
    let (listener, _advert) = listen(core, args, Mode::Sync)?;
    let id = Identity::load_or_create(&orgzr_net::key_path(db))?;
    let report = orgzr_net::sync_serve(&listener, core, &id, &Options::default())?;
    println!("Synced with {}.", report.peer.name);
    print_report(&report.merge);
    Ok(())
}

pub fn sync_with(core: &mut Core, db: &Path, args: WithArgs) -> AnyResult<()> {
    let peer = resolve_peer(core, &args.peer)?;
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
    let id = Identity::load_or_create(&orgzr_net::key_path(db))?;
    let addr = match args.connect.addr {
        Some(addr) => addr,
        None => find_sync_listener(&peer, &args.connect)?,
    };
    let strategies = parse_strategies(&args.strategy, &all, core.device_id(), peer.device_id)?;
    let report = orgzr_net::sync_connect(
        addr,
        core,
        &id,
        peer.device_id,
        &plugs,
        strategies,
        &Options::default(),
    )?;
    println!("Synced with {}.", report.peer.name);
    print_report(&report.merge);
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

/// Binds, prints the address, and advertises until the returned guard is dropped.
fn listen(
    core: &Core,
    args: &ListenArgs,
    mode: Mode,
) -> AnyResult<(TcpListener, Option<Advertisement>)> {
    let listener = TcpListener::bind(args.listen)?;
    let local = reachable(listener.local_addr()?);
    println!("Listening on {local}");
    let advert = if args.no_mdns {
        None
    } else {
        let name = device_name(core)?;
        Some(orgzr_net::advertise(
            &name,
            core.device_id(),
            mode,
            local.port(),
        )?)
    };
    Ok((listener, advert))
}

/// Replaces a wildcard IPv4 address by the one the OS uses to reach the outside, else loopback.
// shortcut: IPv6 wildcard is printed as is, when `--listen [::]` matters.
fn reachable(addr: SocketAddr) -> SocketAddr {
    if !addr.ip().is_ipv4() || !addr.ip().is_unspecified() {
        return addr;
    }
    // Connecting a UDP socket sends nothing; it only makes the OS pick a source address.
    let outbound = std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("192.0.2.1:9").map(|()| s))
        .and_then(|s| s.local_addr())
        .map(|a| a.ip())
        .unwrap_or_else(|_| std::net::Ipv4Addr::LOCALHOST.into());
    SocketAddr::new(outbound, addr.port())
}

fn find_pairing_listener(core: &Core, args: &ConnectArgs) -> AnyResult<SocketAddr> {
    let mut found = browse(Mode::Pair, args)?;
    found.retain(|f| f.device_id != core.device_id());
    match found.as_slice() {
        [one] => Ok(one.addr),
        [] => Err("no device in pairing mode found".into()),
        many => {
            let names: Vec<&str> = many.iter().map(|f| f.name.as_str()).collect();
            Err(format!(
                "several devices in pairing mode ({}): use --addr",
                names.join(", ")
            )
            .into())
        }
    }
}

fn find_sync_listener(peer: &TrustedPeer, args: &ConnectArgs) -> AnyResult<SocketAddr> {
    browse(Mode::Sync, args)?
        .into_iter()
        .find(|f| f.device_id == peer.device_id)
        .map(|f| f.addr)
        .ok_or_else(|| format!("{} is not listening (use --addr)", peer.name).into())
}

fn browse(mode: Mode, args: &ConnectArgs) -> AnyResult<Vec<orgzr_net::Found>> {
    if args.no_mdns {
        return Err("--no-mdns needs --addr".into());
    }
    Ok(orgzr_net::browse(mode, BROWSE_WAIT)?)
}

/// Shows the code and asks the user whether the other device shows the same one.
fn ask(request: &PairingRequest) -> bool {
    println!("Pairing with {}. Code: {}", request.peer_name, request.code);
    print!("Same code on the other device? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().lock().read_line(&mut answer);
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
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
    fn wildcard_listen_address_is_replaced_by_a_usable_one() {
        let fixed: std::net::SocketAddr = "127.0.0.1:4000".parse().unwrap();
        assert_eq!(super::reachable(fixed), fixed);
        let wildcard: std::net::SocketAddr = "0.0.0.0:4000".parse().unwrap();
        let shown = super::reachable(wildcard);
        assert!(!shown.ip().is_unspecified());
        assert_eq!(shown.port(), 4000);
        let v6: std::net::SocketAddr = "[::]:4000".parse().unwrap();
        assert_eq!(super::reachable(v6), v6);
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
