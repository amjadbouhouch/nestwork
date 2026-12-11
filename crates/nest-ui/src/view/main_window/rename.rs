//! Rename this device from the main window (slice R-1). nest-app's
//! `main_rename_preview` and `main_rename` commands are glue over this.
//!
//! The page sends the text the person typed and nothing else; Rust folds
//! it (`fold_hostname`: `Laptop Pro` → `laptop-pro`) for the line under the
//! field ([`preview`]) and again before anything is sent ([`run`]), which
//! renames this computer on every network it is on
//! (`RayAdmin::rename_self`: one `SetHostname` per network whose name
//! differs). Only this computer can be renamed: the page never names a
//! device, and the view offers Rename on this computer's row only
//! ([`super::DeviceView::rename`]).
//!
//! Until the next reading shows the new name (the engine reads Rayfish every
//! few seconds), [`Renames`] makes the view show it at once, for at most
//! [`SHOW_FOR`]; a name Rayfish changed later (a coordinator's clash suffix)
//! shows as Rayfish reports it. The view is rebuilt from the reading with
//! the new name in it, so the `.ray` name follows the same rule as always
//! (shown only when no other device on that network has the name). A name
//! Rayfish did not confirm in time shows no `.ray` name meanwhile.

use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::ray::model::{Overview, clean_name, is_unsafe_char};
use nest_core::ray::mutate::{
    RENAME_TIMEOUT, RayAdmin, RenameLine, RenameResult, fold_hostname, is_placeholder_hostname,
};
use serde::Serialize;

use super::{MAX_ERROR_CHARS, MainView};
use crate::view::{DnsNames, Platform, clean_capped};

/// Longest text the page may send, in bytes (a name is at most 63). The
/// page's field has the same number as its `maxLength` (main.js
/// `startRename`), which counts UTF-16 units: the same for ASCII text;
/// non-ASCII text longer than this in bytes gets [`TOO_LONG`].
pub const MAX_TYPED_LEN: usize = 256;

/// What [`preview`] and [`run`] say when the text is over [`MAX_TYPED_LEN`].
pub const TOO_LONG: &str = "That name is too long.";

/// How long the view shows a new name the reading does not show yet.
pub const SHOW_FOR: Duration = Duration::from_secs(15);

/// The line under the name field while the person types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RenamePreview {
    /// `Saved as laptop-pro` when the saved name differs from the text, or
    /// why there is no name; None when the text is the name.
    pub note: Option<String>,
    /// Save can be clicked: something usable is left after folding.
    pub can_save: bool,
}

/// What [`preview`] says when nothing usable is left.
pub const NO_NAME: &str = "Use letters a-z or digits.";

/// What [`preview`] and [`run`] say for one of Rayfish's placeholder names
/// (`localhost`, `unknown`, `android`; orchestrator decision R-1).
pub fn not_allowed(name: &str) -> String {
    format!("{name} cannot be used. Pick another name.")
}

/// The text the page sent, checked: at most [`MAX_TYPED_LEN`] bytes.
/// Control and invisible characters are dropped by the fold, not refused.
fn check_typed(typed: &str) -> Result<&str, String> {
    if typed.len() > MAX_TYPED_LEN {
        return Err(TOO_LONG.to_owned());
    }
    Ok(typed)
}

/// The line under the field for `typed`.
pub fn preview(typed: &str) -> RenamePreview {
    let typed = match check_typed(typed) {
        Ok(t) => t,
        Err(note) => {
            return RenamePreview {
                note: Some(note),
                can_save: false,
            };
        }
    };
    let name = fold_hostname(typed);
    if name.is_empty() {
        let blank = typed
            .chars()
            .all(|c| c.is_whitespace() || is_unsafe_char(c));
        return RenamePreview {
            note: (!blank).then(|| NO_NAME.to_owned()),
            can_save: false,
        };
    }
    if is_placeholder_hostname(&name) {
        return RenamePreview {
            note: Some(not_allowed(&name)),
            can_save: false,
        };
    }
    RenamePreview {
        note: (name != typed).then(|| format!("Saved as {name}")),
        can_save: true,
    }
}

/// The reply to Save: one short line for the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RenameView {
    pub message: String,
    /// Some network kept its old name (shown as an error).
    pub failed: bool,
}

/// One short line for the result of a rename to `name` (`platform`: which
/// computer this is).
pub fn rename_view(platform: Platform, name: &str, lines: &[RenameLine]) -> RenameView {
    let this = platform.this_device();
    let renamed: Vec<(&str, &str)> = lines
        .iter()
        .filter_map(|l| match &l.result {
            RenameResult::Renamed { name } => Some((l.network.as_str(), name.as_str())),
            _ => None,
        })
        .collect();
    let others: Vec<&RenameLine> = lines
        .iter()
        .filter(|l| {
            !matches!(
                l.result,
                RenameResult::Unchanged | RenameResult::Renamed { .. }
            )
        })
        .collect();
    if others.is_empty() && renamed.is_empty() {
        return RenameView {
            message: format!("{this} is already named {name}."),
            failed: false,
        };
    }
    let mut parts = Vec::new();
    if !renamed.is_empty() {
        parts.push(if others.is_empty() {
            format!("Renamed to {name}.")
        } else {
            let nets: Vec<String> = renamed.iter().map(|(n, _)| format!("“{n}”")).collect();
            format!("Renamed to {name} on {}.", nets.join(", "))
        });
    }
    // A coordinator gave another name (a clash): say where and why.
    parts.extend(renamed.iter().filter(|(_, applied)| *applied != name).map(
        |(network, applied)| {
            format!("On “{network}” it is {applied}: another device there is named {name}.")
        },
    ));
    for l in &others {
        let network = &l.network;
        let old = l.old.as_deref().unwrap_or("its old name");
        parts.push(match &l.result {
            RenameResult::NotConfirmed => format!(
                "On “{network}” the new name is not confirmed yet: Rayfish did not answer \
                 within {} s. Look again in a moment.",
                RENAME_TIMEOUT.as_secs()
            ),
            RenameResult::NotTried => {
                format!("“{network}” kept {old}: not tried, Rayfish stopped answering.")
            }
            RenameResult::Failed { reason } => format!("“{network}” kept {old}: {reason}"),
            RenameResult::Unchanged | RenameResult::Renamed { .. } => continue,
        });
    }
    RenameView {
        message: clean_capped(&parts.join(" "), MAX_ERROR_CHARS * 2),
        failed: !others.is_empty(),
    }
}

/// One line for an error that stopped the rename before any network was
/// renamed (Rayfish not running, no operator rights, …).
pub fn rename_error(e: &NestError) -> String {
    clean_capped(
        &format!("The name was not changed: {e}"),
        MAX_ERROR_CHARS * 2,
    )
}

/// What [`run`] did: the reply for the page, and the name and lines for
/// [`Renames::done`].
#[derive(Debug)]
pub struct RenameDone {
    pub view: RenameView,
    /// The folded name that was sent.
    pub name: String,
    pub lines: Vec<RenameLine>,
}

/// Fold `typed` and rename this computer on every network it is on. The
/// error is one line for the page.
pub async fn run(admin: &RayAdmin, platform: Platform, typed: &str) -> Result<RenameDone, String> {
    let name = fold_hostname(check_typed(typed)?);
    if name.is_empty() {
        return Err(NO_NAME.to_owned());
    }
    if is_placeholder_hostname(&name) {
        return Err(not_allowed(&name));
    }
    let lines = admin
        .rename_self(&name, None)
        .await
        .map_err(|e| rename_error(&e))?;
    Ok(RenameDone {
        view: rename_view(platform, &name, &lines),
        name,
        lines,
    })
}

/// New names this computer got that the reading may not show yet.
#[derive(Debug, Default)]
pub struct Renames {
    shown: Option<Shown>,
}

#[derive(Debug)]
struct Shown {
    networks: Vec<NewName>,
    since: Instant,
}

/// The new name on one network.
#[derive(Debug)]
struct NewName {
    network: String,
    /// The name the reading had before.
    old: Option<String>,
    /// The name Rayfish applied, or the one asked for when not confirmed.
    new: String,
    /// Rayfish answered ([`RenameResult::Renamed`]); else it did not answer
    /// in time ([`RenameResult::NotConfirmed`]).
    confirmed: bool,
}

impl Renames {
    /// A rename to `name` ended at `now` with `lines`: show the networks it
    /// renamed, or may have renamed.
    pub fn done(&mut self, name: &str, lines: &[RenameLine], now: Instant) {
        let networks: Vec<NewName> = lines
            .iter()
            .filter_map(|l| {
                let (new, confirmed) = match &l.result {
                    RenameResult::Renamed { name } => (name.clone(), true),
                    RenameResult::NotConfirmed => (name.to_owned(), false),
                    _ => return None,
                };
                Some(NewName {
                    network: l.network.clone(),
                    old: l.old.clone(),
                    new,
                    confirmed,
                })
            })
            .collect();
        self.shown = (!networks.is_empty()).then_some(Shown {
            networks,
            since: now,
        });
    }

    /// Show the new names in `view` (built from the reading `o` for
    /// `platform`) where the reading still has the old one: this computer's
    /// entry is rebuilt from the reading with the new names in it. A name
    /// not confirmed shows without a `.ray` name. Forget them once the
    /// reading has none of the old names or after [`SHOW_FOR`].
    pub fn apply(
        &mut self,
        view: &mut MainView,
        o: Option<&Overview>,
        platform: Platform,
        now: Instant,
    ) {
        let Some(shown) = &self.shown else {
            return;
        };
        let Some(o) = o else {
            return;
        };
        // The networks whose reading still shows the old name.
        let stale: Vec<&NewName> = shown
            .networks
            .iter()
            .filter(|s| {
                o.networks.iter().any(|n| {
                    clean_name(&n.name) == s.network
                        && n.my_hostname.as_deref().map(clean_name) == s.old
                })
            })
            .collect();
        if stale.is_empty() || now.saturating_duration_since(shown.since) >= SHOW_FOR {
            self.shown = None;
            return;
        }
        if view.this_device.is_none() {
            return;
        }
        let mut patched = o.clone();
        for n in &mut patched.networks {
            if let Some(s) = stale.iter().find(|s| clean_name(&n.name) == s.network) {
                n.my_hostname = Some(s.new.clone());
            }
        }
        let mut d = super::this_device(&patched, &DnsNames::of(&patched), platform);
        for a in &mut d.addresses {
            if stale.iter().any(|s| !s.confirmed && s.network == a.network) {
                a.ray_name = None;
            }
        }
        d.ray_name = d.addresses.first().and_then(|a| a.ray_name.clone());
        d.search = super::search_text(&d.name, &d.short_id, &d.addresses);
        view.this_device = Some(d);
    }
}

#[cfg(test)]
mod tests;
