//! `nestwork share`. Slice S9. Opens a port: High review.
//!
//! Opens exactly one thing: an inbound allow rule for TCP `<port>` on one
//! network, for any machine on it or for one machine (`--peer`, sent to
//! Rayfish as its full endpoint id). Order:
//! 1. Rayfish status: pick the network (`--network`, required when this
//!    machine is on several: usage error, exit 2) and the peer.
//! 2. Scan local listeners: a port with only loopback listeners is refused
//!    (Rayfish never bridges loopback; `nestwork forward` is the way).
//! 3. Read the firewall: an identical rule already there → nothing sent.
//!    The network open to its machines on every port (`nestwork open`, a
//!    suggested allow-all rule, or one for every network) and no deny rule
//!    before that rule for this port → nothing sent either (slice L2). A
//!    deny rule with the same selector would be replaced by Rayfish and
//!    `unshare` could not bring it back: refused unless `--replace-deny`.
//! 4. Print what will be opened, then send one `FirewallAdd`.
//!
//! A network literally named `any` is refused: `FirewallShow` writes the
//! any-network scope the same way, so the rule could not be found again.

use std::process::ExitCode;

use nest_core::NestError;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{FirewallList, FirewallRule, PortProtocol, RayAdmin, machine_on};
use nest_core::ray::{NetworkInfo, Overview};
use nest_core::services::{self, Access, Bind};

/// Open a local port to your networks (firewall allow rule)
///
/// Adds a Rayfish firewall rule that lets your machines on one network
/// connect to TCP <PORT> on this machine. The service must listen on all
/// addresses (0.0.0.0 or ::): services bound to 127.0.0.1 only are never
/// reachable over the mesh; reach those with `nestwork forward` from the
/// other machine. Needs operator rights on the Rayfish daemon
/// (`sudo ray set-operator $USER` once per machine).
#[derive(Debug, clap::Args)]
pub struct Args {
    /// TCP port to open (1-65535)
    #[arg(value_parser = clap::value_parser!(u16).range(1..))]
    pub port: u16,
    /// Only this machine may connect (hostname, short id, endpoint id or
    /// mesh IPv6). Rayfish applies the rule to every device of that
    /// machine's Rayfish user
    #[arg(long)]
    pub peer: Option<String>,
    /// Network to open it on; required when this machine is on several
    #[arg(long)]
    pub network: Option<String>,
    /// Replace a deny rule for exactly this port, network and peer.
    /// `nestwork unshare` removes the share but does not bring the deny back
    #[arg(long)]
    pub replace_deny: bool,
}

/// Rayfish keys inbound peer rules on the user identity (rf:src/daemon/mesh/firewall.rs:44-58).
pub const PER_USER_NOTE: &str = "Rayfish applies a per-machine rule to every device of that \
     machine's Rayfish user, including devices paired later.";

/// `--network` if given (must be one of ours), else the only network.
/// Several networks and no `--network` is a usage error (exit 2).
pub fn pick_network<'a>(
    overview: &'a Overview,
    wanted: Option<&str>,
) -> anyhow::Result<&'a NetworkInfo> {
    let known = || overview.networks.iter().map(|n| n.name.clone()).collect();
    match wanted {
        Some(name) => overview
            .networks
            .iter()
            .find(|n| n.name == name)
            .ok_or_else(|| {
                NestError::UnknownNetwork {
                    name: clean_name(name),
                    known: known(),
                }
                .into()
            }),
        None => match overview.networks.as_slice() {
            [one] => Ok(one),
            [] => Err(NestError::NoMatch(
                "this machine is on no network; join or create one first".into(),
            )
            .into()),
            many => Err(NestError::Usage(format!(
                "this machine is on several networks ({}); choose one with --network <name>",
                many.iter()
                    .map(|n| format!("{:?}", clean_name(&n.name)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .into()),
        },
    }
}

/// The allow-all rule that already opens every port of this machine to the
/// network ([`Access`] `Open`, `OpenBySuggestion` or `AllNetworksRule`),
/// unless a deny rule before it (first match wins, rf:src/firewall.rs:653-666)
/// may stop TCP `port` for some machine in `reach` (the network plus every
/// network its machines share with us, rf:src/firewall.rs:577-583). Default
/// allow and a disabled firewall do not count: a share rule still matters
/// once they change.
fn open_for_port<'a>(
    list: &FirewallList,
    access: &'a Access,
    port: u16,
    reach: &[String],
) -> Option<&'a FirewallRule> {
    let rule = match access {
        Access::Open { rule }
        | Access::OpenBySuggestion { rule }
        | Access::AllNetworksRule { rule } => rule,
        _ => return None,
    };
    let denied_before = list.rules.iter().take(rule.index).any(|r| {
        r.direction == "in"
            && r.action == "deny"
            && (r.protocol == "tcp" || r.protocol == "any")
            && port_covers(&r.port, port)
            && (r.network == "any" || reach.contains(&r.network))
    });
    (!denied_before).then_some(rule)
}

/// A rule's port text (`*`, `443`, `a-b`; rf:src/firewall.rs:1209-1213)
/// includes `port`. Unreadable text counts as covering (the safe side here).
fn port_covers(text: &str, port: u16) -> bool {
    if text == "*" {
        return true;
    }
    let (a, b) = text.split_once('-').unwrap_or((text, text));
    match (a.parse::<u16>(), b.parse::<u16>()) {
        (Ok(a), Ok(b)) => (a..=b).contains(&port),
        _ => true,
    }
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    let overview = admin.client().overview().await?;
    let net = pick_network(&overview, args.network.as_deref())?;
    if net.name == "any" {
        // `FirewallShow` writes the any-network scope as `any` too, so a rule
        // for this network could never be told apart (or unshared) later.
        return Err(NestError::Usage(
            "a network named \"any\" cannot be shared: Rayfish lists a rule for it \
             exactly like a rule for every network, so Nestwork could not find it again to \
             unshare it. Nothing was changed."
                .into(),
        )
        .into());
    }
    let peer = match &args.peer {
        Some(name) => Some(machine_on(&overview, &net.name, name)?),
        None => None,
    };
    let port = args.port;

    // What listens on the port decides whether a rule can help.
    let listening = services::scan().await?;
    let service = listening.iter().find(|s| s.port == port);
    let mut notes = Vec::new();
    match service.map(|s| s.bind) {
        Some(Bind::Loopback) => {
            return Err(NestError::NoMatch(format!(
                "port {port} listens on loopback only ({}), and Rayfish never exposes \
                 loopback services to the mesh, so a firewall rule would not help. \
                 Nothing was changed. From the other machine, run \
                 `nestwork forward {}:{port}` instead, or make the service listen on \
                 0.0.0.0",
                service
                    .map(|s| s
                        .addrs
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", "))
                    .unwrap_or_default(),
                overview.short_id
            ))
            .into());
        }
        Some(Bind::SpecificIp) if !service.is_some_and(|s| s.on_mesh_address(&[net.my_ipv6])) => {
            notes.push(format!(
                "Note: port {port} listens only on addresses the mesh does not reach; the \
                 rule alone will not make it reachable."
            ));
        }
        Some(_) => {}
        None => notes.push(format!(
            "Note: nothing listens on TCP port {port} now (that this user can see); the \
             rule takes effect once something does."
        )),
    }

    let peer_id = peer.map(services::firewall_peer_id);
    let firewall = admin.firewall_list(None).await?;
    let who = match peer {
        Some(m) => m.label(),
        None => format!("any machine on {:?}", clean_name(&net.name)),
    };
    if services::existing_share(&firewall, port, &net.name, peer_id.as_deref()).is_some() {
        println!(
            "TCP port {port} is already open to {who} on {:?}; nothing changed.",
            clean_name(&net.name)
        );
        return Ok(ExitCode::SUCCESS);
    }
    let reach = services::networks_in_reach(&overview.machines, &net.name, peer_id.as_deref());
    let access = services::network_access(&firewall, &net.name, &overview);
    if let Some(rule) = open_for_port(&firewall, &access, port, &reach) {
        println!(
            "TCP port {port} is already open to every machine on {:?} (all ports are open \
             to them, rule {}); nothing changed.",
            clean_name(&net.name),
            rule.index
        );
        return Ok(ExitCode::SUCCESS);
    }

    // `FirewallAdd` drops a same-selector rule before inserting
    // (rf:src/daemon/mesh/firewall.rs:98-99): a deny rule would be gone for good.
    let deny = services::same_selector(&firewall, port, &net.name, peer_id.as_deref())
        .filter(|r| r.action == "deny");
    if let Some(d) = deny
        && !args.replace_deny
    {
        return Err(NestError::NoMatch(format!(
            "a deny rule for TCP port {port} from {who} on {:?} (rule {}) blocks this port; \
             sharing would replace it, and `nestwork unshare` cannot bring it back. \
             Nothing was changed. To replace it anyway, add --replace-deny",
            clean_name(&net.name),
            d.index
        ))
        .into());
    }

    let what = match service.and_then(|s| s.process_label()) {
        Some(p) => format!("TCP port {port} ({p})"),
        None => format!("TCP port {port}"),
    };
    println!("Opening {what} on this machine:");
    println!(
        "  inbound allow TCP {port}, network {:?}, from {who}",
        clean_name(&net.name)
    );
    if deny.is_some() {
        println!(
            "  This replaces the deny rule for the same port and peer; `nestwork unshare` \
             will not bring the deny back."
        );
    }
    if peer.is_some() {
        println!("  {PER_USER_NOTE}");
    }

    // The full endpoint id names exactly the machine shown above.
    let reply = admin
        .firewall_allow_port(
            &net.name,
            port,
            PortProtocol::Tcp,
            peer.map(|m| m.endpoint_id.as_str()),
        )
        .await?;
    println!("Done (Rayfish: {}).", clean_name(&reply));
    println!(
        "Your machines on {:?} reach it at [{}]:{port}.",
        clean_name(&net.name),
        net.my_ipv6
    );
    for n in notes {
        println!("{n}");
    }
    // Network names are not ours to put inside a command: a placeholder,
    // with the real name quoted outside it.
    let peer_flag = peer.map_or_else(String::new, |m| format!(" --peer {}", m.short_id));
    println!(
        "The rule stays, also across restarts, until you remove it with \
         `nestwork unshare {port} --network <network>{peer_flag}` (network {:?}).",
        clean_name(&net.name)
    );
    Ok(ExitCode::SUCCESS)
}
