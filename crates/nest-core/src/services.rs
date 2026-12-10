//! Local listening ports (listeners crate, `spawn_blocking`), classified by bind address. Slice S9.
//!
//! - [`scan`]: TCP sockets in `LISTEN` on this machine, one [`Service`] per
//!   port (IPv4 and IPv6 sockets merged), classified as [`Bind::Wildcard`],
//!   [`Bind::Loopback`] or [`Bind::SpecificIp`]. Without root, sockets of
//!   other users' processes may be missing (the OS hides them).
//! - [`reach`]: can a mesh peer reach a service, given this machine's
//!   firewall? Rayfish denies inbound TCP by default; an allow rule opens a
//!   port. The mesh is IPv6 only: a `::` listener (dual-stack counts) is
//!   reached directly, a loopback listener is never passed on
//!   (rf:src/v4bridge.rs:1-45): only an SSH forward reaches it (`forward`).
//!   A listener on `0.0.0.0` with no `::` listener beside it is passed on
//!   by Rayfish's v4bridge only on Linux and macOS, and only below port
//!   32768; on Windows, Nestwork's engine bridges it ([`bridge`], same
//!   floor, open networks only). Otherwise it is [`Reach::Ipv4Only`]
//!   ([`ipv4_only_reach`]); one the Windows bridge passes on is
//!   [`Reach::Bridged`].
//! - [`list_for_link`] answers nest-link `ListServices` (the link server
//!   serves approved engines only); [`remote`] asks another engine and
//!   cleans what it answers (peer-supplied text).
//! - Firewall helpers for `share` / `unshare`: [`nestwork_shape`] says which
//!   rules Nestwork could have made for a port, [`unshare_plan`] picks the
//!   rules to remove and never picks a default or a suggested rule, and
//!   [`still_open`] lists what still lets the port in afterwards.
//! - Open networks (every port open to a network's machines, like a home
//!   LAN): [`is_open_rule`] is the one rule `RayAdmin::open_network` sends,
//!   [`network_access`] says whether a network is open and why,
//!   [`rules_still_allowing`] lists what still lets its machines in after a
//!   close, and [`stale_open_rules`] finds open rules left for networks this
//!   machine is no longer on.
//! - [`host_fw`]: this computer's own firewall (Windows Firewall, ufw,
//!   firewalld), read only, and the fixed Windows rule scripts (slice L5).
//! - [`bridge`]: the Windows engine's IPv4 bridge (NW-60).
//! - [`device_os`]: the engine's OS answer on the mesh (M-R5); scans leave
//!   its listener out ([`ScanSkip::skips`]), and [`rules_still_allowing`]
//!   its firewall rule ([`device_os::rule`], M-R6).

pub mod bridge;
pub mod device_os;
pub mod host_fw;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::error::{NestError, Result};
use crate::link::LinkClient;
use crate::link::rpc::{ErrorCode, RpcError, ServiceInfo, ServiceList};
use crate::ray::model::clean_name;
use crate::ray::mutate::{FirewallList, FirewallRule, RESERVED_NETWORK_NAME};
use crate::ray::{Machine, Overview};

/// Most services kept from one remote answer. Chosen so the worst case
/// re-encoded for the control socket (about 300 bytes per entry) stays under
/// its 1 MiB response cap.
pub const MAX_REMOTE_SERVICES: usize = 3000;

/// How a port's listeners are bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Bind {
    /// At least one listener on `0.0.0.0` or `::`. Reachable over the mesh
    /// when the firewall allows it, except an IPv4-only one that Rayfish
    /// does not pass on ([`Service::ipv4_only`], [`ipv4_only_reach`]).
    Wildcard,
    /// Only `127.0.0.0/8` / `::1`: never bridged; use an SSH forward.
    Loopback,
    /// Bound to particular addresses (reachable over the mesh only when one
    /// of them is this machine's mesh IPv6).
    SpecificIp,
}

impl Bind {
    pub fn as_str(self) -> &'static str {
        match self {
            Bind::Wildcard => "wildcard",
            Bind::Loopback => "loopback",
            Bind::SpecificIp => "specific-ip",
        }
    }

    /// Exact wire names only.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "wildcard" => Some(Bind::Wildcard),
            "loopback" => Some(Bind::Loopback),
            "specific-ip" => Some(Bind::SpecificIp),
            _ => None,
        }
    }
}

impl fmt::Display for Bind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One listening TCP port on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub port: u16,
    pub bind: Bind,
    /// Every address a listener on this port is bound to; IPv4-mapped IPv6
    /// shown as IPv4. Sorted, no duplicates.
    pub addrs: Vec<IpAddr>,
    /// Names of the listening processes (cleaned for display). Sorted, no
    /// duplicates; empty when unknown.
    pub processes: Vec<String>,
}

impl Service {
    /// The process names joined with `, `, or `None` when unknown.
    pub fn process_label(&self) -> Option<String> {
        (!self.processes.is_empty()).then(|| self.processes.join(", "))
    }

    /// Bound to one of `mesh_ips` (this machine's mesh IPv6 addresses).
    pub fn on_mesh_address(&self, mesh_ips: &[Ipv6Addr]) -> bool {
        self.addrs
            .iter()
            .any(|a| matches!(a, IpAddr::V6(v6) if mesh_ips.contains(v6)))
    }

    /// A listener on `::` (a dual-stack socket shows as `::` too). A
    /// `::ffff:0.0.0.0` bind accepts IPv4 only; [`classify`] keeps it as
    /// `0.0.0.0` (see [`ipv4_only_reach`] for how Rayfish treats it).
    pub fn on_ipv6_wildcard(&self) -> bool {
        self.addrs.contains(&IpAddr::V6(Ipv6Addr::UNSPECIFIED))
    }

    /// Mesh peers could reach it only through Rayfish's v4bridge: a wildcard
    /// listener on `0.0.0.0` with no listener on `::` or on a mesh address
    /// beside it. Rayfish skips a port that has either
    /// (rf:src/v4bridge.rs:556-598 Linux, 629-674 macOS).
    pub fn ipv4_only(&self, mesh_ips: &[Ipv6Addr]) -> bool {
        self.bind == Bind::Wildcard && !self.on_ipv6_wildcard() && !self.on_mesh_address(mesh_ips)
    }
}

/// The OS whose Rayfish daemon serves a machine's mesh address: it decides
/// which IPv4-only listeners reach the mesh ([`ipv4_only_reach`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOs {
    Linux,
    Macos,
    Windows,
}

impl HostOs {
    /// The OS this build runs on. Nestwork targets Linux, macOS and Windows
    /// only; any other OS counts as Windows, which is what Rayfish does for
    /// it too: no v4bridge (rf:src/v4bridge.rs:549-554).
    pub const fn current() -> Self {
        if cfg!(target_os = "linux") {
            HostOs::Linux
        } else if cfg!(target_os = "macos") {
            HostOs::Macos
        } else {
            HostOs::Windows
        }
    }
}

/// The first port Rayfish's v4bridge does not pass on (`EPHEMERAL_FLOOR`,
/// rf:src/v4bridge.rs:94-97, used at rf:src/v4bridge.rs:520-523).
pub const V4_BRIDGE_PORT_LIMIT: u16 = 32768;

/// Why mesh peers cannot reach an IPv4-only listener ([`Service::ipv4_only`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ipv4Only {
    /// Linux or macOS, port [`V4_BRIDGE_PORT_LIMIT`] or higher: Rayfish
    /// passes on lower ports only (rf:src/v4bridge.rs:520-523).
    HighPort,
    /// Windows, port [`V4_BRIDGE_PORT_LIMIT`] or higher: Nestwork's bridge
    /// passes on lower ports only ([`bridge::PORT_LIMIT`]).
    BridgeHighPort,
    /// Windows, the bridge not asked (`share`): Nestwork bridges only on
    /// open networks.
    NotPassedOn,
    /// Windows: no engine answers here, or it predates the bridge. Rayfish
    /// passes nothing on there (rf:src/v4bridge.rs:549-554, 399-402).
    NoEngine,
    /// Windows: the engine could not be asked.
    EngineUnknown,
    /// Windows: the engine's bridge stopped after an error.
    Stopped,
    /// Windows: `ipv4_bridge = false` (or `config.toml` unreadable).
    BridgeOff,
    /// Windows: the engine's last check could not read Rayfish or the
    /// listening ports.
    CheckFailed,
    /// Windows: Rayfish is on standby.
    Standby,
    /// Windows: no network of this machine is open.
    NoOpenNetwork,
    /// Windows: the port is one of Rayfish's mesh SSH ports
    /// ([`bridge::reserved_ports`]).
    Reserved,
    /// Windows: a program also listens on a specific non-loopback IPv4
    /// address on this port.
    SpecificIpv4,
    /// Windows: Windows Firewall's rules could not be read (yet).
    FirewallUnknown,
    /// Windows: an inbound block rule of Windows Firewall stops this
    /// program (or port) on a Private network.
    FirewallBlocks,
    /// Windows: this machine has no IPv4 address to pass connections on to.
    NoHostIpv4,
    /// Windows: more than [`bridge::MAX_PORTS`] ports qualify; this one is
    /// past them.
    TooMany,
    /// Windows: the engine could not listen on the mesh address.
    CannotListen,
    /// Windows: not bridged yet (the engine checks every
    /// [`bridge::RESCAN_INTERVAL`]).
    NotYet,
}

/// Whether an IPv4-only TCP listener on `port` reaches the mesh on `os`:
/// `None` when it does, else why not. Linux and macOS: Rayfish passes it on
/// below port 32768 (`bridge` is ignored). Windows: Nestwork's engine does,
/// for the ports `bridge` lists ([`bridge::not_bridged`]). Pure, so every
/// OS is tested on every OS.
///
/// Not modelled on Linux and macOS (Nestwork cannot see them): Rayfish also
/// passes nothing on when its `v4-bridge` setting is off, when it runs
/// rootless, or when the host has no IPv4 address but loopback
/// (rf:src/v4bridge.rs:494-502, rf:src/daemon/mesh/runtime.rs:1200-1204,
/// 1477-1479), and it skips its own mesh SSH ports
/// (rf:src/v4bridge.rs:520-523). On Linux only an AF_INET `0.0.0.0` row
/// adds a port (rf:src/v4bridge.rs:569-580); a `::ffff:0.0.0.0` row merely
/// does not disqualify one (559-562), so a listener on `::ffff:0.0.0.0`
/// alone is never passed on, though Nestwork reads it as `0.0.0.0` and
/// calls a low port passed on.
pub fn ipv4_only_reach(os: HostOs, port: u16, bridge: &bridge::BridgeView) -> Option<Ipv4Only> {
    let high = port >= V4_BRIDGE_PORT_LIMIT;
    match os {
        HostOs::Windows if high => Some(Ipv4Only::BridgeHighPort),
        HostOs::Windows => bridge::not_bridged(bridge, port),
        HostOs::Linux | HostOs::Macos if high => Some(Ipv4Only::HighPort),
        HostOs::Linux | HostOs::Macos => None,
    }
}

/// `::ffff:a.b.c.d` → `a.b.c.d`; anything else unchanged.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

/// Classify a port by the addresses its listeners are bound to.
pub fn bind_of(addrs: &[IpAddr]) -> Bind {
    let addrs: Vec<IpAddr> = addrs.iter().copied().map(canonical).collect();
    if addrs.iter().any(IpAddr::is_unspecified) {
        Bind::Wildcard
    } else if !addrs.is_empty() && addrs.iter().all(IpAddr::is_loopback) {
        Bind::Loopback
    } else {
        Bind::SpecificIp
    }
}

/// Group listening sockets by port and classify each port. Input: the
/// socket address and the process name, if known. Port 0 is skipped.
/// Output is sorted by port.
pub fn classify(sockets: impl IntoIterator<Item = (SocketAddr, Option<String>)>) -> Vec<Service> {
    let mut by_port: BTreeMap<u16, (BTreeSet<IpAddr>, BTreeSet<String>)> = BTreeMap::new();
    for (addr, process) in sockets {
        if addr.port() == 0 {
            continue;
        }
        let entry = by_port.entry(addr.port()).or_default();
        entry.0.insert(canonical(addr.ip()));
        if let Some(name) = process
            .map(|p| clean_name(p.trim()))
            .filter(|p| !p.is_empty())
        {
            entry.1.insert(name);
        }
    }
    by_port
        .into_iter()
        .map(|(port, (addrs, processes))| {
            let addrs: Vec<IpAddr> = addrs.into_iter().collect();
            Service {
                port,
                bind: bind_of(&addrs),
                addrs,
                processes: processes.into_iter().collect(),
            }
        })
        .collect()
}

/// Only one scan at a time: it walks every process's sockets.
static SCAN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// TCP listeners on this machine, one [`Service`] per port, sorted by port.
/// Runs the OS query on a blocking thread.
pub async fn scan() -> Result<Vec<Service>> {
    scan_except(&ScanSkip::default()).await
}

/// One TCP socket in `LISTEN`, as the OS reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listening {
    pub socket: SocketAddr,
    pub pid: u32,
    /// The process name (raw: [`classify`] cleans it).
    pub name: String,
    /// The executable's path; empty when the OS does not show it to this
    /// user.
    pub path: String,
}

/// Listeners a scan leaves out: the IPv4 bridge's own, and always the OS
/// answer's ([`device_os::PORT`] on a mesh address), which is Nestwork's
/// and never a service to share or forward.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanSkip {
    /// Exact `(address, port)` pairs ([`bridge::BridgeStatus::sockets`]).
    pub sockets: BTreeSet<SocketAddr>,
    /// The engine's process id: its listeners on a mesh address (`200::/7`)
    /// are the bridge's. Only mesh-address listeners of this process are
    /// left out, never another of its sockets.
    pub engine_pid: Option<u32>,
}

impl ScanSkip {
    /// Whether `l` is one of the bridge's own listeners, or the OS answer's.
    pub fn skips(&self, l: &Listening) -> bool {
        if is_device_os_listener(&l.socket) {
            return true;
        }
        // Address and port only (no IPv6 scope or flow).
        if self
            .sockets
            .contains(&SocketAddr::new(l.socket.ip(), l.socket.port()))
        {
            return true;
        }
        self.engine_pid == Some(l.pid)
            && matches!(l.socket.ip(), IpAddr::V6(v6) if bridge::is_mesh_addr(v6))
    }
}

/// The OS answer's listener ([`device_os`]): its port on a mesh address
/// (`200::/7`). Whoever listens there, the engine's server binds exactly
/// this, so a scan never lists it as a service.
pub fn is_device_os_listener(socket: &SocketAddr) -> bool {
    socket.port() == device_os::PORT
        && matches!(socket.ip(), IpAddr::V6(v6) if bridge::is_mesh_addr(v6))
}

/// Every TCP listener on this machine but those `skip` names. Runs the OS
/// query on a blocking thread, one scan at a time.
pub async fn listening(skip: &ScanSkip) -> Result<Vec<Listening>> {
    let skip = skip.clone();
    let _one = SCAN.lock().await;
    tokio::task::spawn_blocking(move || {
        // The listeners error is a non-Send Box<dyn Error>: make it text here.
        listeners::get_all()
            .map(|all| {
                all.into_iter()
                    .filter(|l| {
                        l.protocol == listeners::Protocol::TCP
                            && l.state == listeners::SocketState::Listen
                    })
                    .map(|l| Listening {
                        socket: l.socket,
                        pid: l.process.pid,
                        name: l.process.name,
                        path: l.process.path,
                    })
                    .filter(|l| !skip.skips(l))
                    .collect::<Vec<_>>()
            })
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| NestError::Io(std::io::Error::other(e)))?
    .map_err(|why| {
        NestError::Io(std::io::Error::other(format!(
            "cannot list listening ports: {}",
            clean_name(&why)
        )))
    })
}

/// [`scan`] without the listeners `skip` names (the IPv4 bridge's own):
/// they are left out before ports are merged, so neither their address
/// nor their process shows.
pub async fn scan_except(skip: &ScanSkip) -> Result<Vec<Service>> {
    let all = listening(skip).await?;
    Ok(classify(all.into_iter().map(|l| (l.socket, Some(l.name)))))
}

// ---------------------------------------------------------------------------
// nest-link

/// Wire form of a scan.
pub fn to_wire(services: &[Service]) -> ServiceList {
    ServiceList {
        services: services
            .iter()
            .map(|s| ServiceInfo {
                port: s.port,
                bind: s.bind.as_str().to_owned(),
                process: s.process_label(),
            })
            .collect(),
    }
}

/// Answer a nest-link `ListServices`. The link server calls this only for
/// an approved engine (S5 approval check). This engine's own mesh-address
/// listeners (the IPv4 bridge's) are left out.
pub async fn list_for_link() -> std::result::Result<ServiceList, RpcError> {
    let own = ScanSkip {
        sockets: BTreeSet::new(),
        engine_pid: Some(std::process::id()),
    };
    match scan_except(&own).await {
        Ok(services) => {
            tracing::debug!(count = services.len(), "link: services listed");
            Ok(to_wire(&services))
        }
        Err(e) => {
            tracing::warn!(error = %e, "link: service scan failed");
            Err(RpcError::new(
                ErrorCode::Internal,
                "cannot list listening ports",
            ))
        }
    }
}

/// A service another engine reported. Text fields are cleaned: safe to print.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteService {
    pub port: u16,
    /// `None`: the peer sent a bind kind this build does not know.
    pub bind: Option<Bind>,
    pub process: Option<String>,
}

/// Clean a peer's answer: drop port 0, unknown bind kinds become `None`,
/// process names cleaned and cut, at most [`MAX_REMOTE_SERVICES`], sorted by
/// port.
pub fn from_wire(list: ServiceList) -> Vec<RemoteService> {
    let mut out: Vec<RemoteService> = list
        .services
        .into_iter()
        .filter(|s| s.port != 0)
        .take(MAX_REMOTE_SERVICES)
        .map(|s| RemoteService {
            port: s.port,
            bind: Bind::parse(&s.bind),
            process: s
                .process
                .map(|p| clean_name(p.trim()))
                .filter(|p| !p.is_empty()),
        })
        .collect();
    out.sort_by_key(|s| s.port);
    out
}

/// Ask another engine for its listening services over an authenticated link.
pub async fn remote<S>(client: &mut LinkClient<S>) -> Result<Vec<RemoteService>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    Ok(from_wire(client.list_services().await?))
}

/// `nestwork services <peer>` over the control socket (msgpack named map):
/// the peer's display label and its list. Both are peer-supplied; the
/// engine has cleaned them, and the CLI cleans them again ([`PeerServices::cleaned`])
/// because they crossed a socket.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerServices {
    /// Display name of the peer (may be peer-chosen: a quoted label only).
    #[serde(default)]
    pub peer: String,
    #[serde(default)]
    pub services: Vec<ServiceInfo>,
}

impl PeerServices {
    /// The wire form of a cleaned remote list.
    pub fn new(peer: String, list: &[RemoteService]) -> Self {
        Self {
            peer,
            services: list
                .iter()
                .map(|s| ServiceInfo {
                    port: s.port,
                    bind: s.bind.map_or_else(String::new, |b| b.as_str().to_owned()),
                    process: s.process.clone(),
                })
                .collect(),
        }
    }

    /// Label and list, safe to print: the label cleaned and cut like a
    /// machine name, the list through [`from_wire`].
    pub fn cleaned(self) -> (String, Vec<RemoteService>) {
        (
            clean_name(&self.peer),
            from_wire(ServiceList {
                services: self.services,
            }),
        )
    }
}

// ---------------------------------------------------------------------------
// Firewall: who can reach a port, and which rules Nestwork owns

/// `*`, `443` or `8000-9000` (Rayfish's `rule_view` port forms) covers `port`.
pub fn rule_port_covers(spec: &str, port: u16) -> bool {
    if spec == "*" {
        return true;
    }
    match spec.split_once('-') {
        Some((a, b)) => match (a.parse::<u16>(), b.parse::<u16>()) {
            (Ok(a), Ok(b)) => (a..=b).contains(&port),
            _ => false,
        },
        None => spec.parse::<u16>() == Ok(port),
    }
}

/// `rule` is Rayfish's mesh SSH passthrough rule, by its exact shape
/// (`ssh_passthrough_rule`, rf:src/firewall.rs:186-198): in, allow, TCP, one
/// port, any peer, every network, origin `Ssh`. The origin alone does not
/// tell: `FirewallShow` writes origin `Ssh` as `suggested_by: "ssh"`
/// (rf:src/firewall.rs:1215-1218), and a rule a network named `ssh` suggested
/// shows the same; but a suggested rule is always scoped to its own network
/// (rf:src/firewall.rs:1164-1173), never to `any`.
pub fn is_mesh_ssh_rule(rule: &FirewallRule) -> bool {
    rule.suggested_by.as_deref() == Some("ssh")
        && rule.direction == "in"
        && rule.action == "allow"
        && rule.protocol == "tcp"
        && rule.port.parse::<u16>().is_ok()
        && rule.peer == "any"
        && rule.network == RESERVED_NETWORK_NAME
}

/// The port text `spec` may cover `port`: [`rule_port_covers`], or a text
/// Nestwork cannot read (then it may cover anything).
fn port_may_cover(spec: &str, port: u16) -> bool {
    let readable = spec == "*"
        || match spec.split_once('-') {
            Some((a, b)) => a.parse::<u16>().is_ok() && b.parse::<u16>().is_ok(),
            None => spec.parse::<u16>().is_ok(),
        };
    !readable || rule_port_covers(spec, port)
}

/// `rule` denies inbound TCP to some ports that may include `port`: a port
/// text Nestwork cannot read counts as covering it. For "is the port surely
/// open" questions, where a deny that may apply must not be missed. (In
/// [`still_open`] an unreadable deny does not end the search, so it keeps
/// listing: the safe direction there.)
pub fn may_deny_inbound_tcp(rule: &FirewallRule, port: u16) -> bool {
    rule.direction == "in"
        && rule.action == "deny"
        && (rule.protocol == "tcp" || rule.protocol == "any")
        && port_may_cover(&rule.port, port)
}

/// `rule` allows inbound TCP to some ports that may include `port` (from
/// some peer, on some network): a port text Nestwork cannot read counts as
/// covering it, so [`still_open`] lists the rule rather than miss what still
/// lets machines in.
pub fn may_allow_inbound_tcp(rule: &FirewallRule, port: u16) -> bool {
    rule.direction == "in"
        && rule.action == "allow"
        && (rule.protocol == "tcp" || rule.protocol == "any")
        && port_may_cover(&rule.port, port)
}

/// What a mesh peer can do with a local service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// The firewall is off or allows all inbound traffic.
    Open,
    /// These allow rules open the port.
    Shared(Vec<FirewallRule>),
    /// Reachable address, but no rule opens the port.
    NotShared,
    /// Loopback only: never bridged; use `forward`.
    LoopbackOnly,
    /// Bound to addresses the mesh does not reach.
    OtherAddress,
    /// Listens on IPv4 only (`0.0.0.0`), and neither Rayfish nor Nestwork's
    /// bridge passes it on to the mesh, which is IPv6 only. Also listening
    /// on `::` (IPv6) fixes it.
    Ipv4Only(Ipv4Only),
    /// Listens on IPv4 only (`0.0.0.0`); Nestwork's Windows bridge passes it
    /// on ([`bridge`]), and the firewall lets mesh peers in (what would
    /// otherwise be [`Reach::Open`] or [`Reach::Shared`]).
    Bridged,
}

/// Can mesh peers reach `service`? `mesh_ips`: this machine's mesh IPv6
/// addresses (`Overview.networks[].my_ipv6`).
/// `any_is_a_network`: this machine has a network named `any`
/// ([`has_network_named_any`]); see [`UnshareFilter::any_is_a_network`].
/// `os`: the OS of this machine ([`HostOs::current`]) and `bridge`: what
/// its Windows bridge does, for an IPv4-only listener ([`ipv4_only_reach`]).
/// `service` must not include the bridge's own listeners
/// ([`scan_except`] with [`bridge::BridgeStatus::sockets`]).
pub fn reach(
    service: &Service,
    firewall: &FirewallList,
    mesh_ips: &[Ipv6Addr],
    any_is_a_network: bool,
    os: HostOs,
    bridge: &bridge::BridgeView,
) -> Reach {
    let mut bridged = false;
    match service.bind {
        Bind::Loopback => return Reach::LoopbackOnly,
        Bind::SpecificIp if !service.on_mesh_address(mesh_ips) => return Reach::OtherAddress,
        Bind::Wildcard if service.ipv4_only(mesh_ips) => {
            if let Some(why) = ipv4_only_reach(os, service.port, bridge) {
                return Reach::Ipv4Only(why);
            }
            bridged = os == HostOs::Windows;
        }
        _ => {}
    }
    let reach = firewall_reach(service.port, firewall, any_is_a_network);
    if bridged && matches!(reach, Reach::Open | Reach::Shared(_)) {
        return Reach::Bridged;
    }
    reach
}

/// [`reach`] for a port mesh peers can reach by its address: what the
/// firewall makes of it.
fn firewall_reach(port: u16, firewall: &FirewallList, any_is_a_network: bool) -> Reach {
    let open = still_open(
        firewall,
        &UnshareFilter {
            port,
            any_is_a_network,
            ..UnshareFilter::default()
        },
    );
    if open
        .iter()
        .any(|o| matches!(o, StillOpen::FirewallOff | StillOpen::DefaultAllow))
    {
        return Reach::Open;
    }
    let rules: Vec<FirewallRule> = open
        .into_iter()
        .filter_map(|o| match o {
            StillOpen::Rule(r) => Some(r),
            _ => None,
        })
        .collect();
    if rules.is_empty() {
        Reach::NotShared
    } else {
        Reach::Shared(rules)
    }
}

/// How an inbound firewall rule names a machine: the short id (10 hex) of
/// its Rayfish *user identity*, else of the device
/// (rf:src/daemon/mesh/firewall.rs:44-58, rf:src/firewall.rs:1196-1200).
pub fn firewall_peer_id(machine: &Machine) -> String {
    let id = machine
        .user_identity
        .as_deref()
        .unwrap_or(&machine.endpoint_id);
    id.chars().take(10).collect::<String>().to_ascii_lowercase()
}

/// The machine an inbound rule's `peer` (a short user or device id, see
/// [`firewall_peer_id`]) stands for, if it is one of `machines`.
pub fn machine_for_rule_peer<'a>(machines: &'a [Machine], peer: &str) -> Option<&'a Machine> {
    let peer = peer.to_ascii_lowercase();
    machines.iter().find(|m| firewall_peer_id(m) == peer)
}

/// Which rules `unshare` considers, and which traffic it means to close.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnshareFilter<'a> {
    pub port: u16,
    /// Only rules scoped to this network.
    pub network: Option<&'a str>,
    /// Only rules for this peer (as [`firewall_peer_id`] gives it).
    pub peer: Option<&'a str>,
    /// With `network`: every network some machine in scope also shares
    /// with us ([`networks_in_reach`]). Rayfish matches a rule's network
    /// against *every* network the sending peer shares with us
    /// (rf:src/firewall.rs:577-583), so a machine on both `work` and `home`
    /// gets in through a `home` rule. `None` = roster unknown: rules on any
    /// network count for [`still_open`].
    pub reach_networks: Option<&'a [String]>,
    /// This machine has a network literally named `any` ([`has_network_named_any`]):
    /// a rule shown on network `any` may then be scoped to that network
    /// only, so a deny rule there no longer proves other networks closed.
    pub any_is_a_network: bool,
}

/// Where this machine's network named `any` is listed ([`network_named_any`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnyNetwork {
    /// Joined (`Overview.networks`).
    Joined,
    /// Asked to join, not admitted yet (`Overview.pending_networks`).
    Pending,
    /// Saved but not active (`Overview.inactive_networks`).
    Saved,
}

/// This machine's network (joined, pending or saved, in that order of
/// preference) literally named `any`, which `FirewallShow` cannot tell apart
/// from the any-network scope (rf:src/firewall.rs:1214).
pub fn network_named_any(overview: &Overview) -> Option<AnyNetwork> {
    if overview.networks.iter().any(|n| n.name == "any") {
        Some(AnyNetwork::Joined)
    } else if overview.pending_networks.iter().any(|n| n == "any") {
        Some(AnyNetwork::Pending)
    } else if overview.inactive_networks.iter().any(|(n, _)| n == "any") {
        Some(AnyNetwork::Saved)
    } else {
        None
    }
}

/// [`network_named_any`] is `Some`.
pub fn has_network_named_any(overview: &Overview) -> bool {
    network_named_any(overview).is_some()
}

/// The networks whose rules apply to traffic from machines on `network`
/// (only the machine `peer`, as [`firewall_peer_id`] gives it, when set):
/// `network` itself plus every other network those machines share with us.
pub fn networks_in_reach(machines: &[Machine], network: &str, peer: Option<&str>) -> Vec<String> {
    let mut out = vec![network.to_owned()];
    let in_scope = machines.iter().filter(|m| {
        m.networks.iter().any(|n| n.name == network)
            && peer.is_none_or(|p| firewall_peer_id(m).eq_ignore_ascii_case(p))
    });
    for m in in_scope {
        for n in &m.networks {
            if !out.contains(&n.name) {
                out.push(n.name.clone());
            }
        }
    }
    out
}

/// A rule of the shape `share` sends: inbound, allow, TCP, exactly `port`,
/// scoped to one named network, any peer or one peer id. Ranges, `any`
/// protocol and any-network rules are never Nestwork's.
///
/// Network `any`: `FirewallShow` writes the any-network scope and a network
/// literally named `any` the same way (rf:src/firewall.rs:1214; Rayfish's
/// CLI conflates them too, rf:src/cli/firewall.rs:493). Nestwork reads it as
/// the any-network scope, erring toward "still open": `share` refuses a
/// network named `any`, and `unshare` never removes an `any` rule. In
/// [`still_open`] an `any` allow rule is listed for every network, and an
/// `any` deny rule covers every network only when this machine has no
/// network named `any` ([`UnshareFilter::any_is_a_network`]); otherwise the
/// search goes on and [`StillOpen::AmbiguousAnyDeny`] says why.
pub fn nestwork_shape(rule: &FirewallRule, port: u16) -> bool {
    rule.direction == "in"
        && rule.action == "allow"
        && rule.protocol == "tcp"
        && rule.port == port.to_string()
        && rule.network != "any"
        && (rule.peer == "any" || is_short_id(&rule.peer))
}

fn is_short_id(s: &str) -> bool {
    s.len() == 10 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `rule` has the share shape and matches the filter's network and peer
/// (origin not checked).
fn matches_filter(rule: &FirewallRule, f: &UnshareFilter<'_>) -> bool {
    nestwork_shape(rule, f.port)
        && f.network.is_none_or(|n| rule.network == n)
        && f.peer.is_none_or(|p| rule.peer.eq_ignore_ascii_case(p))
}

/// What `unshare` will do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnsharePlan {
    /// Local rules of the share shape: to remove, highest index first (so
    /// earlier indices stay valid).
    pub remove: Vec<FirewallRule>,
}

/// Pick the rules to remove for `f`: local rules of the share shape only.
/// A rule a network suggested is never picked: Rayfish puts it back from the
/// network's signed suggestions (rf:src/daemon/mesh/reconverge.rs:72-118).
pub fn unshare_plan(list: &FirewallList, f: &UnshareFilter<'_>) -> UnsharePlan {
    let mut remove: Vec<FirewallRule> = list
        .rules
        .iter()
        .filter(|r| matches_filter(r, f) && r.suggested_by.is_none())
        .cloned()
        .collect();
    remove.sort_by_key(|r| std::cmp::Reverse(r.index));
    UnsharePlan { remove }
}

/// Why a port may still be reachable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StillOpen {
    /// `ray firewall off`: every packet is allowed.
    FirewallOff,
    /// The inbound default policy is `allow` and no deny rule covers it.
    DefaultAllow,
    /// This allow rule (any origin, range, any protocol, …) lets it in.
    Rule(FirewallRule),
    /// This deny rule on network `any` was not taken as closing the port:
    /// this machine has a network named `any`, so the rule may cover only
    /// that network. Listed after the entries it did not stop.
    AmbiguousAnyDeny(FirewallRule),
}

/// `rule` applies to *some* traffic in `f`'s scope (network, peer). A rule
/// on another network applies when a machine in scope is on that network
/// too (see [`UnshareFilter::reach_networks`]).
fn overlaps_scope(rule: &FirewallRule, f: &UnshareFilter<'_>) -> bool {
    let net = rule.network == "any"
        || f.network.is_none_or(|n| {
            rule.network == n || f.reach_networks.is_none_or(|r| r.contains(&rule.network))
        });
    let peer = rule.peer == "any"
        || rule.peer.starts_with("any except")
        || f.peer.is_none_or(|p| rule.peer.eq_ignore_ascii_case(p));
    net && peer
}

/// `rule` applies to *all* traffic in `f`'s scope.
fn covers_scope(rule: &FirewallRule, f: &UnshareFilter<'_>) -> bool {
    let net = rule.network == "any" || f.network.is_some_and(|n| rule.network == n);
    let peer = rule.peer == "any" || f.peer.is_some_and(|p| rule.peer.eq_ignore_ascii_case(p));
    net && peer
}

fn denies_inbound_tcp(rule: &FirewallRule, port: u16) -> bool {
    rule.direction == "in"
        && rule.action == "deny"
        && (rule.protocol == "tcp" || rule.protocol == "any")
        && rule_port_covers(&rule.port, port)
}

/// What may still let inbound TCP to `f.port` in, for the traffic `f`
/// describes (its network and peer, when given). Rules are first-match: a
/// deny rule covering the whole scope ends the search (only one whose port
/// Nestwork can read). Conservative: an allow rule that overlaps the scope
/// at all is listed, also one whose port Nestwork cannot read.
pub fn still_open(list: &FirewallList, f: &UnshareFilter<'_>) -> Vec<StillOpen> {
    if list.disabled {
        return vec![StillOpen::FirewallOff];
    }
    let mut out = Vec::new();
    // A deny on `any` that may be the real network `any` (see
    // `UnshareFilter::any_is_a_network`): not trusted to cover the scope.
    let mut skipped: Option<(&FirewallRule, usize)> = None;
    for rule in &list.rules {
        if denies_inbound_tcp(rule, f.port) && covers_scope(rule, f) {
            let ambiguous = f.any_is_a_network && rule.network == "any" && f.network != Some("any");
            if !ambiguous {
                return with_note(out, skipped);
            }
            skipped.get_or_insert((rule, out.len()));
            continue;
        }
        if may_allow_inbound_tcp(rule, f.port) && overlaps_scope(rule, f) {
            out.push(StillOpen::Rule(rule.clone()));
        }
    }
    if list.default_inbound == "allow" {
        out.push(StillOpen::DefaultAllow);
    }
    with_note(out, skipped)
}

/// Append the skipped ambiguous deny rule when something after it was found.
fn with_note(mut out: Vec<StillOpen>, skipped: Option<(&FirewallRule, usize)>) -> Vec<StillOpen> {
    if let Some((rule, before)) = skipped
        && out.len() > before
    {
        out.push(StillOpen::AmbiguousAnyDeny(rule.clone()));
    }
    out
}

/// An identical allow rule already exists: `share` sends nothing.
pub fn existing_share<'a>(
    list: &'a FirewallList,
    port: u16,
    network: &str,
    peer: Option<&str>,
) -> Option<&'a FirewallRule> {
    same_selector(list, port, network, peer).filter(|r| r.action == "allow")
}

/// The rule with the selector `share` would send (Rayfish's
/// `same_selector`: everything but action and origin,
/// rf:src/firewall.rs:206-212). `FirewallAdd` drops it before inserting
/// (rf:src/daemon/mesh/firewall.rs:98-99): a deny rule here would be
/// replaced, and `unshare` cannot bring it back.
pub fn same_selector<'a>(
    list: &'a FirewallList,
    port: u16,
    network: &str,
    peer: Option<&str>,
) -> Option<&'a FirewallRule> {
    let peer = peer.unwrap_or("any");
    list.rules.iter().find(|r| {
        r.direction == "in"
            && r.protocol == "tcp"
            && r.port == port.to_string()
            && r.network == network
            && r.peer.eq_ignore_ascii_case(peer)
    })
}

// ---------------------------------------------------------------------------
// Open networks: one allow-all inbound rule per network (plan-lan-access §2)

/// Port text of a rule with no port limit: `*` (no port filter, what
/// [`RayAdmin::open_network`](crate::ray::mutate::RayAdmin::open_network)
/// sends) or `0-65535` (`--port '*'`, rf:src/firewall.rs:948-956;
/// view rf:src/firewall.rs:1209-1213).
fn all_ports(port: &str) -> bool {
    port == "*" || port == "0-65535"
}

/// In, `action`, protocol `any` (every IP protocol,
/// rf:src/firewall.rs:896-902), every port, any peer. Network and origin not
/// checked.
fn whole_traffic(rule: &FirewallRule, action: &str) -> bool {
    rule.direction == "in"
        && rule.action == action
        && rule.protocol == "any"
        && all_ports(&rule.port)
        && rule.peer == "any"
}

/// `rule` is **the open rule** for `network`, exactly as
/// [`RayAdmin::open_network`](crate::ray::mutate::RayAdmin::open_network)
/// sends it and `close_network` removes it: `FirewallShow` lists
/// `FirewallAdd { in, allow, any, port None, peer None, network <network> }`
/// as `in allow any * any <network>`, added locally
/// (rf:src/firewall.rs:1196-1229). Never true for network `any`, which
/// `FirewallShow` cannot tell apart from the any-network scope
/// (rf:src/firewall.rs:1214).
pub fn is_open_rule(rule: &FirewallRule, network: &str) -> bool {
    network != RESERVED_NETWORK_NAME
        && rule.network == network
        && rule.suggested_by.is_none()
        && rule.port == "*"
        && whole_traffic(rule, "allow")
}

/// `rule` is an open rule for whichever network it names: [`is_open_rule`]
/// with the rule's own network, so only the shape (and "not `any`") is
/// checked.
fn has_open_shape(rule: &FirewallRule) -> bool {
    is_open_rule(rule, &rule.network)
}

/// `rule` has the open rule's selector for `network` (direction, protocol,
/// port, peer, network; action and origin ignored): `FirewallAdd` of the
/// open rule **deletes** it (`same_selector`, rf:src/firewall.rs:206-212;
/// rf:src/daemon/mesh/firewall.rs:97-98). A deny rule of this shape
/// (`deny in any --network <network>`, no port) is gone after an open, and
/// closing does not bring it back.
pub fn has_open_rule_selector(rule: &FirewallRule, network: &str) -> bool {
    network != RESERVED_NETWORK_NAME
        && rule.direction == "in"
        && rule.protocol == "any"
        && rule.port == "*"
        && rule.peer == "any"
        && rule.network == network
}

/// How the machines on a network reach this machine's services
/// ([`network_access`]). Everything but [`Access::Closed`] means every port
/// is open to them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// `ray firewall off`: every packet is allowed (rf:src/firewall.rs:644-649).
    FirewallOff,
    /// A local allow-all rule for this network: the open rule
    /// ([`is_open_rule`]) or the same with port `0-65535`.
    Open { rule: FirewallRule },
    /// An allow-all rule the network's coordinator suggested and this machine
    /// accepted (origin `Network(net)`, rf:src/firewall.rs:1166-1174).
    /// `close_network` does not remove it: Rayfish installs it again
    /// (rf:src/daemon/mesh/reconverge.rs:72-118).
    OpenBySuggestion { rule: FirewallRule },
    /// An allow-all rule for every network (shown on network `any`).
    AllNetworksRule { rule: FirewallRule },
    /// The inbound default is `allow` and no deny-all rule covers this network.
    DefaultAllow,
    /// Only ports with their own allow rule are reachable.
    ///
    /// `blocking_denies`: every inbound deny rule (any protocol, port, peer
    /// or origin, in list order) that applies to some machine on the
    /// network today: scoped to the network itself, to `any`, or to another
    /// network a current member also shares with this machine
    /// ([`networks_in_reach`]; Rayfish matches a rule's network against
    /// every network the sending peer shares, rf:src/firewall.rs:577-583).
    /// `FirewallAdd` inserts the open rule at index 0
    /// (rf:src/daemon/mesh/firewall.rs:89-100) and the first match wins
    /// (rf:src/firewall.rs:653-666), so opening would override each of them
    /// for those machines, and delete one with the open rule's own selector
    /// ([`has_open_rule_selector`]). A deny on a network that only machines
    /// joining later will share cannot be known and is not listed.
    Closed { blocking_denies: Vec<FirewallRule> },
}

impl Access {
    /// Every port is open to the network's machines.
    pub fn is_open(&self) -> bool {
        !matches!(self, Access::Closed { .. })
    }

    /// The allow-all rule that opens the network, for the three rule-based
    /// states (`Open`, `OpenBySuggestion`, `AllNetworksRule`).
    pub fn rule(&self) -> Option<&FirewallRule> {
        match self {
            Access::Open { rule }
            | Access::OpenBySuggestion { rule }
            | Access::AllNetworksRule { rule } => Some(rule),
            Access::FirewallOff | Access::DefaultAllow | Access::Closed { .. } => None,
        }
    }

    /// The rule, when it is one this machine added (`Open`, or
    /// `AllNetworksRule` of local origin): the only kind of "open" that
    /// lasts until the user removes it. A suggested rule goes when the
    /// network withdraws it (rf:src/firewall.rs:330-334); default allow and
    /// a disabled firewall go when someone changes them back.
    pub fn local_rule(&self) -> Option<&FirewallRule> {
        match self {
            Access::Open { rule } | Access::AllNetworksRule { rule }
                if rule.suggested_by.is_none() =>
            {
                Some(rule)
            }
            _ => None,
        }
    }
}

/// Is `network` open to the machines on it ([`Access`])? Rules are read in
/// order, first match wins, as Rayfish does: an allow-all rule that applies
/// to `network` makes it open; a deny-all rule before it (on `network`, or
/// on `any`) makes it closed. A deny rule that stops only some traffic
/// (one port, one protocol, one peer, or a deny-all on another network some
/// members share) does not: the network stays open except for it.
///
/// `overview` (this machine's `Status`) gives two things:
/// - the networks whose deny rules count as blocking ([`Access::Closed`]):
///   `network` plus every network a current member shares with this
///   machine ([`networks_in_reach`]);
/// - whether this machine has a network literally named `any`
///   ([`has_network_named_any`]). A rule shown on `any` may then cover only
///   that network (rf:src/firewall.rs:1214): an allow-all rule there does
///   not prove another network open, and a deny-all rule there does not
///   prove it closed. Asking about `any` itself, such a rule covers it
///   either way. `blocking_denies` lists a deny on `any` either way.
///
/// For a network this machine is not on, no member is known: only rules on
/// `network` and `any` count.
pub fn network_access(list: &FirewallList, network: &str, overview: &Overview) -> Access {
    if list.disabled {
        return Access::FirewallOff;
    }
    let any_is_a_network = has_network_named_any(overview);
    let mut denied = false;
    for rule in &list.rules {
        let on_any = rule.network == RESERVED_NETWORK_NAME;
        if !(on_any || rule.network == network) {
            continue;
        }
        let ambiguous = on_any && any_is_a_network && network != RESERVED_NETWORK_NAME;
        if whole_traffic(rule, "allow") {
            if on_any {
                if ambiguous {
                    continue;
                }
                return Access::AllNetworksRule { rule: rule.clone() };
            }
            return match rule.suggested_by {
                None => Access::Open { rule: rule.clone() },
                Some(_) => Access::OpenBySuggestion { rule: rule.clone() },
            };
        }
        if whole_traffic(rule, "deny") && !ambiguous {
            denied = true;
            break;
        }
    }
    if !denied && list.default_inbound == "allow" {
        return Access::DefaultAllow;
    }
    Access::Closed {
        blocking_denies: blocking_denies(list, network, overview),
    }
}

/// [`network_access`] from the rules alone, as if the firewall were on: a
/// disabled firewall ([`Access::FirewallOff`]) hides which rules would open
/// the network once it is turned back on. For "is our rule already there".
pub fn network_access_by_rules(list: &FirewallList, network: &str, overview: &Overview) -> Access {
    if !list.disabled {
        return network_access(list, network, overview);
    }
    let on = FirewallList {
        disabled: false,
        ..list.clone()
    };
    network_access(&on, network, overview)
}

/// Every inbound deny rule (any protocol, port, peer or origin, in list
/// order) that applies to some machine on `network` today: scoped to
/// `network`, to `any`, or to another network a current member shares with
/// this machine ([`networks_in_reach`]). The open rule, which Rayfish puts
/// first, would override each of them for those machines, whatever the
/// network's [`Access`] is now ([`Access::Closed`] lists the same rules).
pub fn blocking_denies(
    list: &FirewallList,
    network: &str,
    overview: &Overview,
) -> Vec<FirewallRule> {
    let reach = networks_in_reach(&overview.machines, network, None);
    list.rules
        .iter()
        .filter(|r| {
            r.direction == "in"
                && r.action == "deny"
                && (r.network == RESERVED_NETWORK_NAME || reach.contains(&r.network))
        })
        .cloned()
        .collect()
}

/// Inbound allow rules that still let some machine on `network` in, in list
/// order, after a close: any protocol, port, peer or origin, scoped to
/// `network`, to `any`, or to another network a current member shares with
/// this machine ([`networks_in_reach`]). The same scope `unshare` checks
/// ([`still_open`] with `reach_networks`), for every port instead of one.
///
/// Left out, like `unshare` leaves out what is not TCP to its port: rules for
/// ICMP only (the seeded `allow in icmp`, rf:src/firewall.rs:294-317), which
/// let pings in but no service, and the OS answer's rule
/// ([`device_os::rule::is_rule_shape`], M-R6), which lets in Nestwork's
/// one-word answer only. Rules are first-match: a deny-all
/// ([`Access::Closed`] shape, every protocol and port, any peer) on
/// `network` or `any` ends the search, unless it is on `any` and this
/// machine has a network named `any` (then it may cover only that one).
/// Whole-network causes (firewall off, default allow) are in
/// [`network_access`], not here.
pub fn rules_still_allowing(
    list: &FirewallList,
    network: &str,
    overview: &Overview,
) -> Vec<FirewallRule> {
    let any_is_a_network = has_network_named_any(overview);
    let reach = networks_in_reach(&overview.machines, network, None);
    let mut out = Vec::new();
    for rule in &list.rules {
        let on_any = rule.network == RESERVED_NETWORK_NAME;
        if rule.direction != "in" || !(on_any || reach.contains(&rule.network)) {
            continue;
        }
        if rule.action == "deny" {
            let covers = whole_traffic(rule, "deny") && (on_any || rule.network == network);
            let ambiguous = on_any && any_is_a_network && network != RESERVED_NETWORK_NAME;
            if covers && !ambiguous {
                break;
            }
            continue;
        }
        // The OS answer's own rule (M-R6) opens no service: Nestwork's.
        if rule.action == "allow"
            && rule.protocol != "icmp"
            && !device_os::rule::is_rule_shape(rule)
        {
            out.push(rule.clone());
        }
    }
    out
}

/// Open rules left for a network this machine is not on: not joined, not
/// waiting to be admitted, not saved (`Overview.networks`,
/// `pending_networks`, `inactive_networks`). Rayfish keeps a network's
/// rules when the machine leaves it
/// (rf:src/daemon/network_registry.rs:958-970, 1048-1062), and a joined
/// network takes its coordinator's name (rf:src/daemon/mesh/create_join.rs:665-674),
/// so the next network of that name would be open at once. The names were
/// chosen by other machines: quote them, never put one in a command.
pub fn stale_open_rules(list: &FirewallList, overview: &Overview) -> Vec<FirewallRule> {
    let known = |n: &str| {
        overview.networks.iter().any(|x| x.name == n)
            || overview.pending_networks.iter().any(|x| x == n)
            || overview.inactive_networks.iter().any(|(x, _)| x == n)
    };
    list.rules
        .iter()
        .filter(|r| has_open_shape(r) && !known(&r.network))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddrV4, SocketAddrV6};

    /// [`super::reach`] with the bridge not asked (`share`'s view); the
    /// bridge's own cases are in `bridge/tests.rs`.
    fn reach(
        service: &Service,
        firewall: &FirewallList,
        mesh_ips: &[Ipv6Addr],
        any_is_a_network: bool,
        os: HostOs,
    ) -> Reach {
        super::reach(
            service,
            firewall,
            mesh_ips,
            any_is_a_network,
            os,
            &bridge::BridgeView::NotAsked,
        )
    }

    fn ipv4_only_reach(os: HostOs, port: u16) -> Option<Ipv4Only> {
        super::ipv4_only_reach(os, port, &bridge::BridgeView::NotAsked)
    }

    fn v4(ip: [u8; 4], port: u16) -> SocketAddr {
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(ip), port))
    }

    fn v6(ip: &str, port: u16) -> SocketAddr {
        SocketAddr::V6(SocketAddrV6::new(ip.parse().unwrap(), port, 0, 0))
    }

    fn rule(index: usize, port: &str, peer: &str, network: &str) -> FirewallRule {
        FirewallRule {
            index,
            direction: "in".into(),
            action: "allow".into(),
            protocol: "tcp".into(),
            port: port.into(),
            peer: peer.into(),
            network: network.into(),
            suggested_by: None,
        }
    }

    fn icmp(index: usize) -> FirewallRule {
        FirewallRule {
            protocol: "icmp".into(),
            port: "*".into(),
            network: "any".into(),
            ..rule(index, "*", "any", "any")
        }
    }

    fn list(rules: Vec<FirewallRule>) -> FirewallList {
        FirewallList {
            default_inbound: "deny".into(),
            default_outbound: "allow".into(),
            reject: false,
            disabled: false,
            rules,
        }
    }

    fn overview(joined: &[&str], pending: &[&str], saved: &[&str]) -> Overview {
        Overview {
            endpoint_id: String::new(),
            short_id: String::new(),
            active: true,
            daemon_version: String::new(),
            networks: joined
                .iter()
                .map(|n| crate::ray::model::NetworkInfo {
                    name: (*n).into(),
                    role: "member".into(),
                    my_ipv6: Ipv6Addr::LOCALHOST,
                    my_hostname: None,
                    peers: 0,
                    online: 0,
                    incompatible: None,
                    pending_requests: 0,
                })
                .collect(),
            pending_networks: pending.iter().map(|n| (*n).into()).collect(),
            inactive_networks: saved.iter().map(|n| ((*n).into(), None)).collect(),
            machines: Vec::new(),
        }
    }

    #[test]
    fn network_named_any_from_each_source() {
        let cases = [
            (overview(&["home"], &[], &[]), None),
            (
                overview(&["any", "home"], &[], &[]),
                Some(AnyNetwork::Joined),
            ),
            (
                overview(&["home"], &["any"], &[]),
                Some(AnyNetwork::Pending),
            ),
            (overview(&["home"], &[], &["any"]), Some(AnyNetwork::Saved)),
            // Joined wins over the others; pending over saved.
            (
                overview(&["any"], &["any"], &["any"]),
                Some(AnyNetwork::Joined),
            ),
            (overview(&[], &["any"], &["any"]), Some(AnyNetwork::Pending)),
            // Only the exact name.
            (overview(&["Any", "any-1"], &["anyx"], &[" any"]), None),
        ];
        for (o, want) in cases {
            assert_eq!(network_named_any(&o), want, "{o:?}");
            assert_eq!(has_network_named_any(&o), want.is_some());
        }
    }

    #[test]
    fn classify_merges_v4_v6_per_port() {
        let s = classify([
            (v4([0, 0, 0, 0], 3000), Some("node".into())),
            (v6("::", 3000), Some("node".into())),
            (v4([127, 0, 0, 1], 5432), Some("postgres".into())),
            (v6("::1", 5432), Some("postgres".into())),
            (v4([192, 168, 1, 4], 8080), None),
            (v6("::ffff:127.0.0.1", 9000), Some("a".into())),
            (v4([127, 0, 0, 1], 9000), Some("b".into())),
            (v4([0, 0, 0, 0], 0), None),
        ]);
        let got: Vec<(u16, Bind, usize)> =
            s.iter().map(|s| (s.port, s.bind, s.addrs.len())).collect();
        assert_eq!(
            got,
            vec![
                (3000, Bind::Wildcard, 2),
                (5432, Bind::Loopback, 2),
                (8080, Bind::SpecificIp, 1),
                // v4-mapped 127.0.0.1 is the same address as 127.0.0.1.
                (9000, Bind::Loopback, 1),
            ]
        );
        assert_eq!(s[0].processes, vec!["node".to_owned()]);
        assert_eq!(s[2].process_label(), None);
        assert_eq!(s[3].process_label().as_deref(), Some("a, b"));
    }

    #[test]
    fn bind_rules() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(bind_of(&[ip("127.0.0.1"), ip("0.0.0.0")]), Bind::Wildcard);
        assert_eq!(bind_of(&[ip("::ffff:0.0.0.0")]), Bind::Wildcard);
        assert_eq!(bind_of(&[ip("127.0.0.2"), ip("::1")]), Bind::Loopback);
        assert_eq!(
            bind_of(&[ip("127.0.0.1"), ip("10.0.0.1")]),
            Bind::SpecificIp
        );
        assert_eq!(bind_of(&[]), Bind::SpecificIp);
    }

    #[test]
    fn process_names_from_the_os_are_cleaned() {
        let s = classify([(v4([0, 0, 0, 0], 1), Some("ev\x1b[2Jil\u{202E}".into()))]);
        assert!(!s[0].processes[0].contains('\x1b'));
        assert!(!s[0].processes[0].contains('\u{202E}'));
    }

    #[test]
    fn remote_answer_is_cleaned_and_capped() {
        let mut services: Vec<ServiceInfo> = (1..=5000)
            .map(|p| ServiceInfo {
                port: p,
                bind: "wildcard".into(),
                process: None,
            })
            .collect();
        services[0] = ServiceInfo {
            port: 0,
            bind: "wildcard".into(),
            process: None,
        };
        services[1] = ServiceInfo {
            port: 2,
            bind: "\x1b]0;x\x07".into(),
            process: Some("\x1b[31mred\u{202E}\n".into()),
        };
        let out = from_wire(ServiceList { services });
        assert_eq!(out.len(), MAX_REMOTE_SERVICES);
        assert_eq!(out[0].port, 2);
        assert_eq!(out[0].bind, None);
        let p = out[0].process.as_deref().unwrap();
        assert!(
            p.chars().all(|c| !c.is_control() && c != '\u{202E}'),
            "{p:?}"
        );
    }

    #[test]
    fn wire_round_trip_keeps_bind_and_process() {
        let s = classify([(v4([127, 0, 0, 1], 22), Some("sshd".into()))]);
        let back = from_wire(to_wire(&s));
        assert_eq!(
            back,
            vec![RemoteService {
                port: 22,
                bind: Some(Bind::Loopback),
                process: Some("sshd".into()),
            }]
        );
    }

    #[test]
    fn port_specs() {
        assert!(rule_port_covers("*", 1));
        assert!(rule_port_covers("3000", 3000));
        assert!(!rule_port_covers("3000", 3001));
        assert!(rule_port_covers("8000-9000", 8080));
        assert!(!rule_port_covers("8000-9000", 9001));
        assert!(!rule_port_covers("x-1", 1));
        assert!(!rule_port_covers("", 1));
    }

    #[test]
    fn reach_follows_bind_and_firewall() {
        let svc = |bind: Bind, addrs: &[&str]| Service {
            port: 3000,
            bind,
            addrs: addrs.iter().map(|a| a.parse().unwrap()).collect(),
            processes: vec![],
        };
        let mesh: Ipv6Addr = "fd00::1:1".parse().unwrap();
        let fw = list(vec![icmp(0)]);
        let wild = svc(Bind::Wildcard, &["0.0.0.0"]);
        assert_eq!(
            reach(&wild, &fw, &[mesh], false, HostOs::Linux),
            Reach::NotShared
        );
        assert_eq!(
            reach(
                &svc(Bind::Loopback, &["127.0.0.1"]),
                &fw,
                &[mesh],
                false,
                HostOs::Linux
            ),
            Reach::LoopbackOnly
        );
        assert_eq!(
            reach(
                &svc(Bind::SpecificIp, &["10.0.0.2"]),
                &fw,
                &[mesh],
                false,
                HostOs::Linux
            ),
            Reach::OtherAddress
        );
        assert_eq!(
            reach(
                &svc(Bind::SpecificIp, &["fd00::1:1"]),
                &fw,
                &[mesh],
                false,
                HostOs::Linux
            ),
            Reach::NotShared
        );
        let open = list(vec![icmp(0), rule(1, "2000-4000", "any", "home")]);
        assert!(
            matches!(reach(&wild, &open, &[], false, HostOs::Linux), Reach::Shared(r) if r.len() == 1)
        );
        let mut off = list(vec![]);
        off.disabled = true;
        assert_eq!(reach(&wild, &off, &[], false, HostOs::Linux), Reach::Open);
    }

    const OSES: [HostOs; 3] = [HostOs::Linux, HostOs::Macos, HostOs::Windows];

    /// A wildcard service on `port` from these listening addresses, through
    /// [`classify`] as a scan builds it.
    fn listening(port: u16, addrs: &[&str]) -> Service {
        let mut s = classify(addrs.iter().map(|a| (sock(a, port), None)));
        assert_eq!(s.len(), 1);
        s.remove(0)
    }

    fn sock(ip: &str, port: u16) -> SocketAddr {
        SocketAddr::new(ip.parse().unwrap(), port)
    }

    /// The classification table: OS × {`::` only, both, `0.0.0.0` only} ×
    /// {below 32768, from 32768 up}. Firewall off, so only the bind decides.
    #[test]
    fn ipv4_only_table() {
        use Ipv4Only::{BridgeHighPort, HighPort, NotPassedOn};
        let mut off = list(vec![]);
        off.disabled = true;
        let mesh: Ipv6Addr = "fd00::1:1".parse().unwrap();
        let ports = [8000, V4_BRIDGE_PORT_LIMIT - 1, V4_BRIDGE_PORT_LIMIT, 40000];
        for os in OSES {
            for port in ports {
                let high = port >= V4_BRIDGE_PORT_LIMIT;
                let v4_only = match os {
                    HostOs::Windows if high => Reach::Ipv4Only(BridgeHighPort),
                    HostOs::Windows => Reach::Ipv4Only(NotPassedOn),
                    HostOs::Linux | HostOs::Macos if high => Reach::Ipv4Only(HighPort),
                    HostOs::Linux | HostOs::Macos => Reach::Open,
                };
                let cases = [
                    (&["::"][..], Reach::Open),
                    (&["0.0.0.0", "::"][..], Reach::Open),
                    (&["0.0.0.0"][..], v4_only.clone()),
                    // A listener on another IPv6 address does not cover it...
                    (&["0.0.0.0", "::1", "fe80::1"][..], v4_only.clone()),
                    // ...one on the mesh address does.
                    (&["0.0.0.0", "fd00::1:1"][..], Reach::Open),
                ];
                for (addrs, want) in cases {
                    let s = listening(port, addrs);
                    assert_eq!(s.bind, Bind::Wildcard);
                    assert_eq!(
                        reach(&s, &off, &[mesh], false, os),
                        want,
                        "{os:?} {port} {addrs:?}"
                    );
                }
            }
            // The pure function alone.
            assert_eq!(ipv4_only_reach(os, 8000).is_some(), os == HostOs::Windows);
            assert!(ipv4_only_reach(os, 40000).is_some());
        }
        assert_eq!(ipv4_only_reach(HostOs::Linux, 32767), None);
        assert_eq!(ipv4_only_reach(HostOs::Macos, 32768), Some(HighPort));
        assert_eq!(ipv4_only_reach(HostOs::Windows, 22), Some(NotPassedOn));
        assert_eq!(
            ipv4_only_reach(HostOs::Windows, 32768),
            Some(BridgeHighPort)
        );
    }

    /// An IPv4-only listener Rayfish passes on still needs the firewall;
    /// one it does not pass on is not reachable whatever the rules say.
    #[test]
    fn ipv4_only_before_and_after_the_firewall() {
        let none = list(vec![icmp(0)]);
        let shared = list(vec![icmp(0), rule(1, "*", "any", "home")]);
        let low = listening(8000, &["0.0.0.0"]);
        assert_eq!(
            reach(&low, &none, &[], false, HostOs::Linux),
            Reach::NotShared
        );
        assert!(matches!(
            reach(&low, &shared, &[], false, HostOs::Macos),
            Reach::Shared(_)
        ));
        assert_eq!(
            reach(&low, &shared, &[], false, HostOs::Windows),
            Reach::Ipv4Only(Ipv4Only::NotPassedOn)
        );
        let high = listening(40000, &["0.0.0.0"]);
        assert_eq!(
            reach(&high, &shared, &[], false, HostOs::Linux),
            Reach::Ipv4Only(Ipv4Only::HighPort)
        );
    }

    /// Loopback and specific-IP listeners read the same on every OS.
    #[test]
    fn loopback_and_specific_ip_unchanged_on_every_os() {
        let fw = list(vec![icmp(0), rule(1, "*", "any", "home")]);
        let mesh: Ipv6Addr = "fd00::1:1".parse().unwrap();
        for os in OSES {
            for port in [8000, 40000] {
                let lo = listening(port, &["127.0.0.1", "::1"]);
                assert_eq!(reach(&lo, &fw, &[mesh], false, os), Reach::LoopbackOnly);
                let lan = listening(port, &["192.168.1.4"]);
                assert_eq!(reach(&lan, &fw, &[mesh], false, os), Reach::OtherAddress);
                let on_mesh = listening(port, &["fd00::1:1"]);
                assert!(matches!(
                    reach(&on_mesh, &fw, &[mesh], false, os),
                    Reach::Shared(_)
                ));
                assert!(!lo.ipv4_only(&[mesh]) && !lan.ipv4_only(&[mesh]));
            }
        }
    }

    /// `ListServices` as an engine before L7 sends it, and as this one does:
    /// the same bytes. msgpack named map
    /// `{"services": [{"port": 8000, "bind": "wildcard", "process": "python"}]}`.
    const OLD_SHAPE_LIST: &[u8] = &[
        0x81, 0xa8, b's', b'e', b'r', b'v', b'i', b'c', b'e', b's', 0x91, 0x83, 0xa4, b'p', b'o',
        b'r', b't', 0xcd, 0x1f, 0x40, 0xa4, b'b', b'i', b'n', b'd', 0xa8, b'w', b'i', b'l', b'd',
        b'c', b'a', b'r', b'd', 0xa7, b'p', b'r', b'o', b'c', b'e', b's', b's', 0xa6, b'p', b'y',
        b't', b'h', b'o', b'n',
    ];

    /// The nest-link wire is unchanged: an IPv4-only service goes out as a
    /// plain `wildcard` (no new field or bind name an older engine could not
    /// read), and an older engine's answer still parses.
    #[test]
    fn link_wire_keeps_the_old_shape() {
        use crate::link::codec::{decode, encode};
        let mut s = listening(8000, &["0.0.0.0"]);
        s.processes = vec!["python".into()];
        assert_eq!(
            reach(&s, &list(vec![]), &[], false, HostOs::Windows),
            Reach::Ipv4Only(Ipv4Only::NotPassedOn)
        );
        assert_eq!(encode(&to_wire(&[s])).unwrap(), OLD_SHAPE_LIST);

        let old: ServiceList = decode(OLD_SHAPE_LIST).unwrap();
        assert_eq!(
            from_wire(old),
            vec![RemoteService {
                port: 8000,
                bind: Some(Bind::Wildcard),
                process: Some("python".into()),
            }]
        );
    }

    #[test]
    fn unshare_plan_keeps_defaults_suggestions_and_foreign_shapes() {
        let suggested = FirewallRule {
            suggested_by: Some("home".into()),
            ..rule(3, "3000", "any", "home")
        };
        let ssh = FirewallRule {
            suggested_by: Some("ssh".into()),
            ..rule(4, "3000", "any", "any")
        };
        let fw = list(vec![
            rule(0, "3000", "0a1b2c3d4e", "home"),
            icmp(1),
            rule(2, "3000", "any", "home"),
            suggested.clone(),
            ssh.clone(),
            rule(5, "3000", "any", "any"), // any network: not ours
            rule(6, "3000-3001", "any", "home"), // range: not ours
            FirewallRule {
                protocol: "any".into(),
                ..rule(7, "3000", "any", "home")
            },
            FirewallRule {
                action: "deny".into(),
                ..rule(8, "3000", "any", "home")
            },
            rule(9, "3000", "any except laptop", "home"),
            rule(10, "3001", "any", "home"),
        ]);
        let f = UnshareFilter {
            port: 3000,
            ..Default::default()
        };
        let plan = unshare_plan(&fw, &f);
        let idx: Vec<usize> = plan.remove.iter().map(|r| r.index).collect();
        // Never the suggested rule (3) or the SSH passthrough (4).
        assert_eq!(idx, vec![2, 0], "highest index first");

        // Peer and network filters.
        let only_any = unshare_plan(
            &fw,
            &UnshareFilter {
                peer: Some("any"),
                network: Some("home"),
                ..f.clone()
            },
        );
        assert_eq!(
            only_any.remove.iter().map(|r| r.index).collect::<Vec<_>>(),
            vec![2]
        );
        let peer = unshare_plan(
            &fw,
            &UnshareFilter {
                peer: Some("0A1B2C3D4E"),
                ..f.clone()
            },
        );
        assert_eq!(
            peer.remove.iter().map(|r| r.index).collect::<Vec<_>>(),
            vec![0]
        );
        assert!(
            unshare_plan(
                &fw,
                &UnshareFilter {
                    network: Some("work"),
                    ..f.clone()
                }
            )
            .remove
            .is_empty()
        );
    }

    #[test]
    fn still_open_follows_first_match_and_scope() {
        let f = UnshareFilter {
            port: 3000,
            ..Default::default()
        };
        let range = rule(1, "2000-4000", "any", "any");
        let fw = list(vec![icmp(0), range.clone()]);
        assert_eq!(still_open(&fw, &f), vec![StillOpen::Rule(range.clone())]);
        // A deny covering everything before it shadows it.
        let deny = FirewallRule {
            action: "deny".into(),
            ..rule(0, "3000", "any", "any")
        };
        let shadowed = list(vec![deny.clone(), range.clone()]);
        assert!(still_open(&shadowed, &f).is_empty());
        // A deny for one network does not cover a request for every network.
        let deny_home = FirewallRule {
            network: "home".into(),
            ..deny.clone()
        };
        let partial = list(vec![deny_home.clone(), range.clone()]);
        assert_eq!(still_open(&partial, &f).len(), 1);
        let home = UnshareFilter {
            network: Some("home"),
            ..f.clone()
        };
        assert!(still_open(&partial, &home).is_empty());
        // A rule for another peer does not reach a peer-scoped request.
        let other = rule(0, "3000", "0a1b2c3d4e", "home");
        let one_peer = UnshareFilter {
            peer: Some("ffffffffff"),
            ..f.clone()
        };
        assert!(still_open(&list(vec![other.clone()]), &one_peer).is_empty());
        assert_eq!(still_open(&list(vec![other]), &f).len(), 1);
        // A rule on "home" reaches a "work" request when a machine on "work"
        // is on "home" too (Rayfish checks every shared network), and when
        // the roster is unknown.
        let home_rule = list(vec![rule(0, "3000", "any", "home")]);
        let work = UnshareFilter {
            network: Some("work"),
            ..f.clone()
        };
        assert_eq!(still_open(&home_rule, &work).len(), 1, "roster unknown");
        let only_work = ["work".to_owned()];
        let apart = UnshareFilter {
            reach_networks: Some(&only_work),
            ..work.clone()
        };
        assert!(still_open(&home_rule, &apart).is_empty());
        let both = ["work".to_owned(), "home".to_owned()];
        let shared = UnshareFilter {
            reach_networks: Some(&both),
            ..work.clone()
        };
        assert_eq!(still_open(&home_rule, &shared).len(), 1);
        // Default allow and firewall off.
        let mut allow = list(vec![]);
        allow.default_inbound = "allow".into();
        assert_eq!(still_open(&allow, &f), vec![StillOpen::DefaultAllow]);
        allow.rules = vec![deny];
        assert!(still_open(&allow, &f).is_empty());
        allow.disabled = true;
        assert_eq!(still_open(&allow, &f), vec![StillOpen::FirewallOff]);
    }

    /// With a network literally named `any`, a deny rule shown on `any` may
    /// be that network's only: it must not hide an allow on `work`.
    #[test]
    fn deny_on_any_does_not_prove_closed_when_a_network_is_named_any() {
        let deny_any = FirewallRule {
            action: "deny".into(),
            ..rule(0, "3000", "any", "any")
        };
        let allow_work = rule(1, "3000", "any", "work");
        let fw = list(vec![deny_any.clone(), allow_work.clone()]);
        let f = UnshareFilter {
            port: 3000,
            ..UnshareFilter::default()
        };
        // No network named `any`: the deny covers everything.
        assert!(still_open(&fw, &f).is_empty());
        let ambiguous = UnshareFilter {
            any_is_a_network: true,
            ..f.clone()
        };
        assert_eq!(
            still_open(&fw, &ambiguous),
            vec![
                StillOpen::Rule(allow_work.clone()),
                StillOpen::AmbiguousAnyDeny(deny_any.clone())
            ]
        );
        // Asking about network `any` itself: the deny covers it either way.
        let on_any = UnshareFilter {
            network: Some("any"),
            ..ambiguous.clone()
        };
        assert!(still_open(&fw, &on_any).is_empty());
        // Nothing after the deny: closed either way, no note.
        assert!(still_open(&list(vec![deny_any.clone()]), &ambiguous).is_empty());
        // Default allow behind it counts too.
        let mut allow = list(vec![deny_any]);
        allow.default_inbound = "allow".into();
        assert!(still_open(&allow, &f).is_empty());
        assert_eq!(still_open(&allow, &ambiguous)[0], StillOpen::DefaultAllow);
        // The MESH column: shared, not "not shared".
        let wild = Service {
            port: 3000,
            bind: Bind::Wildcard,
            addrs: vec!["::".parse().unwrap()],
            processes: vec![],
        };
        assert_eq!(
            reach(&wild, &fw, &[], false, HostOs::Linux),
            Reach::NotShared
        );
        assert_eq!(
            reach(&wild, &fw, &[], true, HostOs::Linux),
            Reach::Shared(vec![allow_work])
        );
    }

    #[test]
    fn existing_and_replaced_rules() {
        let deny = FirewallRule {
            action: "deny".into(),
            ..rule(0, "3000", "any", "home")
        };
        let fw = list(vec![deny.clone(), rule(1, "3000", "0a1b2c3d4e", "home")]);
        assert_eq!(existing_share(&fw, 3000, "home", None), None);
        assert_eq!(same_selector(&fw, 3000, "home", None), Some(&deny));
        assert_eq!(
            existing_share(&fw, 3000, "home", Some("0a1b2c3d4e")).map(|r| r.index),
            Some(1)
        );
        assert_eq!(existing_share(&fw, 3000, "work", Some("0a1b2c3d4e")), None);
    }

    #[test]
    fn firewall_peer_id_prefers_user_identity() {
        use crate::ray::{MachineNetwork, Online};
        let mut m = Machine {
            endpoint_id: "ab".repeat(32),
            short_id: "ababababab".into(),
            hostname: None,
            networks: vec![MachineNetwork {
                name: "home".into(),
                ipv6: Ipv6Addr::LOCALHOST,
                is_coordinator: false,
                hostname: None,
            }],
            state: Online::Online,
            conn: None,
            rtt_ms: None,
            is_coordinator: false,
            own_device: false,
            user_identity: None,
            incompatible: false,
        };
        assert_eq!(firewall_peer_id(&m), "ababababab");
        m.user_identity = Some("CD".repeat(32));
        assert_eq!(firewall_peer_id(&m), "cdcdcdcdcd");
    }

    // -- open networks -------------------------------------------------------

    /// `in <action> any <port> any <network>`, local.
    fn all(index: usize, action: &str, port: &str, network: &str) -> FirewallRule {
        FirewallRule {
            action: action.into(),
            protocol: "any".into(),
            ..rule(index, port, "any", network)
        }
    }

    fn suggested(r: FirewallRule, by: &str) -> FirewallRule {
        FirewallRule {
            suggested_by: Some(by.into()),
            ..r
        }
    }

    fn deny(r: FirewallRule) -> FirewallRule {
        FirewallRule {
            action: "deny".into(),
            ..r
        }
    }

    /// A machine (seed `seed`) on `networks`.
    fn member(seed: u8, networks: &[&str]) -> Machine {
        use crate::ray::{MachineNetwork, Online};
        let id = format!("{seed:02x}").repeat(32);
        Machine {
            short_id: id[..10].into(),
            endpoint_id: id,
            hostname: None,
            networks: networks
                .iter()
                .map(|n| MachineNetwork {
                    name: (*n).into(),
                    ipv6: Ipv6Addr::LOCALHOST,
                    is_coordinator: false,
                    hostname: None,
                })
                .collect(),
            state: Online::Online,
            conn: None,
            rtt_ms: None,
            is_coordinator: false,
            own_device: false,
            user_identity: None,
            incompatible: false,
        }
    }

    /// This machine on `home` and `work` (and `any` when asked), with
    /// `machines` as the roster.
    fn roster(any: bool, machines: Vec<Machine>) -> Overview {
        let joined: &[&str] = if any {
            &["home", "work", "any"]
        } else {
            &["home", "work"]
        };
        Overview {
            machines,
            ..overview(joined, &[], &[])
        }
    }

    /// [`network_access`] with no roster.
    fn acc(fw: &FirewallList, network: &str, any_is_a_network: bool) -> Access {
        network_access(fw, network, &roster(any_is_a_network, vec![]))
    }

    /// I1: Rayfish matches a rule's network against every network the peer
    /// shares (rf:src/firewall.rs:577-583): a deny on `work` stops a machine
    /// on both `home` and `work`, so opening `home` would override it.
    #[test]
    fn deny_on_a_network_a_member_shares_blocks() {
        let deny_ssh_work = deny(rule(0, "22", "any", "work"));
        let deny_lab = deny(rule(1, "*", "any", "lab"));
        let fw = list(vec![deny_ssh_work.clone(), deny_lab.clone(), icmp(2)]);
        let rows: Vec<(&str, Vec<Machine>, Vec<FirewallRule>)> = vec![
            ("no members known", vec![], vec![]),
            ("a member on home only", vec![member(2, &["home"])], vec![]),
            ("a member on work only", vec![member(3, &["work"])], vec![]),
            (
                "desktop on home and work",
                vec![member(2, &["home", "work"]), member(3, &["home"])],
                vec![deny_ssh_work.clone()],
            ),
            (
                "members on home+work and home+lab",
                vec![member(2, &["home", "work"]), member(3, &["home", "lab"])],
                vec![deny_ssh_work.clone(), deny_lab.clone()],
            ),
        ];
        for (what, machines, want) in rows {
            assert_eq!(
                network_access(&fw, "home", &roster(false, machines)),
                Access::Closed {
                    blocking_denies: want
                },
                "{what}"
            );
        }
        // A deny-all on work does not make home closed for its other
        // members: an open rule after it still counts as open.
        let open = all(1, "allow", "*", "home");
        let fw = list(vec![all(0, "deny", "*", "work"), open.clone()]);
        assert_eq!(
            network_access(
                &fw,
                "home",
                &roster(false, vec![member(2, &["home", "work"])])
            ),
            Access::Open { rule: open }
        );
    }

    #[test]
    fn open_rule_selector_is_what_rayfish_replaces() {
        // Same selector: every field but action and origin
        // (rf:src/firewall.rs:206-212).
        assert!(has_open_rule_selector(&all(0, "deny", "*", "home"), "home"));
        assert!(has_open_rule_selector(
            &all(0, "allow", "*", "home"),
            "home"
        ));
        assert!(has_open_rule_selector(
            &suggested(all(0, "deny", "*", "home"), "home"),
            "home"
        ));
        for other in [
            all(0, "deny", "0-65535", "home"), // a port range is a selector
            all(0, "deny", "*", "any"),
            all(0, "deny", "*", "work"),
            deny(rule(0, "*", "any", "home")), // tcp
            FirewallRule {
                peer: "0a1b2c3d4e".into(),
                ..all(0, "deny", "*", "home")
            },
            FirewallRule {
                direction: "out".into(),
                ..all(0, "deny", "*", "home")
            },
        ] {
            assert!(!has_open_rule_selector(&other, "home"), "{other:?}");
        }
        assert!(!has_open_rule_selector(&all(0, "deny", "*", "any"), "any"));
    }

    #[test]
    fn rules_still_allowing_follow_reach_and_first_match() {
        let share = rule(0, "3000", "any", "home");
        let udp_any = FirewallRule {
            protocol: "udp".into(),
            ..rule(1, "53", "any", "any")
        };
        let on_work = rule(2, "8080", "any", "work");
        let on_lab = rule(3, "9000", "any", "lab");
        let by_net = suggested(all(4, "allow", "*", "home"), "home");
        let fw = list(vec![
            share.clone(),
            udp_any.clone(),
            on_work.clone(),
            on_lab.clone(),
            by_net.clone(),
            icmp(5),
            deny(rule(6, "22", "any", "home")), // not a deny-all: search goes on
            rule(7, "4000", "0a1b2c3d4e", "home"),
            all(8, "deny", "*", "home"), // deny-all: ends the search
            rule(9, "5000", "any", "home"),
        ]);
        let idx = |o: &Overview| -> Vec<usize> {
            rules_still_allowing(&fw, "home", o)
                .iter()
                .map(|r| r.index)
                .collect()
        };
        // No member on work: its rule does not reach home's machines; ICMP
        // left out; nothing after the deny-all.
        assert_eq!(idx(&roster(false, vec![])), [0, 1, 4, 7]);
        // Desktop on home and work: the work rule lets it in.
        assert_eq!(
            idx(&roster(false, vec![member(2, &["home", "work"])])),
            [0, 1, 2, 4, 7]
        );
        // A deny-all on `any` ends the search, unless a network is named
        // `any` (it may cover only that one).
        let after_deny = rule(1, "3000", "any", "home");
        let fw = list(vec![all(0, "deny", "*", "any"), after_deny.clone()]);
        assert!(rules_still_allowing(&fw, "home", &roster(false, vec![])).is_empty());
        assert_eq!(
            rules_still_allowing(&fw, "home", &roster(true, vec![])),
            [after_deny]
        );
    }

    #[test]
    fn open_rule_is_exactly_the_sent_shape() {
        let open = all(0, "allow", "*", "home");
        assert!(is_open_rule(&open, "home"));
        assert!(!is_open_rule(&open, "work"));
        let not_ours = [
            all(0, "allow", "0-65535", "home"), // --port '*'
            suggested(open.clone(), "home"),    // a suggestion
            all(0, "deny", "*", "home"),        // deny
            FirewallRule {
                direction: "out".into(),
                ..open.clone()
            },
            FirewallRule {
                protocol: "tcp".into(),
                ..open.clone()
            },
            FirewallRule {
                peer: "0a1b2c3d4e".into(),
                ..open.clone()
            },
            all(0, "allow", "1-65535", "home"),
            all(0, "allow", "*", "any"),
        ];
        for r in &not_ours {
            assert!(!is_open_rule(r, "home"), "{r:?}");
        }
        // Network `any`: never, whatever the rule says.
        assert!(!is_open_rule(&all(0, "allow", "*", "any"), "any"));
    }

    /// One row per `Access` variant, then the edge rows.
    #[test]
    fn network_access_table() {
        let icmp0 = icmp(0);
        let open = all(1, "allow", "*", "home");
        let wide = all(1, "allow", "0-65535", "home");
        let by_net = suggested(all(1, "allow", "*", "home"), "home");
        let by_net_wide = suggested(all(1, "allow", "0-65535", "home"), "home");
        let every = all(1, "allow", "*", "any");
        let deny_ssh_home = deny(rule(0, "22", "any", "home"));
        let deny_ssh_any = deny(rule(0, "22", "any", "any"));
        let deny_all_home = all(0, "deny", "*", "home");
        let deny_ssh_work = deny(rule(0, "22", "any", "work"));
        let off = FirewallList {
            disabled: true,
            ..list(vec![deny_all_home.clone()])
        };
        let allow_default = |rules| FirewallList {
            default_inbound: "allow".into(),
            ..list(rules)
        };
        let closed = |d: &[&FirewallRule]| Access::Closed {
            blocking_denies: d.iter().map(|r| (*r).clone()).collect(),
        };
        let rows: Vec<(&str, FirewallList, Access)> = vec![
            // One row per variant.
            ("firewall off", off, Access::FirewallOff),
            (
                "open rule",
                list(vec![icmp0.clone(), open.clone()]),
                Access::Open { rule: open.clone() },
            ),
            (
                "suggested allow-all",
                list(vec![icmp0.clone(), by_net.clone()]),
                Access::OpenBySuggestion {
                    rule: by_net.clone(),
                },
            ),
            (
                "allow-all on every network",
                list(vec![icmp0.clone(), every.clone()]),
                Access::AllNetworksRule {
                    rule: every.clone(),
                },
            ),
            (
                "default allow",
                allow_default(vec![icmp0.clone()]),
                Access::DefaultAllow,
            ),
            ("fresh firewall", list(vec![icmp0.clone()]), closed(&[])),
            // Edge rows.
            (
                "port 0-65535 counts",
                list(vec![wide.clone()]),
                Access::Open { rule: wide.clone() },
            ),
            (
                "suggested 0-65535 counts",
                list(vec![by_net_wide.clone()]),
                Access::OpenBySuggestion { rule: by_net_wide },
            ),
            (
                "a deny for one port before it: open except that port",
                list(vec![deny_ssh_home.clone(), open.clone()]),
                Access::Open { rule: open.clone() },
            ),
            (
                "a deny-all before it: closed",
                list(vec![deny_all_home.clone(), open.clone()]),
                closed(&[&deny_all_home]),
            ),
            (
                "a deny-all after it: still open (first match)",
                list(vec![
                    open.clone(),
                    FirewallRule {
                        index: 2,
                        ..deny_all_home.clone()
                    },
                ]),
                Access::Open { rule: open.clone() },
            ),
            (
                "denies on home and on any block; one on work does not",
                list(vec![
                    deny_ssh_home.clone(),
                    deny_ssh_any.clone(),
                    deny_ssh_work.clone(),
                    icmp0.clone(),
                ]),
                closed(&[&deny_ssh_home, &deny_ssh_any]),
            ),
            (
                "a deny on work only: nothing blocks",
                list(vec![deny_ssh_work.clone(), icmp0.clone()]),
                closed(&[]),
            ),
            (
                "default allow behind a deny-all on home: closed",
                allow_default(vec![deny_all_home.clone()]),
                closed(&[&deny_all_home]),
            ),
            (
                "default allow behind a one-port deny: open",
                allow_default(vec![deny_ssh_home.clone()]),
                Access::DefaultAllow,
            ),
            (
                "an open rule for work only",
                list(vec![all(0, "allow", "*", "work")]),
                closed(&[]),
            ),
            (
                "allow-all for one peer is not open",
                list(vec![FirewallRule {
                    peer: "0a1b2c3d4e".into(),
                    ..open.clone()
                }]),
                closed(&[]),
            ),
            (
                "allow tcp every port is not open (udp, icmp stay shut)",
                list(vec![rule(0, "*", "any", "home")]),
                closed(&[]),
            ),
            (
                "outbound allow-all is not open",
                list(vec![FirewallRule {
                    direction: "out".into(),
                    ..open.clone()
                }]),
                closed(&[]),
            ),
            (
                "an outbound deny does not block",
                list(vec![FirewallRule {
                    direction: "out".into(),
                    ..deny_all_home.clone()
                }]),
                closed(&[]),
            ),
        ];
        for (what, fw, want) in rows {
            let got = acc(&fw, "home", false);
            assert_eq!(got, want, "{what}");
            assert_eq!(got.is_open(), !matches!(want, Access::Closed { .. }));
        }
    }

    /// A rule with network `None` and a rule for a network named `any` both
    /// show `any` (rf:src/firewall.rs:1214): the same view, so the same
    /// answer; only `any_is_a_network` changes how far it is trusted.
    #[test]
    fn rule_on_any_with_and_without_a_network_named_any() {
        // Built from Rayfish's view of `network: None` and of `Some("any")`:
        // identical.
        let every = all(0, "allow", "*", "any");
        let fw = list(vec![every.clone()]);
        assert_eq!(
            acc(&fw, "home", false),
            Access::AllNetworksRule {
                rule: every.clone()
            }
        );
        // A network named `any` exists: the rule may be that network's only.
        assert_eq!(
            acc(&fw, "home", true),
            Access::Closed {
                blocking_denies: vec![]
            }
        );
        // Asked about `any` itself: covered either way.
        for flag in [false, true] {
            assert_eq!(
                acc(&fw, "any", flag),
                Access::AllNetworksRule {
                    rule: every.clone()
                }
            );
        }
        // A deny-all shown on `any`: proves home closed only without a
        // network named `any`; listed as blocking either way.
        let deny_every = all(0, "deny", "*", "any");
        let open = all(1, "allow", "*", "home");
        let fw = list(vec![deny_every.clone(), open.clone()]);
        assert_eq!(
            acc(&fw, "home", false),
            Access::Closed {
                blocking_denies: vec![deny_every.clone()]
            }
        );
        assert_eq!(acc(&fw, "home", true), Access::Open { rule: open.clone() });
        let fw = FirewallList {
            default_inbound: "allow".into(),
            ..list(vec![deny_every.clone()])
        };
        assert_eq!(acc(&fw, "home", true), Access::DefaultAllow);
        assert!(!acc(&fw, "home", false).is_open());
        // The open rule is never recognised for network `any`.
        assert!(stale_open_rules(&list(vec![every]), &overview(&[], &[], &[])).is_empty());
    }

    #[test]
    fn stale_open_rules_skip_joined_pending_and_saved_networks() {
        let fw = list(vec![
            all(0, "allow", "*", "home"),                  // joined
            all(1, "allow", "*", "asked"),                 // pending
            all(2, "allow", "*", "saved"),                 // saved, not active
            all(3, "allow", "*", "left"),                  // left: stale
            all(4, "allow", "0-65535", "gone"),            // not our shape
            suggested(all(5, "allow", "*", "old"), "old"), // suggested
            all(6, "deny", "*", "old"),                    // deny
            all(7, "allow", "*", "any"),                   // every network
            icmp(8),
            rule(9, "3000", "any", "old"),   // a port share
            all(10, "allow", "*", "left-2"), // stale
        ]);
        let o = overview(&["home"], &["asked"], &["saved"]);
        let stale: Vec<(usize, String)> = stale_open_rules(&fw, &o)
            .into_iter()
            .map(|r| (r.index, r.network))
            .collect();
        assert_eq!(stale, vec![(3, "left".into()), (10, "left-2".into())]);
        // Nothing joined at all: every open rule is left over.
        assert_eq!(
            stale_open_rules(&fw, &overview(&[], &[], &[])).len(),
            5,
            "home, asked, saved, left, left-2"
        );
    }

    #[test]
    fn worst_case_remote_list_fits_one_control_response() {
        let hostile = ServiceList {
            services: (0..MAX_REMOTE_SERVICES + 100)
                .map(|i| ServiceInfo {
                    port: u16::try_from(i % 65_000 + 1).unwrap(),
                    bind: "specific-ip".into(),
                    process: Some("\u{1D11E}".repeat(500)),
                })
                .collect(),
        };
        let list = from_wire(hostile);
        assert_eq!(list.len(), MAX_REMOTE_SERVICES);
        let resp = crate::control::ControlResponse::Services(PeerServices::new(
            "\u{1D11E}".repeat(500),
            &list,
        ));
        let body = crate::link::codec::encode(&resp).unwrap();
        assert!(
            body.len() < crate::control::MAX_RESPONSE,
            "{} bytes",
            body.len()
        );
    }

    /// L2 r1 I1: mesh SSH by Rayfish's `ssh_passthrough_rule` shape
    /// (rf:src/firewall.rs:186-198), not by the origin text alone.
    #[test]
    fn mesh_ssh_rule_is_known_by_its_shape() {
        let ssh = suggested(rule(0, "22", "any", "any"), "ssh");
        assert!(is_mesh_ssh_rule(&ssh));
        // A network named "ssh": its suggestions are scoped to it.
        assert!(!is_mesh_ssh_rule(&suggested(
            all(1, "allow", "*", "ssh"),
            "ssh"
        )));
        assert!(!is_mesh_ssh_rule(&suggested(
            rule(1, "22", "any", "ssh"),
            "ssh"
        )));
        // Same shape added by hand, a range, one peer, any protocol: not it.
        assert!(!is_mesh_ssh_rule(&rule(0, "22", "any", "any")));
        assert!(!is_mesh_ssh_rule(&suggested(
            rule(0, "22-23", "any", "any"),
            "ssh"
        )));
        assert!(!is_mesh_ssh_rule(&suggested(
            rule(0, "22", "0a1b2c3d4e", "any"),
            "ssh"
        )));
        assert!(!is_mesh_ssh_rule(&suggested(
            all(0, "allow", "*", "any"),
            "ssh"
        )));
    }

    #[test]
    fn may_deny_counts_an_unreadable_port_as_covering() {
        let d = |port: &str| deny(rule(0, port, "any", "home"));
        assert!(may_deny_inbound_tcp(&d("8080"), 8080));
        assert!(may_deny_inbound_tcp(&d("8000-9000"), 8080));
        assert!(may_deny_inbound_tcp(&d("*"), 8080));
        assert!(may_deny_inbound_tcp(&d("??"), 8080));
        assert!(!may_deny_inbound_tcp(&d("9000-9100"), 8080));
        assert!(!may_deny_inbound_tcp(&d("22"), 8080));
        assert!(!may_deny_inbound_tcp(&rule(0, "8080", "any", "home"), 8080));
        let udp = FirewallRule {
            protocol: "udp".into(),
            ..d("8080")
        };
        assert!(!may_deny_inbound_tcp(&udp, 8080));
        // `rule_port_covers` alone reads it as not covering.
        assert!(!rule_port_covers("??", 8080));
    }

    #[test]
    fn still_open_lists_an_allow_rule_whose_port_it_cannot_read() {
        let f = UnshareFilter {
            port: 3000,
            ..Default::default()
        };
        let odd = rule(1, "??", "any", "any");
        assert!(may_allow_inbound_tcp(&odd, 3000));
        assert!(may_allow_inbound_tcp(
            &rule(1, "2000-4000", "any", "any"),
            3000
        ));
        assert!(!may_allow_inbound_tcp(&rule(1, "22", "any", "any"), 3000));
        assert_eq!(
            still_open(&list(vec![odd.clone()]), &f),
            vec![StillOpen::Rule(odd.clone())]
        );
        // An unreadable deny before it does not end the search either.
        let odd_deny = FirewallRule {
            action: "deny".into(),
            ..rule(0, "??", "any", "any")
        };
        assert_eq!(
            still_open(&list(vec![odd_deny, odd.clone()]), &f),
            vec![StillOpen::Rule(odd)]
        );
    }

    #[test]
    fn local_rule_only_for_rules_this_machine_added() {
        let open = all(0, "allow", "*", "home");
        let every = all(0, "allow", "*", "any");
        assert_eq!(
            Access::Open { rule: open.clone() }.local_rule(),
            Some(&open)
        );
        assert_eq!(
            Access::AllNetworksRule {
                rule: every.clone()
            }
            .local_rule(),
            Some(&every)
        );
        let by_net = suggested(open.clone(), "home");
        for a in [
            Access::OpenBySuggestion {
                rule: by_net.clone(),
            },
            Access::AllNetworksRule {
                rule: suggested(every, "home"),
            },
            Access::DefaultAllow,
            Access::FirewallOff,
            Access::Closed {
                blocking_denies: vec![],
            },
        ] {
            assert_eq!(a.local_rule(), None, "{a:?}");
        }
        assert_eq!(
            Access::OpenBySuggestion {
                rule: by_net.clone()
            }
            .rule(),
            Some(&by_net)
        );
        assert_eq!(Access::DefaultAllow.rule(), None);
    }

    #[test]
    fn access_by_rules_sees_the_open_rule_while_the_firewall_is_off() {
        let ov = overview(&["home"], &[], &[]);
        let mut fw = list(vec![all(0, "allow", "*", "home")]);
        fw.disabled = true;
        assert_eq!(network_access(&fw, "home", &ov), Access::FirewallOff);
        assert!(matches!(
            network_access_by_rules(&fw, "home", &ov),
            Access::Open { .. }
        ));
        // Blocking denies are listed whatever the access is.
        let mut fw = list(vec![
            deny(rule(0, "22", "any", "home")),
            all(1, "allow", "*", "home"),
        ]);
        fw.default_inbound = "allow".into();
        assert_eq!(blocking_denies(&fw, "home", &ov).len(), 1);
    }
}
