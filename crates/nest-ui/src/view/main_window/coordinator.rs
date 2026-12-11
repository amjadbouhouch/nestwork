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
//! The dialog names the device by its name on that network and its short id
//! (Rayfish makes look-alikes such as `laptop-1`), as the CLI does.
//!
//! A device that is offline gets the key when it comes online, while this
//! computer is on (the grant waits in this computer's Rayfish, and only it
//! delivers it): the page shows "Waiting for … to come online (keep this
//! Mac on)" with Cancel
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
use nest_core::ray::mutate::{
    Coordinators, GRANT_TIMEOUT, Grant, GrantOutcome, MAX_RAY_LABEL_LEN, RayAdmin,
};
use serde::Serialize;

use super::{MAX_ERROR_CHARS, MainView, check_device_key};
use crate::view::{Platform, clean_capped};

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
    /// A grant waits for the device: "Waiting for phone (a1b2c3d4e5) to come
    /// online (keep this Mac on)" (the page shows Cancel instead of the
    /// button).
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

/// The device as the dialog and the lines name it: its name on the network
/// and its short id, `laptop-1 (1a2b3c4d5e)` ([`Machine::name_on`]).
pub fn device_label(m: &Machine, network: &str) -> String {
    format!("{} ({})", m.name_on(network), m.short_id)
}

/// The dialog's text: which device ([`device_label`]), what it can do from
/// then on, and that it cannot be undone (Rayfish has no way to take the
/// key back).
pub fn confirm_text(device: &str, network: &str) -> String {
    format!("{device} will be able to add and remove devices on {network}. This cannot be undone.")
}

/// The line for a grant waiting for its device: it arrives only while this
/// computer is on (the grant waits in its Rayfish).
pub fn waiting_text(device: &str, platform: Platform) -> String {
    format!(
        "Waiting for {device} to come online (keep {} on)",
        platform.this_device_lower()
    )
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
    /// The device for lines: [`device_label`] on [`Target::network`].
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

/// The refusal for a network this computer does not coordinate (or no
/// network of this reading at all).
const NOT_COORDINATED: &str = "This computer does not coordinate that network (any more).";

/// The networks this computer coordinates in `o`.
fn coordinated(o: &Overview) -> impl Iterator<Item = &str> {
    o.networks
        .iter()
        .filter(|n| n.is_coordinator())
        .map(|n| n.name.as_str())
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
    /// ones known. A failed read, or one whose waiting grants could not be
    /// read (`Coordinators::waiting_unknown`), changes nothing.
    pub fn read_finished(&mut self, network: &str, read: Result<Coordinators, NestError>) {
        if let Ok(list) = read.as_ref()
            && list.waiting_unknown.is_none()
        {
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
    /// Errors are fixed texts (never the arguments). A network name longer
    /// than Rayfish allows (63, `MAX_RAY_LABEL_LEN`, rf:src/hostname.rs:116-118;
    /// shown uncut, as `clean_name` keeps 63 characters) is refused first.
    pub fn target(&self, o: Option<&Overview>, key: &str, shown: &str) -> Result<Target, String> {
        if shown.len() > MAX_RAY_LABEL_LEN {
            return Err(NOT_COORDINATED.to_owned());
        }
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
            return Err(NOT_COORDINATED.to_owned());
        };
        if !m.networks.iter().any(|n| n.name == *network) {
            return Err("That device is not on that network (any more).".to_owned());
        }
        if m.coordinates(network) {
            return Err("That device is a coordinator there already.".to_owned());
        }
        Ok(Target {
            network: (*network).to_owned(),
            key: m.endpoint_id.clone(),
            name: device_label(m, network),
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
    pub fn grant_finished(&mut self, t: &Target, result: Result<Grant, NestError>, now: Instant) {
        self.running = None;
        let (name, net) = (&t.name, &t.shown);
        match result.map(|g| g.outcome) {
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
                        "{name} has the key of {net}; Rayfish has not finished updating the \
                         network yet (it tries again): {reason}"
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
    /// from the reading `o` for `platform`) at `now`; drop lines older than
    /// [`NOTE_FOR`].
    pub fn apply(
        &mut self,
        view: &mut MainView,
        o: Option<&Overview>,
        platform: Platform,
        now: Instant,
    ) {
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
                .filter(|n| m.networks.iter().any(|x| x.name == *n) && !m.coordinates(n))
                .collect();
            let several = nets.len() > 1;
            d.coordinate = nets
                .into_iter()
                .map(|n| {
                    let shown = clean_name(n);
                    let label = device_label(m, n);
                    let busy = self.running.as_ref().and_then(|(t, op)| {
                        (t.key == d.key && t.network == n).then(|| match op {
                            Op::Grant => format!("Making {label} a coordinator…"),
                            Op::Cancel => "Canceling…".to_owned(),
                        })
                    });
                    CoordinateView {
                        label: if several {
                            format!("Make coordinator of {shown}")
                        } else {
                            CONFIRM_BUTTON.to_owned()
                        },
                        confirm: confirm_text(&label, &shown),
                        waiting: self
                            .is_waiting(n, &d.key)
                            .then(|| waiting_text(&label, platform)),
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
    Grant(Result<Grant, NestError>),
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
