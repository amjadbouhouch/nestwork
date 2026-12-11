//! `nestwork rename`: this machine's name on its networks. Slice R-1
//! (orchestrator decision R-1 added the command).
//!
//! The name is folded first (`fold_hostname`: `Laptop Pro` → `laptop-pro`),
//! then `RayAdmin::rename_self` sends one `SetHostname` per network (only
//! where the name differs). One line per network: `old -> new`, `unchanged`,
//! why it kept its old name (refused, not started by Rayfish yet, or not
//! tried after a timeout), or `not confirmed` (no answer in time). Exit 0
//! when every network has the new name (or had it already), 1 when one kept
//! its old name or is not confirmed, 2 for a name with nothing usable in it
//! or one of Rayfish's placeholder names, 3 when Rayfish is not running.

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::NestError;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{
    RENAME_TIMEOUT, RayAdmin, RenameLine, RenameResult, fold_hostname, is_placeholder_hostname,
};

/// Change this machine's name on its networks
///
/// NAME becomes a name Rayfish takes: lowercase letters a-z, digits and
/// '-'. Spaces, '_' and '.' become '-', other characters are dropped, and
/// it is cut to 63 characters ("Laptop Pro" becomes laptop-pro);
/// localhost, unknown and android are not allowed. The name also changes this machine's address, <name>.<network>.ray. Every network
/// this machine is on gets it, or only --network. On a network this machine
/// coordinates, a name another device has gets a number (laptop-1); on the
/// others, the coordinator may still change it. Needs operator rights on
/// the Rayfish daemon (`sudo ray set-operator $USER` once per machine).
#[derive(Debug, clap::Args)]
pub struct Args {
    /// The new name, e.g. laptop or "Laptop Pro"
    pub name: String,
    /// Only this network (as `nestwork status` names it)
    #[arg(long)]
    pub network: Option<String>,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let name = checked_name(&args.name)?;
    let admin = RayAdmin::from_env();
    let lines = admin.rename_self(&name, args.network.as_deref()).await?;
    let (stdout, error) = render(&args.name, &name, &lines);
    print!("{stdout}");
    match error {
        None => Ok(ExitCode::SUCCESS),
        Some(e) => Err(anyhow::anyhow!(e)),
    }
}

/// The folded name, or a usage error when nothing usable is left or it is
/// one of Rayfish's placeholder names (`localhost`, `unknown`, `android`).
pub fn checked_name(typed: &str) -> Result<String, NestError> {
    let name = fold_hostname(typed);
    if name.is_empty() {
        return Err(NestError::Usage(format!(
            "{:?} has no letters a-z or digits, so it cannot be a name; nothing was changed",
            clean_name(typed)
        )));
    }
    if is_placeholder_hostname(&name) {
        return Err(NestError::Usage(format!(
            "{name:?} cannot be a name: Rayfish keeps it for devices that have none; \
             nothing was changed"
        )));
    }
    Ok(name)
}

/// What `rename` prints, and the error line when a network kept its old
/// name. Every name shown went through `clean_name` (Rayfish's) or is the
/// folded name (a valid label).
pub fn render(typed: &str, name: &str, lines: &[RenameLine]) -> (String, Option<String>) {
    let mut out = String::new();
    if typed != name {
        let _ = writeln!(out, "Name: {name} (from {:?})", clean_name(typed));
    }
    let (mut kept, mut unconfirmed) = (0, 0);
    for l in lines {
        let old = l.old.as_deref().unwrap_or("(no name)");
        let _ = match &l.result {
            RenameResult::Unchanged => writeln!(out, "{}: {old} (unchanged)", l.network),
            RenameResult::Renamed { name: applied } if applied != name => writeln!(
                out,
                "{}: {old} -> {applied} (Rayfish added a number: another device there is named {name})",
                l.network
            ),
            RenameResult::Renamed { name: applied } => {
                writeln!(out, "{}: {old} -> {applied}", l.network)
            }
            RenameResult::NotConfirmed => {
                unconfirmed += 1;
                writeln!(
                    out,
                    "{}: {old} -> {name} not confirmed: Rayfish did not answer within {} s \
                     (it saves the name before it answers); look again in a moment",
                    l.network,
                    RENAME_TIMEOUT.as_secs()
                )
            }
            RenameResult::NotTried => {
                kept += 1;
                writeln!(
                    out,
                    "{}: kept {old}: not tried, Rayfish stopped answering",
                    l.network
                )
            }
            RenameResult::Failed { reason } => {
                kept += 1;
                writeln!(out, "{}: kept {old}: {reason}", l.network)
            }
        };
    }
    let n = lines.len();
    let error = match (kept, unconfirmed) {
        (0, 0) => None,
        (k, 0) => Some(format!(
            "{k} of {n} networks kept the old name; run the command again to retry"
        )),
        (0, u) => Some(format!(
            "the new name is not confirmed on {u} of {n} networks; look again in a moment"
        )),
        (k, u) => Some(format!(
            "{k} of {n} networks kept the old name and {u} not confirmed; \
             run the command again to retry"
        )),
    };
    (out, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(network: &str, old: Option<&str>, result: RenameResult) -> RenameLine {
        RenameLine {
            network: network.into(),
            old: old.map(str::to_owned),
            result,
        }
    }

    fn renamed(name: &str) -> RenameResult {
        RenameResult::Renamed { name: name.into() }
    }

    #[test]
    fn prints_old_to_new_per_network() {
        let lines = [
            line("home", Some("laptop"), renamed("tower")),
            line("work", Some("tower"), RenameResult::Unchanged),
            line("lab", None, renamed("tower-1")),
        ];
        let (out, error) = render("Tower", "tower", &lines);
        assert_eq!(
            out,
            "Name: tower (from \"Tower\")\n\
             home: laptop -> tower\n\
             work: tower (unchanged)\n\
             lab: (no name) -> tower-1 (Rayfish added a number: another device there is named tower)\n"
        );
        assert_eq!(error, None);
    }

    #[test]
    fn a_network_that_kept_its_name_is_an_error() {
        let lines = [
            line("home", Some("laptop"), renamed("tower")),
            line(
                "work",
                Some("laptop"),
                RenameResult::Failed {
                    reason: "Rayfish: could not save hostname".into(),
                },
            ),
        ];
        let (out, error) = render("tower", "tower", &lines);
        assert_eq!(
            out,
            "home: laptop -> tower\nwork: kept laptop: Rayfish: could not save hostname\n"
        );
        assert_eq!(
            error.as_deref(),
            Some("1 of 2 networks kept the old name; run the command again to retry")
        );
    }

    /// A timeout: that network is not confirmed (not "kept"), the ones
    /// after it were not tried.
    #[test]
    fn a_timeout_is_not_confirmed_and_the_rest_not_tried() {
        let lines = [
            line("home", Some("laptop"), RenameResult::NotConfirmed),
            line("work", Some("laptop"), RenameResult::NotTried),
        ];
        let (out, error) = render("tower", "tower", &lines);
        assert_eq!(
            out,
            "home: laptop -> tower not confirmed: Rayfish did not answer within 30 s \
             (it saves the name before it answers); look again in a moment\n\
             work: kept laptop: not tried, Rayfish stopped answering\n"
        );
        assert_eq!(
            error.as_deref(),
            Some(
                "1 of 2 networks kept the old name and 1 not confirmed; \
                 run the command again to retry"
            )
        );
        let (_, error) = render("tower", "tower", &lines[..1]);
        assert_eq!(
            error.as_deref(),
            Some("the new name is not confirmed on 1 of 1 networks; look again in a moment")
        );
    }

    #[test]
    fn a_placeholder_name_is_a_usage_error() {
        for typed in ["localhost", "Unknown", "ANDROID", " android "] {
            let err = checked_name(typed).unwrap_err();
            assert!(matches!(err, NestError::Usage(_)), "{typed:?}");
            assert!(err.to_string().contains("cannot be a name"), "{err}");
            assert!(err.to_string().contains("nothing was changed"), "{err}");
        }
        assert_eq!(checked_name("android-2").unwrap(), "android-2");
    }

    #[test]
    fn a_name_with_nothing_usable_is_a_usage_error() {
        assert_eq!(checked_name("My Laptop").unwrap(), "my-laptop");
        for bad in ["!!!", "", "  ", "ÉÀ", "--"] {
            let err = checked_name(bad).unwrap_err();
            assert!(matches!(err, NestError::Usage(_)), "{bad:?}");
            assert!(err.to_string().contains("nothing was changed"), "{err}");
        }
        // The typed text is shown cleaned.
        let err = checked_name("\u{1b}\u{202E}!").unwrap_err().to_string();
        assert!(!err.contains('\u{1b}'), "{err:?}");
    }
}
