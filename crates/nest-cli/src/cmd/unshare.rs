//! `nestwork unshare`. Slice S9. Changes the firewall: High review.
//!
//! Removes only rules `nestwork share` could have made for the port:
//! inbound, allow, TCP, exactly that port, scoped to a named network, any
//! peer or one peer id, added locally. Narrowed by `--network` / `--peer`.
//! Never a default rule, never a range or any-protocol rule, and never a
//! rule a network suggested: Rayfish installs those again from the
//! network's signed suggestions (rf:src/daemon/mesh/reconverge.rs:72-118),
//! so removing one would not last. Each rule goes through
//! `RayAdmin::firewall_remove`, which re-reads the list and refuses when it
//! changed; highest index first, so the indices still to remove stay valid.
//!
//! Afterwards the firewall is read again and everything that still lets the
//! port in (for that network / peer) is listed: other rules (ranges, any
//! network, any protocol, suggested, the mesh SSH passthrough), an inbound
//! default of `allow`, or a disabled firewall. With `--network`, a rule on
//! another network counts when a machine on the chosen network is on that
//! one too: Rayfish matches a rule's network against every network the peer
//! shares with us (rf:src/firewall.rs:577-583). "Done." only when nothing
//! does, and it names the scope it checked; otherwise exit 1. When this
//! machine has a network literally named `any`, a deny rule shown on `any`
//! does not count as closing the port elsewhere (it may be that network's
//! only; rf:src/firewall.rs:1214), and the output says so. The rule
//! `nestwork open` adds is listed as "every port is open", with
//! `nestwork close <network>` to remove it (slice L2).
//!
//! Port 47318 (the OS answer, M-R6) is refused before anything is read: its
//! rule has the share shape, but the engine keeps it, so `unshare` never
//! removes it.

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::NestError;
use nest_core::ray::Overview;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{FirewallRule, RayAdmin};
use nest_core::services::{self, AnyNetwork, StillOpen, UnshareFilter};

/// Remove a port share
///
/// Removes the firewall rules `nestwork share <PORT>` made, then checks that
/// nothing else still lets the port in. Rules one of your networks suggested
/// are never removed (Rayfish would put them back); the output says how to
/// stop them in Rayfish. Needs operator rights on the Rayfish daemon.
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

/// Who a rule lets in: "any machine", a known machine's label, or the id.
fn rule_who(rule: &FirewallRule, overview: &Overview) -> String {
    if rule.peer == "any" {
        return "any machine".to_owned();
    }
    services::machine_for_rule_peer(&overview.machines, &rule.peer)
        .map_or_else(|| format!("peer {}", rule.peer), |m| m.label())
}

fn describe(rule: &FirewallRule, overview: &Overview) -> String {
    let net = if rule.network == "any" {
        "any network".to_owned()
    } else {
        format!("network {:?}", clean_name(&rule.network))
    };
    // Mesh SSH by its exact shape: a network named "ssh" shows the same origin.
    let origin = match rule.suggested_by.as_deref() {
        None => String::new(),
        Some(_) if services::is_mesh_ssh_rule(rule) => " (mesh SSH passthrough)".to_owned(),
        Some(n) => format!(" (suggested by network {:?})", clean_name(n)),
    };
    format!(
        "rule {}: inbound {} {} {}, {net}, from {}{origin}",
        rule.index,
        rule.action,
        rule.protocol.to_ascii_uppercase(),
        rule.port,
        rule_who(rule, overview)
    )
}

/// Every reason the port is still open, with how to close it. Rule indices
/// are numbers and the commands carry placeholders, never a network name.
fn still_open_text(port: u16, open: &[StillOpen], overview: &Overview) -> String {
    let mut out = format!("TCP port {port} is still reachable because:\n");
    let mut suggested = false;
    let mut ssh = false;
    for o in open {
        let line = match o {
            StillOpen::FirewallOff => {
                "the Rayfish firewall is off on this machine (`ray firewall on` turns it back on)"
                    .to_owned()
            }
            StillOpen::DefaultAllow => {
                "the inbound default policy is allow (`ray firewall default deny` changes it)"
                    .to_owned()
            }
            // `nestwork open`'s rule (L2): name the command that removes it.
            StillOpen::Rule(r) if services::is_open_rule(r, &r.network) => format!(
                "rule {}: every port is open to machines on network {:?} (`nestwork close \
                 <network>` closes it)",
                r.index,
                clean_name(&r.network)
            ),
            StillOpen::Rule(r) => {
                if services::is_mesh_ssh_rule(r) {
                    ssh = true;
                } else if r.suggested_by.is_some() {
                    suggested = true;
                }
                describe(r, overview)
            }
            StillOpen::AmbiguousAnyDeny(r) => format!(
                "rule {} denies it on \"any\", but this machine {}: \
                 Rayfish shows that network and the any-network scope the same way, so \
                 Nestwork cannot prove the rule closes the port on your other networks",
                r.index,
                match services::network_named_any(overview) {
                    Some(AnyNetwork::Pending) => "has a pending join to a network named \"any\"",
                    Some(AnyNetwork::Saved) => "has a saved (not active) network named \"any\"",
                    Some(AnyNetwork::Joined) | None => "is on a network named \"any\"",
                }
            ),
        };
        let _ = writeln!(out, "  - {line}");
    }
    if suggested {
        out.push_str(
            "Suggested rules come from that network's coordinator; Nestwork cannot remove \
             them for good, because Rayfish installs them again from the network's \
             suggestions. To stop taking them on this machine, run \
             `ray firewall auto-accept <network> off`, then `ray firewall remove <rule>` \
             for each; Rayfish then only queues them for review \
             (`ray firewall pending <network>`).\n",
        );
    }
    if ssh {
        out.push_str(
            "The mesh SSH passthrough exists while mesh SSH is on; `ray ssh off` removes it. \
             That turns mesh SSH off, which also stops `nestwork shell`, `exec`, `ls`, \
             `cat` and `forward` from reaching this machine.\n",
        );
    }
    let other = open.iter().any(|o| {
        matches!(o, StillOpen::Rule(r)
            if r.suggested_by.is_none() && !services::is_open_rule(r, &r.network))
    });
    if other {
        out.push_str(
            "Other rules were not made by `nestwork share`; remove them with \
             `ray firewall remove <rule>` if you want the port closed.\n",
        );
    }
    out
}

/// What the "Done." line was checked for, so it never claims more: empty
/// for every machine, else " from machines on network "x"" / " from peer
/// <id>" (the id is the rule's 10-hex peer id, not peer-supplied text).
fn scope_text(f: &UnshareFilter<'_>) -> String {
    match (f.network, f.peer) {
        (None, None) => String::new(),
        (None, Some(p)) => format!(" from peer {p}"),
        (Some(n), None) => format!(" from machines on network {:?}", clean_name(n)),
        (Some(n), Some(p)) => format!(" from peer {p} on network {:?}", clean_name(n)),
    }
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    super::share::refuse_device_os_port(args.port)?;
    let admin = RayAdmin::from_env();
    let overview = admin.client().overview().await?;
    let peer = match &args.peer {
        Some(name) => Some(peer_rule_id(&overview, name)?),
        None => None,
    };
    // Rules on other networks still let in a machine on `--network` that is
    // on those networks too (rf:src/firewall.rs:577-583).
    let reach = args
        .network
        .as_deref()
        .map(|n| services::networks_in_reach(&overview.machines, n, peer.as_deref()));
    let filter = UnshareFilter {
        port: args.port,
        network: args.network.as_deref(),
        peer: peer.as_deref(),
        reach_networks: reach.as_deref(),
        any_is_a_network: services::has_network_named_any(&overview),
    };
    let firewall = admin.firewall_list(None).await?;
    let plan = services::unshare_plan(&firewall, &filter);

    if plan.remove.is_empty() {
        let mut msg = format!(
            "no Nestwork share for TCP port {} matches; nothing was removed",
            args.port
        );
        let open = services::still_open(&firewall, &filter);
        if !open.is_empty() {
            msg.push_str(".\n");
            msg.push_str(still_open_text(args.port, &open, &overview).trim_end());
        }
        return Err(NestError::NoMatch(msg).into());
    }

    println!(
        "Removing {} rule(s) for TCP port {}:",
        plan.remove.len(),
        args.port
    );
    for r in &plan.remove {
        println!("  {}", describe(r, &overview));
    }
    for (done, rule) in plan.remove.iter().enumerate() {
        if let Err(e) = admin.firewall_remove(rule).await {
            if done > 0 {
                eprintln!("nestwork: removed {done} rule(s) before this error");
            }
            return Err(e.into());
        }
    }

    // Check the result on a fresh read, not on what we expect.
    let after = admin.firewall_list(None).await?;
    let open = services::still_open(&after, &filter);
    if open.is_empty() {
        println!(
            "Done. Nothing else lets TCP port {} in{}.",
            args.port,
            scope_text(&filter)
        );
        return Ok(ExitCode::SUCCESS);
    }
    Err(anyhow::anyhow!(
        "removed {} rule(s), but {}",
        plan.remove.len(),
        still_open_text(args.port, &open, &overview).trim_end()
    ))
}
