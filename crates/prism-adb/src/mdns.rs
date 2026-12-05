//! Finding phones with Wireless debugging on: they announce `_adb-tls-connect._tcp` (ready
//! for paired computers) and, while "Pair device with pairing code" is open,
//! `_adb-tls-pairing._tcp`. The connect service's instance name is the GUID pairing returns.

use mdns_sd::{ServiceDaemon, ServiceEvent};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

pub const CONNECT: &str = "_adb-tls-connect._tcp.local.";
pub const PAIRING: &str = "_adb-tls-pairing._tcp.local.";

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// Instance name ("adb-<serial>-<suffix>").
    pub name: String,
    pub addr: SocketAddr,
    /// `CONNECT` or `PAIRING`.
    pub kind: &'static str,
}

/// Browse for `wait`, returning what answered (IPv4 first). `stop` ends early once it returns
/// true for what was found so far.
pub fn browse(kinds: &[&'static str], wait: Duration, mut stop: impl FnMut(&[Found]) -> bool) -> Result<Vec<Found>, String> {
    let daemon = ServiceDaemon::new().map_err(|e| format!("mDNS: {e}"))?;
    let mut rx = Vec::new();
    for k in kinds {
        rx.push((*k, daemon.browse(k).map_err(|e| format!("mDNS: {e}"))?));
    }
    let deadline = Instant::now() + wait;
    let mut found: Vec<Found> = Vec::new();
    'outer: while Instant::now() < deadline {
        for (kind, r) in &rx {
            while let Ok(ev) = r.recv_timeout(Duration::from_millis(50)) {
                if let ServiceEvent::ServiceResolved(s) = ev {
                    let name = s.get_fullname().strip_suffix(kind).unwrap_or(s.get_fullname()).trim_end_matches('.').to_string();
                    let mut addrs: Vec<IpAddr> = s.get_addresses().iter().map(|a| a.to_ip_addr()).collect();
                    addrs.sort_by_key(|a| !a.is_ipv4());
                    if let Some(ip) = addrs.first() {
                        let f = Found { name, addr: SocketAddr::new(*ip, s.get_port()), kind };
                        found.retain(|x| !(x.name == f.name && x.kind == f.kind));
                        found.push(f);
                        if stop(&found) {
                            break 'outer;
                        }
                    }
                }
            }
        }
    }
    for k in kinds {
        let _ = daemon.stop_browse(k);
    }
    let _ = daemon.shutdown();
    Ok(found)
}
