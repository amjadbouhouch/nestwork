//! Make another device a coordinator of a network (slice C-1). **High
//! review**: this hands the network's secret key to another device.
//!
//! Rayfish calls it an admin grant (`ray admin <network> add|cancel|list`,
//! rf:src/cli/args.rs:415; handlers rf:src/daemon/mesh/admin.rs). The
//! grantee holds the network key from then on: it can admit and remove
//! devices, mint invites and publish the signed network record. **There is
//! no way to take the key back**: Rayfish has no revoke message, and a kick
//! of a key holder is refused (rf:src/daemon/mesh/runtime.rs:565-569). It
//! stays a coordinator until it leaves or the network is destroyed.
//!
//! The three messages need operator rights: none of them is an open read
//! (rf:src/daemon/ipc_dispatch.rs:15-42), `AdminList` included, though its
//! doc calls it one (rf:ray-proto/src/ipc.rs:486-490). So every one goes
//! through [`RayAdmin::mutate`] (socket and peer checks on Unix).
//!
//! Before anything is sent, Nestwork checks what Rayfish checks and more:
//! the network is one of ours and **this machine coordinates it**
//! ([`NestError::NotCoordinator`]; rf:src/daemon/mesh/admin.rs:213-225,
//! 325-333); the device is a member of that network, found by Nestwork's own
//! lookup ([`machine_on`]); it is not this machine; it is not a coordinator
//! there already. The device goes to Rayfish as its **mesh IPv6 address**,
//! not a name or an id: Rayfish resolves the target by exact hostname
//! first, then by mesh IPv6, then by id (rf:src/daemon/mesh/admin.rs:112-192),
//! and an id also matches every device paired to it as their user identity
//! (`matches_identity`, rf:src/membership.rs:167-169), so a primary
//! device's id is ambiguous on a network where its paired devices are too.
//! The address is derived from the device id (`derive_ipv6`,
//! rf:src/membership.rs:494; Status reports it, rf:src/daemon/mesh/diagnostics.rs:636),
//! so it names one device; a member using that text as its hostname (Rayfish
//! tries hostnames first) is refused ([`refuse_address_as_name`]).
//!
//! A grant to a device that is offline waits in **this machine's** Rayfish
//! config (`pending_admins`) and only this machine's retry loop delivers it
//! (rf:src/daemon/mesh/admin.rs:8-9, 312-320): it arrives only while this
//! machine is on too.

use std::time::Duration;

use ray_proto::ipc::{IpcMessage, NetworkRole, NodeStatus};
use serde::{Deserialize, Serialize};

use super::{MAX_LIST_ROWS, RayAdmin, check_network_arg, is_hex, machine_on};
use crate::error::{NestError, Result};
use crate::ray::client::unexpected;
use crate::ray::model::{Machine, Overview, clean_message, clean_name};

/// Client-side timeout for `AdminAdd`. To a connected device, Rayfish sends
/// the key and waits for it to save it (30 s, rf:src/daemon/mesh/admin.rs:818),
/// then publishes the network record and waits for that (35 s,
/// rf:src/daemon/mesh/admin.rs:7, 460-471) before it answers. The device may
/// hold the key when this fires ([`GrantOutcome::NotConfirmed`]).
pub const GRANT_TIMEOUT: Duration = Duration::from_secs(90);

/// What `AdminAdd` did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GrantOutcome {
    /// The device saved the key and the network record says so
    /// (rf:src/daemon/mesh/admin.rs:477-480).
    Granted,
    /// The device is not connected: Rayfish keeps the grant and delivers it
    /// when it can (retries 30 s, then up to every 10 min;
    /// rf:src/daemon/mesh/admin.rs:8-9, 312-320). [`RayAdmin::cancel_grant`]
    /// drops it before then.
    Queued,
    /// It is a coordinator there already (seen before sending, or Rayfish
    /// says so, rf:src/daemon/mesh/admin.rs:274-277); nothing was sent or
    /// changed.
    Already,
    /// The device saved the key, but Rayfish could not record or publish it
    /// (rf:src/daemon/mesh/admin.rs:431-444, 472-476; the roster snapshot
    /// not saved, :443 with rf:src/daemon/mesh/publish.rs:811-814): it
    /// coordinates anyway. `reason` is Rayfish's text, cleaned.
    Unpublished { reason: String },
    /// Rayfish did not answer within [`GRANT_TIMEOUT`]: the device may hold
    /// the key already, or get it later.
    NotConfirmed,
}

/// What [`RayAdmin::grant_coordinator`] did, and to which device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    /// The device as it was checked: its name on that network and its short
    /// id, `"laptop" (1a2b3c4d5e)`.
    pub device: String,
    pub outcome: GrantOutcome,
}

/// One key holder of a network, or a grant waiting for its device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoordinatorEntry {
    /// Its name (cleaned): the roster's hostname, else its short id.
    pub name: String,
    /// Rayfish's short id (10 hex).
    pub short_id: String,
    /// Its full endpoint id, when the roster has exactly one member with
    /// that short id.
    pub endpoint_id: Option<String>,
    /// This machine.
    pub this_device: bool,
    /// A grant from this machine waiting for the device to come online;
    /// not a coordinator yet.
    pub waiting: bool,
}

/// The coordinators of one network, as [`RayAdmin::coordinators`] lists them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coordinators {
    pub network: String,
    /// This machine coordinates it (only then are waiting grants known).
    pub this_coordinates: bool,
    /// Key holders first (this machine first among them), then waiting grants.
    pub entries: Vec<CoordinatorEntry>,
    /// This machine coordinates the network but Rayfish's list of grants
    /// could not be read (no operator rights, say): `entries` then holds the
    /// roster's key holders only, and this says why (cleaned).
    #[serde(default)]
    pub waiting_unknown: Option<String>,
}

/// The device a grant or cancel is about, checked against `Status`.
struct Target {
    /// What goes to Rayfish: the device's mesh IPv6 on the network.
    selector: String,
    /// `"desktop" (a1b2c3d4e5)`: its name on the network and short id.
    label: String,
    already: bool,
}

/// This machine's role on `network` in `status`.
fn role<'a>(status: &'a NodeStatus, network: &str) -> Option<&'a NetworkRole> {
    status
        .networks
        .iter()
        .find(|n| n.name == network)
        .map(|n| &n.role)
}

/// `peer` names this machine: `self`, its id, short id or a name it has.
fn names_this_machine(status: &NodeStatus, peer: &str) -> bool {
    let wanted = peer.trim();
    let lower = wanted.to_ascii_lowercase();
    let id = status.endpoint_id.to_string();
    lower == "self"
        || lower == id
        || (lower.len() >= 10 && is_hex(&lower) && id.starts_with(&lower))
        || status.networks.iter().any(|n| {
            n.my_hostname
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(wanted))
                || n.my_ipv6.to_string() == lower
        })
}

/// Rayfish resolves an `AdminAdd` target by exact hostname before the mesh
/// address (rf:src/daemon/mesh/admin.rs:112-192): refuse when a device on
/// `network` (this one too) has `address` as its name, so the address can
/// only name its own device.
fn refuse_address_as_name(status: &NodeStatus, network: &str, address: &str) -> Result<()> {
    let taken = status
        .networks
        .iter()
        .filter(|n| n.name == network)
        .any(|n| {
            n.my_hostname
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(address))
                || n.peers.iter().any(|p| {
                    p.hostname
                        .as_deref()
                        .is_some_and(|h| h.eq_ignore_ascii_case(address))
                })
        });
    if taken {
        return Err(NestError::Protocol(format!(
            "a device on {:?} uses that device's address as its name, so Rayfish could pick the \
             wrong device; nothing was sent",
            clean_name(network)
        )));
    }
    Ok(())
}

impl RayAdmin {
    /// Test hook: a shorter `AdminAdd` timeout than [`GRANT_TIMEOUT`].
    #[doc(hidden)]
    pub fn with_grant_timeout(mut self, timeout: Duration) -> Self {
        self.grant_timeout = timeout;
        self
    }

    /// The checks every grant and cancel runs before sending (see the
    /// module docs). `peer` is any name `nestwork peers` shows.
    async fn coordinator_target(&self, network: &str, peer: &str) -> Result<Target> {
        let status = self.status_with(network).await?;
        if role(&status, network) != Some(&NetworkRole::Coordinator) {
            return Err(NestError::NotCoordinator {
                network: clean_name(network),
            });
        }
        if names_this_machine(&status, peer) {
            return Err(NestError::Usage(format!(
                "{:?} is this machine; it coordinates {:?} already",
                clean_name(peer),
                clean_name(network)
            )));
        }
        let overview = Overview::from_status(&status);
        let machine = machine_on(&overview, network, peer)?;
        let ipv6 = machine
            .networks
            .iter()
            .find(|n| n.name == network)
            .map(|n| n.ipv6)
            .ok_or_else(|| unexpected("status"))?;
        let selector = ipv6.to_string();
        refuse_address_as_name(&status, network, &selector)?;
        Ok(Target {
            selector,
            label: format!("{:?} ({})", machine.name_on(network), machine.short_id),
            already: machine.coordinates(network),
        })
    }

    /// Make `peer` (any name `nestwork peers` shows) a coordinator of
    /// `network`: `AdminAdd`, as `ray admin <network> add <peer>` sends it
    /// (rf:src/cli/connect.rs:454; rf:src/daemon/ipc_dispatch.rs:856-858). **Cannot
    /// be undone** once the device has the key.
    ///
    /// Refused before anything is sent (module docs): a network that is not
    /// ours ([`NestError::UnknownNetwork`]), one this machine does not
    /// coordinate ([`NestError::NotCoordinator`]), this machine
    /// ([`NestError::Usage`]), a device that is unknown, ambiguous or not on
    /// that network. A device that coordinates there already gets nothing
    /// ([`GrantOutcome::Already`]). The reply names the device as checked
    /// ([`Grant::device`]).
    pub async fn grant_coordinator(&self, network: &str, peer: &str) -> Result<Grant> {
        check_network_arg(network)?;
        let target = self.coordinator_target(network, peer).await?;
        let device = target.label.clone();
        let outcome = if target.already {
            GrantOutcome::Already
        } else {
            self.send_grant(network, target.selector).await?
        };
        Ok(Grant { device, outcome })
    }

    async fn send_grant(&self, network: &str, selector: String) -> Result<GrantOutcome> {
        let msg = IpcMessage::AdminAdd {
            network: network.to_owned(),
            identity: selector,
        };
        let reply = self.mutate("admin add", msg, self.grant_timeout).await;
        tracing::debug!(ok = reply.is_ok(), "coordinator grant sent");
        match reply {
            Ok(IpcMessage::Ok { message }) => Ok(grant_outcome(&message)),
            Ok(_) => Err(unexpected("admin add")),
            Err(NestError::Timeout { .. }) => Ok(GrantOutcome::NotConfirmed),
            // The device saved the key; only the record failed.
            Err(NestError::Ray { message })
                if message.starts_with(KEY_SAVED_BUT) || message.starts_with(ROSTER_NOT_SAVED) =>
            {
                Ok(GrantOutcome::Unpublished {
                    reason: clean_message(&message),
                })
            }
            // Status was stale (rf:src/daemon/mesh/admin.rs:215-218).
            Err(NestError::Ray { message }) if message.starts_with(ONLY_A_COORDINATOR) => {
                Err(NestError::NotCoordinator {
                    network: clean_name(network),
                })
            }
            Err(e) => Err(e),
        }
    }

    /// Drop a grant to `peer` on `network` that waits for the device to come
    /// online: `AdminCancel` (rf:src/daemon/mesh/admin.rs:323-396). The same
    /// checks as [`Self::grant_coordinator`] first; a device that
    /// coordinates there already is refused ([`NestError::NoMatch`]: the key
    /// cannot be taken back). Rayfish's refusal when nothing waits, or the
    /// key was delivered meanwhile, comes back as [`NestError::NoMatch`].
    /// Returns the device as checked (`"phone" (a1b2c3d4e5)`).
    pub async fn cancel_grant(&self, network: &str, peer: &str) -> Result<String> {
        check_network_arg(network)?;
        let target = self.coordinator_target(network, peer).await?;
        let net = clean_name(network);
        if target.already {
            return Err(NestError::NoMatch(format!(
                "{} already coordinates {net:?}; that cannot be undone",
                target.label
            )));
        }
        let msg = IpcMessage::AdminCancel {
            network: network.to_owned(),
            identity: target.selector,
        };
        match self
            .mutate("admin cancel", msg, self.client.timeout())
            .await
        {
            Ok(IpcMessage::Ok { .. }) => Ok(target.label),
            Ok(_) => Err(unexpected("admin cancel")),
            // rf:src/daemon/mesh/admin.rs:389-395
            Err(NestError::Ray { message }) if message.contains("cannot be cancelled") => {
                Err(NestError::NoMatch(format!(
                    "{} has the key of {net:?} already; that cannot be undone",
                    target.label
                )))
            }
            Err(NestError::Ray { message }) if message.starts_with("no queued admin grant") => {
                Err(NestError::NoMatch(format!(
                    "no grant to {} is waiting on {net:?}",
                    target.label
                )))
            }
            Err(NestError::Ray { message }) if message.starts_with(ONLY_A_COORDINATOR) => {
                Err(NestError::NotCoordinator { network: net })
            }
            Err(e) => Err(e),
        }
    }

    /// Every key holder of `network` and, when this machine coordinates it,
    /// the grants from here that wait for their device.
    ///
    /// Key holders come from the signed roster in `Status` (an open read;
    /// `PeerStatus.is_coordinator`, rf:ray-proto/src/ipc.rs:1590-1595) and
    /// this machine's role, so a coordinator made by another device shows
    /// too. Only a coordinator reads `AdminList` (operator rights): it lists
    /// itself, the devices it granted the key to, and the waiting grants
    /// (rf:src/daemon/mesh/admin.rs:751-809). A granted device the roster
    /// does not mark yet (its record not published) counts as a key holder;
    /// one no longer on the roster is left out (Rayfish never drops granted
    /// ids from its list: rf:src/daemon/mesh/admin.rs:421, 590,
    /// rf:src/daemon/mesh/accept.rs:1126). When that list cannot be read the
    /// roster's key holders still come back, with
    /// [`Coordinators::waiting_unknown`].
    pub async fn coordinators(&self, network: &str) -> Result<Coordinators> {
        let status = self.status_with(network).await?;
        let overview = Overview::from_status(&status);
        let this_coordinates = role(&status, network) == Some(&NetworkRole::Coordinator);
        let mut entries = Vec::new();
        if this_coordinates {
            let my_name = status
                .networks
                .iter()
                .find(|n| n.name == network)
                .and_then(|n| n.my_hostname.as_deref())
                .map_or_else(|| overview.short_id.clone(), clean_name);
            entries.push(CoordinatorEntry {
                name: my_name,
                short_id: overview.short_id.clone(),
                endpoint_id: Some(overview.endpoint_id.clone()),
                this_device: true,
                waiting: false,
            });
        }
        let on_network: Vec<&Machine> = overview
            .machines
            .iter()
            .filter(|m| m.networks.iter().any(|n| n.name == network))
            .collect();
        for m in on_network.iter().filter(|m| m.coordinates(network)) {
            entries.push(entry(m, false));
        }
        let mut waiting_unknown = None;
        if this_coordinates {
            let msg = IpcMessage::AdminList {
                network: network.to_owned(),
            };
            let admins = match self.mutate("admin list", msg, self.client.timeout()).await {
                Ok(IpcMessage::AdminListResponse { admins }) => admins,
                Ok(_) => return Err(unexpected("admin list")),
                // Rayfish stopped meanwhile: as for the Status read.
                Err(e @ NestError::RayUnavailable { .. }) => return Err(e),
                Err(e) => {
                    waiting_unknown = Some(clean_message(&e.to_string()));
                    Vec::new()
                }
            };
            let mut waiting = Vec::new();
            for a in admins.into_iter().take(MAX_LIST_ROWS) {
                let short = a.short_id.to_ascii_lowercase();
                if a.self_node || !is_hex(&short) || short.is_empty() || short.len() > 64 {
                    continue;
                }
                if entries.iter().any(|e| e.short_id == short) {
                    continue;
                }
                let found: Vec<&&Machine> = on_network
                    .iter()
                    .filter(|m| m.endpoint_id.starts_with(&short))
                    .collect();
                let e = match found.as_slice() {
                    [m] => entry(m, a.pending),
                    // Granted once, no longer on the roster: it left.
                    [] if !a.pending => continue,
                    _ => CoordinatorEntry {
                        name: a
                            .hostname
                            .as_deref()
                            .map(clean_name)
                            .filter(|h| !h.trim().is_empty())
                            .unwrap_or_else(|| short.clone()),
                        short_id: short,
                        endpoint_id: None,
                        this_device: false,
                        waiting: a.pending,
                    },
                };
                if e.waiting {
                    waiting.push(e);
                } else {
                    entries.push(e);
                }
            }
            entries.extend(waiting);
        }
        Ok(Coordinators {
            network: clean_name(network),
            this_coordinates,
            entries,
            waiting_unknown,
        })
    }
}

fn entry(m: &Machine, waiting: bool) -> CoordinatorEntry {
    CoordinatorEntry {
        name: m.display_name(),
        short_id: m.short_id.clone(),
        endpoint_id: Some(m.endpoint_id.clone()),
        this_device: false,
        waiting,
    }
}

/// Start of Rayfish's errors after the device saved the key
/// (rf:src/daemon/mesh/admin.rs:432, 438, 474).
const KEY_SAVED_BUT: &str = "peer saved the network key, but";

/// Start of Rayfish's error when the device saved the key and the grant was
/// recorded, but the roster snapshot could not be saved
/// (`unsaved_snapshot_error`, rf:src/daemon/mesh/admin.rs:443,
/// rf:src/daemon/mesh/publish.rs:811-814).
const ROSTER_NOT_SAVED: &str = "could not save the updated roster for ";

/// Start of Rayfish's refusal when this machine holds no key
/// (rf:src/daemon/mesh/admin.rs:217, 329).
const ONLY_A_COORDINATOR: &str = "only a coordinator (network key holder)";

/// Read `AdminAdd`'s `Ok` text (rf:src/daemon/mesh/admin.rs): "granted
/// network key to …" (:479); "… is already an admin on …" (:276); "this
/// device is already a coordinator …" (:234); "queued admin grant …"
/// (:318), "… is already queued …" (:315), "… is already in progress"
/// (:295). Anything else counts as waiting: the next listing shows the
/// truth.
fn grant_outcome(message: &str) -> GrantOutcome {
    if message.starts_with("granted network key to ") {
        GrantOutcome::Granted
    } else if message.contains(" is already an admin on ")
        || message.starts_with("this device is already a coordinator")
    {
        GrantOutcome::Already
    } else {
        GrantOutcome::Queued
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_texts_are_read_as_rayfish_words_them() {
        assert_eq!(
            grant_outcome("granted network key to desktop (a1b2c3d4e5)"),
            GrantOutcome::Granted
        );
        assert_eq!(
            grant_outcome("desktop (a1b2c3d4e5) is already an admin on 'home'"),
            GrantOutcome::Already
        );
        assert_eq!(
            grant_outcome("this device is already a coordinator on 'home'"),
            GrantOutcome::Already
        );
        for queued in [
            "queued admin grant for desktop (a1b2c3d4e5) on 'home' (will deliver when connected)",
            "admin grant for desktop (a1b2c3d4e5) on 'home' is already queued (will deliver when connected)",
            "admin grant for desktop (a1b2c3d4e5) on 'home' is already in progress",
            "something new",
        ] {
            assert_eq!(grant_outcome(queued), GrantOutcome::Queued, "{queued}");
        }
    }

    #[test]
    fn grant_timeout_covers_delivery_and_publication() {
        // 30 s delivery + 35 s publication, with room for the connection.
        assert!(GRANT_TIMEOUT >= Duration::from_secs(65 + 10));
    }
}
