//! `nestwork status`. Slice S1; ACCESS column slice L3 (plan-lan-access §2.4);
//! the host-firewall lines slice L5 (§2.5); the system info port line M-R6.

use std::fmt::Write as _;
use std::net::Ipv6Addr;
use std::process::ExitCode;

use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{FirewallList, RESERVED_NETWORK_NAME, RayAdmin};
use nest_core::ray::{Machine, NetworkInfo, Overview};
use nest_core::services::host_fw;
use nest_core::services::{self, Access, device_os};

use super::open::host_firewall_text;
use super::peers::{NO_NETWORKS, table};

/// Show this machine, its Rayfish networks, peer counts and which networks
/// are open to their machines
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    // The Rayfish firewall read (an open read, no operator rights) only
    // fills the ACCESS column and runs alongside the overview; a failed
    // firewall read never fails the command. This computer's own firewall
    // (read only, bounded child processes) is checked only when this
    // machine is on a network, so after the overview, still alongside the
    // firewall read.
    let first = async {
        let overview = admin.client().overview().await?;
        let advice = if overview.networks.is_empty() {
            None
        } else {
            host_fw::check().await.advice()
        };
        anyhow::Ok((overview, advice))
    };
    let (first, firewall) = tokio::join!(first, admin.firewall_list(None));
    let (overview, advice) = first?;
    let firewall = firewall.map_err(|e| e.to_string());
    let host = match advice {
        Some(advice) => {
            let mesh: Vec<Ipv6Addr> = overview.networks.iter().map(|n| n.my_ipv6).collect();
            Some(host_firewall_text(advice, &mesh).await)
        }
        None => None,
    };
    print!(
        "{}",
        render_text(
            &overview,
            firewall.as_ref().map_err(String::as_str),
            host.as_deref()
        )
    );
    Ok(ExitCode::SUCCESS)
}

/// The ACCESS cell for `network` ([`services::network_access`]).
pub fn access_text(access: &Access, network: &str) -> &'static str {
    match access {
        Access::Open { .. } => "open",
        // On a network literally named `any`, a rule shown on `any` opens it
        // whether Rayfish means that network or every network.
        Access::AllNetworksRule { .. } if network == RESERVED_NETWORK_NAME => "open",
        Access::AllNetworksRule { .. } => "open (all networks)",
        Access::FirewallOff => "open (firewall off)",
        Access::DefaultAllow => "open (default allow)",
        Access::OpenBySuggestion { .. } => "open (suggested by the network)",
        Access::Closed { .. } => "closed",
    }
}

/// At most this many closed networks in the note; the table lists them all.
const MAX_NOTE_NAMES: usize = 3;

/// `"a", "b"`: names from other machines, cleaned and quoted, never bare;
/// past `max`, `"a", "b", "c" and 2 more`.
fn quoted(names: &[String], max: usize) -> String {
    let mut out = names
        .iter()
        .take(max)
        .map(|n| format!("{:?}", clean_name(n)))
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > max {
        let _ = write!(out, " and {} more", names.len() - max);
    }
    out
}

/// The lines under the table about access: closed networks and left-over
/// open rules. Network names are only quoted, never put in a command
/// (REVIEW.md "No peer-supplied text inside a command").
fn access_notes(
    networks: &[NetworkInfo],
    accesses: &[Access],
    firewall: &FirewallList,
    o: &Overview,
) -> Vec<String> {
    let mut notes = Vec::new();
    let closed: Vec<&NetworkInfo> = networks
        .iter()
        .zip(accesses)
        .filter(|(_, a)| !a.is_open())
        .map(|(n, _)| n)
        .collect();
    let openable: Vec<String> = closed
        .iter()
        .filter(|n| n.name != RESERVED_NETWORK_NAME)
        .map(|n| n.name.clone())
        .collect();
    if !openable.is_empty() {
        notes.push(format!(
            "Closed: {}.\n\
             Machines on a closed network reach only the ports you share,\n\
             unless they are also on an open network with this machine.\n\
             Open a network to every port with `nestwork open <network>`.\n",
            quoted(&openable, MAX_NOTE_NAMES)
        ));
    }
    if closed.iter().any(|n| n.name == RESERVED_NETWORK_NAME) {
        notes.push(
            // `share` refuses `any` too; a local rename is the way out
            // (`ray rename`, rf:src/cli/args.rs:514-525, rf:src/main.rs:418; the
            // network's rules move with it, rf:src/firewall.rs:340-353).
            "A network named \"any\" can't be opened or shared with Nestwork. Give it \
             another name on this machine with `ray rename <network> <new-name>`, \
             then open it.\n"
                .to_owned(),
        );
    }
    let mut stale: Vec<String> = Vec::new();
    for r in services::stale_open_rules(firewall, o) {
        if !stale.contains(&r.network) {
            stale.push(r.network);
        }
    }
    match stale.len() {
        0 => {}
        1 => notes.push(format!(
            "Left-over open rule for {}, a network this machine is not on.\n\
             A new network with that name would be open at once.\n\
             Remove the rule with `nestwork close <network>`.\n",
            // All of them: they are listed nowhere else.
            quoted(&stale, usize::MAX)
        )),
        _ => notes.push(format!(
            "Left-over open rules for {}: networks this machine is not on.\n\
             A new network with one of those names would be open at once.\n\
             Remove each with `nestwork close <network>`.\n",
            // All of them: they are listed nowhere else.
            quoted(&stale, usize::MAX)
        )),
    }
    // This computer's own firewall (slice L5) follows these notes in
    // `render_text`: it does not depend on the Rayfish firewall read.
    notes
}

/// The line about the OS answer's port (M-R6), in three groups: the
/// networks whose firewall holds an allow rule for it
/// ([`device_os::rule::present`], whoever added it), those where a deny rule
/// keeps the engine from adding one ([`device_os::rule::denied`], the
/// engine's own check over `machines`), and the rest, with no rule. It
/// never says the engine will add one: it may not run, may lack operator
/// rights, or may have given up. Network `any` is left out (the engine
/// never adds it there). `None` on no network.
fn system_info_line(
    networks: &[NetworkInfo],
    machines: &[Machine],
    firewall: &FirewallList,
) -> Option<String> {
    let (mut open, mut denied, mut missing) = (Vec::new(), Vec::new(), Vec::new());
    for n in networks.iter().filter(|n| n.name != RESERVED_NETWORK_NAME) {
        if device_os::rule::present(firewall, &n.name) {
            open.push(n.name.clone());
        } else if device_os::rule::denied(firewall, &n.name, machines) {
            denied.push(n.name.clone());
        } else {
            missing.push(n.name.clone());
        }
    }
    let mut parts = Vec::new();
    if !open.is_empty() {
        parts.push(format!("open to {}", quoted(&open, usize::MAX)));
    }
    if !denied.is_empty() {
        parts.push(format!(
            "a deny rule closes it on {}",
            quoted(&denied, usize::MAX)
        ));
    }
    if !missing.is_empty() {
        parts.push(format!("no rule for {}", quoted(&missing, usize::MAX)));
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "System info port (TCP {}): {}.\n",
        device_os::PORT,
        parts.join("; ")
    ))
}

/// Asserts that no backticked span (a command the user may paste) of `out`
/// holds one of `names` as a word: network names are only quoted outside
/// commands (REVIEW.md "No peer-supplied text inside a command"). Shared by
/// this crate's render tests.
#[cfg(test)]
pub(crate) fn assert_no_name_in_commands(out: &str, names: &[&str]) {
    for (i, span) in out.split('`').enumerate() {
        if i % 2 == 0 {
            continue;
        }
        let words: Vec<&str> = span
            .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
            .collect();
        for n in names {
            assert!(
                !words.contains(n),
                "network name {n:?} inside the command `{span}`:\n{out}"
            );
        }
    }
}

/// The `status` text. `firewall`: this machine's Rayfish firewall, or why
/// it could not be read (the ACCESS column is then `?` and no access note
/// is shown). `host`: the lines about this computer's own firewall
/// (`open::host_firewall_hint`), shown once, after the access notes, when
/// this machine is on a network.
pub fn render_text(
    o: &Overview,
    firewall: Result<&FirewallList, &str>,
    host: Option<&str>,
) -> String {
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

    let accesses: Option<Vec<Access>> = firewall.ok().map(|fw| {
        o.networks
            .iter()
            .map(|n| services::network_access(fw, &n.name, o))
            .collect()
    });

    if o.networks.is_empty() {
        out.push_str(NO_NETWORKS);
    } else {
        let mut rows = vec![
            [
                "NETWORK", "ROLE", "ADDRESS", "PEERS", "ONLINE", "ACCESS", "NOTES",
            ]
            .map(String::from)
            .to_vec(),
        ];
        for (i, n) in o.networks.iter().enumerate() {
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
            let access = accesses
                .as_ref()
                .map_or("?", |a| access_text(&a[i], &n.name));
            rows.push(vec![
                clean_name(&n.name),
                n.role.clone(),
                n.my_ipv6.to_string(),
                n.peers.to_string(),
                n.online.to_string(),
                access.to_owned(),
                notes.join("; "),
            ]);
        }
        out.push_str(&table(&rows));
        let _ = writeln!(
            out,
            "\n{} machine(s) on your networks; `nestwork peers` lists them.",
            o.machines.len()
        );
        if let Err(e) = firewall {
            let _ = writeln!(out, "Cannot tell which networks are open (ACCESS ?): {e}");
        }
    }

    if let Ok(fw) = firewall
        && let Some(line) = system_info_line(&o.networks, &o.machines, fw)
    {
        out.push('\n');
        out.push_str(&line);
    }
    if let (Ok(fw), Some(a)) = (firewall, &accesses) {
        for note in access_notes(&o.networks, a, fw, o) {
            out.push('\n');
            out.push_str(&note);
        }
    }
    if let Some(h) = host.filter(|_| !o.networks.is_empty()) {
        out.push('\n');
        out.push_str(h);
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

#[cfg(test)]
mod tests {
    use super::*;
    use nest_core::ray::mutate::FirewallRule;
    use nest_core::ray::{Machine, MachineNetwork, Online};
    use std::net::Ipv6Addr;

    fn net(name: &str, i: u16, peers: usize) -> NetworkInfo {
        NetworkInfo {
            name: name.into(),
            role: "member".into(),
            my_ipv6: Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, i, 1),
            my_hostname: Some("laptop".into()),
            peers,
            online: 0,
            incompatible: None,
            pending_requests: 0,
        }
    }

    fn overview(networks: Vec<NetworkInfo>) -> Overview {
        Overview {
            endpoint_id: "8a88e3dd74".repeat(6) + "abcd",
            short_id: "8a88e3dd74".into(),
            active: true,
            daemon_version: "0.5.21".into(),
            networks,
            pending_networks: vec![],
            inactive_networks: vec![],
            machines: vec![],
        }
    }

    /// A peer on `networks`, so deny rules there count for each of them.
    fn machine(seed: u8, networks: &[&str]) -> Machine {
        let id = format!("{seed:02x}").repeat(32);
        Machine {
            short_id: id[..10].into(),
            endpoint_id: id,
            hostname: Some(format!("m{seed}")),
            networks: networks
                .iter()
                .map(|n| MachineNetwork {
                    name: (*n).into(),
                    ipv6: Ipv6Addr::LOCALHOST,
                    is_coordinator: false,
                    hostname: None,
                })
                .collect(),
            state: Online::Online,
            conn: None,
            rtt_ms: None,
            is_coordinator: false,
            own_device: false,
            user_identity: None,
            incompatible: false,
        }
    }

    /// `in <action> <protocol> <port> any <network>`, `FirewallShow` text.
    fn rule(action: &str, protocol: &str, port: &str, network: &str) -> FirewallRule {
        FirewallRule {
            index: 0,
            direction: "in".into(),
            action: action.into(),
            protocol: protocol.into(),
            port: port.into(),
            peer: "any".into(),
            network: network.into(),
            suggested_by: None,
        }
    }

    fn open_rule(network: &str) -> FirewallRule {
        rule("allow", "any", "*", network)
    }

    fn suggested(network: &str) -> FirewallRule {
        FirewallRule {
            suggested_by: Some(network.into()),
            ..open_rule(network)
        }
    }

    /// Rayfish's defaults (inbound deny, seeded `allow in icmp`) plus `rules`
    /// first, with their list indices.
    fn fw(rules: Vec<FirewallRule>) -> FirewallList {
        let mut rules = rules;
        rules.push(rule("allow", "icmp", "*", "any"));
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

    fn render(o: &Overview, f: &FirewallList) -> String {
        let out = render_text(o, Ok(f), None);
        // Every network name: joined, pending, saved, or from a rule.
        let mut names: Vec<&str> = o.networks.iter().map(|n| n.name.as_str()).collect();
        names.extend(o.pending_networks.iter().map(String::as_str));
        names.extend(o.inactive_networks.iter().map(|(n, _)| n.as_str()));
        names.extend(f.rules.iter().map(|r| r.network.as_str()));
        assert_no_name_in_commands(&out, &names);
        out
    }

    /// Column (in characters, as the table pads) where `word` starts.
    fn char_col(line: &str, word: &str) -> usize {
        line[..line.find(word).unwrap()].chars().count()
    }

    /// The ACCESS cell of `network`'s row.
    fn access_cell(out: &str, network: &str) -> String {
        let header = out.lines().find(|l| l.starts_with("NETWORK")).unwrap();
        let col = char_col(header, "ACCESS");
        let notes = char_col(header, "NOTES");
        let row = out
            .lines()
            .find(|l| l.split_whitespace().next() == Some(network))
            .unwrap_or_else(|| panic!("no row for {network}:\n{out}"));
        row.chars()
            .skip(col)
            .take(notes - col)
            .collect::<String>()
            .trim()
            .to_owned()
    }

    #[test]
    fn every_access_value_has_its_cell() {
        let r = open_rule("home");
        let cases = [
            (Access::Open { rule: r.clone() }, "home", "open"),
            (
                Access::AllNetworksRule { rule: r.clone() },
                "home",
                "open (all networks)",
            ),
            (Access::AllNetworksRule { rule: r.clone() }, "any", "open"),
            (Access::FirewallOff, "home", "open (firewall off)"),
            (Access::DefaultAllow, "home", "open (default allow)"),
            (
                Access::OpenBySuggestion { rule: r.clone() },
                "home",
                "open (suggested by the network)",
            ),
            (
                Access::Closed {
                    blocking_denies: vec![],
                },
                "home",
                "closed",
            ),
        ];
        for (access, network, want) in cases {
            assert_eq!(access_text(&access, network), want, "{access:?}");
        }
    }

    #[test]
    fn each_access_renders_in_the_table() {
        let o = overview(vec![net("home", 1, 1)]);
        let mut off = fw(vec![]);
        off.disabled = true;
        let mut allow = fw(vec![]);
        allow.default_inbound = "allow".into();
        let cases = [
            (fw(vec![open_rule("home")]), "open"),
            (fw(vec![rule("allow", "any", "0-65535", "home")]), "open"),
            (fw(vec![open_rule("any")]), "open (all networks)"),
            (off, "open (firewall off)"),
            (allow, "open (default allow)"),
            (
                fw(vec![suggested("home")]),
                "open (suggested by the network)",
            ),
            (fw(vec![]), "closed"),
            (fw(vec![rule("allow", "tcp", "8080", "home")]), "closed"),
            (
                fw(vec![rule("deny", "any", "*", "home"), open_rule("home")]),
                "closed",
            ),
        ];
        for (f, want) in cases {
            let out = render(&o, &f);
            assert_eq!(access_cell(&out, "home"), want, "{f:?}\n{out}");
            assert_eq!(
                out.contains("reach only the ports you share"),
                want == "closed",
                "{out}"
            );
            assert!(!out.contains("Left-over"), "{out}");
        }
    }

    #[test]
    fn three_networks_with_mixed_access() {
        let mut o = overview(vec![net("home", 1, 2), net("work", 2, 1), net("lab", 3, 0)]);
        o.networks[0].role = "coordinator".into();
        o.networks[0].pending_requests = 1;
        o.machines = vec![machine(2, &["home"]), machine(3, &["home", "work"])];
        let f = fw(vec![
            open_rule("home"),
            rule("allow", "tcp", "47318", "home"),
        ]);
        let out = render(&o, &f);
        eprintln!("{out}");
        assert_eq!(
            out,
            "This machine: laptop (8a88e3dd74)\n\
             Rayfish:      active, daemon 0.5.21\n\
             \n\
             NETWORK  ROLE         ADDRESS    PEERS  ONLINE  ACCESS  NOTES\n\
             home     coordinator  fd00::1:1  2      0       open    1 join request(s) waiting\n\
             work     member       fd00::2:1  1      0       closed\n\
             lab      member       fd00::3:1  0      0       closed\n\
             \n\
             2 machine(s) on your networks; `nestwork peers` lists them.\n\
             \n\
             System info port (TCP 47318): open to \"home\"; no rule for \"work\", \"lab\".\n\
             \n\
             Closed: \"work\", \"lab\".\n\
             Machines on a closed network reach only the ports you share,\n\
             unless they are also on an open network with this machine.\n\
             Open a network to every port with `nestwork open <network>`.\n"
        );
    }

    /// M-R6: the line names the networks whose firewall holds an allow rule
    /// for the OS answer (Nestwork's, or the same rule suggested by the
    /// network), those a deny rule closes, and those without a rule; never
    /// `any`, never inside a command, never "yet".
    #[test]
    fn system_info_port_line() {
        let both = [net("home", 1, 1), net("work", 2, 1)];
        let ours = |n: &str| rule("allow", "tcp", "47318", n);
        let line = |f: FirewallList| system_info_line(&both, &[], &f);
        assert_eq!(
            line(fw(vec![ours("home"), ours("work")])).as_deref(),
            Some("System info port (TCP 47318): open to \"home\", \"work\".\n")
        );
        assert_eq!(
            line(fw(vec![])).as_deref(),
            Some("System info port (TCP 47318): no rule for \"home\", \"work\".\n")
        );
        let mut sugg = ours("work");
        sugg.suggested_by = Some("work".into());
        assert_eq!(
            line(fw(vec![ours("home"), sugg])).as_deref(),
            Some("System info port (TCP 47318): open to \"home\", \"work\".\n")
        );
        // A deny covering the port: the engine's own check, named as such.
        assert_eq!(
            line(fw(vec![ours("home"), rule("deny", "tcp", "47318", "work")])).as_deref(),
            Some(
                "System info port (TCP 47318): open to \"home\"; a deny rule closes it on \
                 \"work\".\n"
            )
        );
        assert_eq!(
            system_info_line(
                &[net("home", 1, 1), net("work", 2, 1), net("lab", 3, 0)],
                &[],
                &fw(vec![ours("home"), rule("deny", "any", "*", "work")])
            )
            .as_deref(),
            Some(
                "System info port (TCP 47318): open to \"home\"; a deny rule closes it on \
                 \"work\"; no rule for \"lab\".\n"
            )
        );
        // Not the rule: another port, every network.
        for other in [
            rule("allow", "tcp", "8080", "home"),
            rule("allow", "tcp", "47318", "any"),
        ] {
            assert_eq!(
                system_info_line(&both[..1], &[], &fw(vec![other.clone()])).as_deref(),
                Some("System info port (TCP 47318): no rule for \"home\".\n"),
                "{other:?}"
            );
        }
        // No network, or only `any`: no line.
        assert_eq!(system_info_line(&[], &[], &fw(vec![])), None);
        assert_eq!(
            system_info_line(&[net("any", 1, 0)], &[], &fw(vec![])),
            None
        );
        let out = render(&overview(both.to_vec()), &fw(vec![]));
        assert_no_name_in_commands(&out, &["home", "work"]);
        assert!(!out.contains(" yet"), "{out}");
    }

    #[test]
    fn all_open_shows_no_hint() {
        let o = overview(vec![net("home", 1, 1), net("work", 2, 1)]);
        let f = fw(vec![open_rule("work"), suggested("home")]);
        let out = render(&o, &f);
        eprintln!("{out}");
        assert_eq!(access_cell(&out, "home"), "open (suggested by the network)");
        assert_eq!(access_cell(&out, "work"), "open");
        assert!(!out.contains("closed"), "{out}");
        assert!(!out.contains("nestwork open"), "{out}");
    }

    #[test]
    fn closed_network_with_no_machines_yet() {
        let o = overview(vec![net("home", 1, 0)]);
        let out = render(&o, &fw(vec![]));
        eprintln!("{out}");
        assert_eq!(access_cell(&out, "home"), "closed");
        assert!(out.contains("0 machine(s) on your networks"), "{out}");
        assert!(
            out.ends_with(
                "Closed: \"home\".\n\
                 Machines on a closed network reach only the ports you share,\n\
                 unless they are also on an open network with this machine.\n\
                 Open a network to every port with `nestwork open <network>`.\n"
            ),
            "{out}"
        );
    }

    #[test]
    fn firewall_read_failure_shows_question_mark_and_no_hint() {
        let mut o = overview(vec![net("home", 1, 1), net("work", 2, 0)]);
        o.pending_networks = vec!["club".into()];
        let out = render_text(&o, Err("Rayfish did not answer in time"), None);
        eprintln!("{out}");
        assert_eq!(access_cell(&out, "home"), "?");
        assert_eq!(access_cell(&out, "work"), "?");
        assert!(
            out.contains(
                "Cannot tell which networks are open (ACCESS ?): Rayfish did not answer in time\n"
            ),
            "{out}"
        );
        assert!(!out.contains("nestwork open"), "{out}");
        assert!(!out.contains("Left-over"), "{out}");
        // Everything else as before.
        assert!(out.contains("Waiting for approval to join: club"), "{out}");
        // The fixture lists no machines.
        assert!(
            out.contains("\n0 machine(s) on your networks; `nestwork peers` lists them.\n"),
            "{out}"
        );

        // No networks: nothing to say about access, the failure is not shown.
        let empty = overview(vec![]);
        assert_eq!(
            render_text(&empty, Err("x"), None),
            render_text(&empty, Ok(&fw(vec![])), None)
        );
    }

    #[test]
    fn left_over_open_rule_is_noted_without_its_name_in_the_command() {
        let o = overview(vec![net("home", 1, 1)]);
        let f = fw(vec![open_rule("old"), open_rule("home")]);
        let out = render(&o, &f);
        eprintln!("{out}");
        assert_eq!(access_cell(&out, "home"), "open");
        assert!(
            out.ends_with(
                "Left-over open rule for \"old\", a network this machine is not on.\n\
                 A new network with that name would be open at once.\n\
                 Remove the rule with `nestwork close <network>`.\n"
            ),
            "{out}"
        );

        // Two, and a duplicate rule: each name once. Shown with no network too.
        let mut f = fw(vec![open_rule("old"), open_rule("gone"), open_rule("old")]);
        f.rules[2].suggested_by = None;
        let o = overview(vec![]);
        let out = render(&o, &f);
        eprintln!("{out}");
        assert!(out.contains(NO_NETWORKS), "{out}");
        assert!(
            out.contains(
                "Left-over open rules for \"old\", \"gone\": networks this machine is not on.\n\
                 A new network with one of those names would be open at once.\n\
                 Remove each with `nestwork close <network>`.\n"
            ),
            "{out}"
        );

        // Pending or saved networks are not left over.
        let mut o = overview(vec![]);
        o.pending_networks = vec!["old".into()];
        o.inactive_networks = vec![("gone".into(), None)];
        let out = render(&o, &f);
        assert!(!out.contains("Left-over"), "{out}");
    }

    #[test]
    fn network_named_any() {
        // Closed: not offered the open command (it refuses `any`).
        let o = overview(vec![net("any", 1, 1)]);
        let out = render(&o, &fw(vec![]));
        eprintln!("{out}");
        assert_eq!(access_cell(&out, "any"), "closed");
        assert!(!out.contains("nestwork open"), "{out}");
        assert!(
            out.contains(
                "A network named \"any\" can't be opened or shared with Nestwork. Give it \
                 another name on this machine with `ray rename <network> <new-name>`, \
                 then open it.\n"
            ),
            "{out}"
        );
        // An allow-all rule shown on `any` opens it, whichever Rayfish means.
        let out = render(&o, &fw(vec![open_rule("any")]));
        assert_eq!(access_cell(&out, "any"), "open");

        // Beside `any`, a rule shown on `any` may cover only that network: it
        // proves nothing for `home` (L1, `network_access`).
        let o = overview(vec![net("any", 1, 1), net("home", 2, 1)]);
        let out = render(&o, &fw(vec![open_rule("any")]));
        eprintln!("{out}");
        assert_eq!(access_cell(&out, "any"), "open");
        assert_eq!(access_cell(&out, "home"), "closed");
        assert!(
            out.contains("\nClosed: \"home\".\nMachines on a closed network"),
            "{out}"
        );
        assert!(!out.contains("named \"any\""), "{out}");

        // Both closed: the open hint lists `home` only.
        let out = render(&o, &fw(vec![]));
        assert!(
            out.contains("\nClosed: \"home\".\nMachines on a closed network"),
            "{out}"
        );
        assert!(out.contains("named \"any\" can't be opened"), "{out}");
    }

    #[test]
    fn host_firewall_lines_come_once_after_the_access_notes() {
        let host = "The ufw service is active on this computer and may block your machines.\n";
        let o = overview(vec![net("home", 1, 1), net("work", 2, 0)]);
        let f = fw(vec![open_rule("old"), open_rule("home")]);
        let out = render_text(&o, Ok(&f), Some(host));
        eprintln!("{out}");
        assert_eq!(out.matches(host).count(), 1, "{out}");
        // After the closed note and the left-over note, last.
        assert!(
            out.ends_with(&format!(
                "Remove the rule with `nestwork close <network>`.\n\n{host}"
            )),
            "{out}"
        );
        // Shown when the Rayfish firewall could not be read too.
        let out = render_text(&o, Err("Rayfish did not answer in time"), Some(host));
        assert!(out.ends_with(&format!("\n\n{host}")), "{out}");
        // Not on any network: nothing to reach here.
        let empty = overview(vec![]);
        assert_eq!(
            render_text(&empty, Ok(&f), Some(host)),
            render_text(&empty, Ok(&f), None)
        );
        // No hint: the text as before.
        assert!(!render_text(&o, Ok(&f), None).contains("may block"));
    }

    #[test]
    fn long_names_keep_the_columns_aligned() {
        let long = "n".repeat(70);
        let o = overview(vec![
            net(&long, 1, 3),
            net("work", 2, 0),
            net("lab", 3, 1),
            net("club", 4, 0),
        ]);
        let f = fw(vec![suggested("work"), open_rule("club")]);
        let out = render_text(&o, Ok(&f), None);
        eprintln!("{out}");
        let lines: Vec<&str> = out.lines().collect();
        let header = lines.iter().position(|l| l.starts_with("NETWORK")).unwrap();
        let col = char_col(lines[header], "ACCESS");
        // Cut to the 63-character name cap, every row's ACCESS starts at
        // the header's column.
        // NETWORK (63 + "…") ROLE ADDRESS PEERS ONLINE, each + 2 spaces.
        assert_eq!(col, (64 + 2) + (6 + 2) + (9 + 2) + (5 + 2) + (6 + 2));
        for row in &lines[header + 1..header + 5] {
            let cell: String = row.chars().skip(col).collect();
            assert!(
                cell.starts_with("open") || cell.starts_with("closed"),
                "{row}"
            );
            assert!(row.chars().count() < 140, "{row}");
        }
        assert_eq!(access_cell(&out, "work"), "open (suggested by the network)");

        // The note names at most three networks.
        let o = overview(vec![
            net(&long, 1, 0),
            net(&format!("{long}2"), 2, 0),
            net("lab", 3, 0),
            net("club", 4, 0),
            net("work", 5, 0),
        ]);
        let out = render(&o, &fw(vec![]));
        eprintln!("{out}");
        let note = out.lines().find(|l| l.starts_with("Closed: ")).unwrap();
        assert!(note.ends_with(", \"lab\" and 2 more."), "{note}");
        assert!(note.chars().count() < 220, "{note}");
    }
}
