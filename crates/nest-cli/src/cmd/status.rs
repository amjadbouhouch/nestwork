//! `nestwork status`. Slice S1.

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::ray::model::clean_name;
use nest_core::ray::{Overview, RayClient};

use super::peers::{NO_NETWORKS, table};

/// Show this machine, its Rayfish networks and peer counts
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    let overview = RayClient::from_env().overview().await?;
    print!("{}", render_text(&overview));
    Ok(ExitCode::SUCCESS)
}

/// The `status` text.
pub fn render_text(o: &Overview) -> String {
    let mut out = String::new();
    let me = match o.my_hostname() {
        Some(h) => format!("{} ({})", clean_name(h), o.short_id),
        None => o.short_id.clone(),
    };
    let version = if o.daemon_version.is_empty() {
        "daemon version unknown".to_owned()
    } else {
        format!("daemon {}", o.daemon_version)
    };
    let state = if o.active {
        "active"
    } else {
        "on standby (run `ray up`)"
    };
    let _ = writeln!(out, "This machine: {me}");
    let _ = writeln!(out, "Rayfish:      {state}, {version}");
    out.push('\n');

    if o.networks.is_empty() {
        out.push_str(NO_NETWORKS);
    } else {
        let mut rows = vec![
            ["NETWORK", "ROLE", "ADDRESS", "PEERS", "ONLINE", "NOTES"]
                .map(String::from)
                .to_vec(),
        ];
        for n in &o.networks {
            let mut notes = Vec::new();
            if let Some(v) = n.incompatible {
                notes.push(format!(
                    "INCOMPATIBLE: network speaks mesh v{}, this daemon v{}; run `ray update`",
                    v.network, v.ours
                ));
            }
            if n.pending_requests > 0 {
                notes.push(format!("{} join request(s) waiting", n.pending_requests));
            }
            rows.push(vec![
                clean_name(&n.name),
                n.role.clone(),
                n.my_ipv6.to_string(),
                n.peers.to_string(),
                n.online.to_string(),
                notes.join("; "),
            ]);
        }
        out.push_str(&table(&rows));
        let _ = writeln!(
            out,
            "\n{} machine(s) on your networks; `nestwork peers` lists them.",
            o.machines.len()
        );
    }

    if !o.pending_networks.is_empty() {
        let _ = writeln!(
            out,
            "\nWaiting for approval to join: {}",
            o.pending_networks
                .iter()
                .map(|n| clean_name(n))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !o.inactive_networks.is_empty() {
        out.push_str("\nNot restored yet:\n");
        for (name, reason) in &o.inactive_networks {
            let name = clean_name(name);
            match reason {
                Some(r) => {
                    let _ = writeln!(out, "  {name}: {r}");
                }
                None => {
                    let _ = writeln!(out, "  {name}");
                }
            }
        }
    }
    out
}
