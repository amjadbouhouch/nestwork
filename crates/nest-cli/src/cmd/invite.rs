//! `nestwork invite create|list|revoke`. Slice S2.
//!
//! The code of a new invite is printed once, on its own line, and nowhere
//! else (not in errors, not in logs).

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{
    CreatedInvite, InviteEntry, InviteOptions, RayAdmin, RevokeOutcome, parse_expiry,
};

/// Create, list or revoke invite codes
///
/// Needs operator rights on the Rayfish daemon (`sudo ray set-operator $USER`
/// once per machine) and must run on a coordinator of the network.
#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub action: Action,
}

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// Create an invite code and show it once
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
    let mut out = String::new();
    if invites.is_empty() {
        let _ = writeln!(out, "No invites on {:?}.", clean_name(network));
        return out;
    }
    let rows: Vec<[String; 5]> = invites
        .iter()
        .map(|i| {
            [
                i.id.clone(),
                i.status.clone(),
                if i.reusable {
                    "reusable".into()
                } else {
                    "single-use".into()
                },
                i.hostname.clone().unwrap_or_else(|| "-".into()),
                i.redeemer.clone().unwrap_or_else(|| "-".into()),
            ]
        })
        .collect();
    let header = ["ID", "STATUS", "KIND", "HOSTNAME", "USED BY"];
    let mut widths = header.map(str::len);
    for r in &rows {
        for (w, c) in widths.iter_mut().zip(r) {
            *w = (*w).max(c.chars().count());
        }
    }
    let line = |cells: [&str; 5]| {
        let mut l = String::new();
        for (i, (c, w)) in cells.iter().zip(widths).enumerate() {
            if i == 4 {
                l.push_str(c);
            } else {
                let _ = write!(l, "{c:<w$}  ");
            }
        }
        l.trim_end().to_owned()
    };
    let _ = writeln!(out, "{}", line(header));
    for r in &rows {
        let _ = writeln!(
            out,
            "{}",
            line([&r[0], &r[1], &r[2], &r[3], &r[4]].map(String::as_str))
        );
    }
    out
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
