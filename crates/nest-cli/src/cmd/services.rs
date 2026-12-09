//! `nestwork services`. Slice S9.
//!
//! Without a peer: the TCP ports listening on this machine and whether your
//! other machines can reach each one over the mesh (bind address plus this
//! machine's Rayfish firewall; a port that is reachable because its network
//! is open to every port shows `yes (open to "<name>")`). Works without
//! Rayfish; the MESH column is then `?`. A program that listens on IPv4 only
//! (`0.0.0.0`) shows `no (IPv4 only)` where it does not reach the mesh, with
//! one hint ([`ipv4_only_hint`]): on Linux and macOS, Rayfish passes such a
//! port on below 32768; on Windows, Nestwork's engine does (its IPv4 bridge,
//! asked with [`ask_bridge`]), and such a port shows
//! `yes (bridged by Nestwork)`.
//!
//! With a peer: that machine's list over nest-link, asked by the running
//! engine (`nestwork daemon`) like `clip pull`: the peer answers approved
//! engines only, and its answer is used only if it is approved here.

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv6Addr};
use std::process::ExitCode;
use std::time::Duration;

use nest_core::NestError;
use nest_core::Paths;
use nest_core::control::ControlClient;
use nest_core::link::DialOptions;
use nest_core::ray::Overview;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{FirewallList, FirewallRule, RESERVED_NETWORK_NAME, RayAdmin};
use nest_core::services::bridge::{self, BridgeView};
use nest_core::services::{self, Bind, HostOs, Ipv4Only, Reach, RemoteService, ScanSkip, Service};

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
    let os = HostOs::current();
    let (bridge, skip) = match os {
        HostOs::Windows => ask_bridge().await,
        HostOs::Linux | HostOs::Macos => (BridgeView::NotAsked, ScanSkip::default()),
    };
    let services = services::scan_except(&skip).await?;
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
        Ok((overview, fw)) => print!(
            "{}",
            render_local(&services, Some((&overview, &fw)), os, &bridge)
        ),
        Err(e) => {
            print!("{}", render_local(&services, None, os, &bridge));
            println!("Cannot tell what the mesh reaches: {e}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// How long `services` waits for the engine's bridge state.
const BRIDGE_TIMEOUT: Duration = Duration::from_secs(3);

/// The engine's IPv4 bridge (Windows): its state, [`BridgeView::NoEngine`]
/// when no engine runs or it is older than the bridge, else
/// [`BridgeView::Unknown`]; and the listeners the scan leaves out (the
/// bridge's own, which are not services of this machine): the sockets the
/// engine reports, and every mesh-address listener of the engine's process
/// (from its pipe record), so they stay out when it cannot be asked.
async fn ask_bridge() -> (BridgeView, ScanSkip) {
    let Ok(paths) = Paths::from_env() else {
        return (BridgeView::Unknown, ScanSkip::default());
    };
    let client = ControlClient::new(&paths).with_reply_timeout(BRIDGE_TIMEOUT);
    let view = match client.bridge().await {
        Ok(Some(status)) => BridgeView::Engine(status),
        Ok(None) | Err(NestError::EngineUnavailable { .. }) => BridgeView::NoEngine,
        Err(_) => BridgeView::Unknown,
    };
    let skip = ScanSkip {
        sockets: match &view {
            BridgeView::Engine(s) => s.sockets(),
            _ => Default::default(),
        },
        engine_pid: client.engine_pid().await,
    };
    (view, skip)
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

/// In, allow, every protocol, every port (`*`, or `0-65535` from
/// `--port '*'`), any peer, any origin: a rule that lets a network's
/// machines reach every port here (the shape `services::network_access`
/// counts as open).
fn allows_everything(rule: &FirewallRule) -> bool {
    rule.direction == "in"
        && rule.action == "allow"
        && rule.protocol == "any"
        && (rule.port == "*" || rule.port == "0-65535")
        && rule.peer == "any"
}

/// This machine has joined `network` (`Overview.networks`).
fn joined(overview: &Overview, network: &str) -> bool {
    overview.networks.iter().any(|n| n.name == network)
}

/// [`services::reach`] without allow-all rules for a network this machine
/// has not joined (left over after `ray leave`, or a network still waiting
/// or saved): Rayfish lets a rule's network match only peers that share it
/// with us now (rf:src/firewall.rs:577-583), so nobody comes in through
/// them. `status` notes the left-over ones. If nothing else opens the port,
/// it is [`Reach::NotShared`]. One [`Reach`] per service, in order. `os`:
/// this machine's ([`HostOs::current`]).
fn mesh_reaches(
    services: &[Service],
    overview: &Overview,
    fw: &FirewallList,
    os: HostOs,
    bridge: &BridgeView,
) -> Vec<Reach> {
    let mesh_ips: Vec<Ipv6Addr> = overview.networks.iter().map(|n| n.my_ipv6).collect();
    let any_net = services::has_network_named_any(overview);
    services
        .iter()
        .map(|s| {
            joined_only(
                services::reach(s, fw, &mesh_ips, any_net, os, bridge),
                overview,
            )
        })
        .collect()
}

/// [`mesh_reaches`] for one service: drop allow-all rules of networks this
/// machine has not joined.
fn joined_only(reach: Reach, overview: &Overview) -> Reach {
    match reach {
        Reach::Shared(rules) => {
            let rules: Vec<FirewallRule> = rules
                .into_iter()
                .filter(|r| {
                    !allows_everything(r)
                        || r.network == RESERVED_NETWORK_NAME
                        || joined(overview, &r.network)
                })
                .collect();
            if rules.is_empty() {
                Reach::NotShared
            } else {
                Reach::Shared(rules)
            }
        }
        other => other,
    }
}

/// The MESH words for an allow-all `rule` that opens its network
/// ([`services::network_access`]): `open to "home"` when a rule this machine
/// added opens it ([`services::Access::local_rule`]: what `nestwork open` adds and
/// `nestwork close` removes, or an allow-all for every network); with
/// `, suggested by the network` when the rule that opens it is the
/// coordinator's suggestion instead ([`services::Access::OpenBySuggestion`], `status`
/// says `open (suggested by the network)`; `close` does not remove it).
/// `None` for any other rule, a rule shown on `any`, or a network that a
/// deny rule keeps closed; those read as `shared: ...`. Firewall off and
/// default allow never get here: [`services::reach`] gives [`Reach::Open`].
fn open_label(rule: &FirewallRule, fw: &FirewallList, overview: &Overview) -> Option<String> {
    if !allows_everything(rule) || rule.network == RESERVED_NETWORK_NAME {
        return None;
    }
    let name = format!("{:?}", clean_name(&rule.network));
    let access = services::network_access(fw, &rule.network, overview);
    if !access.is_open() {
        return None;
    }
    if access.local_rule().is_none() && access.rule().is_some() {
        return Some(format!("open to {name}, suggested by the network"));
    }
    Some(format!("open to {name}"))
}

fn mesh_text(reach: &Reach, overview: &Overview, fw: &FirewallList) -> String {
    match reach {
        Reach::Open => "yes (firewall allows all)".into(),
        Reach::Shared(rules) => {
            // Every allow-all rule of an open network folds into one entry.
            let mut open: Vec<String> = Vec::new();
            let mut scopes: Vec<String> = Vec::new();
            for r in rules {
                match open_label(r, fw, overview) {
                    Some(label) if !open.contains(&label) => open.push(label),
                    Some(_) => {}
                    None => scopes.push(rule_scope(r, overview)),
                }
            }
            match (open.is_empty(), scopes.is_empty()) {
                (true, _) => format!("shared: {}", scopes.join("; ")),
                (false, true) => format!("yes ({})", open.join("; ")),
                (false, false) => {
                    format!("yes ({}); shared: {}", open.join("; "), scopes.join("; "))
                }
            }
        }
        Reach::NotShared => "not shared".into(),
        Reach::LoopbackOnly => "no (loopback only)".into(),
        Reach::OtherAddress => "no (not on a mesh address)".into(),
        Reach::Ipv4Only(Ipv4Only::EngineUnknown) => "? (IPv4 only)".into(),
        Reach::Ipv4Only(Ipv4Only::FirewallBlocks) => {
            "no (Windows Firewall blocks this program)".into()
        }
        Reach::Ipv4Only(_) => "no (IPv4 only)".into(),
        Reach::Bridged => "yes (bridged by Nestwork)".into(),
    }
}

/// Why your machines cannot reach a program that listens on IPv4 only
/// ([`Reach::Ipv4Only`]): one sentence, also used by `share`.
pub(crate) fn ipv4_only_reason(why: Ipv4Only) -> String {
    const V4: &str = "programs that listen on IPv4 only (0.0.0.0)";
    match why {
        Ipv4Only::HighPort => format!(
            "Rayfish does not pass {V4} on to your machines on ports from {} up.",
            services::V4_BRIDGE_PORT_LIMIT
        ),
        Ipv4Only::BridgeHighPort => format!(
            "Nestwork does not pass {V4} on to your machines on ports from {} up.",
            bridge::PORT_LIMIT
        ),
        Ipv4Only::NotPassedOn => format!(
            "Nestwork passes {V4} on to your machines only on open networks \
             (`nestwork open <network>`)."
        ),
        Ipv4Only::NoEngine => format!(
            "No Nestwork engine that passes {V4} on to your machines runs here (the Nestwork \
             app and `nestwork daemon` run one)."
        ),
        Ipv4Only::EngineUnknown => {
            format!("Nestwork could not ask its engine whether it passes {V4} on to your machines.")
        }
        Ipv4Only::Stopped => format!(
            "Nestwork's engine stopped passing {V4} on to your machines after an error (its log \
             says more); it starts again with the engine."
        ),
        Ipv4Only::BridgeOff => format!(
            "Nestwork does not pass {V4} on to your machines: `{}` is `false` under `[{}]` in \
             config.toml, or config.toml cannot be read.",
            bridge::CONFIG_KEY,
            bridge::CONFIG_SECTION
        ),
        Ipv4Only::CheckFailed => format!(
            "Nestwork's engine could not read Rayfish or the listening ports at its last \
             check, so it passes no {V4} on to your machines."
        ),
        Ipv4Only::Standby => format!(
            "Nestwork passes {V4} on to your machines only while Rayfish is connected, and it is \
             on standby."
        ),
        Ipv4Only::NoOpenNetwork => format!(
            "Nestwork passes {V4} on to your machines only on open networks, and none of this \
             machine's networks is open (`nestwork open <network>`)."
        ),
        Ipv4Only::Reserved => format!(
            "Nestwork does not pass {V4} on to your machines on ports reserved for Rayfish's mesh \
             SSH."
        ),
        Ipv4Only::SpecificIpv4 => format!(
            "Nestwork does not pass {V4} on to your machines on a port where a program also \
             listens on one of this machine's own IPv4 addresses."
        ),
        Ipv4Only::FirewallUnknown => format!(
            "Nestwork passes {V4} on to your machines only once it has read Windows Firewall's \
             rules, and it could not read them (yet)."
        ),
        Ipv4Only::FirewallBlocks => {
            "Windows Firewall blocks this program on private networks, and Nestwork treats your \
             machines like a private network, so it does not pass the program on to them."
                .into()
        }
        Ipv4Only::NoHostIpv4 => format!(
            "Nestwork passes {V4} on to your machines at this machine's IPv4 address, and it \
             found none it can use."
        ),
        Ipv4Only::TooMany => format!(
            "Nestwork passes at most {} ports of {V4} on to your machines, the lowest first.",
            bridge::MAX_PORTS
        ),
        Ipv4Only::CannotListen => {
            "Nestwork's engine could not listen on the mesh address on this port (its log says \
             why)."
                .into()
        }
        Ipv4Only::NotYet => format!(
            "Nestwork's engine checks for {V4} again {} seconds after each check ends and has not \
             passed this one on yet.",
            bridge::RESCAN_INTERVAL.as_secs()
        ),
    }
}

/// The fix for [`ipv4_only_reason`], without a closing period: `program`
/// keeps `0.0.0.0` (IPv4 clients) and adds `::`. Also used by `share`.
pub(crate) fn ipv4_only_fix(program: &str) -> String {
    format!("Make {program} also listen on `::` (IPv6)")
}

/// The one line under the table for the rows that read `no (IPv4 only)`:
/// why, and the fix. `rows`: those services, with why. The process names
/// are this machine's own (cleaned by the scan), never peer text.
fn ipv4_only_hint(rows: &[(&Service, Ipv4Only)]) -> Option<String> {
    let (first, why) = rows.first()?;
    let program = match (rows.len(), first.process_label()) {
        (1, Some(name)) => format!("{name:?}"),
        (1, None) => "this program".to_owned(),
        _ => "these programs".to_owned(),
    };
    let fix = match why {
        // Listening on `::` too would not help: Windows Firewall filters
        // that listener for the mesh itself.
        Ipv4Only::FirewallBlocks => format!(
            "If your machines should reach {program}, remove the inbound rule that blocks it in \
             Windows Firewall (wf.msc)"
        ),
        _ => ipv4_only_fix(&program),
    };
    Some(format!(
        "{} {fix}, then check again.",
        ipv4_only_reason(*why)
    ))
}

/// The local table plus hints. `mesh`: Rayfish status and firewall, when
/// readable. `os`: this machine's ([`HostOs::current`]); a parameter so
/// tests show every OS's texts on every OS.
pub fn render_local(
    services: &[Service],
    mesh: Option<(&Overview, &FirewallList)>,
    os: HostOs,
    bridge: &BridgeView,
) -> String {
    let mut out = String::new();
    if services.is_empty() {
        out.push_str("Nothing listens on TCP here (that this user can see).\n");
        return out;
    }
    let reaches: Option<Vec<Reach>> = mesh.map(|(o, fw)| mesh_reaches(services, o, fw, os, bridge));
    let rows: Vec<Vec<String>> = services
        .iter()
        .enumerate()
        .map(|(i, s)| {
            vec![
                s.port.to_string(),
                s.bind.to_string(),
                addr_text(&s.addrs),
                s.process_label().unwrap_or_else(|| "-".into()),
                match (mesh, &reaches) {
                    (Some((o, fw)), Some(r)) => mesh_text(&r[i], o, fw),
                    _ => "?".into(),
                },
            ]
        })
        .collect();
    let reaches = reaches.unwrap_or_default();
    out.push_str(&super::table(
        &["PORT", "BIND", "ADDRESS", "PROCESS", "MESH"],
        &rows,
    ));
    if reaches.contains(&Reach::NotShared) {
        // A placeholder, never a network name, inside the command.
        out.push_str(
            "\nOpen one port to your machines with `nestwork share <port>`, or every port \
             of a network with `nestwork open <network>`.\n",
        );
    }
    let ipv4_only: Vec<(&Service, Ipv4Only)> = services
        .iter()
        .zip(&reaches)
        .filter_map(|(s, r)| match r {
            Reach::Ipv4Only(why) => Some((s, *why)),
            _ => None,
        })
        .collect();
    if let Some(hint) = ipv4_only_hint(&ipv4_only) {
        let _ = writeln!(out, "\n{hint}");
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
            render_local(&[], None, HostOs::Linux, &BridgeView::NotAsked),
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
        let out = render_local(&s, None, HostOs::Linux, &BridgeView::NotAsked);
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

    /// The coordinator's allow-all suggestion for `network`.
    fn suggested(network: &str) -> FirewallRule {
        FirewallRule {
            suggested_by: Some(network.into()),
            ..open_rule(network)
        }
    }

    /// `in deny any * any <network>`.
    fn deny_all(network: &str) -> FirewallRule {
        FirewallRule {
            action: "deny".into(),
            ..open_rule(network)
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

    /// Listens on `0.0.0.0` only.
    fn v4_only(port: u16, process: Option<&str>) -> Service {
        Service {
            port,
            bind: Bind::Wildcard,
            addrs: vec!["0.0.0.0".parse().unwrap()],
            processes: process.into_iter().map(Into::into).collect(),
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

    #[test]
    fn open_network_shows_open_to_its_name() {
        let o = overview(&["home", "work"]);
        let services = [wildcard(8000), wildcard(9000), loopback(5432)];
        let cases = [
            (fw(vec![open_rule("home")]), r#"yes (open to "home")"#),
            (
                fw(vec![open_rule("home"), open_rule("work")]),
                r#"yes (open to "home"; open to "work")"#,
            ),
            (
                fw(vec![rule("any", "0-65535", "home")]),
                r#"yes (open to "home")"#,
            ),
            (
                fw(vec![suggested("home")]),
                r#"yes (open to "home", suggested by the network)"#,
            ),
            (
                fw(vec![open_rule("home"), suggested("work")]),
                r#"yes (open to "home"; open to "work", suggested by the network)"#,
            ),
            // S1: every allow-all rule of an open network folds into one entry.
            (
                fw(vec![open_rule("home"), suggested("home")]),
                r#"yes (open to "home")"#,
            ),
            (
                fw(vec![open_rule("home"), rule("any", "0-65535", "home")]),
                r#"yes (open to "home")"#,
            ),
            // A deny-all before it keeps "home" closed: no "open" wording.
            (
                fw(vec![deny_all("home"), open_rule("home")]),
                r#"shared: any peer on "home""#,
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
            let out = render_local(
                &services,
                Some((&o, &f)),
                HostOs::Linux,
                &BridgeView::NotAsked,
            );
            eprintln!("{out}");
            assert_eq!(mesh_cell(&out, 8000), want, "{f:?}");
            assert_eq!(mesh_cell(&out, 5432), "no (loopback only)");
            assert!(
                out.contains("use `nestwork forward 8a88e3dd74:<port>`."),
                "{out}"
            );
            crate::cmd::status::assert_no_name_in_commands(&out, &["home", "work", "gone"]);
        }
    }

    /// The mesh SSH rule (`ray firewall ssh on`) is known by its shape
    /// (`services::is_mesh_ssh_rule`), never by the name "ssh": a network
    /// called `ssh` opened by its own suggestion still reads as open.
    #[test]
    fn mesh_ssh_rule_and_a_network_named_ssh() {
        let o = overview(&["home", "ssh"]);
        let ssh = FirewallRule {
            protocol: "tcp".into(),
            port: "22".into(),
            suggested_by: Some("ssh".into()),
            ..open_rule("any")
        };
        assert!(services::is_mesh_ssh_rule(&ssh));
        let f = fw(vec![open_rule("home"), ssh]);
        let out = render_local(
            &[wildcard(22), wildcard(8000)],
            Some((&o, &f)),
            HostOs::Linux,
            &BridgeView::NotAsked,
        );
        eprintln!("{out}");
        assert_eq!(
            mesh_cell(&out, 22),
            r#"yes (open to "home"); shared: any peer on any network"#
        );
        assert_eq!(mesh_cell(&out, 8000), r#"yes (open to "home")"#);

        let f = fw(vec![suggested("ssh")]);
        assert!(!services::is_mesh_ssh_rule(&f.rules[0]));
        let out = render_local(
            &[wildcard(8000)],
            Some((&o, &f)),
            HostOs::Linux,
            &BridgeView::NotAsked,
        );
        assert_eq!(
            mesh_cell(&out, 8000),
            r#"yes (open to "ssh", suggested by the network)"#
        );
        crate::cmd::status::assert_no_name_in_commands(&out, &["home", "ssh"]);
    }

    /// I2: an open rule left for a network this machine is not on lets
    /// nobody in (Rayfish matches only peers that share the network with us,
    /// rf:src/firewall.rs:577-583): MESH shows nothing for it.
    #[test]
    fn left_over_open_rule_is_not_reachable() {
        let mut o = overview(&["home"]);
        let services = [wildcard(8000)];
        let hint = "`nestwork share <port>`";

        let f = fw(vec![open_rule("gone")]);
        let out = render_local(
            &services,
            Some((&o, &f)),
            HostOs::Linux,
            &BridgeView::NotAsked,
        );
        eprintln!("{out}");
        assert_eq!(mesh_cell(&out, 8000), "not shared");
        assert!(out.contains(hint), "{out}");

        // Beside a real share, only the share shows.
        let f = fw(vec![open_rule("gone"), rule("tcp", "8000", "home")]);
        let out = render_local(
            &services,
            Some((&o, &f)),
            HostOs::Linux,
            &BridgeView::NotAsked,
        );
        assert_eq!(mesh_cell(&out, 8000), r#"shared: any peer on "home""#);

        // Beside an open network, only that one.
        let f = fw(vec![open_rule("gone"), open_rule("home")]);
        let out = render_local(
            &services,
            Some((&o, &f)),
            HostOs::Linux,
            &BridgeView::NotAsked,
        );
        assert_eq!(mesh_cell(&out, 8000), r#"yes (open to "home")"#);

        // Waiting or saved networks have no machines in yet either.
        o.pending_networks = vec!["gone".into()];
        let f = fw(vec![open_rule("gone")]);
        let out = render_local(
            &services,
            Some((&o, &f)),
            HostOs::Linux,
            &BridgeView::NotAsked,
        );
        assert_eq!(mesh_cell(&out, 8000), "not shared");
        crate::cmd::status::assert_no_name_in_commands(&out, &["home", "gone"]);
    }

    #[test]
    fn hint_names_share_and_open() {
        let o = overview(&["home", "work"]);
        // 9000 is shared on `work` only; 8000 is not shared at all.
        let f = fw(vec![open_rule("home"), rule("tcp", "9000", "work")]);
        let services = [wildcard(9000), loopback(5432)];
        let out = render_local(
            &services,
            Some((&o, &f)),
            HostOs::Linux,
            &BridgeView::NotAsked,
        );
        eprintln!("{out}");
        assert!(!out.contains("nestwork share"), "all reachable:\n{out}");

        let f = fw(vec![rule("tcp", "9000", "work")]);
        let services = [wildcard(8000), wildcard(9000), loopback(5432)];
        let out = render_local(
            &services,
            Some((&o, &f)),
            HostOs::Linux,
            &BridgeView::NotAsked,
        );
        eprintln!("{out}");
        assert_eq!(mesh_cell(&out, 8000), "not shared");
        assert!(
            out.contains(
                "\nOpen one port to your machines with `nestwork share <port>`, or every \
                 port of a network with `nestwork open <network>`.\n"
            ),
            "{out}"
        );
        crate::cmd::status::assert_no_name_in_commands(&out, &["home", "work", "gone"]);
    }

    #[test]
    fn network_named_any_beside_an_open_network() {
        // A rule shown on `any` may be the network `any` only: not "open".
        let o = overview(&["any", "home"]);
        let f = fw(vec![open_rule("home")]);
        let out = render_local(
            &[wildcard(8000)],
            Some((&o, &f)),
            HostOs::Linux,
            &BridgeView::NotAsked,
        );
        assert_eq!(mesh_cell(&out, 8000), r#"yes (open to "home")"#);
        let f = fw(vec![open_rule("any")]);
        let out = render_local(
            &[wildcard(8000)],
            Some((&o, &f)),
            HostOs::Linux,
            &BridgeView::NotAsked,
        );
        assert_eq!(mesh_cell(&out, 8000), "shared: any peer on any network");
    }

    const WINDOWS_HINT: &str = "\nNo Nestwork engine that passes programs that listen on IPv4 \
         only (0.0.0.0) on to your machines runs here (the Nestwork app and `nestwork daemon` \
         run one). Make \"python\" also listen on `::` (IPv6), then check again.\n";
    const HIGH_PORT_HINT: &str = "\nRayfish does not pass programs that listen on IPv4 only \
         (0.0.0.0) on to your machines on ports from 32768 up. Make \"python\" also listen on \
         `::` (IPv6), then check again.\n";

    /// Windows without an engine: an IPv4-only program is not reachable,
    /// whatever the firewall says; one hint names it. `::` and dual-stack
    /// rows are unchanged.
    #[test]
    fn windows_ipv4_only_without_an_engine_is_not_reachable() {
        let no = BridgeView::NoEngine;
        let o = overview(&["home"]);
        let f = fw(vec![open_rule("home")]);
        let mut both = v4_only(9001, Some("node"));
        both.addrs.push("::".parse().unwrap());
        let services = [
            loopback(5432),
            v4_only(8000, Some("python")),
            wildcard(9000),
            both,
        ];
        let out = render_local(&services, Some((&o, &f)), HostOs::Windows, &no);
        eprintln!("{out}");
        assert_eq!(mesh_cell(&out, 8000), "no (IPv4 only)");
        assert_eq!(mesh_cell(&out, 9000), r#"yes (open to "home")"#);
        assert_eq!(mesh_cell(&out, 9001), r#"yes (open to "home")"#);
        assert_eq!(mesh_cell(&out, 5432), "no (loopback only)");
        assert_eq!(out.matches(WINDOWS_HINT).count(), 1, "{out}");
        assert!(!out.contains("32768"), "{out}");
        assert!(!out.contains("nestwork share"), "{out}");

        // Not shared either: still `no (IPv4 only)`, and no share hint for it.
        let out = render_local(
            &services[..2],
            Some((&o, &fw(vec![]))),
            HostOs::Windows,
            &no,
        );
        assert_eq!(mesh_cell(&out, 8000), "no (IPv4 only)");
        assert!(!out.contains("nestwork share"), "{out}");
        assert_eq!(out.matches(WINDOWS_HINT).count(), 1, "{out}");

        // Several such rows, or no process name: one hint, no name.
        let out = render_local(
            &[v4_only(8000, Some("python")), v4_only(8001, None)],
            Some((&o, &f)),
            HostOs::Windows,
            &no,
        );
        assert_eq!(mesh_cell(&out, 8001), "no (IPv4 only)");
        assert_eq!(out.matches("No Nestwork engine").count(), 1, "{out}");
        assert!(
            out.contains("Make these programs also listen on `::` (IPv6), then check again."),
            "{out}"
        );
        let out = render_local(&[v4_only(8001, None)], Some((&o, &f)), HostOs::Windows, &no);
        assert!(
            out.contains("Make this program also listen on `::` (IPv6), then check again."),
            "{out}"
        );
    }

    fn bridging(ports: &[u16]) -> bridge::BridgeStatus {
        bridge::BridgeStatus {
            running: true,
            checked: true,
            enabled: true,
            open_addrs: vec!["200::1".parse().unwrap()],
            host_ipv4: true,
            ports: ports
                .iter()
                .map(|p| bridge::BridgedPort {
                    port: *p,
                    addrs: vec!["200::1".parse().unwrap()],
                })
                .collect(),
            ..bridge::BridgeStatus::default()
        }
    }

    /// Windows with the engine's bridge: a bridged port reads
    /// `yes (bridged by Nestwork)` while the firewall lets the network in;
    /// a port it does not bridge keeps the L7 text, with the engine's reason.
    #[test]
    fn windows_bridged_ports() {
        let o = overview(&["home"]);
        let open = fw(vec![open_rule("home")]);
        let view = BridgeView::Engine(bridging(&[8000]));
        let services = [
            v4_only(8000, Some("python")),
            v4_only(8001, Some("node")),
            wildcard(9000),
        ];
        let out = render_local(&services, Some((&o, &open)), HostOs::Windows, &view);
        eprintln!("{out}");
        assert_eq!(mesh_cell(&out, 8000), "yes (bridged by Nestwork)");
        assert_eq!(mesh_cell(&out, 9000), r#"yes (open to "home")"#);
        assert_eq!(mesh_cell(&out, 8001), "no (IPv4 only)");
        assert!(
            out.contains(
                "\nNestwork's engine checks for programs that listen on IPv4 only (0.0.0.0) \
                 again 15 seconds after each check ends and has not passed this one on yet. \
                 Make \"node\" also listen on `::` (IPv6), then check again.\n"
            ),
            "{out}"
        );
        // Only the bridged row: no hint at all.
        let out = render_local(&services[..1], Some((&o, &open)), HostOs::Windows, &view);
        assert!(!out.contains("IPv4"), "{out}");

        // Closed since the engine's last check: not reachable.
        let out = render_local(
            &services[..1],
            Some((&o, &fw(vec![]))),
            HostOs::Windows,
            &view,
        );
        assert_eq!(mesh_cell(&out, 8000), "not shared");

        // The engine could not be asked: `?`, and why.
        let out = render_local(
            &services[..1],
            Some((&o, &open)),
            HostOs::Windows,
            &BridgeView::Unknown,
        );
        assert_eq!(mesh_cell(&out, 8000), "? (IPv4 only)");
        assert!(out.contains("could not ask its engine"), "{out}");

        // Each reason the engine reports, in the hint.
        let reasons: [(bridge::BridgeStatus, &str); 4] = [
            (
                bridge::BridgeStatus {
                    enabled: false,
                    ..bridging(&[])
                },
                "`ipv4_bridge` is `false` under `[services]` in config.toml",
            ),
            (
                bridge::BridgeStatus {
                    open_addrs: vec![],
                    ..bridging(&[])
                },
                "none of this machine's networks is open",
            ),
            (
                bridge::BridgeStatus {
                    too_many: vec![8000],
                    ..bridging(&[])
                },
                "at most 64 ports",
            ),
            (
                bridge::BridgeStatus {
                    cannot_listen: vec![8000],
                    ..bridging(&[])
                },
                "could not listen on the mesh address",
            ),
        ];
        for (status, want) in reasons {
            let out = render_local(
                &services[..1],
                Some((&o, &open)),
                HostOs::Windows,
                &BridgeView::Engine(status),
            );
            assert_eq!(mesh_cell(&out, 8000), "no (IPv4 only)");
            assert!(out.contains(want), "{want}: {out}");
        }

        // From port 32768 up: never, and Nestwork (not Rayfish) says so.
        let out = render_local(
            &[v4_only(40000, Some("python"))],
            Some((&o, &open)),
            HostOs::Windows,
            &BridgeView::Engine(bridging(&[40000])),
        );
        assert_eq!(mesh_cell(&out, 40000), "no (IPv4 only)");
        assert!(
            out.contains(
                "Nestwork does not pass programs that listen on IPv4 only (0.0.0.0) on \
                 to your machines on ports from 32768 up."
            ),
            "{out}"
        );
    }

    /// Every reason has one sentence ending in a period, and none names
    /// Rayfish but the Linux/macOS one.
    #[test]
    fn ipv4_only_reasons_are_sentences() {
        use Ipv4Only::*;
        for why in [
            HighPort,
            BridgeHighPort,
            NotPassedOn,
            NoEngine,
            EngineUnknown,
            Stopped,
            BridgeOff,
            CheckFailed,
            Standby,
            NoOpenNetwork,
            Reserved,
            SpecificIpv4,
            FirewallUnknown,
            FirewallBlocks,
            NoHostIpv4,
            TooMany,
            CannotListen,
            NotYet,
        ] {
            let text = ipv4_only_reason(why);
            assert!(text.ends_with('.'), "{why:?}: {text}");
            assert_eq!(text.contains("Rayfish does not"), why == HighPort, "{text}");
            // No promise of a time the code does not keep.
            assert!(!text.contains("within"), "{text}");
        }
        assert!(ipv4_only_reason(Reserved).contains("Rayfish's mesh SSH"));
        assert!(ipv4_only_reason(Standby).contains("standby"));
    }

    /// A port Windows Firewall blocks: its own MESH words, and the fix is
    /// the firewall rule, not `::`.
    #[test]
    fn windows_firewall_blocked_port() {
        let o = overview(&["home"]);
        let f = fw(vec![open_rule("home")]);
        let status = bridge::BridgeStatus {
            firewall_blocked: vec![8000],
            ..bridging(&[])
        };
        let out = render_local(
            &[v4_only(8000, Some("python"))],
            Some((&o, &f)),
            HostOs::Windows,
            &BridgeView::Engine(status),
        );
        assert!(
            out.contains("no (Windows Firewall blocks this program)"),
            "{out}"
        );
        assert!(out.contains("wf.msc"), "{out}");
        assert!(!out.contains("listen on `::`"), "{out}");
    }

    /// Linux and macOS: Rayfish passes an IPv4-only program on below port
    /// 32768 (MESH as before, no hint); from 32768 up it does not.
    #[test]
    fn linux_and_macos_ipv4_only_by_port() {
        let o = overview(&["home"]);
        let f = fw(vec![open_rule("home")]);
        for os in [HostOs::Linux, HostOs::Macos] {
            let out = render_local(
                &[v4_only(8000, Some("python")), wildcard(40001)],
                Some((&o, &f)),
                os,
                &BridgeView::NotAsked,
            );
            eprintln!("{out}");
            assert_eq!(mesh_cell(&out, 8000), r#"yes (open to "home")"#);
            assert_eq!(mesh_cell(&out, 40001), r#"yes (open to "home")"#);
            assert!(!out.contains("IPv4 only"), "{out}");

            let out = render_local(
                &[v4_only(8000, None)],
                Some((&o, &fw(vec![]))),
                os,
                &BridgeView::NotAsked,
            );
            assert_eq!(mesh_cell(&out, 8000), "not shared");

            let out = render_local(
                &[v4_only(8000, None), v4_only(40000, Some("python"))],
                Some((&o, &f)),
                os,
                &BridgeView::NotAsked,
            );
            eprintln!("{out}");
            assert_eq!(mesh_cell(&out, 8000), r#"yes (open to "home")"#);
            assert_eq!(mesh_cell(&out, 40000), "no (IPv4 only)");
            assert_eq!(out.matches(HIGH_PORT_HINT).count(), 1, "{out}");
            assert!(!out.contains("reach only programs"), "{out}");
        }
    }

    /// Without Rayfish the MESH column is `?` and no IPv4 hint is shown.
    #[test]
    fn ipv4_only_hint_needs_the_mesh_view() {
        for os in [HostOs::Linux, HostOs::Macos, HostOs::Windows] {
            let out = render_local(
                &[v4_only(40000, Some("python"))],
                None,
                os,
                &BridgeView::NotAsked,
            );
            assert_eq!(mesh_cell(&out, 40000), "?");
            assert!(!out.contains("IPv4"), "{out}");
        }
    }
}
