//! `nestwork invite create|list|revoke`. Slice S2.
//!
//! The code of a new invite is printed once, on its own line, and nowhere
//! else (not in errors, not in logs).
//!
//! `invite create` also opens the network to its machines once the invite
//! exists (slice L2, plan-lan-access §2.3), as `nestwork open` does. When
//! that fails or a deny rule blocks it, the invite still stands: a "not
//! opened" note goes to standard error and the exit code stays 0.

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{
    CreatedInvite, InviteEntry, InviteOptions, OpenOutcome, RayAdmin, RevokeOutcome, parse_expiry,
};

use super::open::{blocked_text, render_open};

/// Create, list or revoke invite codes
///
/// Needs operator rights on the Rayfish daemon (`sudo ray set-operator $USER`
/// once per machine) and must run on a coordinator of the network.
/// `invite create` also opens the network to its machines: they can reach
/// every service on this machine that listens on the network, as on a home
/// Wi-Fi (`nestwork close` undoes it).
#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub action: Action,
}

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// Create an invite code and show it once; opens the network to its
    /// machines
    Create {
        /// Network to invite into (as `nestwork status` names it)
        network: String,
        /// How long the code stays valid: 30m, 12h, 7d… (default 7d; 30d with --reusable)
        #[arg(long, value_name = "DURATION")]
        expires: Option<String>,
        /// Hostname the new machine gets when it joins (single-use invites only)
        #[arg(long, conflicts_with = "reusable")]
        hostname: Option<String>,
        /// Let the code admit several machines until it expires
        #[arg(long)]
        reusable: bool,
    },
    /// List the invites of a network
    List {
        /// Network (as `nestwork status` names it)
        network: String,
    },
    /// Revoke an unused invite
    Revoke {
        /// Network (as `nestwork status` names it)
        network: String,
        /// Invite id from `nestwork invite list` (a unique prefix is enough)
        id: String,
    },
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    match args.action {
        Action::Create {
            network,
            expires,
            hostname,
            reusable,
        } => {
            let expires = expires.as_deref().map(parse_expiry).transpose()?;
            let opts = InviteOptions {
                expires,
                hostname,
                reusable,
            };
            let created = admin.invite_create(&network, opts).await?;
            print!("{}", render_created(&network, &created));
            // The invite is the command's job: it stands whatever the open
            // does, and a failed invite never changed the firewall.
            let opened = admin.open_network(&network, false).await;
            let (stdout, note) = render_open_after_invite(&network, &opened);
            print!("{stdout}");
            if let Some(note) = note {
                eprintln!("nestwork: {note}");
            }
        }
        Action::List { network } => {
            let invites = admin.invite_list(&network).await?;
            print!("{}", render_list(&network, &invites));
        }
        Action::Revoke { network, id } => {
            let out = match admin.invite_revoke(&network, &id).await? {
                RevokeOutcome::Revoked { id, .. } => {
                    format!("Revoked invite {id} on {:?}.\n", clean_name(&network))
                }
                RevokeOutcome::AlreadyRevoked { id } => {
                    format!("Invite {id} was already revoked; nothing to do.\n")
                }
            };
            print!("{out}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// "7d", "12h", "30m" (largest whole unit, like `ray invite`).
pub fn human_duration(secs: u64) -> String {
    match secs {
        s if s >= 86_400 && s % 86_400 == 0 => format!("{}d", s / 86_400),
        s if s >= 3_600 && s % 3_600 == 0 => format!("{}h", s / 3_600),
        s if s >= 60 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

/// The open after an invite was created: text for standard output (the
/// open, after a blank line; nothing when it was open already), and a "not
/// opened" note for standard error when it could not open. The invite stands
/// either way (exit 0). The note never holds the code.
pub fn render_open_after_invite(
    network: &str,
    opened: &nest_core::Result<OpenOutcome>,
) -> (String, Option<String>) {
    let net = clean_name(network);
    match opened {
        Ok(OpenOutcome::AlreadyOpen(_)) => (String::new(), None),
        Ok(OpenOutcome::BlockedByDeny(rules)) => (
            String::new(),
            Some(format!(
                "the invite is ready, but {net:?} is not opened to its machines. {}",
                blocked_text(network, rules)
            )),
        ),
        Ok(outcome) => (format!("\n{}", render_open(network, outcome)), None),
        Err(e) => (
            String::new(),
            Some(format!(
                "the invite is ready, but {net:?} is not opened to its machines: {e}\n\
                 Try again with `nestwork open <network>` (network {net:?})."
            )),
        ),
    }
}

/// The one place an invite code is printed.
pub fn render_created(network: &str, c: &CreatedInvite) -> String {
    let mut out = String::new();
    let kind = if c.reusable { "reusable" } else { "single-use" };
    let _ = writeln!(
        out,
        "Invite {} for {:?} ({kind}, expires in {}):",
        c.id,
        clean_name(network),
        human_duration(c.expires_secs)
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "  {}", c.code);
    let _ = writeln!(out);
    if let Some(h) = &c.hostname {
        let _ = writeln!(
            out,
            "The machine that uses it joins as {:?}.",
            clean_name(h)
        );
    }
    let _ = writeln!(
        out,
        "On the new machine, run `nestwork join` and paste the code."
    );
    let _ = writeln!(
        out,
        "Anyone with the code can join until it expires or is revoked; it is shown only once."
    );
    out
}

pub fn render_list(network: &str, invites: &[InviteEntry]) -> String {
    if invites.is_empty() {
        return format!("No invites on {:?}.\n", clean_name(network));
    }
    let rows: Vec<Vec<String>> = invites
        .iter()
        .map(|i| {
            vec![
                i.id.clone(),
                i.status.clone(),
                if i.reusable { "reusable" } else { "single-use" }.into(),
                i.hostname.clone().unwrap_or_else(|| "-".into()),
                i.redeemer.clone().unwrap_or_else(|| "-".into()),
            ]
        })
        .collect();
    super::table(&["ID", "STATUS", "KIND", "HOSTNAME", "USED BY"], &rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_use_the_largest_whole_unit() {
        assert_eq!(human_duration(7 * 86_400), "7d");
        assert_eq!(human_duration(36 * 3_600), "36h");
        assert_eq!(human_duration(5_400), "90m");
        assert_eq!(human_duration(59), "59s");
    }
}
