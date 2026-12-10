//! The rule keeper's decisions, from readings and firewall lists alone. The
//! same cases against the fake Rayfish are in `tests/device_os_rule.rs`.

use std::net::Ipv6Addr;
use std::path::PathBuf;

use super::*;
use crate::ray::model::{MachineNetwork, NetworkInfo};

fn overview(active: bool, names: &[&str]) -> Overview {
    Overview {
        endpoint_id: "ff".repeat(32),
        short_id: "ffffffffff".into(),
        active,
        daemon_version: String::new(),
        networks: names
            .iter()
            .enumerate()
            .map(|(i, n)| NetworkInfo {
                name: (*n).to_owned(),
                role: "member".into(),
                my_ipv6: Ipv6Addr::new(0x200, 0, 0, 0, 0, 0, 0, i as u16 + 1),
                my_hostname: None,
                peers: 0,
                online: 0,
                incompatible: None,
                pending_requests: 0,
            })
            .collect(),
        pending_networks: Vec::new(),
        inactive_networks: Vec::new(),
        machines: Vec::new(),
    }
}

fn rule(action: &str, protocol: &str, port: &str, peer: &str, network: &str) -> FirewallRule {
    FirewallRule {
        index: 0,
        direction: "in".into(),
        action: action.into(),
        protocol: protocol.into(),
        port: port.into(),
        peer: peer.into(),
        network: network.into(),
        suggested_by: None,
    }
}

/// The rule exactly as `FirewallShow` lists what the engine sends.
fn ours(network: &str) -> FirewallRule {
    rule("allow", "tcp", "47318", "any", network)
}

fn list(rules: Vec<FirewallRule>) -> FirewallList {
    FirewallList {
        default_inbound: "deny".into(),
        default_outbound: "allow".into(),
        reject: false,
        disabled: false,
        rules: rules
            .into_iter()
            .enumerate()
            .map(|(i, mut r)| {
                r.index = i;
                r
            })
            .collect(),
    }
}

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

fn not_operator() -> NestError {
    NestError::RayPermission {
        hint: "sudo ray set-operator <user>".into(),
    }
}

#[test]
fn the_rule_shape_is_exact() {
    assert_eq!(PORT, 47318);
    assert!(is_rule_shape(&ours("home")));
    // Network `any`: cannot be told from every network.
    assert!(!is_rule_shape(&ours("any")));
    let mut suggested = ours("home");
    suggested.suggested_by = Some("home".into());
    for other in [
        suggested,
        rule("deny", "tcp", "47318", "any", "home"),
        rule("allow", "udp", "47318", "any", "home"),
        rule("allow", "any", "47318", "any", "home"),
        rule("allow", "tcp", "47317-47318", "any", "home"),
        rule("allow", "tcp", "*", "any", "home"),
        rule("allow", "tcp", "47318", "0123456789", "home"),
        FirewallRule {
            direction: "out".into(),
            ..ours("home")
        },
    ] {
        assert!(!is_rule_shape(&other), "{other:?}");
    }
}

#[test]
fn wanted_is_every_joined_network_while_up() {
    assert_eq!(
        wanted(&overview(true, &["home", "work"])),
        names(&["home", "work"])
    );
    // Standby: nothing.
    assert!(wanted(&overview(false, &["home"])).is_empty());
    // `any` and a name Rayfish would refuse are left out.
    assert_eq!(
        wanted(&overview(true, &["any", "Bad Name", "home"])),
        names(&["home"])
    );
}

#[test]
fn missing_rule_is_added_once_present_rule_gets_nothing() {
    let now = Instant::now();
    let mut k = RuleKeeper::default();
    let home = names(&["home"]);
    assert_eq!(k.plan(&home, &[], &list(vec![]), now), home);
    k.added("home");
    // Present: nothing.
    assert!(
        k.plan(&home, &[], &list(vec![ours("home")]), now)
            .is_empty()
    );
    assert!(
        k.plan(&home, &[], &list(vec![ours("home")]), now)
            .is_empty()
    );
    // Present from the start (an earlier run): nothing.
    let mut k = RuleKeeper::default();
    assert!(
        k.plan(&home, &[], &list(vec![ours("home")]), now)
            .is_empty()
    );
}

#[test]
fn the_same_rule_suggested_by_the_network_counts_as_present() {
    let mut suggested = ours("home");
    suggested.suggested_by = Some("home".into());
    let mut k = RuleKeeper::default();
    assert!(
        k.plan(
            &names(&["home"]),
            &[],
            &list(vec![suggested]),
            Instant::now()
        )
        .is_empty()
    );
}

#[test]
fn two_networks_get_one_rule_each() {
    let now = Instant::now();
    let mut k = RuleKeeper::default();
    let both = names(&["home", "work"]);
    assert_eq!(k.plan(&both, &[], &list(vec![]), now), both);
    k.added("home");
    k.added("work");
    // One rule on `home` does not count for `work`.
    let mut k = RuleKeeper::default();
    assert_eq!(
        k.plan(&both, &[], &list(vec![ours("home")]), now),
        names(&["work"])
    );
}

#[test]
fn a_network_joined_later_gets_the_rule_at_the_next_check() {
    let now = Instant::now();
    let mut k = RuleKeeper::default();
    assert_eq!(
        k.plan(&names(&["home"]), &[], &list(vec![]), now),
        names(&["home"])
    );
    k.added("home");
    let fw = list(vec![ours("home")]);
    assert_eq!(
        k.plan(&names(&["home", "work"]), &[], &fw, now + CHECK_INTERVAL),
        names(&["work"])
    );
}

#[test]
fn a_rule_the_user_deletes_is_readded_once_then_left_alone() {
    let now = Instant::now();
    let mut k = RuleKeeper::default();
    let home = names(&["home"]);
    // Seen at start, then deleted: re-added once.
    assert!(
        k.plan(&home, &[], &list(vec![ours("home")]), now)
            .is_empty()
    );
    assert_eq!(k.plan(&home, &[], &list(vec![]), now), home);
    k.added("home");
    assert!(
        k.plan(&home, &[], &list(vec![ours("home")]), now)
            .is_empty()
    );
    // Deleted again: left alone for this run, however often it is checked.
    for i in 1..5 {
        assert!(
            k.plan(&home, &[], &list(vec![]), now + CHECK_INTERVAL * i)
                .is_empty()
        );
    }
    // Another network is not affected.
    assert_eq!(
        k.plan(&names(&["home", "work"]), &[], &list(vec![]), now),
        names(&["work"])
    );
    // A new run (a new keeper) starts over.
    assert_eq!(
        RuleKeeper::default().plan(&home, &[], &list(vec![]), now),
        home
    );
}

#[test]
fn added_by_the_engine_then_deleted_twice_is_left_alone() {
    let now = Instant::now();
    let mut k = RuleKeeper::default();
    let home = names(&["home"]);
    assert_eq!(k.plan(&home, &[], &list(vec![]), now), home);
    k.added("home");
    assert_eq!(k.plan(&home, &[], &list(vec![]), now), home);
    k.added("home");
    assert!(k.plan(&home, &[], &list(vec![]), now).is_empty());
}

#[test]
fn a_deny_rule_for_the_port_keeps_the_rule_out() {
    let now = Instant::now();
    let home = names(&["home"]);
    for deny in [
        rule("deny", "tcp", "47318", "any", "home"),
        rule("deny", "tcp", "47318", "any", "any"),
        rule("deny", "any", "*", "any", "home"),
        rule("deny", "tcp", "40000-50000", "0123456789", "home"),
        rule("deny", "tcp", "not a port", "any", "home"),
    ] {
        let mut k = RuleKeeper::default();
        assert!(
            k.plan(&home, &[], &list(vec![deny.clone()]), now)
                .is_empty(),
            "{deny:?}"
        );
    }
    // A deny for another port, protocol or network does not.
    for other in [
        rule("deny", "tcp", "22", "any", "home"),
        rule("deny", "udp", "47318", "any", "home"),
        rule("deny", "icmp", "*", "any", "home"),
        rule("deny", "tcp", "47318", "any", "work"),
    ] {
        let mut k = RuleKeeper::default();
        assert_eq!(
            k.plan(&home, &[], &list(vec![other.clone()]), now),
            home,
            "{other:?}"
        );
    }
}

/// Rayfish matches a rule's network against every network the peer shares
/// (rf:src/firewall.rs:577-583): a deny on `work` stops a machine that is on
/// `home` too, so `home` gets no rule while that machine is there.
#[test]
fn a_deny_on_a_network_members_share_keeps_the_rule_out() {
    let now = Instant::now();
    let both = names(&["home", "work"]);
    let deny = list(vec![rule("deny", "any", "*", "0123456789", "work")]);
    let on_both = Machine {
        endpoint_id: "02".repeat(32),
        short_id: "0202020202".into(),
        hostname: None,
        networks: ["home", "work"]
            .into_iter()
            .map(|n| MachineNetwork {
                name: n.into(),
                ipv6: Ipv6Addr::new(0x200, 0, 0, 0, 0, 0, 0, 9),
                is_coordinator: false,
                hostname: None,
            })
            .collect(),
        state: crate::ray::model::Online::Online,
        conn: None,
        rtt_ms: None,
        is_coordinator: false,
        own_device: false,
        user_identity: None,
        incompatible: false,
    };
    let mut k = RuleKeeper::default();
    assert!(
        k.plan(&both, std::slice::from_ref(&on_both), &deny, now)
            .is_empty()
    );
    // Only on `home`: `home` is free of the deny.
    let mut only_home = on_both;
    only_home.networks.retain(|n| n.name == "home");
    let mut k = RuleKeeper::default();
    assert_eq!(k.plan(&both, &[only_home], &deny, now), names(&["home"]));
}

#[test]
fn not_operator_pauses_every_change_without_a_loop() {
    let now = Instant::now();
    let mut k = RuleKeeper::default();
    let both = names(&["home", "work"]);
    assert_eq!(k.plan(&both, &[], &list(vec![]), now), both);
    k.failed("home", &not_operator(), now);
    assert!(k.refused(now));
    // Every check in the pause: nothing.
    for i in 1..30 {
        assert!(
            k.plan(&both, &[], &list(vec![]), now + CHECK_INTERVAL * i)
                .is_empty()
        );
    }
    // After the pause: one more try.
    assert_eq!(k.plan(&both, &[], &list(vec![]), now + REFUSED_PAUSE), both);
    // A socket that is not root's counts as refused too.
    let mut k = RuleKeeper::default();
    k.failed(
        "home",
        &NestError::RaySocketUntrusted {
            socket: PathBuf::from("/x"),
            reason: "is owned by uid 501, not root".into(),
        },
        now,
    );
    assert!(k.refused(now));
}

/// Each refusal says its own reason: Rayfish's permission refusal carries
/// Nestwork's fix for that daemon mode; an untrusted socket names the owner
/// check (and no operator fix). Other errors are not refusals.
#[test]
fn each_refusal_names_its_own_reason() {
    let perm = refusal(&not_operator()).unwrap();
    assert!(perm.contains("permission denied"), "{perm}");
    assert!(perm.contains("sudo ray set-operator <user>"), "{perm}");
    let app = refusal(&NestError::RayPermission {
        hint: crate::ray::client::APP_MODE_FIX.into(),
    })
    .unwrap();
    assert!(app.contains("Rayfish app"), "{app}");
    assert!(!app.contains("set-operator"), "{app}");
    let socket = refusal(&NestError::RaySocketUntrusted {
        socket: PathBuf::from("/x"),
        reason: "is owned by uid 501, not root".into(),
    })
    .unwrap();
    assert!(socket.contains("owner check"), "{socket}");
    assert!(socket.contains("nothing was sent"), "{socket}");
    assert!(!socket.contains("operator"), "{socket}");
    for other in [
        NestError::RayManagedByApp,
        NestError::Timeout {
            op: "firewall add".into(),
            after: Duration::from_secs(5),
        },
        NestError::Ray {
            message: "x".into(),
        },
    ] {
        assert_eq!(refusal(&other), None, "{other:?}");
    }
    assert_eq!(minutes(REFUSED_PAUSE), 30);
    assert_eq!(minutes(ERROR_PAUSE), 5);
}

#[test]
fn another_failure_waits_for_that_network_only() {
    let now = Instant::now();
    let mut k = RuleKeeper::default();
    let both = names(&["home", "work"]);
    assert_eq!(k.plan(&both, &[], &list(vec![]), now), both);
    k.failed(
        "home",
        &NestError::Timeout {
            op: "firewall add".into(),
            after: Duration::from_secs(5),
        },
        now,
    );
    k.added("work");
    assert!(!k.refused(now));
    let fw = list(vec![ours("work")]);
    assert!(k.plan(&both, &[], &fw, now + CHECK_INTERVAL).is_empty());
    assert_eq!(k.plan(&both, &[], &fw, now + ERROR_PAUSE), names(&["home"]));
}

#[test]
fn a_network_left_and_joined_again_starts_over() {
    let now = Instant::now();
    let mut k = RuleKeeper::default();
    let home = names(&["home"]);
    assert!(
        k.plan(&home, &[], &list(vec![ours("home")]), now)
            .is_empty()
    );
    assert_eq!(k.plan(&home, &[], &list(vec![]), now), home);
    k.added("home");
    // Left: forgotten.
    assert!(k.plan(&[], &[], &list(vec![]), now).is_empty());
    // Joined again, rule gone: added as a first add, then once more.
    assert_eq!(k.plan(&home, &[], &list(vec![]), now), home);
    k.added("home");
    assert_eq!(k.plan(&home, &[], &list(vec![]), now), home);
}
