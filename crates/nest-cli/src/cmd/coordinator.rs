//! `nestwork coordinator`: make another device a coordinator of a network,
//! cancel a grant that waits for its device, list the coordinators. Slice
//! C-1 (orchestrator decision C-1 added the command).
//!
//! `add` and `cancel` need this machine to coordinate the network and
//! operator rights on the Rayfish daemon; `RayAdmin` checks the network,
//! the device and this machine before it sends anything. Exit 0 when the
//! device has the key, waits for it, or had it already; 1 when it is not
//! confirmed or an error; 2 for this machine as the device or no network
//! name; 3 when Rayfish is not running. `list` goes on past a network it
//! cannot read, and shows the roster's coordinators where it could not read
//! the waiting grants (no operator rights); it then exits 1 at the end.

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::NestError;
use nest_core::ray::RayClient;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{Coordinators, GRANT_TIMEOUT, Grant, GrantOutcome, RayAdmin};

use super::table;

/// Make another device a coordinator of a network
///
/// A coordinator holds the network's key: it can add and remove devices
/// (invites, join requests) and publish the network's record, so the
/// network keeps working while this machine is off. It can be a phone.
/// This cannot be undone: Rayfish has no way to take the key back. The
/// device keeps it until it leaves the network or the network is deleted.
///
/// A device that is offline gets the key when it comes online while this
/// machine is on too: the grant waits in this machine's Rayfish, which
/// tries again every 30 seconds to 10 minutes; `cancel` drops it before
/// then. Needs operator rights on the Rayfish daemon (`sudo ray
/// set-operator $USER` once per machine) on a coordinator of the network.
#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub action: Action,
}

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// Give DEVICE the key of NETWORK (cannot be undone)
    Add {
        /// The network, as `nestwork status` names it
        network: String,
        /// The device: a name, short id or address `nestwork peers` shows
        device: String,
    },
    /// Drop a grant that still waits for DEVICE to come online (it is
    /// delivered only while this machine is on)
    Cancel {
        /// The network, as `nestwork status` names it
        network: String,
        /// The device: a name, short id or address `nestwork peers` shows
        device: String,
    },
    /// List the coordinators of NETWORK (every network when left out)
    List {
        /// The network, as `nestwork status` names it
        network: Option<String>,
    },
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    match args.action {
        Action::Add { network, device } => {
            let grant = admin.grant_coordinator(&network, &device).await?;
            let (text, failed) = render_grant(&network, &grant);
            match failed {
                false => {
                    print!("{text}");
                    Ok(ExitCode::SUCCESS)
                }
                true => Err(anyhow::anyhow!(text.trim_end().to_owned())),
            }
        }
        Action::Cancel { network, device } => {
            let device = admin.cancel_grant(&network, &device).await?;
            println!(
                "Canceled: {device} will not get the key of {:?}.",
                clean_name(&network)
            );
            Ok(ExitCode::SUCCESS)
        }
        Action::List { network } => {
            let names = match network {
                Some(n) => vec![n],
                None => {
                    let status = RayClient::from_env().status().await?;
                    if status.networks.is_empty() {
                        return Err(NestError::NoMatch(
                            "this machine is not on a network yet".into(),
                        )
                        .into());
                    }
                    status.networks.iter().map(|n| n.name.clone()).collect()
                }
            };
            let mut lists = Vec::with_capacity(names.len());
            let mut failed = false;
            for n in &names {
                match admin.coordinators(n).await {
                    Ok(list) => lists.push(list),
                    // One network asked for, or Rayfish gone: as always.
                    Err(e) if names.len() == 1 || matches!(e, NestError::RayUnavailable { .. }) => {
                        return Err(e.into());
                    }
                    // The others are still listed.
                    Err(e) => {
                        eprintln!("error: {:?}: {e}", clean_name(n));
                        failed = true;
                    }
                }
            }
            print!("{}", render_list(&lists));
            // Waiting grants not read (no operator rights): not the whole list.
            failed |= lists.iter().any(|l| l.waiting_unknown.is_some());
            Ok(if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            })
        }
    }
}

/// What `add` prints, and whether it is an error (exit 1). The device is
/// named as it was checked: its name on that network and its short id.
pub fn render_grant(network: &str, grant: &Grant) -> (String, bool) {
    let (device, network) = (&grant.device, format!("{:?}", clean_name(network)));
    match &grant.outcome {
        GrantOutcome::Granted => (
            format!(
                "{device} is now a coordinator of {network}: it can add and remove devices there.\n\
                 This cannot be undone.\n"
            ),
            false,
        ),
        GrantOutcome::Queued => (
            format!(
                "{device} is offline. It becomes a coordinator of {network} when it comes online \
                 while this machine is on: the grant waits here, and Rayfish tries again every \
                 30 seconds to 10 minutes. Keep this machine on until then.\n\
                 To stop that before then: nestwork coordinator cancel NETWORK DEVICE\n"
            ),
            false,
        ),
        GrantOutcome::Already => (
            format!("{device} is a coordinator of {network} already; nothing changed.\n"),
            false,
        ),
        GrantOutcome::Unpublished { reason } => (
            format!(
                "{device} has the key of {network}, Rayfish has not finished updating the network yet (it tries again): {reason}"
            ),
            true,
        ),
        GrantOutcome::NotConfirmed => (
            format!(
                "not confirmed: Rayfish did not answer within {} s. {device} may have the key of \
                 {network} already; run `nestwork coordinator list` in a moment",
                GRANT_TIMEOUT.as_secs()
            ),
            true,
        ),
    }
}

/// What `list` prints: one table, a row per coordinator and waiting grant.
pub fn render_list(lists: &[Coordinators]) -> String {
    let mut rows = Vec::new();
    for l in lists {
        for e in &l.entries {
            let state = match (e.this_device, e.waiting) {
                (true, _) => "coordinator (this machine)",
                (false, true) => "waiting until it is online",
                (false, false) => "coordinator",
            };
            rows.push(vec![
                l.network.clone(),
                e.name.clone(),
                e.short_id.clone(),
                state.to_owned(),
            ]);
        }
    }
    let mut out = table(&["NETWORK", "DEVICE", "ID", "STATE"], &rows);
    for l in lists {
        if let Some(why) = &l.waiting_unknown {
            let _ = writeln!(
                out,
                "{:?}: the grants waiting for their device could not be read: {why}",
                l.network
            );
        }
    }
    for l in lists.iter().filter(|l| l.entries.is_empty()) {
        let _ = writeln!(out, "{:?}: no coordinator is listed", l.network);
    }
    for l in lists.iter().filter(|l| !l.this_coordinates) {
        let _ = writeln!(
            out,
            "This machine does not coordinate {:?}; ask one of its coordinators to add devices there.",
            l.network
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use nest_core::ray::mutate::CoordinatorEntry;

    fn entry(name: &str, this: bool, waiting: bool) -> CoordinatorEntry {
        CoordinatorEntry {
            name: name.into(),
            short_id: "a1b2c3d4e5".into(),
            endpoint_id: None,
            this_device: this,
            waiting,
        }
    }

    fn grant(device: &str, outcome: GrantOutcome) -> Grant {
        Grant {
            device: device.into(),
            outcome,
        }
    }

    #[test]
    fn grant_texts_say_it_cannot_be_undone_and_hint_has_no_peer_text() {
        let phone = "\"phone\" (a1b2c3d4e5)";
        let (text, failed) = render_grant("home", &grant(phone, GrantOutcome::Granted));
        assert!(!failed);
        assert!(text.contains("\"phone\" (a1b2c3d4e5) is now a coordinator of \"home\""));
        assert!(text.contains("cannot be undone"));
        let (text, failed) = render_grant(
            "ho;me",
            &grant("\"ph`one\" (a1b2c3d4e5)", GrantOutcome::Queued),
        );
        assert!(!failed);
        assert!(text.contains("\"ph`one\" (a1b2c3d4e5) is offline"));
        assert!(text.contains("while this machine is on"));
        let hint = text.lines().last().unwrap();
        assert_eq!(
            hint,
            "To stop that before then: nestwork coordinator cancel NETWORK DEVICE"
        );
        let (text, failed) = render_grant("home", &grant(phone, GrantOutcome::NotConfirmed));
        assert!(failed);
        assert!(text.contains("\"phone\" (a1b2c3d4e5) may have the key"));
        assert!(!render_grant("home", &grant(phone, GrantOutcome::Already)).1);
    }

    #[test]
    fn list_shows_this_machine_waiting_and_member_networks() {
        let out = render_list(&[
            Coordinators {
                network: "home".into(),
                this_coordinates: true,
                entries: vec![entry("laptop", true, false), entry("phone", false, true)],
                waiting_unknown: None,
            },
            Coordinators {
                network: "work".into(),
                this_coordinates: false,
                entries: vec![entry("server", false, false)],
                waiting_unknown: None,
            },
        ]);
        assert_eq!(
            out,
            "NETWORK  DEVICE  ID          STATE\n\
             home     laptop  a1b2c3d4e5  coordinator (this machine)\n\
             home     phone   a1b2c3d4e5  waiting until it is online\n\
             work     server  a1b2c3d4e5  coordinator\n\
             This machine does not coordinate \"work\"; ask one of its coordinators to add devices there.\n"
        );
    }
}
