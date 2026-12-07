//! `nestwork unshare`. Slice S9. Changes the firewall: High review.
//!
//! Removes only rules `nestwork share` could have made for the port:
//! inbound, allow, TCP, exactly that port, scoped to a named network, any
//! peer or one peer id, added locally. Narrowed by `--network` / `--peer`.
//! Never a default rule, never a range or any-protocol rule, and never a
//! rule a network (or mesh SSH) suggested unless `--suggested-by` names
//! that origin. Each rule goes through `RayAdmin::firewall_remove`, which
//! re-reads the list and refuses when it changed. Highest index first, so
//! the indices still to remove stay valid.

use std::process::ExitCode;

use nest_core::NestError;
use nest_core::ray::Overview;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{FirewallRule, RayAdmin};
use nest_core::services::{self, UnshareFilter};

/// Remove a port share
///
/// Removes the firewall rules `nestwork share <PORT>` made. Rules that one
/// of your networks suggested are kept unless you name that network with
/// --suggested-by. Needs operator rights on the Rayfish daemon.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// TCP port (1-65535)
    #[arg(value_parser = clap::value_parser!(u16).range(1..))]
    pub port: u16,
    /// Only the rule for this machine (hostname, short id, endpoint id or
    /// mesh IPv6; or the peer id shown in the firewall rule)
    #[arg(long)]
    pub peer: Option<String>,
    /// Only rules on this network
    #[arg(long)]
    pub network: Option<String>,
    /// Also remove matching rules this network suggested (`ssh` = the mesh
    /// SSH passthrough)
    #[arg(long, value_name = "NETWORK")]
    pub suggested_by: Option<String>,
}

/// `--peer` → the id an inbound rule carries: a known machine, else a hex
/// id of at least 10 characters (a machine that left).
fn peer_rule_id(overview: &Overview, name: &str) -> anyhow::Result<String> {
    match overview.find(name) {
        Ok(m) => Ok(services::firewall_peer_id(m)),
        Err(e) => {
            let hex = name.trim();
            if hex.len() >= 10 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                Ok(hex[..10].to_ascii_lowercase())
            } else {
                Err(e.into())
            }
        }
    }
}

fn describe(rule: &FirewallRule, overview: &Overview) -> String {
    let who = if rule.peer == "any" {
        "any machine".to_owned()
    } else {
        overview
            .machines
            .iter()
            .find(|m| services::firewall_peer_id(m) == rule.peer.to_ascii_lowercase())
            .map_or_else(|| format!("peer {}", rule.peer), |m| m.label())
    };
    format!(
        "inbound allow TCP {}, network {:?}, from {who}",
        rule.port,
        clean_name(&rule.network)
    )
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    let overview = admin.client().overview().await?;
    let peer = match &args.peer {
        Some(name) => Some(peer_rule_id(&overview, name)?),
        None => None,
    };
    let filter = UnshareFilter {
        port: args.port,
        network: args.network.as_deref(),
        peer: peer.as_deref(),
        suggested_by: args.suggested_by.as_deref(),
    };
    let firewall = admin.firewall_list(None).await?;
    let plan = services::unshare_plan(&firewall, &filter);

    let kept_note = || {
        let mut origins: Vec<String> = plan
            .kept_suggested
            .iter()
            .filter_map(|r| r.suggested_by.as_deref())
            .map(|n| format!("{:?}", clean_name(n)))
            .collect();
        origins.dedup();
        (!origins.is_empty()).then(|| {
            format!(
                "Kept {} rule(s) for TCP port {} that {} suggested; Nestwork did not make \
                 them. To remove them too, add --suggested-by with that network's name.",
                plan.kept_suggested.len(),
                args.port,
                origins.join(", ")
            )
        })
    };

    if plan.remove.is_empty() {
        let mut msg = format!(
            "no Nestwork share for TCP port {} matches; nothing was removed",
            args.port
        );
        if let Some(note) = kept_note() {
            msg.push_str(". ");
            msg.push_str(&note);
        }
        return Err(NestError::NoMatch(msg).into());
    }

    println!(
        "Removing {} rule(s) for TCP port {}:",
        plan.remove.len(),
        args.port
    );
    for r in &plan.remove {
        let origin = r
            .suggested_by
            .as_deref()
            .map(|n| format!(" (suggested by {:?})", clean_name(n)))
            .unwrap_or_default();
        println!("  {}{origin}", describe(r, &overview));
    }
    for (done, rule) in plan.remove.iter().enumerate() {
        if let Err(e) = admin.firewall_remove(rule).await {
            if done > 0 {
                eprintln!("nestwork: removed {done} rule(s) before this error");
            }
            return Err(e.into());
        }
    }
    println!("Done.");
    if let Some(note) = kept_note() {
        println!("{note}");
    }
    Ok(ExitCode::SUCCESS)
}
