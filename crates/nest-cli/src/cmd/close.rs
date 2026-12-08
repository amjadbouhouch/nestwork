//! `nestwork close`. Slice L2 (plan-lan-access §2.3). Changes the firewall:
//! High review.
//!
//! Removes the open rule `nestwork open` added (`RayAdmin::close_network`),
//! also for a network this machine has left (Rayfish keeps a network's rules
//! when the machine leaves it). Then it shows everything that still lets
//! machines on the network in, from a fresh firewall read: the firewall
//! being off, an inbound default of allow, and every allow rule
//! (`AfterClose::allowed`: port shares, suggested rules, rules for every
//! network or for another network those machines share). Exit 0 only when
//! nothing but the mesh SSH rule is left; a half-done close exits 1.

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::ray::Overview;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{CloseOutcome, FirewallRule, RayAdmin};
use nest_core::services::{self, Access};

use super::open::describe;
use super::share::pick_network;

/// Stop the machines on a network from reaching every service here
///
/// Removes the rule `nestwork open` added for NETWORK, and no other rule.
/// Works for a network this machine has left too. Then lists everything
/// else that still lets the network's machines in (port shares, other
/// rules, the firewall's defaults) and exits 1 if anything but pings and
/// mesh SSH does. Changing the firewall needs operator rights on the
/// Rayfish daemon.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Network to close (as `nestwork status` names it, or a network this
    /// machine has left); needed when this machine is on several
    pub network: Option<String>,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    let network = match args.network {
        // Not checked against `Status`: a left network keeps its rule.
        Some(n) => n,
        None => {
            let overview: Overview = admin.client().overview().await?;
            pick_network(&overview, None, "name one: `nestwork close <network>`")?
                .name
                .clone()
        }
    };
    let outcome = admin.close_network(&network).await?;
    let (stdout, error) = render_close(&network, &outcome);
    print!("{stdout}");
    match error {
        None => Ok(ExitCode::SUCCESS),
        Some(e) => Err(anyhow::anyhow!(e)),
    }
}

/// What a close did: text for standard output, and the error (exit 1) when
/// it was not fully done or something still lets the network's machines
/// in. Network names are quoted labels, never inside a command.
pub fn render_close(network: &str, outcome: &CloseOutcome) -> (String, Option<String>) {
    let net = clean_name(network);
    let removed = &outcome.removed;
    let mut out = String::new();
    if removed.is_empty() {
        // Nothing sent; `after` is the read before.
    } else {
        let indices = removed
            .iter()
            .map(|r| r.index.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let what = match removed.len() {
            1 => format!("the open rule (it was rule {indices})"),
            n => format!("{n} open rules (they were rules {indices})"),
        };
        let _ = writeln!(out, "Closed {net:?}: removed {what}.");
    }
    if let Some(e) = &outcome.interrupted {
        return (
            out,
            Some(format!(
                "removed {} open rule(s) for {net:?}, then stopped: {e}. Run `nestwork close \
                 <network>` again (network {net:?})",
                removed.len()
            )),
        );
    }
    let after = match &outcome.after {
        Ok(a) => a,
        Err(e) => {
            return (
                out,
                Some(format!(
                    "removed {} open rule(s) for {net:?}, but could not check what still \
                     lets its machines in: {e}",
                    removed.len()
                )),
            );
        }
    };

    let mut reasons: Vec<String> = Vec::new();
    match &after.access {
        Access::FirewallOff => reasons.push(
            "the Rayfish firewall is off on this machine (`ray firewall on` turns it back on)"
                .into(),
        ),
        Access::DefaultAllow => reasons.push(
            "the inbound default policy is allow (`ray firewall default deny` changes it)".into(),
        ),
        _ => {
            if let Some(rule) = after.access.rule()
                && !after.allowed.iter().any(|r| r.index == rule.index)
            {
                reasons.push(format!("rule {}: {}", rule.index, describe(rule)));
            }
        }
    }
    let mut ssh: Option<&FirewallRule> = None;
    let mut suggested = false;
    let mut by_hand = false;
    for r in &after.allowed {
        // By its exact shape: a network named "ssh" shows the same origin.
        if services::is_mesh_ssh_rule(r) {
            ssh.get_or_insert(r);
            continue;
        }
        match r.suggested_by {
            Some(_) => suggested = true,
            None => by_hand = true,
        }
        reasons.push(format!("rule {}: {}", r.index, describe(r)));
    }
    let ssh_note = ssh.map(|r| {
        format!(
            "Mesh SSH (rule {}) stays reachable while mesh SSH is on; `nestwork shell`, \
             `exec`, `ls`, `cat` and `forward` use it.\n",
            r.index
        )
    });

    if reasons.is_empty() {
        if removed.is_empty() {
            let _ = writeln!(out, "{net:?} was not open; nothing was removed.");
        } else if ssh.is_some() {
            let _ = writeln!(
                out,
                "Machines on {net:?} can now reach only mesh SSH here (and pings, if \
                 allowed)."
            );
        } else {
            let _ = writeln!(
                out,
                "Machines on {net:?} can no longer reach any service here (pings may still \
                 get through)."
            );
        }
        out.push_str(ssh_note.as_deref().unwrap_or_default());
        return (out, None);
    }

    if removed.is_empty() {
        let _ = writeln!(
            out,
            "There is no open rule for {net:?}; nothing was removed."
        );
    }
    let mut err = format!("machines on {net:?} can still reach this machine because:\n");
    for r in &reasons {
        let _ = writeln!(err, "  - {r}");
    }
    if by_hand {
        err.push_str(
            "Remove a port share with `nestwork unshare <port> --network <network>`, other \
             rules with `ray firewall remove <rule>`.\n",
        );
    }
    if suggested {
        err.push_str(
            "Suggested rules come from a network's coordinator, and Rayfish installs them \
             again; to stop taking them, run `ray firewall auto-accept <network> off`, then \
             `ray firewall remove <rule>` for each.\n",
        );
    }
    err.push_str(ssh_note.as_deref().unwrap_or_default());
    (out, Some(err.trim_end().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nest_core::NestError;
    use nest_core::ray::mutate::AfterClose;

    const HOSTILE: &str = "home; rm -rf ~";

    fn rule(index: usize, protocol: &str, port: &str, network: &str) -> FirewallRule {
        FirewallRule {
            index,
            direction: "in".into(),
            action: "allow".into(),
            protocol: protocol.into(),
            port: port.into(),
            peer: "any".into(),
            network: network.into(),
            suggested_by: None,
        }
    }

    fn closed(allowed: Vec<FirewallRule>) -> nest_core::Result<AfterClose> {
        Ok(AfterClose {
            access: Access::Closed {
                blocking_denies: vec![],
            },
            allowed,
        })
    }

    fn outcome(removed: Vec<FirewallRule>, after: nest_core::Result<AfterClose>) -> CloseOutcome {
        CloseOutcome {
            removed,
            interrupted: None,
            after,
        }
    }

    fn commands(text: &str) -> Vec<&str> {
        text.split('`').skip(1).step_by(2).collect()
    }

    #[test]
    fn closed_with_nothing_left_is_done() {
        let (out, err) = render_close(
            "home",
            &outcome(vec![rule(0, "any", "*", "home")], closed(vec![])),
        );
        assert_eq!(err, None);
        assert_eq!(
            out,
            "Closed \"home\": removed the open rule (it was rule 0).\n\
             Machines on \"home\" can no longer reach any service here (pings may still get \
             through).\n"
        );
    }

    #[test]
    fn nothing_open_says_was_not_open() {
        let (out, err) = render_close("home", &outcome(vec![], closed(vec![])));
        assert_eq!(err, None);
        assert_eq!(out, "\"home\" was not open; nothing was removed.\n");
    }

    #[test]
    fn mesh_ssh_alone_does_not_fail() {
        let mut ssh = rule(0, "tcp", "22", "any");
        ssh.suggested_by = Some("ssh".into());
        let (out, err) = render_close(
            "home",
            &outcome(vec![rule(1, "any", "*", "home")], closed(vec![ssh])),
        );
        assert_eq!(err, None, "{out}");
        assert_eq!(
            out,
            "Closed \"home\": removed the open rule (it was rule 1).\n\
             Machines on \"home\" can now reach only mesh SSH here (and pings, if allowed).\n\
             Mesh SSH (rule 0) stays reachable while mesh SSH is on; `nestwork shell`, \
             `exec`, `ls`, `cat` and `forward` use it.\n"
        );
    }

    /// I1: a network named "ssh" shows the same origin text as mesh SSH
    /// (rf:src/firewall.rs:1215-1218); its allow-all is a reason, not a note.
    #[test]
    fn a_network_named_ssh_is_not_mesh_ssh() {
        let mut from_net = rule(0, "any", "*", "ssh");
        from_net.suggested_by = Some("ssh".into());
        let mut ssh = rule(1, "tcp", "22", "any");
        ssh.suggested_by = Some("ssh".into());
        for net in ["ssh", "home"] {
            let (out, err) = render_close(
                net,
                &outcome(
                    vec![rule(2, "any", "*", net)],
                    closed(vec![from_net.clone(), ssh.clone()]),
                ),
            );
            let err = err.unwrap_or_else(|| panic!("{net}: exit 0:\n{out}"));
            assert!(
                err.contains(
                    "  - rule 0: allow all traffic from any machine on network \"ssh\" \
                     (suggested by network \"ssh\")\n"
                ),
                "{err}"
            );
            assert!(err.contains("Mesh SSH (rule 1) stays reachable"), "{err}");
            assert!(!out.contains("can no longer reach"), "{out}");
        }
    }

    #[test]
    fn allowed_rules_are_shown_even_when_access_is_closed() {
        // Another network's open rule lets a shared machine in on every
        // port: `access` alone says closed.
        let mut suggested = rule(3, "tcp", "443", "home");
        suggested.suggested_by = Some("home".into());
        let (out, err) = render_close(
            "home",
            &outcome(
                vec![rule(0, "any", "*", "home")],
                closed(vec![
                    rule(1, "any", "*", "work"),
                    rule(2, "tcp", "8080", "home"),
                    suggested,
                ]),
            ),
        );
        assert!(out.starts_with("Closed \"home\""), "{out}");
        let err = err.expect("exit 1");
        assert!(
            err.starts_with("machines on \"home\" can still reach this machine because:\n"),
            "{err}"
        );
        assert!(
            err.contains("  - rule 1: allow all traffic from any machine on network \"work\"\n"),
            "{err}"
        );
        assert!(
            err.contains("  - rule 2: allow TCP port 8080 from any machine on network \"home\"\n"),
            "{err}"
        );
        assert!(err.contains("nestwork unshare <port> --network <network>"));
        assert!(err.contains("auto-accept <network> off"), "{err}");
    }

    #[test]
    fn default_allow_and_firewall_off_are_reasons() {
        for (access, says) in [
            (Access::DefaultAllow, "inbound default policy is allow"),
            (Access::FirewallOff, "firewall is off"),
        ] {
            let (out, err) = render_close(
                "home",
                &outcome(
                    vec![],
                    Ok(AfterClose {
                        access,
                        allowed: vec![],
                    }),
                ),
            );
            assert_eq!(
                out,
                "There is no open rule for \"home\"; nothing was removed.\n"
            );
            assert!(err.unwrap().contains(says));
        }
    }

    #[test]
    fn interrupted_close_fails_with_the_retry() {
        let o = CloseOutcome {
            removed: vec![rule(4, "any", "*", "home")],
            interrupted: Some(NestError::Changed("the list moved".into())),
            after: closed(vec![]),
        };
        let (out, err) = render_close("home", &o);
        assert!(
            out.contains("removed the open rule (it was rule 4)"),
            "{out}"
        );
        let err = err.expect("exit 1");
        assert!(
            err.starts_with("removed 1 open rule(s) for \"home\", then stopped: "),
            "{err}"
        );
        assert!(
            err.ends_with("Run `nestwork close <network>` again (network \"home\")"),
            "{err}"
        );
    }

    #[test]
    fn failed_read_after_prints_the_removed_rule_and_fails() {
        let o = outcome(
            vec![rule(0, "any", "*", "home")],
            Err(NestError::Changed("read failed".into())),
        );
        let (out, err) = render_close("home", &o);
        assert!(out.contains("Closed \"home\": removed the open rule (it was rule 0)"));
        let err = err.expect("exit 1");
        assert!(
            err.starts_with(
                "removed 1 open rule(s) for \"home\", but could not check what still lets \
                 its machines in: "
            ),
            "{err}"
        );
    }

    #[test]
    fn no_network_name_inside_a_command() {
        let mut suggested = rule(3, "tcp", "443", HOSTILE);
        suggested.suggested_by = Some(HOSTILE.into());
        let cases = [
            outcome(vec![rule(0, "any", "*", HOSTILE)], closed(vec![])),
            outcome(
                vec![rule(0, "any", "*", HOSTILE)],
                closed(vec![rule(2, "tcp", "80", HOSTILE), suggested]),
            ),
            CloseOutcome {
                removed: vec![rule(0, "any", "*", HOSTILE)],
                interrupted: Some(NestError::Changed("x".into())),
                after: closed(vec![]),
            },
        ];
        for o in &cases {
            let (out, err) = render_close(HOSTILE, o);
            let all = format!("{out}{}", err.unwrap_or_default());
            for c in commands(&all) {
                assert!(!c.contains("home"), "network name inside `{c}`:\n{all}");
            }
            assert!(all.contains(&format!("{HOSTILE:?}")), "{all}");
        }
    }
}
