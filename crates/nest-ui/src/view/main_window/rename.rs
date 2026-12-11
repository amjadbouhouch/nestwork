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
//! shows as Rayfish reports it.

use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::ray::model::{Overview, clean_name, is_unsafe_char};
use nest_core::ray::mutate::{RayAdmin, RenameLine, RenameResult, fold_hostname};
use serde::Serialize;

use super::{MAX_ERROR_CHARS, MainView};
use crate::view::{Platform, clean_capped};

/// Longest text the page may send, in bytes (a name is at most 63).
pub const MAX_TYPED_LEN: usize = 256;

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

/// The text the page sent, checked: at most [`MAX_TYPED_LEN`] bytes.
/// Control and invisible characters are dropped by the fold, not refused.
fn check_typed(typed: &str) -> Result<&str, String> {
    if typed.len() > MAX_TYPED_LEN {
        return Err("That name is too long.".to_owned());
    }
    Ok(typed)
}

/// The line under the field for `typed`.
pub fn preview(typed: &str) -> RenamePreview {
    let Ok(typed) = check_typed(typed) else {
        return RenamePreview {
            note: Some("That name is too long.".to_owned()),
            can_save: false,
        };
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
    let failed: Vec<&RenameLine> = lines
        .iter()
        .filter(|l| matches!(l.result, RenameResult::Failed { .. }))
        .collect();
    let renamed: Vec<(&str, &str)> = lines
        .iter()
        .filter_map(|l| match &l.result {
            RenameResult::Renamed { name, .. } => Some((l.network.as_str(), name.as_str())),
            _ => None,
        })
        .collect();
    if failed.is_empty() && renamed.is_empty() {
        return RenameView {
            message: format!("{this} is already named {name}."),
            failed: false,
        };
    }
    let mut parts = Vec::new();
    // A coordinator gave another name (a clash): say where and why.
    let clashes: Vec<String> = renamed
        .iter()
        .filter(|(_, applied)| *applied != name)
        .map(|(network, applied)| {
            format!("On “{network}” it is {applied}: another device there is named {name}.")
        })
        .collect();
    if !renamed.is_empty() {
        parts.push(if failed.is_empty() {
            format!("Renamed to {name}.")
        } else {
            let nets: Vec<String> = renamed.iter().map(|(n, _)| format!("“{n}”")).collect();
            format!("Renamed to {name} on {}.", nets.join(", "))
        });
    }
    parts.extend(clashes);
    for l in &failed {
        if let RenameResult::Failed { reason } = &l.result {
            let old = l.old.as_deref().unwrap_or("its old name");
            parts.push(format!("“{}” kept {old}: {reason}", l.network));
        }
    }
    RenameView {
        message: clean_capped(&parts.join(" "), MAX_ERROR_CHARS * 2),
        failed: !failed.is_empty(),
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

/// Fold `typed` and rename this computer on every network it is on. The
/// error is one line for the page.
pub async fn run(
    admin: &RayAdmin,
    platform: Platform,
    typed: &str,
) -> Result<(RenameView, Vec<RenameLine>), String> {
    let name = fold_hostname(check_typed(typed)?);
    if name.is_empty() {
        return Err(NO_NAME.to_owned());
    }
    let lines = admin
        .rename_self(&name, None)
        .await
        .map_err(|e| rename_error(&e))?;
    Ok((rename_view(platform, &name, &lines), lines))
}

/// New names this computer got that the reading may not show yet.
#[derive(Debug, Default)]
pub struct Renames {
    shown: Option<Shown>,
}

#[derive(Debug)]
struct Shown {
    /// (network, old name, new name) of each network renamed.
    networks: Vec<(String, Option<String>, String)>,
    since: Instant,
}

impl Renames {
    pub fn new() -> Self {
        Self::default()
    }

    /// A rename ended at `now` with `lines`: show the networks it renamed.
    pub fn done(&mut self, lines: &[RenameLine], now: Instant) {
        let networks: Vec<_> = lines
            .iter()
            .filter_map(|l| match &l.result {
                RenameResult::Renamed { name, .. } => {
                    Some((l.network.clone(), l.old.clone(), name.clone()))
                }
                _ => None,
            })
            .collect();
        self.shown = (!networks.is_empty()).then_some(Shown {
            networks,
            since: now,
        });
    }

    /// Show the new names in `view` (built from the reading `o`) where the
    /// reading still has the old one; forget them once it has none of them
    /// or after [`SHOW_FOR`].
    pub fn apply(&mut self, view: &mut MainView, o: Option<&Overview>, now: Instant) {
        let Some(shown) = &self.shown else {
            return;
        };
        let Some(o) = o else {
            return;
        };
        // The networks whose reading still shows the old name.
        let stale: Vec<&(String, Option<String>, String)> = shown
            .networks
            .iter()
            .filter(|(network, old, _)| {
                o.networks.iter().any(|n| {
                    clean_name(&n.name) == *network
                        && n.my_hostname.as_deref().map(clean_name) == *old
                })
            })
            .collect();
        if stale.is_empty() || now.saturating_duration_since(shown.since) >= SHOW_FOR {
            self.shown = None;
            return;
        }
        let Some(d) = view.this_device.as_mut() else {
            return;
        };
        for a in &mut d.addresses {
            if let Some((_, _, new)) = stale.iter().find(|(n, _, _)| *n == a.network)
                && a.ray_name.is_some()
            {
                a.ray_name = Some(format!("{new}.{}.ray", a.network));
            }
        }
        // The name the list shows is the first network's.
        let first = o.networks.first().map(|n| clean_name(&n.name));
        if let Some((_, _, new)) = stale.iter().find(|(n, _, _)| Some(n) == first.as_ref()) {
            d.name = new.clone();
            d.rename = Some(new.clone());
        }
        d.ray_name = d.addresses.first().and_then(|a| a.ray_name.clone());
        d.search = super::search_text(&d.name, &d.short_id, &d.addresses);
    }
}

#[cfg(test)]
mod tests;
