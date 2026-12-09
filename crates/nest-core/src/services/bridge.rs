//! Nestwork's IPv4 bridge (Windows, NW-60): the pure half.
//!
//! The mesh is IPv6 only. Rayfish's v4bridge passes mesh TCP connections on
//! to programs that listen on IPv4 only (`0.0.0.0`), but only on Linux and
//! macOS: on Windows it can list neither the host's listeners nor its IPv4
//! addresses (rf:src/v4bridge.rs:399-402, 548-554). The Windows engine does
//! the same job here, with Rayfish's rules:
//!
//! - TCP only; a port is a candidate when a program listens on `0.0.0.0`
//!   and nothing listens on `::` or on one of this machine's mesh addresses
//!   on that port ([`Service::ipv4_only`]; rf:src/v4bridge.rs:556-598).
//!   A loopback or specific-address listener is never a candidate: it is
//!   not on `0.0.0.0`.
//! - Ports below 32768 only (`EPHEMERAL_FLOOR`, rf:src/v4bridge.rs:94-97,
//!   520-523), and never Rayfish's own mesh SSH ports: the configured one
//!   and its internal listener 30022 (rf:src/v4bridge.rs:520-523,
//!   rf:src/forward.rs:97, 140-144).
//! - Each connection goes on to the program at one of this machine's own
//!   non-loopback IPv4 addresses, never `127.0.0.1`: many programs trust a
//!   loopback client more than any other, and a mesh peer must not inherit
//!   that (rf:src/v4bridge.rs:21-36).
//! - Nestwork's own rules on top: only on networks that are open
//!   ([`super::network_access`]; a closed network gets no new port), only on
//!   this machine's mesh addresses (`200::/7`, rf:src/membership.rs:660-667),
//!   never `::` or a LAN address, and only while the `ipv4_bridge` setting
//!   (`[services]` in `config.toml`) is not `false`.
//! - Rayfish's firewall still filters every packet before it reaches the
//!   listener (rf:src/v4bridge.rs:37-43); the bridge does not get around it.
//!
//! The sockets (listeners, connections, the rescan loop) are in [`run`].
//! [`BridgeStatus`] is what the engine reports over the control socket, and
//! [`BridgeView`] is what `nestwork services` makes of it.

pub mod run;

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{Service, network_access};
use crate::ray::Overview;
use crate::ray::mutate::FirewallList;

/// The first port not bridged: the same floor as Rayfish's
/// (`EPHEMERAL_FLOOR`, rf:src/v4bridge.rs:94-97).
pub const PORT_LIMIT: u16 = super::V4_BRIDGE_PORT_LIMIT;

/// Rayfish's internal mesh SSH listener port (`SSH_LISTEN_PORT`,
/// rf:src/forward.rs:97), which its v4bridge never bridges
/// (rf:src/v4bridge.rs:520-523).
pub const RAYFISH_SSH_LISTEN_PORT: u16 = 30022;

/// Most ports bridged at once; the lowest ports win.
pub const MAX_PORTS: usize = 64;

/// Most connections at once on one bridged port. Past it the port stops
/// accepting: further clients wait in the listen backlog.
pub const MAX_CONNECTIONS_PER_PORT: usize = 64;

/// Most bridged connections at once over every port. A connection past it
/// is closed as soon as it is accepted.
pub const MAX_CONNECTIONS: usize = 256;

/// A bridged connection that moves no byte either way for this long is
/// closed.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// How long the program may take to accept a bridged connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the engine looks at the listeners, the networks and the
/// setting again (Rayfish's own `RESCAN_INTERVAL`, rf:src/v4bridge.rs:66-70).
pub const RESCAN_INTERVAL: Duration = Duration::from_secs(15);

/// Bytes buffered per direction of one connection.
pub const BUFFER_BYTES: usize = 16 * 1024;

/// The `config.toml` table and key that turn the bridge off.
pub const CONFIG_SECTION: &str = "services";
pub const CONFIG_KEY: &str = "ipv4_bridge";

/// `ipv4_bridge` under `[services]` in a whole `config.toml` text: `true`
/// when the file, the table or the key is missing. Anything but a boolean
/// is an error; the engine then bridges nothing.
pub fn enabled_in_config(text: Option<&str>) -> Result<bool, String> {
    let Some(text) = text else {
        return Ok(true);
    };
    // Not the parser's message: it quotes the file's text.
    let doc: toml::Table = toml::from_str(text).map_err(|e| match e.span() {
        Some(span) => format!(
            "config.toml is not valid TOML (line {})",
            text[..span.start.min(text.len())].matches('\n').count() + 1
        ),
        None => "config.toml is not valid TOML".to_owned(),
    })?;
    let Some(section) = doc.get(CONFIG_SECTION) else {
        return Ok(true);
    };
    let Some(table) = section.as_table() else {
        return Err(format!("[{CONFIG_SECTION}] must be a table"));
    };
    match table.get(CONFIG_KEY) {
        None => Ok(true),
        Some(toml::Value::Boolean(on)) => Ok(*on),
        Some(_) => Err(format!(
            "[{CONFIG_SECTION}] {CONFIG_KEY} must be true or false"
        )),
    }
}

/// A Rayfish overlay address: IPv6 `200::/7` (rf:src/membership.rs:660-667).
pub fn is_mesh_addr(ip: Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xfe00) == 0x0200
}

/// The addresses the bridge listens on: this machine's mesh address on
/// each network that is open ([`network_access`]), sorted, no duplicates.
/// None while the VPN is on standby. An address outside `200::/7` is never
/// returned, whatever Rayfish reports.
pub fn open_mesh_addrs(overview: &Overview, fw: &FirewallList) -> Vec<Ipv6Addr> {
    if !overview.active {
        return Vec::new();
    }
    let set: BTreeSet<Ipv6Addr> = overview
        .networks
        .iter()
        .filter(|n| is_mesh_addr(n.my_ipv6))
        .filter(|n| network_access(fw, &n.name, overview).is_open())
        .map(|n| n.my_ipv6)
        .collect();
    set.into_iter().collect()
}

/// Every mesh address this machine has (open networks or not): a program
/// listening on one of them covers its port itself.
pub fn all_mesh_addrs(overview: &Overview) -> Vec<Ipv6Addr> {
    let set: BTreeSet<Ipv6Addr> = overview.networks.iter().map(|n| n.my_ipv6).collect();
    set.into_iter().collect()
}

/// The IPv4 address a bridged connection goes to: a private or global one;
/// never loopback, link-local, unspecified, broadcast or multicast.
pub fn usable_host_ipv4(ip: Ipv4Addr) -> bool {
    !(ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast())
}

/// Whether a bridged port may carry this connection: from a mesh address
/// only. Anything else did not come over the mesh.
pub fn is_mesh_peer(peer: &SocketAddr) -> bool {
    match peer.ip() {
        IpAddr::V6(v6) => is_mesh_addr(v6),
        IpAddr::V4(_) => false,
    }
}

/// Ports never bridged whatever listens there: Rayfish's mesh SSH port
/// (`mesh_ssh_port`, its configured one) and its internal listener.
pub fn reserved_ports(mesh_ssh_port: u16) -> Vec<u16> {
    let mut v = vec![mesh_ssh_port, RAYFISH_SSH_LISTEN_PORT];
    v.sort_unstable();
    v.dedup();
    v
}

/// Which ports to bridge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Bridged: the [`MAX_PORTS`] lowest candidates.
    pub ports: BTreeSet<u16>,
    /// Candidates past [`MAX_PORTS`]: not bridged.
    pub too_many: BTreeSet<u16>,
}

/// The ports to bridge. `services`: a scan without the bridge's own
/// listeners ([`super::scan_except`]). `mesh`: every mesh address of this
/// machine ([`all_mesh_addrs`]). `reserved`: [`reserved_ports`].
pub fn plan(services: &[Service], mesh: &[Ipv6Addr], reserved: &[u16], max: usize) -> Plan {
    let candidates: BTreeSet<u16> = services
        .iter()
        .filter(|s| {
            s.port != 0
                && s.port < PORT_LIMIT
                && !reserved.contains(&s.port)
                && s.addrs.contains(&IpAddr::V4(Ipv4Addr::UNSPECIFIED))
                && s.ipv4_only(mesh)
        })
        .map(|s| s.port)
        .collect();
    let mut plan = Plan::default();
    for port in candidates {
        if plan.ports.len() < max {
            plan.ports.insert(port);
        } else {
            plan.too_many.insert(port);
        }
    }
    plan
}

// ---------------------------------------------------------------------------
// What the engine reports (control socket wire: msgpack named map)
// ---------------------------------------------------------------------------

/// One bridged port and the mesh addresses it listens on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgedPort {
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub addrs: Vec<Ipv6Addr>,
}

/// The bridge as the engine last left it (`ControlRequest::Bridge`).
/// Every field defaults, so a newer client reads an older engine's reply.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeStatus {
    /// This engine runs the bridge (Windows engines started by
    /// `nestwork daemon` or the app).
    #[serde(default)]
    pub running: bool,
    /// At least one check is done; the fields below are its result.
    #[serde(default)]
    pub checked: bool,
    /// The `ipv4_bridge` setting is not `false` (and `config.toml` was
    /// readable).
    #[serde(default)]
    pub enabled: bool,
    /// The last check could not read Rayfish (or the listeners); nothing
    /// is bridged until one can.
    #[serde(default)]
    pub failed: bool,
    /// Mesh addresses the bridge listens on (open networks).
    #[serde(default)]
    pub open_addrs: Vec<Ipv6Addr>,
    /// This machine has an IPv4 address connections can go on to.
    #[serde(default)]
    pub host_ipv4: bool,
    /// Bridged now.
    #[serde(default)]
    pub ports: Vec<BridgedPort>,
    /// Candidates past [`MAX_PORTS`].
    #[serde(default)]
    pub too_many: Vec<u16>,
    /// Candidates whose mesh address could not be listened on.
    #[serde(default)]
    pub cannot_listen: Vec<u16>,
}

impl BridgeStatus {
    /// Every `(mesh address, port)` the bridge listens on: the sockets a
    /// scan should leave out ([`super::scan_except`]).
    pub fn sockets(&self) -> BTreeSet<SocketAddr> {
        self.ports
            .iter()
            .flat_map(|p| {
                p.addrs
                    .iter()
                    .map(move |a| SocketAddr::new(IpAddr::V6(*a), p.port))
            })
            .collect()
    }

    pub fn bridges(&self, port: u16) -> bool {
        self.ports
            .iter()
            .any(|p| p.port == port && !p.addrs.is_empty())
    }
}

/// What `nestwork services` knows about this machine's bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeView {
    /// Not asked: `share`, and every OS but Windows (Rayfish bridges there).
    NotAsked,
    /// No engine answers here, or it is older than the bridge: nothing is
    /// bridged.
    NoEngine,
    /// The engine could not be asked (a timeout or an error).
    Unknown,
    /// The engine's answer.
    Engine(BridgeStatus),
}

/// Why a Windows engine does not bridge `port` now, or `None` when it does.
/// Only for an IPv4-only listener ([`Service::ipv4_only`]) below
/// [`PORT_LIMIT`].
pub fn not_bridged(view: &BridgeView, port: u16) -> Option<super::Ipv4Only> {
    use super::Ipv4Only as W;
    let s = match view {
        BridgeView::NotAsked => return Some(W::NotPassedOn),
        BridgeView::NoEngine => return Some(W::NoEngine),
        BridgeView::Unknown => return Some(W::EngineUnknown),
        BridgeView::Engine(s) => s,
    };
    Some(if !s.running {
        W::NoEngine
    } else if s.bridges(port) {
        return None;
    } else if !s.checked {
        W::NotYet
    } else if !s.enabled {
        W::BridgeOff
    } else if s.failed {
        W::CheckFailed
    } else if s.open_addrs.is_empty() {
        W::NoOpenNetwork
    } else if !s.host_ipv4 {
        W::NoHostIpv4
    } else if s.too_many.contains(&port) {
        W::TooMany
    } else if s.cannot_listen.contains(&port) {
        W::CannotListen
    } else {
        W::NotYet
    })
}

#[cfg(test)]
mod tests;
