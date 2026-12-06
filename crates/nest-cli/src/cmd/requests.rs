//! `nestwork requests list|accept|deny`. Slice S2.
//!
//! Hostnames here are claimed by the joiners themselves: shown for reference,
//! never sent back. Rayfish gets the short id.

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{JoinRequest, RayAdmin};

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
        /// Request id from `nestwork requests list` (or a unique prefix)
        id: String,
    },
    /// Refuse a pending machine
    Deny {
        /// Network (as `nestwork status` names it)
        network: String,
        /// Request id from `nestwork requests list` (or a unique prefix)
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
                    .filter(|n| n.role == "coordinator")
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
            let msg = admin.accept_request(&network, &id).await?;
            println!("{msg}");
        }
        Action::Deny { network, id } => {
            let msg = admin.deny_request(&network, &id).await?;
            println!("{msg}");
        }
    }
    Ok(ExitCode::SUCCESS)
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
    let mut out = String::new();
    if no_coordinated {
        let _ = writeln!(
            out,
            "This machine coordinates no network, so it has no join requests."
        );
        return out;
    }
    if rows.is_empty() {
        let _ = writeln!(out, "No pending join requests.");
        return out;
    }
    let cells: Vec<[String; 4]> = rows
        .iter()
        .map(|(n, r)| {
            [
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
    let header = ["NETWORK", "ID", "CLAIMED NAME", "WAITING"];
    let mut widths = header.map(str::len);
    for r in &cells {
        for (w, c) in widths.iter_mut().zip(r) {
            *w = (*w).max(c.chars().count());
        }
    }
    let mut line = |c: [&str; 4]| {
        let _ = writeln!(
            out,
            "{:<w0$}  {:<w1$}  {:<w2$}  {}",
            c[0],
            c[1],
            c[2],
            c[3],
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2]
        );
    };
    line(header);
    for r in &cells {
        line([&r[0], &r[1], &r[2], &r[3]].map(String::as_str));
    }
    let _ = writeln!(
        out,
        "\nAccept with `nestwork requests accept <network> <id>` \
         or deny with `nestwork requests deny <network> <id>`."
    );
    out
}
