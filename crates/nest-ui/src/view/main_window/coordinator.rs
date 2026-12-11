//! Make another device a coordinator from the main window (slice C-1).
//! nest-app's `main_make_coordinator` and `main_cancel_coordinator`
//! commands are glue over this.
//!
//! A device's page offers **Make coordinator** for each network this
//! computer coordinates and the device is on, where it is not a coordinator
//! yet ([`CoordinateView`]; one action per network, the network named in
//! the label when there are several). The page asks first, in a dialog with
//! [`confirm_text`]; then it sends the device key (a full endpoint id) and
//! the network's name **as this view shows it**. Rust takes both only when
//! they name a network and device of the last reading that still qualify
//! ([`Grants::target`]); what goes to Rayfish is the reading's own network
//! name and endpoint id (`RayAdmin::grant_coordinator`, which checks again).
//!
//! A device that is offline gets the key when it comes online: the page
//! shows "Waiting for … to come online" with Cancel
//! (`RayAdmin::cancel_grant`). Which grants wait is known from the grant's
//! own reply and from Rayfish's list (`RayAdmin::coordinators`), read when
//! the window opens or comes to the front and after each change
//! ([`Grants::networks_to_read`], [`Grants::read_finished`]).
//!
//! One change runs at a time. A finished one leaves a line on its device
//! for [`NOTE_FOR`].

use std::collections::HashMap;
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::ray::model::{Machine, Overview, clean_name};
use nest_core::ray::mutate::{Coordinators, GRANT_TIMEOUT, GrantOutcome, RayAdmin};
use serde::Serialize;

use super::{MAX_ERROR_CHARS, MainView, check_device_key};
use crate::view::clean_capped;

/// How long a finished change's line stays on its device.
pub const NOTE_FOR: Duration = Duration::from_secs(60);

/// The confirm button's label (the action's own label may name a network).
pub const CONFIRM_BUTTON: &str = "Make coordinator";

/// One network on which this device can be made a coordinator, or waits to
/// be one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CoordinateView {
    /// The network as shown (what the page sends back).
    pub network: String,
    /// The button: "Make coordinator", or "Make coordinator of home" when
    /// the device has the action on several networks.
    pub label: String,
    /// The dialog's text ([`confirm_text`]).
    pub confirm: String,
    /// A grant waits for the device: "Waiting for phone to come online"
    /// (the page shows Cancel instead of the button).
    pub waiting: Option<String>,
    /// A change for this network runs: its line ("Making … a coordinator…",
    /// "Canceling…"); the buttons are disabled.
    pub busy: Option<String>,
}

/// The line a finished change leaves on its device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CoordinatorNote {
    pub text: String,
    /// Shown as an error.
    pub failed: bool,
}

/// The dialog's text: what the device can do from then on, and that it
/// cannot be undone (Rayfish has no way to take the key back).
pub fn confirm_text(device: &str, network: &str) -> String {
    format!("{device} will be able to add and remove devices on {network}. This cannot be undone.")
}

/// The line for a grant waiting for its device.
pub fn waiting_text(device: &str) -> String {
    format!("Waiting for {device} to come online")
}

/// Which change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Grant,
    Cancel,
}

/// A checked change: the reading's network and device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The network's name as Rayfish has it.
    pub network: String,
    /// The device's full endpoint id.
    pub key: String,
    /// The device's name, cleaned (for lines).
    pub name: String,
    /// The network as shown.
    pub shown: String,
}

/// The window's coordinator grants: which wait, the change running, the
/// lines finished changes left.
#[derive(Debug, Default)]
pub struct Grants {
    /// Full endpoint ids of devices whose grant waits, by network (Rayfish's
    /// name).
    waiting: HashMap<String, Vec<String>>,
    running: Option<(Target, Op)>,
    notes: HashMap<String, (CoordinatorNote, Instant)>,
}

/// The networks this computer coordinates in `o`.
fn coordinated(o: &Overview) -> impl Iterator<Item = &str> {
    o.networks
        .iter()
        .filter(|n| n.is_coordinator())
        .map(|n| n.name.as_str())
}

/// `m` holds the key of `network`.
fn holds_key(m: &Machine, network: &str) -> bool {
    m.networks
        .iter()
        .any(|n| n.name == network && n.is_coordinator)
}

impl Grants {
    pub fn new() -> Self {
        Self::default()
    }

    /// The networks whose waiting grants to read: those this computer
    /// coordinates.
    pub fn networks_to_read(o: Option<&Overview>) -> Vec<String> {
        o.map(|o| coordinated(o).map(str::to_owned).collect())
            .unwrap_or_default()
    }

    /// Rayfish's list of `network` was read: its waiting grants replace the
    /// ones known. A failed read changes nothing.
    pub fn read_finished(&mut self, network: &str, read: Result<Coordinators, NestError>) {
        if let Ok(list) = read {
            let ids = list
                .entries
                .iter()
                .filter(|e| e.waiting)
                .filter_map(|e| e.endpoint_id.clone())
                .collect();
            self.waiting.insert(network.to_owned(), ids);
        }
    }

    fn is_waiting(&self, network: &str, key: &str) -> bool {
        self.waiting
            .get(network)
            .is_some_and(|ids| ids.iter().any(|k| k == key))
    }

    /// Check what the page sent: `key` a device of the reading `o` (not
    /// this computer), `shown` the name of a network this computer
    /// coordinates and the device is on, where it does not hold the key.
    /// Errors are fixed texts (never the arguments).
    pub fn target(&self, o: Option<&Overview>, key: &str, shown: &str) -> Result<Target, String> {
        let key = check_device_key(key)?;
        let o =
            o.ok_or_else(|| "No reading of Rayfish's status; nothing was changed.".to_owned())?;
        if key == o.endpoint_id {
            return Err("This computer is a coordinator there already.".to_owned());
        }
        let m = o
            .machines
            .iter()
            .find(|m| m.endpoint_id == key)
            .ok_or_else(|| "That device is not in the list (any more).".to_owned())?;
        let named: Vec<&str> = coordinated(o).filter(|n| clean_name(n) == shown).collect();
        let [network] = named.as_slice() else {
            return Err("This computer does not coordinate that network (any more).".to_owned());
        };
        if !m.networks.iter().any(|n| n.name == *network) {
            return Err("That device is not on that network (any more).".to_owned());
        }
        if holds_key(m, network) {
            return Err("That device is a coordinator there already.".to_owned());
        }
        Ok(Target {
            network: (*network).to_owned(),
            key: m.endpoint_id.clone(),
            name: m.display_name(),
            shown: shown.to_owned(),
        })
    }

    /// Start `op` on `t`; refused while another change runs.
    pub fn start(&mut self, t: Target, op: Op) -> Result<(), String> {
        if self.running.is_some() {
            return Err(
                "Another coordinator change is running. Try again when it ends.".to_owned(),
            );
        }
        self.notes.remove(&t.key);
        self.running = Some((t, op));
        Ok(())
    }

    fn note(&mut self, t: &Target, text: String, failed: bool, now: Instant) {
        let note = CoordinatorNote {
            text: clean_capped(&text, MAX_ERROR_CHARS * 2),
            failed,
        };
        self.notes.insert(t.key.clone(), (note, now));
    }

    fn set_waiting(&mut self, t: &Target, waiting: bool) {
        let ids = self.waiting.entry(t.network.clone()).or_default();
        ids.retain(|k| k != &t.key);
        if waiting {
            ids.push(t.key.clone());
        }
    }

    /// The grant of `t` ended with `result`.
    pub fn grant_finished(
        &mut self,
        t: &Target,
        result: Result<GrantOutcome, NestError>,
        now: Instant,
    ) {
        self.running = None;
        let (name, net) = (&t.name, &t.shown);
        match result {
            Ok(GrantOutcome::Granted) => {
                self.set_waiting(t, false);
                self.note(
                    t,
                    format!("{name} is now a coordinator of {net}."),
                    false,
                    now,
                );
            }
            Ok(GrantOutcome::Queued) => self.set_waiting(t, true),
            Ok(GrantOutcome::Already) => {
                self.set_waiting(t, false);
                self.note(
                    t,
                    format!("{name} is a coordinator of {net} already."),
                    false,
                    now,
                );
            }
            Ok(GrantOutcome::Unpublished { reason }) => {
                self.set_waiting(t, false);
                self.note(
                    t,
                    format!(
                        "{name} has the key of {net}, but Rayfish could not record it: {reason}"
                    ),
                    true,
                    now,
                );
            }
            Ok(GrantOutcome::NotConfirmed) => self.note(
                t,
                format!(
                    "Not confirmed: Rayfish did not answer within {} s. {name} may have the key \
                     already; look again in a moment.",
                    GRANT_TIMEOUT.as_secs()
                ),
                true,
                now,
            ),
            Err(e) => self.note(
                t,
                format!("{name} was not made a coordinator: {e}"),
                true,
                now,
            ),
        }
    }

    /// The cancel of `t` ended with `result`.
    pub fn cancel_finished(&mut self, t: &Target, result: Result<String, NestError>, now: Instant) {
        self.running = None;
        let (name, net) = (&t.name, &t.shown);
        match result {
            Ok(_) => {
                self.set_waiting(t, false);
                self.note(
                    t,
                    format!("Canceled: {name} will not get the key of {net}."),
                    false,
                    now,
                );
            }
            Err(e) => {
                // Delivered meanwhile, or nothing waits: the list says.
                if matches!(e, NestError::NoMatch(_)) {
                    self.set_waiting(t, false);
                }
                self.note(t, format!("Not canceled: {e}"), true, now);
            }
        }
    }

    /// Fill each device's coordinator actions and line in `view` (built
    /// from the reading `o`) at `now`; drop lines older than [`NOTE_FOR`].
    pub fn apply(&mut self, view: &mut MainView, o: Option<&Overview>, now: Instant) {
        self.notes
            .retain(|_, (_, at)| now.saturating_duration_since(*at) < NOTE_FOR);
        let Some(o) = o else {
            return;
        };
        let mine: Vec<&str> = coordinated(o).collect();
        for d in view.groups.iter_mut().flat_map(|g| g.devices.iter_mut()) {
            d.coordinator_note = self.notes.get(&d.key).map(|(n, _)| n.clone());
            let Some(m) = o.machines.iter().find(|m| m.endpoint_id == d.key) else {
                continue;
            };
            let nets: Vec<&str> = mine
                .iter()
                .copied()
                .filter(|n| m.networks.iter().any(|x| x.name == *n) && !holds_key(m, n))
                .collect();
            let several = nets.len() > 1;
            d.coordinate = nets
                .into_iter()
                .map(|n| {
                    let shown = clean_name(n);
                    let busy = self.running.as_ref().and_then(|(t, op)| {
                        (t.key == d.key && t.network == n).then(|| match op {
                            Op::Grant => format!("Making {} a coordinator…", d.name),
                            Op::Cancel => "Canceling…".to_owned(),
                        })
                    });
                    CoordinateView {
                        label: if several {
                            format!("Make coordinator of {shown}")
                        } else {
                            CONFIRM_BUTTON.to_owned()
                        },
                        confirm: confirm_text(&d.name, &shown),
                        waiting: self.is_waiting(n, &d.key).then(|| waiting_text(&d.name)),
                        busy,
                        network: shown,
                    }
                })
                .collect();
        }
    }
}

/// Run `op` on `t` through `admin` (its own checks and time limits).
pub async fn run(admin: &RayAdmin, t: &Target, op: Op) -> Done {
    match op {
        Op::Grant => Done::Grant(admin.grant_coordinator(&t.network, &t.key).await),
        Op::Cancel => Done::Cancel(admin.cancel_grant(&t.network, &t.key).await),
    }
}

/// What [`run`] got back, for [`Grants::finished`].
#[derive(Debug)]
pub enum Done {
    Grant(Result<GrantOutcome, NestError>),
    Cancel(Result<String, NestError>),
}

impl Grants {
    /// [`Grants::grant_finished`] or [`Grants::cancel_finished`].
    pub fn finished(&mut self, t: &Target, done: Done, now: Instant) {
        match done {
            Done::Grant(r) => self.grant_finished(t, r, now),
            Done::Cancel(r) => self.cancel_finished(t, r, now),
        }
    }

    /// A change runs (the page's buttons wait).
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// The window closed: forget the lines (a running change still ends
    /// and reports into the next window).
    pub fn window_closed(&mut self) {
        self.notes.clear();
    }
}

#[cfg(test)]
mod tests;
