//! The fake's co-coordinator grants (slice C-1): `AdminAdd`, `AdminCancel`
//! and `AdminList`, checked and answered like Rayfish v0.5.21
//! (rf:src/daemon/mesh/admin.rs). None of them is an open read, so the
//! caller check refuses a non-operator first (rf:src/daemon/ipc_dispatch.rs:15-42,
//! `AdminList` included). Every rule cites its Rayfish source line; texts
//! are Rayfish's.
//!
//! State per network: the devices granted the key from here (`admins`) and
//! the grants waiting for their device (`pending_admins`), as Rayfish keeps
//! them in its network config. A grant to a member whose `PeerStatus.state`
//! is `Active` (a live connection) is delivered at once; any other is
//! queued (rf:src/daemon/mesh/admin.rs:281-320). Scripted `Status` replies
//! do not change on a grant: script the new roster when a test reads it
//! again (as for `SetHostname`).

use std::collections::HashMap;
use std::net::Ipv6Addr;

use ray_proto::ipc::{AdminInfo, IpcMessage, NetworkRole, NetworkStatus, PeerState};

use super::{FakeStatus, Reply, endpoint_hex, err, parse_endpoint};

/// One network's grants, as Rayfish's network config holds them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FakeAdmins {
    /// Full ids (hex) of devices granted the key from here (`net.admins`).
    pub granted: Vec<String>,
    /// Full ids (hex) of grants waiting for their device (`net.pending_admins`).
    pub pending: Vec<String>,
}

/// Grants by network name.
#[derive(Debug, Default)]
pub(super) struct AdminState {
    pub(super) networks: HashMap<String, FakeAdmins>,
}

/// One roster member as `resolve_admin_target` sees it: the peers, and this
/// node itself (Rayfish's roster lists it too).
struct Member {
    id: String,
    user: Option<String>,
    hostname: Option<String>,
    ipv6: Ipv6Addr,
    coordinator: bool,
    active: bool,
}

fn members(roster: &FakeStatus, net: &NetworkStatus) -> Vec<Member> {
    let mut out: Vec<Member> = net
        .peers
        .iter()
        .map(|p| Member {
            id: p.endpoint_id.to_string(),
            user: p.user_identity.map(|u| u.to_string()),
            hostname: p.hostname.clone(),
            ipv6: p.ipv6,
            coordinator: p.is_coordinator,
            active: p.state == PeerState::Active,
        })
        .collect();
    out.push(Member {
        id: endpoint_hex(roster.seed),
        user: None,
        hostname: net.my_hostname.clone(),
        ipv6: net.my_ipv6,
        coordinator: net.role == NetworkRole::Coordinator,
        active: false,
    });
    out
}

/// `fmt_short` of a full id.
fn short(id: &str) -> String {
    id[..10].to_owned()
}

/// `format_peer_label` with the roster's name (rf:src/daemon/mesh/admin.rs:24-29,
/// 46-54; the fake has no aliases).
fn label(members: &[Member], id: &str) -> String {
    match members
        .iter()
        .find(|m| m.id == id)
        .and_then(|m| m.hostname.clone())
    {
        Some(name) => format!("{name} ({})", short(id)),
        None => short(id),
    }
}

/// `peer_selector_for_network` (rf:src/daemon/network_registry.rs:344-353).
fn selector_for<'a>(network: &str, peer: &'a str) -> Option<&'a str> {
    match peer.strip_suffix(&format!(".{network}.ray")) {
        Some(host) => Some(host),
        None => match peer.strip_suffix(".ray") {
            Some(name) if !name.contains('.') => Some(name),
            Some(_) => None,
            None => Some(peer),
        },
    }
}

/// `resolve_admin_target` (rf:src/daemon/mesh/admin.rs:112-192), without
/// aliases: strip `.<network>.ray` / `.ray` (rf:src/daemon/network_registry.rs:344-353);
/// `self`; an exact hostname naming one member (several: an error); a mesh
/// IPv6; a full id matching one member by device or paired user identity
/// (`matches_identity`, rf:src/membership.rs:167-169; several: an error);
/// then an id prefix naming one member (rf:src/membership.rs:306-325).
fn resolve(
    roster: &FakeStatus,
    net: &NetworkStatus,
    network: &str,
    peer: &str,
) -> Result<String, String> {
    let unresolved = || format!("could not resolve member '{peer}' on '{network}'");
    let Some(selector) = selector_for(network, peer) else {
        return Err(unresolved());
    };
    if selector == "self" {
        return Ok(endpoint_hex(roster.seed));
    }
    let all = members(roster, net);
    let named: Vec<&Member> = all
        .iter()
        .filter(|m| m.hostname.as_deref() == Some(selector))
        .collect();
    match named.as_slice() {
        [one] => return Ok(one.id.clone()),
        [] => {}
        _ => {
            return Err(format!(
                "multiple members share hostname '{selector}' on '{network}'; specify a device id"
            ));
        }
    }
    if let Ok(v6) = selector.parse::<Ipv6Addr>()
        && let Some(m) = all.iter().find(|m| m.ipv6 == v6)
    {
        return Ok(m.id.clone());
    }
    if let Some(id) = parse_endpoint(selector) {
        let hits: Vec<&Member> = all
            .iter()
            .filter(|m| m.id == id || m.user.as_deref() == Some(id.as_str()))
            .collect();
        match hits.as_slice() {
            [one] => return Ok(one.id.clone()),
            [] => {}
            many => {
                let list: Vec<String> = many.iter().map(|m| label(&all, &m.id)).collect();
                return Err(format!(
                    "'{peer}' matches multiple devices on '{network}' ({}); specify a device hostname or id",
                    list.join(", ")
                ));
            }
        }
    }
    if !selector.is_empty() {
        let hits: Vec<&Member> = all
            .iter()
            .filter(|m| {
                m.id.starts_with(selector)
                    || m.user.as_deref().is_some_and(|u| u.starts_with(selector))
            })
            .collect();
        if let [one] = hits.as_slice() {
            return Ok(one.id.clone());
        }
    }
    Err(unresolved())
}

impl AdminState {
    /// Seed one grant (`pending`: waiting for its device).
    pub(super) fn add(&mut self, network: &str, id: String, pending: bool) {
        let n = self.networks.entry(network.to_owned()).or_default();
        let list = if pending {
            &mut n.pending
        } else {
            &mut n.granted
        };
        if !list.contains(&id) {
            list.push(id);
        }
    }

    /// The answer to an admin message, or `None` for any other request.
    /// Runs after the caller check, like Rayfish's handlers.
    pub(super) fn answer(
        &mut self,
        roster: Option<&FakeStatus>,
        req: &IpcMessage,
    ) -> Option<Reply> {
        let net = |name: &str| roster.and_then(|r| r.networks.iter().find(|n| n.name == name));
        match req {
            IpcMessage::AdminAdd { network, identity } => {
                // rf:src/daemon/mesh/admin.rs:213-225
                let Some(n) = net(network) else {
                    return err(format!("network '{network}' not active"));
                };
                if n.role != NetworkRole::Coordinator {
                    return err("only a coordinator (network key holder) can grant admin");
                }
                let roster = roster?;
                let id = match resolve(roster, n, network, identity) {
                    Ok(id) => id,
                    Err(message) => return err(message),
                };
                // rf:src/daemon/mesh/admin.rs:232-236
                if id == endpoint_hex(roster.seed) {
                    return Some(Reply::ok(format!(
                        "this device is already a coordinator on '{network}'"
                    )));
                }
                let all = members(roster, n);
                let label = label(&all, &id);
                let member = all.iter().find(|m| m.id == id)?;
                let state = self.networks.entry(network.clone()).or_default();
                // rf:src/daemon/mesh/admin.rs:240-278
                if member.coordinator && state.granted.contains(&id) && !state.pending.contains(&id)
                {
                    return Some(Reply::ok(format!(
                        "{label} is already an admin on '{network}'"
                    )));
                }
                let already_queued = state.pending.contains(&id);
                if !already_queued {
                    state.pending.push(id.clone());
                }
                // A live connection: delivered and recorded at once
                // (rf:src/daemon/mesh/admin.rs:284-300, 398-481).
                if member.active {
                    state.pending.retain(|p| p != &id);
                    if !state.granted.contains(&id) {
                        state.granted.push(id);
                    }
                    return Some(Reply::ok(format!("granted network key to {label}")));
                }
                // rf:src/daemon/mesh/admin.rs:312-320
                Some(Reply::ok(if already_queued {
                    format!(
                        "admin grant for {label} on '{network}' is already queued (will deliver when connected)"
                    )
                } else {
                    format!(
                        "queued admin grant for {label} on '{network}' (will deliver when connected)"
                    )
                }))
            }
            IpcMessage::AdminCancel { network, identity } => {
                // rf:src/daemon/mesh/admin.rs:325-333
                let Some(n) = net(network) else {
                    return err(format!("network '{network}' not active"));
                };
                if n.role != NetworkRole::Coordinator {
                    return err(
                        "only a coordinator (network key holder) can cancel a queued admin grant",
                    );
                }
                let roster = roster?;
                let state = self.networks.entry(network.clone()).or_default();
                // rf:src/daemon/mesh/admin.rs:341-367: a member, else a queued
                // id by full id or unique prefix.
                let id = match resolve(roster, n, network, identity) {
                    Ok(id) => id,
                    Err(message) => {
                        let selector = selector_for(network, identity).unwrap_or(identity);
                        let direct = parse_endpoint(selector);
                        let hits: Vec<&String> = state
                            .pending
                            .iter()
                            .filter(|p| match &direct {
                                Some(id) => *p == id,
                                None => p.starts_with(selector),
                            })
                            .collect();
                        match hits.as_slice() {
                            [one] => (*one).clone(),
                            _ => return err(message),
                        }
                    }
                };
                let label = label(&members(roster, n), &id);
                // rf:src/daemon/mesh/admin.rs:369-395
                let before = state.pending.len();
                state.pending.retain(|p| p != &id);
                if state.pending.len() != before {
                    Some(Reply::ok(format!(
                        "cancelled queued admin grant for {label} on '{network}'"
                    )))
                } else if state.granted.contains(&id) {
                    err(format!(
                        "{label} has already been granted the network key on '{network}' (cannot be cancelled)"
                    ))
                } else {
                    err(format!("no queued admin grant for {label} on '{network}'"))
                }
            }
            // rf:src/daemon/mesh/admin.rs:751-809
            IpcMessage::AdminList { network } => {
                let n = net(network);
                let holds_key = n.is_some_and(|n| n.role == NetworkRole::Coordinator);
                let state = self.networks.get(network).cloned().unwrap_or_default();
                let all = match (roster, n) {
                    (Some(r), Some(n)) => members(r, n),
                    _ => Vec::new(),
                };
                let name_for = |id: &str| {
                    all.iter()
                        .find(|m| m.id == id)
                        .and_then(|m| m.hostname.clone())
                };
                let self_id = roster.map(|r| endpoint_hex(r.seed));
                let mut admins = Vec::new();
                if holds_key && let Some(me) = &self_id {
                    admins.push(AdminInfo {
                        short_id: short(me),
                        self_node: true,
                        pending: false,
                        hostname: name_for(me),
                    });
                }
                for id in &state.granted {
                    if Some(id) != self_id.as_ref() {
                        admins.push(AdminInfo {
                            short_id: short(id),
                            self_node: false,
                            pending: false,
                            hostname: name_for(id),
                        });
                    }
                }
                for id in &state.pending {
                    if Some(id) != self_id.as_ref() && !state.granted.contains(id) {
                        admins.push(AdminInfo {
                            short_id: short(id),
                            self_node: false,
                            pending: true,
                            hostname: name_for(id),
                        });
                    }
                }
                if !holds_key && admins.is_empty() {
                    return err(format!(
                        "network '{network}' not found or not a coordinator"
                    ));
                }
                Some(Reply::with(move || IpcMessage::AdminListResponse {
                    admins: admins
                        .iter()
                        .map(|a| AdminInfo {
                            short_id: a.short_id.clone(),
                            self_node: a.self_node,
                            pending: a.pending,
                            hostname: a.hostname.clone(),
                        })
                        .collect(),
                }))
            }
            _ => None,
        }
    }
}
