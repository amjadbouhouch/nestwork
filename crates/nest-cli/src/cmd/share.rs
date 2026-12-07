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
//! 4. Print what will be opened, then send one `FirewallAdd`.

use std::process::ExitCode;

use nest_core::NestError;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{PortProtocol, RayAdmin};
use nest_core::ray::{Machine, NetworkInfo, Overview};
use nest_core::services::{self, Bind};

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

/// `--peer` on `network`: a machine Rayfish lists there.
fn pick_peer<'a>(overview: &'a Overview, name: &str, network: &str) -> anyhow::Result<&'a Machine> {
    let m = overview.find(name)?;
    if !m.networks.iter().any(|n| n.name == network) {
        return Err(NestError::NoMatch(format!(
            "{} is not on network {:?}",
            m.label(),
            clean_name(network)
        ))
        .into());
    }
    Ok(m)
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    let overview = admin.client().overview().await?;
    let net = pick_network(&overview, args.network.as_deref())?;
    let peer = match &args.peer {
        Some(name) => Some(pick_peer(&overview, name, &net.name)?),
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

    let what = match service.and_then(|s| s.process_label()) {
        Some(p) => format!("TCP port {port} ({p})"),
        None => format!("TCP port {port}"),
    };
    println!("Opening {what} on this machine:");
    println!(
        "  inbound allow TCP {port}, network {:?}, from {who}",
        clean_name(&net.name)
    );
    if let Some(old) = services::replaced_by_share(&firewall, port, &net.name, peer_id.as_deref()) {
        println!(
            "  (replaces the {} rule for the same port and peer)",
            old.action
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
    match peer {
        Some(m) => println!(
            "Close it again with `nestwork unshare {port} --peer {}`.",
            m.short_id
        ),
        None => println!("Close it again with `nestwork unshare {port}`."),
    }
    Ok(ExitCode::SUCCESS)
}
