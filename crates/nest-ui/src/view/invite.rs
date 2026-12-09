//! Invite logic of the main window's Add a device page (S-M7's invite
//! window; on that page since M-R4): which networks may invite, the page's
//! argument checks, invite list rows, and the one invite code the page
//! shows ([`Session`]). nest-app's `commands/invite.rs` only wires these to
//! Tauri and Rayfish.
//!
//! The invite code is a secret (plan §2.5): it lives in [`Session`] (redacted
//! `Debug`, no `Display`, no `Serialize`) from the click that created it
//! until the page is left, the window closes, a new code is made or the
//! invite is revoked. Only [`CreatedView`] carries it, and only as the reply
//! to the page's own Create call. Errors shown to the page go through [`clean_error`], which drops
//! the code if any text ever contained it.
//!
//! Network names and statuses come from Rayfish and pass through
//! `clean_name`; the page inserts every string with `textContent`.
//! A non-coordinator network names its coordinators by Rayfish short id
//! only (never by a peer-chosen hostname).

use std::fmt;
use std::time::Duration;

use nest_core::ray::model::{Overview, clean_message, clean_name, is_unsafe_char};
use nest_core::ray::mutate::{InviteEntry, InviteOptions, RevokeOutcome, check_ray_label};
use serde::Serialize;

mod service;
pub use service::{InviteService, WRONG_WINDOW};

/// The label of the window whose Add a device page holds the invite flow
/// (the main window, M-R4); every invite command refuses other windows.
pub const WINDOW_LABEL: &str = super::main_window::WINDOW_LABEL;

/// Lifetime of an invite made here: single use, 24 h (plan §10 Q7).
pub const INVITE_EXPIRY: Duration = Duration::from_secs(24 * 3_600);

/// Longest network name, hostname or invite id accepted from the page, in
/// bytes. Rayfish labels are at most 63 bytes and invite ids are 8 hex
/// characters (rf:src/invite.rs:47-48, 76).
pub const MAX_ARG_LEN: usize = 64;

/// Most invites listed (newest first).
pub const MAX_ROWS: usize = 50;

/// Longest error line shown on the page.
pub const MAX_ERROR_CHARS: usize = 300;

/// What replaces an invite code that turns up in an error text.
const CODE_REDACTED: &str = "[invite code]";

// ---------------------------------------------------------------------------
// Networks
// ---------------------------------------------------------------------------

/// One active network of this computer. The page's picker lists the ones
/// it coordinates; the others show their `note`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NetworkChoice {
    /// The network's name (cleaned).
    pub name: String,
    /// This computer holds the network key: it can mint invites.
    pub coordinator: bool,
    /// Short ids of the coordinators this computer can see (only when
    /// `coordinator` is false), for "ask a coordinator".
    pub coordinators: Vec<String>,
    /// Why no invite can be made here ([`not_coordinator_message`]); only
    /// when `coordinator` is false.
    pub note: Option<String>,
}

/// Every active network, coordinator networks first, each in name order
/// (`platform`: which computer this is, for the notes).
pub fn network_choices(o: &Overview, platform: super::Platform) -> Vec<NetworkChoice> {
    let mut out: Vec<NetworkChoice> = o
        .networks
        .iter()
        .map(|n| {
            let coordinator = n.is_coordinator();
            let mut coordinators: Vec<String> = if coordinator {
                Vec::new()
            } else {
                o.machines
                    .iter()
                    .filter(|m| {
                        m.networks
                            .iter()
                            .any(|mn| mn.name == n.name && mn.is_coordinator)
                    })
                    .map(|m| clean_name(&m.short_id))
                    .collect()
            };
            coordinators.sort();
            coordinators.dedup();
            let mut choice = NetworkChoice {
                name: clean_name(&n.name),
                coordinator,
                coordinators,
                note: None,
            };
            if !coordinator {
                choice.note = Some(not_coordinator_message(&choice, platform));
            }
            choice
        })
        .collect();
    out.sort_by(|a, b| b.coordinator.cmp(&a.coordinator).then(a.name.cmp(&b.name)));
    out
}

/// Why a Create was refused before anything was sent (`platform`: which
/// computer this is, [`super::Platform::current`] in the app).
pub fn not_coordinator_message(choice: &NetworkChoice, platform: super::Platform) -> String {
    let this = platform.this_device();
    if choice.coordinators.is_empty() {
        format!(
            "{this} is not a coordinator of “{}”; ask a coordinator for an invite.",
            choice.name
        )
    } else {
        format!(
            "{this} is not a coordinator of “{}”; ask a coordinator ({}) for an invite.",
            choice.name,
            choice.coordinators.join(", ")
        )
    }
}

// ---------------------------------------------------------------------------
// Arguments from the page
// ---------------------------------------------------------------------------

/// A string argument from the page: at most [`MAX_ARG_LEN`] bytes, no
/// control or invisible characters. The value is never echoed.
pub fn check_arg<'a>(what: &str, s: &'a str) -> Result<&'a str, String> {
    if s.len() > MAX_ARG_LEN {
        return Err(format!("The {what} is too long."));
    }
    if s.chars().any(is_unsafe_char) {
        return Err(format!(
            "The {what} contains control or invisible characters."
        ));
    }
    Ok(s)
}

/// The network argument: checked, and one of `choices`.
pub fn pick_network<'a>(
    choices: &'a [NetworkChoice],
    network: &str,
    platform: super::Platform,
) -> Result<&'a NetworkChoice, String> {
    let network = check_arg("network name", network)?;
    choices.iter().find(|c| c.name == network).ok_or_else(|| {
        format!(
            "That network is not active on {} (any more).",
            platform.this_device_lower()
        )
    })
}

/// Options for a Create: single use, [`INVITE_EXPIRY`], and the optional
/// hostname for the new device (trimmed; empty = none), checked with
/// Rayfish's own label rule.
pub fn create_options(hostname: Option<&str>) -> Result<InviteOptions, String> {
    let hostname = match hostname.map(str::trim) {
        None | Some("") => None,
        Some(h) => {
            check_arg("hostname", h)?;
            check_ray_label("hostname", h).map_err(|e| clean_message(&e.to_string()))?;
            Some(h.to_owned())
        }
    };
    Ok(InviteOptions {
        expires: Some(INVITE_EXPIRY),
        hostname,
        reusable: false,
    })
}

/// An invite id from the page: hex, as `invite_list` reported it.
pub fn check_invite_id(id: &str) -> Result<&str, String> {
    let id = check_arg("invite id", id)?;
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("That is not an invite id.".into());
    }
    Ok(id)
}

// ---------------------------------------------------------------------------
// The shown invite
// ---------------------------------------------------------------------------

/// The reply to Create: the only value that carries the code to the page.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct CreatedView {
    pub network: String,
    pub id: String,
    pub code: String,
    /// "24 hours", for "Expires in …".
    pub expires: String,
    pub hostname: Option<String>,
}

impl fmt::Debug for CreatedView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedView")
            .field("network", &self.network)
            .field("id", &self.id)
            .field("code", &"[redacted]")
            .field("expires", &self.expires)
            .field("hostname", &self.hostname)
            .finish()
    }
}

/// Proof that a Create started while the page had a given generation;
/// [`Session::store`] keeps the code only if the page is still the one shown
/// then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket(u64);

/// The Add a device page's secret state: at most one code, while the page
/// is shown. Leaving the page (or the window closing) starts a new
/// generation and forgets the code; a Create that finishes for an older
/// generation is not stored. "Open" below means: the page is shown.
#[derive(Default)]
pub struct Session {
    generation: u64,
    open: bool,
    shown: Option<Shown>,
}

struct Shown {
    network: String,
    id: String,
    code: String,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("generation", &self.generation)
            .field("open", &self.open)
            .field("shown", &self.shown.as_ref().map(|s| &s.id))
            .finish()
    }
}

impl Session {
    pub fn new() -> Self {
        Self::default()
    }

    /// The page was shown (again): nothing shown yet.
    pub fn opened(&mut self) {
        self.generation += 1;
        self.open = true;
        self.shown = None;
    }

    /// The page was left or its window destroyed: forget the code.
    pub fn closed(&mut self) {
        self.generation += 1;
        self.open = false;
        self.shown = None;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Start a Create for the page shown now (`None` when it is not).
    pub fn ticket(&self) -> Option<Ticket> {
        self.open.then_some(Ticket(self.generation))
    }

    /// Whether `ticket`'s page is still the one shown.
    pub fn current(&self, ticket: Ticket) -> bool {
        self.open && ticket.0 == self.generation
    }

    /// Keep `code` for the page of `ticket` (it replaces the code shown
    /// before). `false` (nothing kept) when that page was left since.
    pub fn store(&mut self, ticket: Ticket, network: &str, id: &str, code: String) -> bool {
        if !self.current(ticket) {
            return false;
        }
        self.shown = Some(Shown {
            network: network.to_owned(),
            id: id.to_owned(),
            code,
        });
        true
    }

    /// The code shown now, if any.
    pub fn code(&self) -> Option<&str> {
        self.shown.as_ref().map(|s| s.code.as_str())
    }

    /// The (network, id) of the invite shown now.
    pub fn shown_invite(&self) -> Option<(&str, &str)> {
        self.shown
            .as_ref()
            .map(|s| (s.network.as_str(), s.id.as_str()))
    }

    /// Forget the code if it belongs to invite `id` on `network` (it was
    /// revoked).
    pub fn forget(&mut self, network: &str, id: &str) {
        if self.shown_invite() == Some((network, id)) {
            self.shown = None;
        }
    }
}

// ---------------------------------------------------------------------------
// Invite list
// ---------------------------------------------------------------------------

/// One row of the page's invite list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InviteRow {
    pub id: String,
    /// "Not used yet", "Used", "Expired", "Revoked", "Refused: …".
    pub status: String,
    /// "expires in 23 hours", "used by a1b2c3d4e5", … (may be empty).
    pub detail: String,
    pub hostname: Option<String>,
    /// A Revoke button makes sense (unused, not expired).
    pub revocable: bool,
    /// The invite whose code the page shows now.
    pub current: bool,
}

/// Rows for the single-use invites of `entries` (reusable keys are not part
/// of this page, v1), newest first, at most [`MAX_ROWS`]. `now` is Unix
/// seconds; `current` is the id of the invite whose code is shown.
pub fn invite_rows(entries: &[InviteEntry], now: u64, current: Option<&str>) -> Vec<InviteRow> {
    let mut list: Vec<&InviteEntry> = entries.iter().filter(|e| !e.reusable).collect();
    list.sort_by(|a, b| b.created.cmp(&a.created).then(a.id.cmp(&b.id)));
    list.into_iter()
        .take(MAX_ROWS)
        .map(|e| row(e, now, current))
        .collect()
}

fn row(e: &InviteEntry, now: u64, current: Option<&str>) -> InviteRow {
    let unused_until = |label: String| {
        if now >= e.expires {
            ("Expired".to_owned(), String::new(), false)
        } else {
            (label, format!("expires in {}", span(e.expires - now)), true)
        }
    };
    // Statuses as Rayfish lists them (rf:src/invite.rs:476-500).
    let (status, detail, revocable) = match e.status.as_str() {
        "pending" => unused_until("Not used yet".to_owned()),
        "redeemed" => (
            "Used".to_owned(),
            e.redeemer
                .as_deref()
                .map(|r| format!("by {}", clean_name(r)))
                .unwrap_or_default(),
            false,
        ),
        "revoked" => ("Revoked".to_owned(), String::new(), false),
        "expired" => ("Expired".to_owned(), String::new(), false),
        s => match s.strip_prefix("refused: ") {
            // Still pending in Rayfish's ledger: revocable.
            Some(reason) => unused_until(format!("Refused: {}", clean_name(reason))),
            None => (clean_name(s), String::new(), false),
        },
    };
    InviteRow {
        id: clean_name(&e.id),
        status,
        detail,
        hostname: e.hostname.as_deref().map(clean_name),
        revocable,
        current: current == Some(e.id.as_str()),
    }
}

/// A duration in whole units for people: "45 minutes", "23 hours", "6 days".
pub fn span(secs: u64) -> String {
    let (n, unit) = if secs < 3_600 {
        (secs.div_ceil(60).max(1), "minute")
    } else if secs < 2 * 86_400 {
        (secs / 3_600, "hour")
    } else {
        (secs / 86_400, "day")
    };
    if n == 1 {
        format!("1 {unit}")
    } else {
        format!("{n} {unit}s")
    }
}

/// The reply to Revoke.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RevokeView {
    pub id: String,
    /// One line for the page.
    pub message: String,
}

impl RevokeView {
    pub fn of(outcome: &RevokeOutcome) -> Self {
        match outcome {
            RevokeOutcome::Revoked { id, .. } => Self {
                id: clean_name(id),
                message: "Invite revoked; its code no longer works.".into(),
            },
            RevokeOutcome::AlreadyRevoked { id } => Self {
                id: clean_name(id),
                message: "That invite was already revoked.".into(),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// One clean line for the page: control characters replaced, capped at
/// [`MAX_ERROR_CHARS`], and `secret` (the shown code) replaced if it is in
/// the text at all.
pub fn clean_error(msg: &str, secret: Option<&str>) -> String {
    // Replace before cleaning: a cut made by the cleaner could leave part
    // of the code behind.
    let mut line = match secret.filter(|c| !c.is_empty()) {
        Some(code) => clean_message(&msg.replace(code, CODE_REDACTED)),
        None => clean_message(msg),
    };
    if line.chars().count() > MAX_ERROR_CHARS {
        line = line.chars().take(MAX_ERROR_CHARS).collect();
        line.push('…');
    }
    line
}

// Unix only until the Windows app slices (plan-xplat X-WA*): these tests use
// the fake Rayfish daemon (a Unix socket) or macOS paths and tools.
#[cfg(all(test, unix))]
mod tests;
