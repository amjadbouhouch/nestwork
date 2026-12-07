//! Local listening ports (listeners crate, `spawn_blocking`), classified by bind address. Slice S9.
//!
//! - [`scan`]: TCP sockets in `LISTEN` on this machine, one [`Service`] per
//!   port (IPv4 and IPv6 sockets merged), classified as [`Bind::Wildcard`],
//!   [`Bind::Loopback`] or [`Bind::SpecificIp`]. Without root, sockets of
//!   other users' processes may be missing (the OS hides them).
//! - [`reach`]: can a mesh peer reach a service, given this machine's
//!   firewall? Rayfish denies inbound TCP by default; an allow rule opens a
//!   port. A `0.0.0.0` listener is bridged onto the mesh IPv6 by Rayfish's
//!   v4bridge, a `::` listener is reached directly, and a loopback listener
//!   is never bridged (rf:src/v4bridge.rs:1-45): only an SSH forward reaches
//!   it (`forward`).
//! - [`list_for_link`] answers nest-link `ListServices` (the link server
//!   serves approved engines only); [`remote`] asks another engine and
//!   cleans what it answers (peer-supplied text).
//! - Firewall helpers for `share` / `unshare`: [`nestwork_shape`] says which
//!   rules Nestwork could have made for a port, [`unshare_plan`] picks the
//!   rules to remove and never picks a default or a suggested rule, and
//!   [`still_open`] lists what still lets the port in afterwards.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::error::{NestError, Result};
use crate::link::LinkClient;
use crate::link::rpc::{ErrorCode, RpcError, ServiceInfo, ServiceList};
use crate::ray::model::clean_name;
use crate::ray::mutate::{FirewallList, FirewallRule};
use crate::ray::{Machine, Overview};

/// Most services kept from one remote answer. Chosen so the worst case
/// re-encoded for the control socket (about 300 bytes per entry) stays under
/// its 1 MiB response cap.
pub const MAX_REMOTE_SERVICES: usize = 3000;

/// How a port's listeners are bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Bind {
    /// At least one listener on `0.0.0.0` or `::`: reachable over the mesh
    /// when the firewall allows it.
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
    let _one = SCAN.lock().await;
    let sockets = tokio::task::spawn_blocking(|| {
        // The listeners error is a non-Send Box<dyn Error>: make it text here.
        listeners::get_all()
            .map(|all| {
                all.into_iter()
                    .filter(|l| {
                        l.protocol == listeners::Protocol::TCP
                            && l.state == listeners::SocketState::Listen
                    })
                    .map(|l| (l.socket, Some(l.process.name)))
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
    })?;
    Ok(classify(sockets))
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
/// an approved engine (S5 approval check).
pub async fn list_for_link() -> std::result::Result<ServiceList, RpcError> {
    match scan().await {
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

/// `rule` allows inbound TCP to `port` (from some peer, on some network).
pub fn allows_inbound_tcp(rule: &FirewallRule, port: u16) -> bool {
    rule.direction == "in"
        && rule.action == "allow"
        && (rule.protocol == "tcp" || rule.protocol == "any")
        && rule_port_covers(&rule.port, port)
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
}

/// Can mesh peers reach `service`? `mesh_ips`: this machine's mesh IPv6
/// addresses (`Overview.networks[].my_ipv6`).
/// `any_is_a_network`: this machine has a network named `any`
/// ([`has_network_named_any`]); see [`UnshareFilter::any_is_a_network`].
pub fn reach(
    service: &Service,
    firewall: &FirewallList,
    mesh_ips: &[Ipv6Addr],
    any_is_a_network: bool,
) -> Reach {
    match service.bind {
        Bind::Loopback => return Reach::LoopbackOnly,
        Bind::SpecificIp if !service.on_mesh_address(mesh_ips) => return Reach::OtherAddress,
        _ => {}
    }
    let open = still_open(
        firewall,
        &UnshareFilter {
            port: service.port,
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
/// deny rule covering the whole scope ends the search. Conservative: an
/// allow rule that overlaps the scope at all is listed.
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
        if allows_inbound_tcp(rule, f.port) && overlaps_scope(rule, f) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddrV4, SocketAddrV6};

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
        assert_eq!(reach(&wild, &fw, &[mesh], false), Reach::NotShared);
        assert_eq!(
            reach(&svc(Bind::Loopback, &["127.0.0.1"]), &fw, &[mesh], false),
            Reach::LoopbackOnly
        );
        assert_eq!(
            reach(&svc(Bind::SpecificIp, &["10.0.0.2"]), &fw, &[mesh], false),
            Reach::OtherAddress
        );
        assert_eq!(
            reach(&svc(Bind::SpecificIp, &["fd00::1:1"]), &fw, &[mesh], false),
            Reach::NotShared
        );
        let open = list(vec![icmp(0), rule(1, "2000-4000", "any", "home")]);
        assert!(matches!(reach(&wild, &open, &[], false), Reach::Shared(r) if r.len() == 1));
        let mut off = list(vec![]);
        off.disabled = true;
        assert_eq!(reach(&wild, &off, &[], false), Reach::Open);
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
        assert_eq!(reach(&wild, &fw, &[], false), Reach::NotShared);
        assert_eq!(
            reach(&wild, &fw, &[], true),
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
}
