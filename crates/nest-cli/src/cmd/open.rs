//! `nestwork open`. Slice L2 (plan-lan-access §2.3). Opens the firewall:
//! High review.
//!
//! Sends one Rayfish rule through `RayAdmin::open_network`: machines on the
//! network may reach every service on this machine that listens on the
//! network (every protocol, every port), as on a home Wi-Fi. `join` and
//! `invite create` open the same way and print the same texts, which live
//! here ([`render_open`], [`warning`]).
//!
//! Network names come from other machines (a joined network takes its
//! coordinator's name): they are quoted in plain text and never put inside
//! a command; commands carry the `<network>` placeholder (REVIEW.md "No
//! peer-supplied text inside a command").

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::ray::Overview;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{FirewallRule, OpenOutcome, RayAdmin};
use nest_core::services::Access;

use super::share::pick_network;

/// Let the machines on a network reach every service here
///
/// Adds one Rayfish firewall rule: machines on NETWORK may connect to every
/// service on this machine that listens on the network (any port, any
/// protocol), as on a home Wi-Fi, also machines that join it later.
/// Services that listen only on 127.0.0.1 (localhost) stay private.
/// `nestwork close` removes the rule again. If a deny rule stops some of
/// the network's machines today, nothing is changed unless you add
/// --override-deny. Needs operator rights on the Rayfish daemon.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Network to open (as `nestwork status` names it); needed when this
    /// machine is on several
    pub network: Option<String>,
    /// Open even when deny rules stop some of the network's machines today:
    /// the open rule comes first, so they no longer apply to them, and a
    /// deny rule for the whole network is removed
    #[arg(long)]
    pub override_deny: bool,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    let network = match args.network {
        Some(n) => n,
        // `open_network` checks a given name against `Status` itself.
        None => {
            let overview: Overview = admin.client().overview().await?;
            pick_network(&overview, None)?.name.clone()
        }
    };
    match admin.open_network(&network, args.override_deny).await? {
        OpenOutcome::BlockedByDeny(rules) => Err(anyhow::anyhow!(blocked_text(&network, &rules))),
        outcome => {
            print!("{}", render_open(&network, &outcome));
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// What an open did, for `open`, `join` and `invite create`: `Opened` →
/// what Rayfish did, the deny rules removed or overridden, and the
/// [`warning`]; `AlreadyOpen` → one line, why. `BlockedByDeny` is an error
/// ([`blocked_text`]).
pub fn render_open(network: &str, outcome: &OpenOutcome) -> String {
    let net = clean_name(network);
    let mut out = String::new();
    match outcome {
        OpenOutcome::Opened {
            message,
            replaced,
            overridden,
        } => {
            let _ = writeln!(
                out,
                "Opened {net:?} to its machines (Rayfish: {}).",
                clean_name(message)
            );
            if !replaced.is_empty() {
                let _ = writeln!(
                    out,
                    "Removed (the open rule took its place; `nestwork close` does not bring \
                     it back):"
                );
                for r in replaced {
                    let _ = writeln!(out, "  - {}", describe(r));
                }
                if replaced.iter().any(|r| r.suggested_by.is_some()) {
                    // rf:src/firewall.rs:330-334: suggestions are installed
                    // again at the end of the list (auto-accept) or queued.
                    let _ = writeln!(
                        out,
                        "  A rule a network suggested can come back: Rayfish adds it again \
                         at the end of the list (after the open rule, where it no longer \
                         applies to machines on {net:?}) if this machine accepts that \
                         network's suggestions automatically, else it waits for review \
                         again (`ray firewall pending <network>`)."
                    );
                }
            }
            if !overridden.is_empty() {
                let _ = writeln!(
                    out,
                    "These deny rules stay, but no longer apply to machines on {net:?} \
                     (the open rule comes first):"
                );
                for r in overridden {
                    let _ = writeln!(out, "  - {}", describe(r));
                }
            }
            out.push_str(&warning(network));
        }
        OpenOutcome::AlreadyOpen(access) => {
            let _ = writeln!(
                out,
                "Already open to every machine on {net:?}{}; nothing changed.",
                why_open(access)
            );
        }
        OpenOutcome::BlockedByDeny(rules) => out.push_str(&blocked_text(network, rules)),
    }
    out
}

/// " (reason)" for an open network, empty for this network's own open rule.
fn why_open(access: &Access) -> String {
    match access {
        Access::Open { .. } | Access::Closed { .. } => String::new(),
        Access::OpenBySuggestion { rule } => {
            format!(" (rule {}, which the network suggested)", rule.index)
        }
        Access::AllNetworksRule { rule } => {
            format!(" (rule {} opens every network)", rule.index)
        }
        Access::DefaultAllow => " (the Rayfish firewall lets everything in by default)".into(),
        Access::FirewallOff => " (the Rayfish firewall is off)".into(),
    }
}

/// The error when deny rules block an open: each rule by index, in plain
/// words, and how to go ahead anyway.
pub fn blocked_text(network: &str, rules: &[FirewallRule]) -> String {
    let net = clean_name(network);
    let mut out = format!(
        "{net:?} was not opened: these deny rules stop some machines on it today, and the \
         open rule would come before them, so they would no longer apply to those machines:\n"
    );
    for r in rules {
        let gone = if nest_core::services::has_open_rule_selector(r, network) {
            " (opening would remove this one)"
        } else {
            ""
        };
        let _ = writeln!(out, "  - rule {}: {}{gone}", r.index, describe(r));
    }
    let _ = write!(
        out,
        "Nothing was changed. To open it anyway, run `nestwork open <network> \
         --override-deny` (network {net:?})."
    );
    out
}

/// One rule in plain words, without its index. The network is a quoted
/// label, never part of a command.
pub fn describe(r: &FirewallRule) -> String {
    let proto = match r.protocol.as_str() {
        "any" => "all traffic".to_owned(),
        p => p.to_ascii_uppercase(),
    };
    let port = match r.port.as_str() {
        "*" | "0-65535" if r.protocol == "any" => String::new(),
        "*" | "0-65535" => " (all ports)".to_owned(),
        p => format!(" port {p}"),
    };
    let net = if r.network == "any" {
        "every network".to_owned()
    } else {
        format!("network {:?}", clean_name(&r.network))
    };
    let who = match r.peer.as_str() {
        "any" => "any machine".to_owned(),
        p => match p.strip_prefix("any except") {
            Some(rest) => format!("any machine except {}", clean_name(rest.trim())),
            None => format!("peer {}", clean_name(p)),
        },
    };
    let origin = match r.suggested_by.as_deref() {
        None => String::new(),
        Some("ssh") => " (mesh SSH)".to_owned(),
        Some(n) => format!(" (suggested by network {:?})", clean_name(n)),
    };
    format!(
        "{} {proto}{port} from {who} on {net}{origin}",
        if r.action == "deny" { "deny" } else { "allow" },
    )
}

/// Windows only: services Windows itself may run (plan §2.6).
#[cfg(windows)]
const WINDOWS_LINE: &str = "Windows file sharing and Remote Desktop, if they are turned on, \
     are reachable too (they still ask for a password).\n";

/// The warning shown each time a network is opened (`open`, `join`,
/// `invite create`; plan §2.6).
pub fn warning(network: &str) -> String {
    let net = clean_name(network);
    let mut out = format!(
        "Machines on {net:?} can now reach every service on this machine that listens on \
         the network, as on a home Wi-Fi: web servers, file shares, game servers, SSH. \
         Machines that join {net:?} later can too. Services that listen only on 127.0.0.1 \
         (localhost) stay private.\n"
    );
    #[cfg(windows)]
    out.push_str(WINDOWS_LINE);
    let _ = writeln!(
        out,
        "Close it again with `nestwork close <network>` (network {net:?})."
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name another machine chose, with command-like text in it.
    const HOSTILE: &str = "home; rm -rf ~";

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

    /// Every `backticked` span of `text` (command hints).
    fn commands(text: &str) -> Vec<&str> {
        text.split('`').skip(1).step_by(2).collect()
    }

    fn assert_no_name_in_commands(text: &str) {
        for c in commands(text) {
            assert!(!c.contains("home"), "network name inside `{c}`:\n{text}");
        }
    }

    #[test]
    fn no_network_name_inside_a_command() {
        let mut suggested = rule(1, "deny", "any", "*", HOSTILE);
        suggested.suggested_by = Some(HOSTILE.into());
        let texts = [
            render_open(
                HOSTILE,
                &OpenOutcome::Opened {
                    message: "1 rule added".into(),
                    replaced: vec![suggested.clone()],
                    overridden: vec![rule(2, "deny", "tcp", "22", HOSTILE)],
                },
            ),
            render_open(HOSTILE, &OpenOutcome::AlreadyOpen(Access::DefaultAllow)),
            blocked_text(HOSTILE, &[suggested, rule(0, "deny", "tcp", "22", "any")]),
            warning(HOSTILE),
        ];
        for t in &texts {
            assert_no_name_in_commands(t);
            // Quoted outside the command instead.
            assert!(t.contains(&format!("{HOSTILE:?}")), "{t}");
        }
    }

    #[test]
    fn opened_says_what_was_removed_and_what_no_longer_applies() {
        let mut from_net = rule(3, "deny", "any", "*", "home");
        from_net.suggested_by = Some("home".into());
        let text = render_open(
            "home",
            &OpenOutcome::Opened {
                message: "1 rule added".into(),
                replaced: vec![from_net],
                overridden: vec![rule(0, "deny", "tcp", "22", "any")],
            },
        );
        assert!(
            text.starts_with("Opened \"home\" to its machines (Rayfish: 1 rule added).\n"),
            "{text}"
        );
        assert!(
            text.contains("Removed (the open rule took its place"),
            "{text}"
        );
        assert!(
            text.contains(
                "  - deny all traffic from any machine on network \"home\" (suggested by \
                 network \"home\")"
            ),
            "{text}"
        );
        assert!(text.contains("can come back"), "{text}");
        assert!(
            text.contains("no longer apply to machines on \"home\"")
                && text.contains("  - deny TCP port 22 from any machine on every network"),
            "{text}"
        );
        assert!(text.contains(&warning("home")), "{text}");

        // A local deny that was replaced does not come back: no such note.
        let text = render_open(
            "home",
            &OpenOutcome::Opened {
                message: "1 rule added".into(),
                replaced: vec![rule(3, "deny", "any", "*", "home")],
                overridden: vec![],
            },
        );
        assert!(!text.contains("can come back"), "{text}");
        assert!(!text.contains("no longer apply"), "{text}");
    }

    #[test]
    fn already_open_says_why() {
        let own = rule(0, "allow", "any", "*", "home");
        assert_eq!(
            render_open(
                "home",
                &OpenOutcome::AlreadyOpen(Access::Open { rule: own })
            ),
            "Already open to every machine on \"home\"; nothing changed.\n"
        );
        assert_eq!(
            render_open("home", &OpenOutcome::AlreadyOpen(Access::FirewallOff)),
            "Already open to every machine on \"home\" (the Rayfish firewall is off); \
             nothing changed.\n"
        );
        let all = rule(4, "allow", "any", "*", "any");
        assert!(
            render_open(
                "home",
                &OpenOutcome::AlreadyOpen(Access::AllNetworksRule { rule: all })
            )
            .contains("(rule 4 opens every network)")
        );
    }

    #[test]
    fn blocked_lists_rules_by_index_and_the_flag() {
        let text = blocked_text(
            "home",
            &[
                rule(0, "deny", "tcp", "22", "home"),
                rule(2, "deny", "any", "*", "home"),
            ],
        );
        assert!(
            text.contains("  - rule 0: deny TCP port 22 from any machine on network \"home\"\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "  - rule 2: deny all traffic from any machine on network \"home\" (opening \
                 would remove this one)\n"
            ),
            "{text}"
        );
        assert!(
            text.ends_with(
                "Nothing was changed. To open it anyway, run `nestwork open <network> \
                 --override-deny` (network \"home\")."
            ),
            "{text}"
        );
    }

    #[test]
    fn warning_text() {
        let text = warning("home");
        assert!(text.starts_with(
            "Machines on \"home\" can now reach every service on this machine that listens on \
             the network, as on a home Wi-Fi: web servers, file shares, game servers, SSH. \
             Machines that join \"home\" later can too. Services that listen only on \
             127.0.0.1 (localhost) stay private.\n"
        ));
        assert!(
            text.ends_with("Close it again with `nestwork close <network>` (network \"home\").\n")
        );
    }

    #[cfg(windows)]
    #[test]
    fn warning_names_windows_services_on_windows() {
        assert!(warning("home").contains(
            "Windows file sharing and Remote Desktop, if they are turned on, are reachable \
             too (they still ask for a password).\n"
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn warning_has_no_windows_line_elsewhere() {
        assert!(!warning("home").contains("Windows"), "{}", warning("home"));
    }
}
