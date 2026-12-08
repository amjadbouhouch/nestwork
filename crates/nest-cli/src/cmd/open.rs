//! `nestwork open`. Slice L2 (plan-lan-access §2.3). Opens the firewall:
//! High review.
//!
//! Sends one Rayfish rule through `RayAdmin::open_network`: machines on the
//! network may reach every service on this machine that listens on the
//! network (every protocol, every port), as on a home Wi-Fi. `join` and
//! `invite create` open the same way and print the same texts, which live
//! here ([`render_open`], [`render_open_after`], [`warning`], [`describe`]).
//!
//! After an open, and in `status`, a few lines say when this computer's own
//! firewall may still stop the machines (slice L5, plan-lan-access §2.5):
//! [`host_firewall_hint`], from the read-only check in
//! `nest_core::services::host_fw`.
//!
//! Network names come from other machines (a joined network takes its
//! coordinator's name): they are quoted in plain text and never put inside
//! a command; commands carry the `<network>` placeholder (REVIEW.md "No
//! peer-supplied text inside a command").

use std::fmt::Write as _;
use std::net::Ipv6Addr;
use std::process::ExitCode;

use nest_core::NestError;
use nest_core::ray::Overview;
use nest_core::ray::model::{clean_message, clean_name};
use nest_core::ray::mutate::{FirewallRule, OpenOutcome, RayAdmin};
use nest_core::services::host_fw::{self, HostFirewall, Interface, Unit};
use nest_core::services::{self, Access};

use super::share::pick_network;

/// Let the machines on a network reach every service here
///
/// Adds one Rayfish firewall rule: machines on NETWORK may connect to every
/// service on this machine that listens on the network (any port, any
/// protocol), as on a home Wi-Fi, also machines that join it later.
/// Services that listen only on 127.0.0.1 (localhost) stay private.
/// `nestwork close` removes the rule again. If a deny rule stops some of
/// the network's machines today, nothing is changed unless you add
/// --override-deny. Changing the firewall needs operator rights on the
/// Rayfish daemon.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Network to open (as `nestwork status` names it); needed when this
    /// machine is on several
    pub network: Option<String>,
    /// Open even when deny rules stop some of the network's machines today.
    /// The open rule comes first, so those rules no longer apply to them. A
    /// deny rule for exactly this network, every protocol and every port,
    /// from any machine, is deleted (if the network suggested it, it can
    /// come back); other deny rules stay
    #[arg(long)]
    pub override_deny: bool,
}

/// How to name a network when this machine is on several.
const CHOOSE: &str = "name one: `nestwork open <network>`";

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    let network = match args.network {
        Some(n) => n,
        // `open_network` checks a given name against `Status` itself.
        None => {
            let overview: Overview = admin.client().overview().await?;
            pick_network(&overview, None, CHOOSE)?.name.clone()
        }
    };
    match admin.open_network(&network, args.override_deny).await? {
        OpenOutcome::BlockedByDeny(rules) => Err(anyhow::anyhow!(blocked_text(&network, &rules))),
        outcome => {
            print!("{}", render_open(&network, &outcome));
            if matches!(outcome, OpenOutcome::Opened { .. }) {
                print!("{}", host_firewall_after_open(&admin, None).await);
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// After `open`, `join` or `invite create` opened a network (or found it
/// open): the [`host_firewall_hint`] after a blank line, or "" when the
/// check says nothing (or cannot tell). `mesh`: this machine's mesh address
/// when known; else, only when the Linux hint needs the interface, the
/// addresses come from Rayfish (none if that read fails: the hint then says
/// how to check the name).
pub async fn host_firewall_after_open(admin: &RayAdmin, mesh: Option<Ipv6Addr>) -> String {
    let fw = host_fw::check().await;
    if !fw.may_block() {
        return String::new();
    }
    let mesh: Vec<Ipv6Addr> = match (mesh, &fw) {
        (Some(a), _) => vec![a],
        (None, HostFirewall::Linux(_)) => admin
            .client()
            .overview()
            .await
            .map(|o| o.networks.iter().map(|n| n.my_ipv6).collect())
            .unwrap_or_default(),
        (None, _) => Vec::new(),
    };
    match host_firewall_text(&fw, &mesh).await {
        Some(hint) => format!("\n{hint}"),
        None => String::new(),
    }
}

/// [`host_firewall_hint`] for `fw`, with the Linux interface looked up by
/// `mesh` (this machine's mesh addresses) only when a Linux hint shows.
pub async fn host_firewall_text(fw: &HostFirewall, mesh: &[Ipv6Addr]) -> Option<String> {
    if !fw.may_block() {
        return None;
    }
    let iface = match fw {
        HostFirewall::Linux(_) => host_fw::interface(mesh).await,
        _ => Interface::Unchecked,
    };
    host_firewall_hint(fw, &iface)
}

/// What to say when this computer's own firewall may stop the machines
/// ([`HostFirewall::may_block`]); `None` otherwise, also when the check
/// could not tell. Fixed text: no network name, nothing from other machines;
/// the only variable part is the Linux interface name, which is
/// `rayfish` + 1-3 digits or the literal `rayfish0`.
pub fn host_firewall_hint(fw: &HostFirewall, iface: &Interface) -> Option<String> {
    if !fw.may_block() {
        return None;
    }
    let mut out = String::new();
    match fw {
        HostFirewall::Windows(_) => {
            out.push_str(
                "Windows Firewall may block your machines: it is on for public networks \
                 (Rayfish's network is one), and its Nestwork-Mesh-In rule, which lets them \
                 in, is missing or turned off.\n\
                 To add the rule, run this once in PowerShell opened as Administrator:\n\n",
            );
            for line in host_fw::WINDOWS_RULE_SCRIPT.lines() {
                let _ = writeln!(out, "    {line}");
            }
        }
        HostFirewall::Linux(l) => {
            let ufw = l.ufw == Unit::Active;
            let firewalld = l.firewalld == Unit::Active;
            let which = match (ufw, firewalld) {
                (true, true) => "The ufw and firewalld services are",
                (true, false) => "The ufw service is",
                _ => "The firewalld service is",
            };
            let name = iface.name();
            let _ = writeln!(
                out,
                "{which} active on this computer and may block your machines \
                 (Nestwork can't read firewall rules without root).\n\
                 To let them in, run:"
            );
            if ufw {
                let _ = writeln!(out, "    sudo ufw allow in on {name}");
            }
            if firewalld {
                let _ = writeln!(
                    out,
                    "    sudo firewall-cmd --permanent --zone=trusted --add-interface={name} \
                     && sudo firewall-cmd --reload"
                );
            }
            if *iface == Interface::Unchecked {
                let _ = writeln!(
                    out,
                    "Rayfish's network interface is usually {name}; check the name with \
                     `ip -6 addr`."
                );
            }
        }
        HostFirewall::NotChecked => return None,
    }
    Some(out)
}

/// What an open did, for `open`, `join` and `invite create`: `Opened` →
/// what Rayfish did, what let the machines in before (and that the
/// network's own suggestion was replaced, when it was), the rules removed
/// or overridden, and the [`warning`]; `AlreadyOpen` → one line, why.
/// `BlockedByDeny` is an error ([`blocked_text`]).
pub fn render_open(network: &str, outcome: &OpenOutcome) -> String {
    let net = clean_name(network);
    let mut out = String::new();
    match outcome {
        OpenOutcome::Opened {
            message,
            replaced,
            overridden,
            was_open,
        } => {
            let _ = writeln!(
                out,
                "Opened {net:?} to its machines (Rayfish: {}).",
                clean_message(message)
            );
            // The network's own suggestion with the open rule's selector:
            // Rayfish deleted it (rf:src/daemon/mesh/firewall.rs:97-98).
            let gone_suggestion = match was_open {
                Some(Access::OpenBySuggestion { rule }) => {
                    replaced.iter().find(|r| r.index == rule.index)
                }
                _ => None,
            };
            if let Some(rule) = gone_suggestion {
                // rf:src/firewall.rs:330-334: suggestions are installed again
                // at the end of the list (auto-accept) or queued for review.
                let _ = writeln!(
                    out,
                    "They could already reach every service here, because of the network's \
                     own suggestion (rule {}). That rule had the same shape as this machine's \
                     open rule, so Rayfish replaced it with the open rule: the suggestion is \
                     gone, and `nestwork close` does not bring it back. It comes back if the \
                     network sends it again: Rayfish then adds it at the end of the list if \
                     this machine accepts that network's suggestions automatically, else it \
                     waits for review (`ray firewall pending <network>`).",
                    rule.index
                );
            } else if let Some(before) = was_open.as_ref().and_then(was_open_text) {
                let _ = writeln!(
                    out,
                    "They could already reach every service here, because {before}; the new \
                     rule keeps it that way if that changes."
                );
            }
            let removed: Vec<&FirewallRule> = replaced
                .iter()
                .filter(|r| gone_suggestion.is_none_or(|g| g.index != r.index))
                .collect();
            if !removed.is_empty() {
                let _ = writeln!(
                    out,
                    "Removed (the open rule took its place; `nestwork close` does not bring \
                     it back):"
                );
                for r in &removed {
                    let _ = writeln!(out, "  - {}", describe(r));
                }
                if removed.iter().any(|r| r.suggested_by.is_some()) {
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
            let why = match access.rule() {
                Some(r) if r.network == "any" => {
                    format!(" (rule {} opens every network)", r.index)
                }
                Some(r) => format!(" (rule {})", r.index),
                None => String::new(),
            };
            let _ = writeln!(
                out,
                "Already open to every machine on {net:?}{why}; nothing changed."
            );
        }
        OpenOutcome::BlockedByDeny(rules) => out.push_str(&blocked_text(network, rules)),
    }
    out
}

/// Why the machines could reach every port before an open that may not
/// have lasted (`OpenOutcome::Opened::was_open`).
fn was_open_text(access: &Access) -> Option<String> {
    Some(match access {
        Access::OpenBySuggestion { rule } => {
            format!("of the network's own suggestion (rule {})", rule.index)
        }
        Access::DefaultAllow => {
            "this machine's firewall lets every network in by default".to_owned()
        }
        Access::FirewallOff => "the Rayfish firewall is off".to_owned(),
        Access::Open { .. } | Access::AllNetworksRule { .. } | Access::Closed { .. } => {
            return None;
        }
    })
}

/// The error when deny rules block an open: each rule by index, in plain
/// words, and how to go ahead anyway.
pub fn blocked_text(network: &str, rules: &[FirewallRule]) -> String {
    let net = clean_name(network);
    let mut out = format!(
        "{net:?} was not opened: these deny rules apply to some machines on it, and the open \
         rule would come before them, so they would no longer apply to those machines:\n"
    );
    for r in rules {
        let gone = if services::has_open_rule_selector(r, network) {
            " (opening would delete this one)"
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

/// After `join` or `invite create` (`lead`: what already worked, e.g.
/// `joined "office"`), the open that follows: text for standard output, and
/// the "not opened" message when it was blocked or failed, with what to do.
/// `AlreadyOpen` prints nothing unless `show_already_open`.
pub fn render_open_after(
    lead: &str,
    network: &str,
    opened: &nest_core::Result<OpenOutcome>,
    show_already_open: bool,
) -> (String, Option<String>) {
    let net = clean_name(network);
    match opened {
        Ok(OpenOutcome::BlockedByDeny(rules)) => (
            String::new(),
            Some(format!(
                "{lead}, but {net:?} is not opened to its machines. {}",
                blocked_text(network, rules)
            )),
        ),
        Ok(OpenOutcome::AlreadyOpen(_)) if !show_already_open => (String::new(), None),
        Ok(outcome) => (format!("\n{}", render_open(network, outcome)), None),
        Err(e) => (
            String::new(),
            Some(format!(
                "{lead}, but could not open {net:?} to its machines: {e}{}",
                failed_open_hint(network, e)
            )),
        ),
    }
}

/// What to do after an open failed with `e`, as "\n<line>": the retry for
/// errors a retry can fix (a deadline, Rayfish not running, operator rights,
/// a firewall that changed meanwhile), the rename step for a name Nestwork
/// refuses (`ray rename`, rf:src/cli/args.rs:514-525), else nothing.
/// (`RayManagedByApp` comes only from `Up`/`Down`, never from an open.)
pub fn failed_open_hint(network: &str, e: &NestError) -> String {
    let net = clean_name(network);
    match e {
        NestError::Timeout { .. }
        | NestError::RayUnavailable { .. }
        | NestError::RayPermission { .. }
        | NestError::Changed(_) => {
            format!("\nTry again with `nestwork open <network>` (network {net:?}).")
        }
        // The name check (or the reserved name `any`): a retry fails the same way.
        NestError::Usage(_) => format!(
            "\nNestwork cannot open a network with that name. Rename it on this machine \
             with `ray rename <network> <new-name>` (network {net:?}), then run \
             `nestwork open <new-name>`."
        ),
        _ => String::new(),
    }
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
    let origin = if services::is_mesh_ssh_rule(r) {
        " (mesh SSH)".to_owned()
    } else {
        match r.suggested_by.as_deref() {
            None => String::new(),
            Some(n) => format!(" (suggested by network {:?})", clean_name(n)),
        }
    };
    format!(
        "{} {proto}{port} from {who} on {net}{origin}",
        if r.action == "deny" { "deny" } else { "allow" },
    )
}

/// Windows only: services Windows itself may run (plan §2.6). Password
/// protection can be turned off in Windows, so it is not promised.
#[cfg(windows)]
const WINDOWS_LINE: &str = "Windows file sharing and Remote Desktop, if they are turned on, \
     are reachable too (they ask for a password unless that was turned off).\n";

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
    use std::time::Duration;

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

    fn opened(
        replaced: Vec<FirewallRule>,
        overridden: Vec<FirewallRule>,
        was_open: Option<Access>,
    ) -> OpenOutcome {
        OpenOutcome::Opened {
            message: "1 rule added".into(),
            replaced,
            overridden,
            was_open,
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
        let timeout = NestError::Timeout {
            op: "firewall show".into(),
            after: Duration::from_secs(5),
        };
        let bad_name = NestError::Usage("invalid network name".into());
        let texts = [
            render_open(
                HOSTILE,
                &opened(
                    vec![suggested.clone()],
                    vec![rule(2, "deny", "tcp", "22", HOSTILE)],
                    Some(Access::OpenBySuggestion {
                        rule: suggested.clone(),
                    }),
                ),
            ),
            blocked_text(HOSTILE, &[suggested, rule(0, "deny", "tcp", "22", "any")]),
            warning(HOSTILE),
            failed_open_hint(HOSTILE, &timeout),
            failed_open_hint(HOSTILE, &bad_name),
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
            &opened(
                vec![from_net],
                vec![rule(0, "deny", "tcp", "22", "any")],
                None,
            ),
        );
        assert!(
            text.starts_with("Opened \"home\" to its machines (Rayfish: 1 rule added).\n"),
            "{text}"
        );
        assert!(!text.contains("could already reach"), "{text}");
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
            &opened(vec![rule(3, "deny", "any", "*", "home")], vec![], None),
        );
        assert!(!text.contains("can come back"), "{text}");
        assert!(!text.contains("no longer apply"), "{text}");
    }

    #[test]
    fn opened_says_what_let_the_machines_in_before() {
        // Port 0-65535: not the open rule's selector, so the suggestion stays.
        let mut suggested = rule(2, "allow", "any", "0-65535", "home");
        suggested.suggested_by = Some("home".into());
        for (before, says) in [
            (
                Access::OpenBySuggestion { rule: suggested },
                "because of the network's own suggestion (rule 2);",
            ),
            (
                Access::DefaultAllow,
                "because this machine's firewall lets every network in by default;",
            ),
            (Access::FirewallOff, "because the Rayfish firewall is off;"),
        ] {
            let text = render_open("home", &opened(vec![], vec![], Some(before)));
            assert!(
                text.contains(&format!(
                    "They could already reach every service here, {says} the new rule keeps \
                     it that way if that changes.\n"
                )),
                "{text}"
            );
        }
    }

    #[test]
    fn opened_says_the_networks_suggestion_was_replaced() {
        // The suggested allow-all has the open rule's selector: Rayfish
        // deleted it, so it is not "kept", and it is not listed twice.
        let mut suggested = rule(1, "allow", "any", "*", "home");
        suggested.suggested_by = Some("home".into());
        let text = render_open(
            "home",
            &opened(
                vec![suggested.clone()],
                vec![],
                Some(Access::OpenBySuggestion { rule: suggested }),
            ),
        );
        assert_eq!(
            text,
            format!(
                "Opened \"home\" to its machines (Rayfish: 1 rule added).\n\
                 They could already reach every service here, because of the network's own \
                 suggestion (rule 1). That rule had the same shape as this machine's open \
                 rule, so Rayfish replaced it with the open rule: the suggestion is gone, and \
                 `nestwork close` does not bring it back. It comes back if the network sends \
                 it again: Rayfish then adds it at the end of the list if this machine accepts \
                 that network's suggestions automatically, else it waits for review (`ray \
                 firewall pending <network>`).\n{}",
                warning("home")
            )
        );

        // A suggested deny replaced under --override-deny is still listed.
        let mut allow = rule(1, "allow", "any", "*", "home");
        allow.suggested_by = Some("home".into());
        let mut deny = rule(3, "deny", "any", "*", "home");
        deny.suggested_by = Some("home".into());
        let text = render_open(
            "home",
            &opened(
                vec![allow.clone(), deny],
                vec![],
                Some(Access::OpenBySuggestion { rule: allow }),
            ),
        );
        assert!(text.contains("Rayfish replaced it"), "{text}");
        assert_eq!(text.matches("  - ").count(), 1, "{text}");
        assert!(text.contains("  - deny all traffic"), "{text}");
    }

    #[test]
    fn rayfish_message_is_not_cut_at_a_name_length() {
        let long = "1 rule added (note: not currently on network 'a-rather-long-network-name')";
        let text = render_open(
            "home",
            &OpenOutcome::Opened {
                message: long.into(),
                replaced: vec![],
                overridden: vec![],
                was_open: None,
            },
        );
        assert!(text.contains(long), "{text}");
    }

    #[test]
    fn already_open_says_which_rule() {
        let own = rule(0, "allow", "any", "*", "home");
        assert_eq!(
            render_open(
                "home",
                &OpenOutcome::AlreadyOpen(Access::Open { rule: own })
            ),
            "Already open to every machine on \"home\" (rule 0); nothing changed.\n"
        );
        let all = rule(4, "allow", "any", "*", "any");
        assert_eq!(
            render_open(
                "home",
                &OpenOutcome::AlreadyOpen(Access::AllNetworksRule { rule: all })
            ),
            "Already open to every machine on \"home\" (rule 4 opens every network); \
             nothing changed.\n"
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
                 would delete this one)\n"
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
    fn failed_open_gives_a_retry_only_when_it_can_help() {
        let retry = "\nTry again with `nestwork open <network>` (network \"home\").";
        for e in [
            NestError::Timeout {
                op: "firewall show".into(),
                after: Duration::from_secs(5),
            },
            NestError::RayUnavailable {
                socket: "/var/run/rayfish.sock".into(),
            },
            NestError::RayPermission { hint: "x".into() },
            NestError::Changed("the list moved".into()),
        ] {
            assert_eq!(failed_open_hint("home", &e), retry, "{e:?}");
        }
        let rename = failed_open_hint("home", &NestError::Usage("invalid network name".into()));
        assert!(
            rename.contains("`ray rename <network> <new-name>` (network \"home\")")
                && !rename.contains("Try again"),
            "{rename}"
        );
        assert_eq!(
            failed_open_hint(
                "home",
                &NestError::Ray {
                    message: "boom".into()
                }
            ),
            ""
        );
    }

    #[test]
    fn mesh_ssh_is_named_by_its_shape_not_its_origin_text() {
        let mut ssh = rule(0, "allow", "tcp", "22", "any");
        ssh.suggested_by = Some("ssh".into());
        assert!(describe(&ssh).ends_with("(mesh SSH)"), "{}", describe(&ssh));
        // A network named "ssh" suggested an allow-all.
        let mut from_net = rule(1, "allow", "any", "*", "ssh");
        from_net.suggested_by = Some("ssh".into());
        assert!(
            describe(&from_net).ends_with("(suggested by network \"ssh\")"),
            "{}",
            describe(&from_net)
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
             too (they ask for a password unless that was turned off).\n"
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn warning_has_no_windows_line_elsewhere() {
        assert!(!warning("home").contains("Windows"), "{}", warning("home"));
    }

    use nest_core::services::host_fw::{LinuxFirewall, RuleState, WindowsFirewall};

    fn windows(rule: RuleState, public_on: Option<bool>) -> HostFirewall {
        HostFirewall::Windows(WindowsFirewall { rule, public_on })
    }

    fn linux(ufw: Unit, firewalld: Unit) -> HostFirewall {
        HostFirewall::Linux(LinuxFirewall { ufw, firewalld })
    }

    #[test]
    fn windows_hint_has_the_fixed_script() {
        let hint = host_firewall_hint(
            &windows(RuleState::Missing, Some(true)),
            &Interface::Unchecked,
        )
        .unwrap();
        let mut want = "Windows Firewall may block your machines: it is on for public networks \
             (Rayfish's network is one), and its Nestwork-Mesh-In rule, which lets them in, is \
             missing or turned off.\n\
             To add the rule, run this once in PowerShell opened as Administrator:\n\n"
            .to_owned();
        for line in host_fw::WINDOWS_RULE_SCRIPT.lines() {
            want.push_str(&format!("    {line}\n"));
        }
        assert_eq!(hint, want);
        // The script block is the constant, line for line.
        let block: Vec<&str> = hint
            .lines()
            .skip(3)
            .map(|l| l.strip_prefix("    ").unwrap())
            .collect();
        assert_eq!(
            block,
            host_fw::WINDOWS_RULE_SCRIPT.lines().collect::<Vec<_>>()
        );
    }

    #[test]
    fn linux_hints_name_the_checked_interface() {
        let iface = Interface::Checked("rayfish3".into());
        assert_eq!(
            host_firewall_hint(&linux(Unit::Active, Unit::Inactive), &iface).unwrap(),
            "The ufw service is active on this computer and may block your machines \
             (Nestwork can't read firewall rules without root).\n\
             To let them in, run:\n    \
             sudo ufw allow in on rayfish3\n"
        );
        assert_eq!(
            host_firewall_hint(&linux(Unit::Unknown, Unit::Active), &iface).unwrap(),
            "The firewalld service is active on this computer and may block your machines \
             (Nestwork can't read firewall rules without root).\n\
             To let them in, run:\n    \
             sudo firewall-cmd --permanent --zone=trusted --add-interface=rayfish3 && sudo \
             firewall-cmd --reload\n"
        );
        let both = host_firewall_hint(&linux(Unit::Active, Unit::Active), &iface).unwrap();
        assert!(
            both.starts_with("The ufw and firewalld services are active"),
            "{both}"
        );
        assert!(
            both.contains("    sudo ufw allow in on rayfish3\n"),
            "{both}"
        );
        assert!(
            both.contains("--add-interface=rayfish3 && sudo firewall-cmd --reload\n"),
            "{both}"
        );
        assert!(!both.contains("ip -6 addr"), "{both}");
    }

    #[test]
    fn linux_hint_falls_back_to_rayfish0_and_says_how_to_check() {
        let hint = host_firewall_hint(&linux(Unit::Active, Unit::Inactive), &Interface::Unchecked)
            .unwrap();
        assert!(
            hint.ends_with(
                "    sudo ufw allow in on rayfish0\n\
                 Rayfish's network interface is usually rayfish0; check the name with \
                 `ip -6 addr`.\n"
            ),
            "{hint}"
        );
    }

    #[test]
    fn no_hint_unless_the_check_says_it_may_block() {
        for fw in [
            HostFirewall::NotChecked,
            windows(RuleState::Present, Some(true)),
            windows(RuleState::Missing, Some(false)),
            windows(RuleState::Missing, None),
            windows(RuleState::Unknown, Some(true)),
            windows(RuleState::Unknown, None),
            linux(Unit::Inactive, Unit::Inactive),
            linux(Unit::Unknown, Unit::Unknown),
            linux(Unit::Inactive, Unit::Unknown),
        ] {
            for iface in [Interface::Unchecked, Interface::Checked("rayfish0".into())] {
                assert_eq!(host_firewall_hint(&fw, &iface), None, "{fw:?}");
            }
        }
    }

    /// The real check of this computer, read only and unelevated, printed
    /// with its hint: `cargo test -p nest-cli real_host_firewall_check --
    /// --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "reads this computer's real firewall (read only, never elevated); run by hand"]
    async fn real_host_firewall_check() {
        #[cfg(windows)]
        let fw =
            HostFirewall::Windows(host_fw::check_windows(&host_fw::WindowsProbe::system()).await);
        #[cfg(target_os = "linux")]
        let fw =
            HostFirewall::Linux(host_fw::check_linux(&host_fw::LinuxProbe::system().await).await);
        #[cfg(not(any(windows, target_os = "linux")))]
        let fw = HostFirewall::NotChecked;
        let iface = host_fw::interface_from(std::path::Path::new("/proc/net/if_inet6"), &[]).await;
        eprintln!("check: {fw:?}");
        eprintln!(
            "hint:\n{}",
            host_firewall_hint(&fw, &iface).unwrap_or_else(|| "(none)\n".into())
        );
    }

    #[test]
    fn hints_hold_no_network_name() {
        // The hints take no network name at all; none of the fixed words is
        // one either (a network may be called `home` or `rayfish0`, but the
        // interface name comes from this machine, checked).
        for fw in [
            windows(RuleState::Missing, Some(true)),
            linux(Unit::Active, Unit::Active),
        ] {
            let hint = host_firewall_hint(&fw, &Interface::Unchecked).unwrap();
            assert_no_name_in_commands(&hint);
            assert!(!hint.contains(HOSTILE), "{hint}");
        }
    }
}
