//! mDNS: advertise a listener and find listeners on the local network.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo, instance_name_unescaped};
use orgzr_core::kit::Id;

use crate::{Mode, NetError};

const SERVICE: &str = "_orgzr._tcp.local.";

fn mdns(e: mdns_sd::Error) -> NetError {
    NetError::Io(std::io::Error::other(e.to_string()))
}

fn mode_text(mode: Mode) -> &'static str {
    match mode {
        Mode::Pair => "pair",
        Mode::Sync => "sync",
    }
}

/// Advertises `_orgzr._tcp.local.` until dropped.
pub struct Advertisement {
    daemon: ServiceDaemon,
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

/// Instance name = device name; TXT records `id`, `mode`, `proto`.
pub fn advertise(
    name: &str,
    device_id: Id,
    mode: Mode,
    port: u16,
) -> Result<Advertisement, NetError> {
    let daemon = ServiceDaemon::new().map_err(mdns)?;
    let txt = [
        ("id", device_id.to_string()),
        ("mode", mode_text(mode).to_string()),
        ("proto", crate::channel::PROTO.to_string()),
    ];
    let host = format!("{device_id}.local.");
    let info = ServiceInfo::new(SERVICE, name, &host, "", port, &txt[..])
        .map_err(mdns)?
        .enable_addr_auto();
    daemon.register(info).map_err(mdns)?;
    Ok(Advertisement { daemon })
}

pub struct Found {
    pub name: String,
    pub device_id: Id,
    pub addr: SocketAddr,
}

/// Listeners in `mode` seen within `wait`.
pub fn browse(mode: Mode, wait: Duration) -> Result<Vec<Found>, NetError> {
    let daemon = ServiceDaemon::new().map_err(mdns)?;
    let events = daemon.browse(SERVICE).map_err(mdns)?;
    let deadline = Instant::now() + wait;
    let mut found: Vec<Found> = Vec::new();
    while let Ok(event) = events.recv_deadline(deadline) {
        let ServiceEvent::ServiceResolved(info) = event else {
            continue;
        };
        let device_id = info
            .get_property_val_str("id")
            .and_then(|s| s.parse::<Id>().ok());
        let ip = info
            .get_addresses_v4()
            .into_iter()
            .next()
            .map(IpAddr::V4)
            .or_else(|| info.get_addresses().iter().next().map(|a| a.to_ip_addr()));
        if let (Some(device_id), Some(ip)) = (device_id, ip)
            && info.get_property_val_str("mode") == Some(mode_text(mode))
            && !found.iter().any(|f| f.device_id == device_id)
        {
            found.push(Found {
                name: instance_name_unescaped(info.get_fullname()),
                device_id,
                addr: SocketAddr::new(ip, info.get_port()),
            });
        }
    }
    let _ = daemon.shutdown();
    Ok(found)
}
