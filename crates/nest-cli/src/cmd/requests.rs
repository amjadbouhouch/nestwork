//! `nestwork requests list|accept|deny`. Slice S2.
//!
//! Hostnames here are claimed by the joiners themselves: shown for reference,
//! never sent back. Rayfish gets the short id.

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{JoinRequest, RayAdmin, RequestDecision};

/// See and accept or deny join requests
///
/// Listing is open to any user; accepting and denying need operator rights on
/// the Rayfish daemon. Run on a coordinator of the network.
#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub action: Action,
}

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// List pending join requests (every network you coordinate if none given)
    List {
        /// Network (as `nestwork status` names it)
        network: Option<String>,
    },
    /// Admit a pending machine
    Accept {
        /// Network (as `nestwork status` names it)
        network: String,
        /// Request id from `nestwork requests list` (or a unique prefix). A
        /// name works too, but it is only what the requester claims: anyone
        /// can claim any name, so prefer the id
        id: String,
    },
    /// Refuse a pending machine
    Deny {
        /// Network (as `nestwork status` names it)
        network: String,
        /// Request id from `nestwork requests list` (or a unique prefix), or
        /// the name the requester claims
        id: String,
    },
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    match args.action {
        Action::List { network } => {
            let networks = match network {
                Some(n) => vec![n],
                None => admin
                    .client()
                    .overview()
                    .await?
                    .networks
                    .into_iter()
                    .filter(|n| n.is_coordinator())
                    .map(|n| n.name)
                    .collect(),
            };
            let mut rows = Vec::new();
            for n in &networks {
                for r in admin.requests(n).await? {
                    rows.push((n.clone(), r));
                }
            }
            print!("{}", render_list(&rows, networks.is_empty()));
        }
        Action::Accept { network, id } => {
            let d = admin.accept_request(&network, &id).await?;
            print!("{}", render_decision("Accepted", &network, &d));
        }
        Action::Deny { network, id } => {
            let d = admin.deny_request(&network, &id).await?;
            print!("{}", render_decision("Denied", &network, &d));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// "Accepted request 6e7a1cdd29 (claimed name "newbox") on "home"." plus the
/// daemon's message. The id comes first: the claimed name proves nothing.
pub fn render_decision(verb: &str, network: &str, d: &RequestDecision) -> String {
    let mut out = String::new();
    let claimed = match &d.request.hostname {
        Some(h) => format!(" (claimed name {:?})", clean_name(h)),
        None => " (no claimed name)".into(),
    };
    let _ = writeln!(
        out,
        "{verb} request {}{claimed} on {:?}.",
        d.request.short_id,
        clean_name(network)
    );
    let _ = writeln!(out, "Rayfish: {}", d.message);
    out
}

/// "42s", "5m", "3h", "2d".
pub fn waited(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3_600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3_600),
        s => format!("{}d", s / 86_400),
    }
}

pub fn render_list(rows: &[(String, JoinRequest)], no_coordinated: bool) -> String {
    if no_coordinated {
        return "This machine coordinates no network, so it has no join requests.\n".into();
    }
    if rows.is_empty() {
        return "No pending join requests.\n".into();
    }
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|(n, r)| {
            vec![
                clean_name(n),
                r.short_id.clone(),
                r.hostname
                    .as_deref()
                    .map(clean_name)
                    .unwrap_or_else(|| "-".into()),
                waited(r.waiting_secs),
            ]
        })
        .collect();
    let mut out = super::table(&["NETWORK", "ID", "CLAIMED NAME", "WAITING"], &cells);
    out.push_str(
        "\nNames are claimed by the requesters themselves. Accept with \
         `nestwork requests accept <network> <id>` or deny with \
         `nestwork requests deny <network> <id>`.\n",
    );
    out
}
