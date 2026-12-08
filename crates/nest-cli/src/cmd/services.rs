//! `nestwork services`. Slice S9.
//!
//! Without a peer: the TCP ports listening on this machine and whether your
//! other machines can reach each one over the mesh (bind address plus this
//! machine's Rayfish firewall; a port that is reachable because its network
//! is open to every port shows `yes (open to "<name>")`). Works without
//! Rayfish; the MESH column is then `?`.
//!
//! With a peer: that machine's list over nest-link, asked by the running
//! engine (`nestwork daemon`) like `clip pull`: the peer answers approved
//! engines only, and its answer is used only if it is approved here.

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv6Addr};
use std::process::ExitCode;
use std::time::Duration;

use nest_core::Paths;
use nest_core::control::ControlClient;
use nest_core::link::DialOptions;
use nest_core::ray::Overview;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{FirewallList, FirewallRule, RESERVED_NETWORK_NAME, RayAdmin};
use nest_core::services::{self, Access, Bind, Reach, RemoteService, Service};

/// List listening services on this machine or a peer
///
/// Shows each listening TCP port, how it is bound, the process (when this
/// user may see it) and whether your other machines can reach it over the
/// mesh. Ports bound to 127.0.0.1 only are never reachable over the mesh;
/// use `nestwork forward` from the other machine.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Machine to ask instead of this one: name, short id or endpoint id
    /// (see `nestwork peers`). Needs `nestwork daemon` running here, and
    /// each machine's engine approved on the other
    pub peer: Option<String>,
}

/// Extra wait for the engine's answer beyond its own bound on the call.
const REPLY_MARGIN: Duration = Duration::from_secs(5);

/// Reply deadline for `services <peer>`: the engine's bound on one
/// dial-and-ask (Rayfish lookup, dial, request, reply) plus a margin, so the
/// engine's own error arrives before we give up.
fn reply_timeout() -> Duration {
    DialOptions::default().call_timeout() + REPLY_MARGIN
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    if let Some(peer) = args.peer {
        let paths = Paths::from_env()?;
        let (label, list) = ControlClient::new(&paths)
            .with_reply_timeout(reply_timeout())
            .list_services(&peer)
            .await?;
        print!("{}", render_remote(&label, &list));
        return Ok(ExitCode::SUCCESS);
    }
    let services = services::scan().await?;
    let admin = RayAdmin::from_env();
    // The mesh view is optional: the list is useful without Rayfish.
    let mesh = match admin.client().overview().await {
        Ok(overview) => match admin.firewall_list(None).await {
            Ok(fw) => Ok((overview, fw)),
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    };
    match mesh {
        Ok((overview, fw)) => print!("{}", render_local(&services, Some((&overview, &fw)))),
        Err(e) => {
            print!("{}", render_local(&services, None));
            println!("Cannot tell what the mesh reaches: {e}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn addr_text(addrs: &[IpAddr]) -> String {
    addrs
        .iter()
        .map(|a| match a {
            IpAddr::V6(v6) => format!("[{v6}]"),
            IpAddr::V4(v4) => v4.to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Who a sharing rule lets in, for the MESH column.
fn rule_scope(rule: &FirewallRule, overview: &Overview) -> String {
    let who = if rule.peer == "any" {
        "any peer".to_owned()
    } else {
        services::machine_for_rule_peer(&overview.machines, &rule.peer)
            .map_or_else(|| format!("peer {}", rule.peer), |m| m.display_name())
    };
    let net = if rule.network == "any" {
        "any network".to_owned()
    } else {
        format!("{:?}", clean_name(&rule.network))
    };
    format!("{who} on {net}")
}

/// `rule` is what opens its network to every port: [`services::network_access`]
/// names this very rule as the reason the network is open (the open rule,
/// the same with port `0-65535`, or a coordinator's allow-all suggestion).
/// Never for a rule shown on `any`.
fn opens_its_network(rule: &FirewallRule, fw: &FirewallList, overview: &Overview) -> bool {
    if rule.network == RESERVED_NETWORK_NAME {
        return false;
    }
    match services::network_access(fw, &rule.network, overview) {
        Access::Open { rule: r } | Access::OpenBySuggestion { rule: r } => r == *rule,
        _ => false,
    }
}

fn mesh_text(s: &Service, overview: &Overview, fw: &FirewallList) -> String {
    let mesh_ips: Vec<Ipv6Addr> = overview.networks.iter().map(|n| n.my_ipv6).collect();
    let any_net = services::has_network_named_any(overview);
    match services::reach(s, fw, &mesh_ips, any_net) {
        Reach::Open => "yes (firewall allows all)".into(),
        Reach::Shared(rules) => {
            let (open, other): (Vec<&FirewallRule>, Vec<&FirewallRule>) = rules
                .iter()
                .partition(|r| opens_its_network(r, fw, overview));
            let mut open_to: Vec<String> = Vec::new();
            for r in open {
                let name = format!("{:?}", clean_name(&r.network));
                if !open_to.contains(&name) {
                    open_to.push(name);
                }
            }
            let scopes: Vec<String> = other.iter().map(|r| rule_scope(r, overview)).collect();
            match (open_to.is_empty(), scopes.is_empty()) {
                (true, _) => format!("shared: {}", scopes.join("; ")),
                (false, true) => format!("yes (open to {})", open_to.join(", ")),
                (false, false) => format!(
                    "yes (open to {}); shared: {}",
                    open_to.join(", "),
                    scopes.join("; ")
                ),
            }
        }
        Reach::NotShared => "not shared".into(),
        Reach::LoopbackOnly => "no (loopback only)".into(),
        Reach::OtherAddress => "no (not on a mesh address)".into(),
    }
}

/// The local table plus hints. `mesh`: Rayfish status and firewall, when
/// readable.
pub fn render_local(services: &[Service], mesh: Option<(&Overview, &FirewallList)>) -> String {
    let mut out = String::new();
    if services.is_empty() {
        out.push_str("Nothing listens on TCP here (that this user can see).\n");
        return out;
    }
    let rows: Vec<Vec<String>> = services
        .iter()
        .map(|s| {
            vec![
                s.port.to_string(),
                s.bind.to_string(),
                addr_text(&s.addrs),
                s.process_label().unwrap_or_else(|| "-".into()),
                match mesh {
                    Some((o, fw)) => mesh_text(s, o, fw),
                    None => "?".into(),
                },
            ]
        })
        .collect();
    out.push_str(&super::table(
        &["PORT", "BIND", "ADDRESS", "PROCESS", "MESH"],
        &rows,
    ));
    let not_shared = mesh.is_some_and(|(o, fw)| {
        services.iter().any(|s| {
            let ips: Vec<Ipv6Addr> = o.networks.iter().map(|n| n.my_ipv6).collect();
            services::reach(s, fw, &ips, services::has_network_named_any(o)) == Reach::NotShared
        })
    });
    if not_shared {
        // A placeholder, never a network name, inside the command.
        out.push_str(
            "\nOpen one port to your machines with `nestwork share <port>`, or every port \
             of a network with `nestwork open <network>`.\n",
        );
    }
    if services.iter().any(|s| s.bind == Bind::Loopback) {
        let id = mesh.map_or_else(|| "<this machine>".to_owned(), |(o, _)| o.short_id.clone());
        let _ = writeln!(
            out,
            "\nLoopback-only ports are never reachable over the mesh. From another \
             machine, use `nestwork forward {id}:<port>`."
        );
    }
    out
}

/// A peer's list. `label` and the rows must already be cleaned
/// (`PeerServices::cleaned`); the label is printed quoted only.
pub fn render_remote(label: &str, services: &[RemoteService]) -> String {
    if services.is_empty() {
        return format!("Nothing listens on TCP on {label:?} (that its user can see).\n");
    }
    let rows: Vec<Vec<String>> = services
        .iter()
        .map(|s| {
            vec![
                s.port.to_string(),
                s.bind.map_or_else(|| "?".into(), |b| b.to_string()),
                s.process.clone().unwrap_or_else(|| "-".into()),
            ]
        })
        .collect();
    super::table(&["PORT", "BIND", "PROCESS"], &rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_waits_longer_than_the_engine_may_take() {
        // Every step the engine may wait on, counted here rather than taken
        // from `call_timeout`: two Rayfish calls (peer lookup, our own
        // identity), the dial, the request write and the reply read.
        let d = DialOptions::default();
        let steps = nest_core::ray::client::DEFAULT_TIMEOUT * 2
            + d.deadline
            + d.link.write_timeout
            + d.link.read_timeout;
        // ...plus room for the engine's own error to arrive first.
        assert!(
            reply_timeout() >= steps + Duration::from_secs(1),
            "{:?} vs {steps:?}",
            reply_timeout()
        );
    }

    #[test]
    fn remote_render_shows_cleaned_rows() {
        let out = render_remote(
            "desk",
            &[RemoteService {
                port: 22,
                bind: None,
                process: Some("sshd".into()),
            }],
        );
        assert_eq!(out, "PORT  BIND  PROCESS\n22    ?     sshd\n");
        assert!(render_remote("desk", &[]).contains("Nothing listens"));
    }

    #[test]
    fn no_listeners_render_an_empty_list() {
        assert_eq!(
            render_local(&[], None),
            "Nothing listens on TCP here (that this user can see).\n"
        );
    }

    #[test]
    fn local_render_without_rayfish_marks_mesh_unknown() {
        let s = vec![Service {
            port: 5432,
            bind: Bind::Loopback,
            addrs: vec!["127.0.0.1".parse().unwrap()],
            processes: vec!["postgres".into()],
        }];
        let out = render_local(&s, None);
        assert!(
            out.contains("5432  loopback  127.0.0.1  postgres  ?"),
            "{out}"
        );
        assert!(
            out.contains("nestwork forward <this machine>:<port>"),
            "{out}"
        );
    }

    fn overview(networks: &[&str]) -> Overview {
        Overview {
            endpoint_id: "8a88e3dd74".repeat(6) + "abcd",
            short_id: "8a88e3dd74".into(),
            active: true,
            daemon_version: "0.5.21".into(),
            networks: networks
                .iter()
                .zip(1u16..)
                .map(|(n, i)| nest_core::ray::NetworkInfo {
                    name: (*n).into(),
                    role: "member".into(),
                    my_ipv6: Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, i, 1),
                    my_hostname: None,
                    peers: 1,
                    online: 1,
                    incompatible: None,
                    pending_requests: 0,
                })
                .collect(),
            pending_networks: vec![],
            inactive_networks: vec![],
            machines: vec![],
        }
    }

    fn rule(protocol: &str, port: &str, network: &str) -> FirewallRule {
        FirewallRule {
            index: 0,
            direction: "in".into(),
            action: "allow".into(),
            protocol: protocol.into(),
            port: port.into(),
            peer: "any".into(),
            network: network.into(),
            suggested_by: None,
        }
    }

    /// The open rule (`in allow any * any <network>`).
    fn open_rule(network: &str) -> FirewallRule {
        rule("any", "*", network)
    }

    /// Rayfish's defaults (inbound deny) with `rules` in this order.
    fn fw(mut rules: Vec<FirewallRule>) -> FirewallList {
        for (i, r) in rules.iter_mut().enumerate() {
            r.index = i;
        }
        FirewallList {
            default_inbound: "deny".into(),
            default_outbound: "allow".into(),
            reject: false,
            disabled: false,
            rules,
        }
    }

    fn wildcard(port: u16) -> Service {
        Service {
            port,
            bind: Bind::Wildcard,
            addrs: vec!["::".parse().unwrap()],
            processes: vec!["python".into()],
        }
    }

    fn loopback(port: u16) -> Service {
        Service {
            port,
            bind: Bind::Loopback,
            addrs: vec!["127.0.0.1".parse().unwrap()],
            processes: vec!["postgres".into()],
        }
    }

    fn mesh_cell(out: &str, port: u16) -> String {
        let header = out.lines().next().unwrap();
        let col = header.find("MESH").unwrap();
        let row = out
            .lines()
            .find(|l| l.starts_with(&format!("{port} ")))
            .unwrap_or_else(|| panic!("no row for {port}:\n{out}"));
        row[col..].to_owned()
    }

    /// No network name between backticks: commands use `<network>`.
    fn assert_no_name_in_commands(out: &str, names: &[&str]) {
        for (i, span) in out.split('`').enumerate() {
            if i % 2 == 1 {
                let words: Vec<&str> = span
                    .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
                    .collect();
                for n in names {
                    assert!(!words.contains(n), "{n:?} inside `{span}`:\n{out}");
                }
            }
        }
    }

    #[test]
    fn open_network_shows_open_to_its_name() {
        let o = overview(&["home", "work"]);
        let services = [wildcard(8000), wildcard(9000), loopback(5432)];
        let cases = [
            (fw(vec![open_rule("home")]), r#"yes (open to "home")"#),
            (
                fw(vec![open_rule("home"), open_rule("work")]),
                r#"yes (open to "home", "work")"#,
            ),
            (
                fw(vec![rule("any", "0-65535", "home")]),
                r#"yes (open to "home")"#,
            ),
            (
                fw(vec![FirewallRule {
                    suggested_by: Some("home".into()),
                    ..open_rule("home")
                }]),
                r#"yes (open to "home")"#,
            ),
            (
                fw(vec![rule("tcp", "8000", "work"), open_rule("home")]),
                r#"yes (open to "home"); shared: any peer on "work""#,
            ),
            // Not the open rule: as before.
            (
                fw(vec![rule("tcp", "8000", "home")]),
                r#"shared: any peer on "home""#,
            ),
            (
                fw(vec![open_rule("any")]),
                "shared: any peer on any network",
            ),
        ];
        for (f, want) in cases {
            let out = render_local(&services, Some((&o, &f)));
            eprintln!("{out}");
            assert_eq!(mesh_cell(&out, 8000), want, "{f:?}");
            assert_eq!(mesh_cell(&out, 5432), "no (loopback only)");
            assert!(
                out.contains("use `nestwork forward 8a88e3dd74:<port>`."),
                "{out}"
            );
            assert_no_name_in_commands(&out, &["home", "work"]);
        }
    }

    #[test]
    fn hint_names_share_and_open() {
        let o = overview(&["home", "work"]);
        // 9000 is shared on `work` only; 8000 is not shared at all.
        let f = fw(vec![open_rule("home"), rule("tcp", "9000", "work")]);
        let services = [wildcard(9000), loopback(5432)];
        let out = render_local(&services, Some((&o, &f)));
        eprintln!("{out}");
        assert!(!out.contains("nestwork share"), "all reachable:\n{out}");

        let f = fw(vec![rule("tcp", "9000", "work")]);
        let services = [wildcard(8000), wildcard(9000), loopback(5432)];
        let out = render_local(&services, Some((&o, &f)));
        eprintln!("{out}");
        assert_eq!(mesh_cell(&out, 8000), "not shared");
        assert!(
            out.contains(
                "\nOpen one port to your machines with `nestwork share <port>`, or every \
                 port of a network with `nestwork open <network>`.\n"
            ),
            "{out}"
        );
        assert_no_name_in_commands(&out, &["home", "work"]);
    }

    #[test]
    fn network_named_any_beside_an_open_network() {
        // A rule shown on `any` may be the network `any` only: not "open".
        let o = overview(&["any", "home"]);
        let f = fw(vec![open_rule("home")]);
        let out = render_local(&[wildcard(8000)], Some((&o, &f)));
        assert_eq!(mesh_cell(&out, 8000), r#"yes (open to "home")"#);
        let f = fw(vec![open_rule("any")]);
        let out = render_local(&[wildcard(8000)], Some((&o, &f)));
        assert_eq!(mesh_cell(&out, 8000), "shared: any peer on any network");
    }
}
