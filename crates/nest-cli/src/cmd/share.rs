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
//!    A rule this machine added that opens every port to the network
//!    (`nestwork open`'s, or a local allow-all on every network) and no deny
//!    rule before it that may stop this port → nothing sent either (slice
//!    L2). Open only by the network's suggestion, default allow or a
//!    firewall that is off does not count: those can change. A
//!    deny rule with the same selector would be replaced by Rayfish and
//!    `unshare` could not bring it back: refused unless `--replace-deny`.
//! 4. Print what will be opened, then send one `FirewallAdd`.
//!
//! Port 47318 (the OS answer, M-R6) is refused before anything is sent:
//! the engine keeps that rule itself.
//!
//! A network literally named `any` is refused: `FirewallShow` writes the
//! any-network scope the same way, so the rule could not be found again.

use std::net::Ipv6Addr;
use std::process::ExitCode;

use nest_core::NestError;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{FirewallList, FirewallRule, PortProtocol, RayAdmin, machine_on};
use nest_core::ray::{NetworkInfo, Overview};
use nest_core::services::bridge::BridgeView;
use nest_core::services::{self, Access, Bind, HostOs, Ipv4Only, device_os};

use super::services::{ipv4_only_fix, ipv4_only_reason};

/// Open a local port to your networks (firewall allow rule)
///
/// Adds a Rayfish firewall rule that lets your machines on one network
/// connect to TCP <PORT> on this machine. The service must listen on ::
/// (IPv6), alone or beside 0.0.0.0; one on 0.0.0.0 alone is passed on by
/// Rayfish only on Linux and macOS, below port 32768. Services bound to 127.0.0.1 only are
/// never reachable over the mesh; reach those with `nestwork forward` from
/// the other machine. Needs operator rights on the Rayfish daemon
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

/// `wanted` if given (must be one of ours), else the only network. Several
/// networks and no name is a usage error (exit 2) ending with `choose`, the
/// calling command's own way to name one.
pub fn pick_network<'a>(
    overview: &'a Overview,
    wanted: Option<&str>,
    choose: &str,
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
                "this machine is on several networks ({}); {choose}",
                many.iter()
                    .map(|n| format!("{:?}", clean_name(&n.name)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .into()),
        },
    }
}

/// The rule this machine added that already opens every port to the
/// network ([`Access::local_rule`]: `nestwork open`'s rule, or a local
/// allow-all on every network), unless a deny rule before it (first match
/// wins, rf:src/firewall.rs:653-666) may stop TCP `port` for some machine in
/// `reach` (the network, or the `--peer` machine, plus every network those
/// machines share with us, rf:src/firewall.rs:577-583). A deny whose port
/// Nestwork cannot read counts as stopping it
/// ([`services::may_deny_inbound_tcp`]), so "already open" is never claimed
/// on a guess. A network's suggestion, default allow and a disabled firewall
/// do not count: they can change without the user, and the share must stay.
fn open_for_port<'a>(
    list: &FirewallList,
    access: &'a Access,
    port: u16,
    reach: &[String],
) -> Option<&'a FirewallRule> {
    let rule = access.local_rule()?;
    let denied_before = list.rules.iter().take(rule.index).any(|r| {
        services::may_deny_inbound_tcp(r, port)
            && (r.network == "any" || reach.contains(&r.network))
    });
    (!denied_before).then_some(rule)
}

/// The note for a port whose program listens on IPv4 only (`0.0.0.0`) and
/// that Rayfish (Linux, macOS) does not pass on, or that Nestwork's Windows
/// bridge passes on only on open networks (`services::ipv4_only_reach`).
fn ipv4_only_note(port: u16, why: Ipv4Only) -> String {
    format!(
        "Note: port {port} listens on IPv4 only (0.0.0.0). {} The rule alone will not make it \
         reachable. {}.",
        ipv4_only_reason(why),
        ipv4_only_fix("the program")
    )
}

/// `share` and `unshare` refuse the OS answer's port (M-R6): the engine
/// keeps its rule, and it is no service. Nothing is sent.
pub fn refuse_device_os_port(port: u16) -> anyhow::Result<()> {
    if port == device_os::PORT {
        return Err(NestError::Usage(format!(
            "port {port} is Nestwork's own: your other devices ask it which system this one \
             runs, and the Nestwork engine keeps its firewall rule itself. Nothing was changed."
        ))
        .into());
    }
    Ok(())
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    refuse_device_os_port(args.port)?;
    let admin = RayAdmin::from_env();
    let overview = admin.client().overview().await?;
    let net = pick_network(
        &overview,
        args.network.as_deref(),
        "choose one with --network <name>",
    )?;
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
                 `nestwork forward {}:{port}` instead, or make the service also listen on \
                 `::` (IPv6)",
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
        Some(Bind::Wildcard) => {
            let mesh_ips: Vec<Ipv6Addr> = overview.networks.iter().map(|n| n.my_ipv6).collect();
            if let Some(why) = service.filter(|s| s.ipv4_only(&mesh_ips)).and_then(|_| {
                services::ipv4_only_reach(HostOs::current(), port, &BridgeView::NotAsked)
            }) {
                notes.push(ipv4_only_note(port, why));
            }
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
    // The rules, also while the firewall is off: our rule decides once it is on.
    let access = services::network_access_by_rules(&firewall, &net.name, &overview);
    if let Some(rule) = open_for_port(&firewall, &access, port, &reach) {
        println!(
            "TCP port {port} is already open to {who}: rule {} lets them reach every port; \
             nothing changed.",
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

#[cfg(test)]
mod tests {
    use super::*;

    /// M-R6: only the OS answer's port is refused, as a usage error (exit 2).
    #[test]
    fn the_os_answer_port_is_refused() {
        let err = refuse_device_os_port(47318).unwrap_err();
        assert!(
            matches!(err.downcast_ref::<NestError>(), Some(NestError::Usage(_))),
            "{err:?}"
        );
        assert!(err.to_string().contains("Nothing was changed"), "{err}");
        for other in [1, 22, 8080, 47317, 47319, 65535] {
            assert!(refuse_device_os_port(other).is_ok());
        }
    }

    fn rule(index: usize, action: &str, protocol: &str, port: &str, network: &str) -> FirewallRule {
        FirewallRule {
            index,
            direction: "in".into(),
            action: action.into(),
            protocol: protocol.into(),
            port: port.into(),
            peer: "any".into(),
            network: network.into(),
            suggested_by: None,
        }
    }

    fn list(rules: Vec<FirewallRule>) -> FirewallList {
        FirewallList {
            default_inbound: "deny".into(),
            default_outbound: "allow".into(),
            reject: false,
            disabled: false,
            rules,
        }
    }

    fn reach(nets: &[&str]) -> Vec<String> {
        nets.iter().map(|n| (*n).to_owned()).collect()
    }

    /// `rules[open]` is the open rule for "home"; is TCP 8080 surely open?
    fn open(rules: Vec<FirewallRule>, open: usize, nets: &[&str]) -> bool {
        let access = Access::Open {
            rule: rules[open].clone(),
        };
        open_for_port(&list(rules), &access, 8080, &reach(nets)).is_some()
    }

    #[test]
    fn open_rule_alone_covers_the_port() {
        assert!(open(
            vec![rule(0, "allow", "any", "*", "home")],
            0,
            &["home"]
        ));
    }

    #[test]
    fn deny_after_the_open_rule_does_not_matter() {
        let rules = vec![
            rule(0, "allow", "any", "*", "home"),
            rule(1, "deny", "tcp", "8080", "home"),
        ];
        assert!(open(rules, 0, &["home"]));
    }

    #[test]
    fn deny_before_the_open_rule_stops_it_when_it_reaches() {
        // The port itself, a range holding it, and all of TCP.
        for port in ["8080", "8000-9000", "*"] {
            let rules = vec![
                rule(0, "deny", "tcp", port, "home"),
                rule(1, "allow", "any", "*", "home"),
            ];
            assert!(!open(rules, 1, &["home"]), "{port}");
        }
        // A range without it does not.
        let rules = vec![
            rule(0, "deny", "tcp", "9000-9100", "home"),
            rule(1, "allow", "any", "*", "home"),
        ];
        assert!(open(rules, 1, &["home"]));
    }

    #[test]
    fn deny_on_another_network_counts_only_for_machines_on_it() {
        let rules = vec![
            rule(0, "deny", "tcp", "8080", "work"),
            rule(1, "allow", "any", "*", "home"),
        ];
        // `--peer` on home only: work is not in its reach.
        assert!(open(rules.clone(), 1, &["home"]));
        // Some machine on home is also on work.
        assert!(!open(rules.clone(), 1, &["home", "work"]));
        // A deny on every network reaches everyone.
        let rules = vec![
            rule(0, "deny", "any", "*", "any"),
            rule(1, "allow", "any", "*", "home"),
        ];
        assert!(!open(rules, 1, &["home"]));
    }

    #[test]
    fn unreadable_deny_port_counts_as_stopping_it() {
        let rules = vec![
            rule(0, "deny", "tcp", "??", "home"),
            rule(1, "allow", "any", "*", "home"),
        ];
        assert!(!open(rules, 1, &["home"]));
    }

    #[test]
    fn suggestion_default_allow_and_firewall_off_are_not_lasting() {
        let mut suggested = rule(0, "allow", "any", "*", "home");
        suggested.suggested_by = Some("home".into());
        let l = list(vec![suggested.clone()]);
        let home = reach(&["home"]);
        for access in [
            Access::OpenBySuggestion { rule: suggested },
            Access::DefaultAllow,
            Access::FirewallOff,
        ] {
            assert!(
                open_for_port(&l, &access, 8080, &home).is_none(),
                "{access:?}"
            );
        }
        // A local allow-all on every network is this machine's own.
        let all = rule(0, "allow", "any", "*", "any");
        let access = Access::AllNetworksRule { rule: all.clone() };
        assert!(open_for_port(&list(vec![all]), &access, 8080, &home).is_some());
    }

    #[test]
    fn ipv4_only_note_texts() {
        assert_eq!(
            ipv4_only_note(8000, Ipv4Only::NotPassedOn),
            "Note: port 8000 listens on IPv4 only (0.0.0.0). Nestwork passes programs that \
             listen on IPv4 only (0.0.0.0) on to your machines only on open networks \
             (`nestwork open <network>`). The rule alone will not make it reachable. Make the \
             program also listen on `::` (IPv6)."
        );
        assert_eq!(
            ipv4_only_note(40000, Ipv4Only::HighPort),
            "Note: port 40000 listens on IPv4 only (0.0.0.0). Rayfish does not pass programs \
             that listen on IPv4 only (0.0.0.0) on to your machines on ports from 32768 up. The \
             rule alone will not make it reachable. Make the program also listen on `::` (IPv6)."
        );
    }
}
