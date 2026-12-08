//! `nestwork open`, `close`, and the open that `join` and `invite create`
//! do, as a real binary against the strict fake Rayfish daemon. Slice L2.
//!
//! The fake models `FirewallShow/Add/Remove` as Rayfish v0.5.21 does
//! (same-selector drop and insert at index 0, rf:src/daemon/mesh/firewall.rs:89-100;
//! rules kept for a network the node is not on, rf:src/daemon/mesh/firewall.rs:69-77).
//!
//! Windows: the same tests against the fake's named pipe; the warning has
//! its Windows line there.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_core::ray::mutate::{TRUST_USER_SOCKET_ENV, TRUST_USER_SOCKET_WARNING};
use nest_testkit::fake_ray::{
    Auth, Direction, FakeRay, FakeRule, FakeStatus, FwAction, Kind, Protocol, RayMessage,
    RayPeerState, RayRole, Reply, invite_code, ipv6, network, peer, stale_socket,
};
use nest_testkit::homes::TempHome;

fn run_at(socket: &Path, args: &[&str], stdin: Option<&str>) -> Output {
    let home = TempHome::new().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_nestwork"))
        .args(args)
        .env("HOME", home.root())
        .env(NEST_HOME_ENV, home.paths().home())
        .env(NEST_RAY_SOCKET_ENV, socket)
        .env(TRUST_USER_SOCKET_ENV, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run nestwork");
    {
        let mut input = child.stdin.take().unwrap();
        if let Some(s) = stdin {
            input.write_all(s.as_bytes()).unwrap();
        }
    }
    child.wait_with_output().unwrap()
}

fn run(ray: &FakeRay, args: &[&str]) -> Output {
    run_at(ray.socket(), args, None)
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// stderr without the test-override warning line.
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr)
        .lines()
        .filter(|l| *l != TRUST_USER_SOCKET_WARNING)
        .map(|l| format!("{l}\n"))
        .collect()
}

/// Self = seed 1, member of "home" with "desktop" (seed 2).
fn home() -> FakeStatus {
    FakeStatus::new(1).network(network(
        "home",
        RayRole::Coordinator,
        vec![peer(2, Some("desktop"), RayPeerState::Active)],
    ))
}

fn two_networks() -> FakeStatus {
    home().network(network(
        "work",
        RayRole::Member,
        vec![peer(3, Some("server"), RayPeerState::Active)],
    ))
}

fn daemon(status: FakeStatus) -> FakeRay {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(status));
    ray
}

/// Firewall changes sent, in order.
fn changes(ray: &FakeRay) -> Vec<RayMessage> {
    ray.take_requests()
        .into_iter()
        .filter(|m| {
            matches!(
                m,
                RayMessage::FirewallAdd { .. } | RayMessage::FirewallRemove { .. }
            )
        })
        .collect()
}

/// The one rule `open` sends for `net` (plan §2.1).
fn assert_open_rule(m: &RayMessage, net: &str) {
    let RayMessage::FirewallAdd {
        direction,
        action,
        protocol,
        port,
        peer,
        network,
    } = m
    else {
        panic!("not a FirewallAdd: {m:?}")
    };
    assert_eq!(
        (
            direction.to_string(),
            action.to_string(),
            protocol.to_string(),
            port.clone(),
            peer.clone(),
            network.clone()
        ),
        (
            "in".to_owned(),
            "allow".to_owned(),
            "any".to_owned(),
            None,
            None,
            Some(net.to_owned())
        )
    );
}

/// Every `backticked` span (command hints) holds no network name.
fn assert_no_name_in_commands(text: &str, names: &[&str]) {
    for c in text.split('`').skip(1).step_by(2) {
        for n in names {
            assert!(!c.contains(n), "network name {n:?} inside `{c}`:\n{text}");
        }
    }
}

const WINDOWS_LINE: &str = "Windows file sharing and Remote Desktop, if they are turned on, \
                            are reachable too (they still ask for a password).";

fn deny_all(net: &str) -> FakeRule {
    FakeRule::new(Direction::In, FwAction::Deny, Protocol::Any).network(net)
}

fn deny_tcp(port: u16, net: &str) -> FakeRule {
    FakeRule::new(Direction::In, FwAction::Deny, Protocol::Tcp)
        .ports(port, port)
        .network(net)
}

// ---------------------------------------------------------------------------
// open

#[test]
fn open_without_name_on_one_network_sends_the_rule_and_warns() {
    let ray = daemon(home());
    let out = run(&ray, &["open"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    eprintln!("sample open output:\n{text}");
    assert!(
        text.starts_with("Opened \"home\" to its machines (Rayfish: 1 rule added).\n"),
        "{text}"
    );
    assert!(
        text.contains(
            "Machines on \"home\" can now reach every service on this machine that listens \
             on the network"
        ) && text.contains("Services that listen only on 127.0.0.1 (localhost) stay private.")
            && text
                .ends_with("Close it again with `nestwork close <network>` (network \"home\").\n"),
        "{text}"
    );
    assert_eq!(text.contains(WINDOWS_LINE), cfg!(windows), "{text}");
    assert_no_name_in_commands(&text, &["home"]);
    let sent = changes(&ray);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_open_rule(&sent[0], "home");

    // Again: already open, nothing sent.
    let again = run(&ray, &["open", "home"]);
    assert_eq!(again.status.code(), Some(0), "{}", stderr(&again));
    assert_eq!(
        stdout(&again),
        "Already open to every machine on \"home\"; nothing changed.\n"
    );
    assert!(changes(&ray).is_empty());
}

#[test]
fn open_on_several_networks_needs_a_name() {
    let ray = daemon(two_networks());
    let out = run(&ray, &["open"]);
    assert_eq!(out.status.code(), Some(2), "{}", stdout(&out));
    assert!(
        stderr(&out).contains("on several networks (\"home\", \"work\")"),
        "{}",
        stderr(&out)
    );
    assert!(changes(&ray).is_empty());
    let out = run(&ray, &["open", "work"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_open_rule(&changes(&ray)[0], "work");
}

#[test]
fn open_and_close_reject_extra_arguments_as_usage() {
    let ray = daemon(home());
    for args in [
        &["open", "home", "8080"][..],
        &["open", "--peer", "desktop"],
        &["close", "home", "8080"],
        &["close", "--override-deny"],
    ] {
        let out = run(&ray, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
    }
    assert_eq!(ray.connections(), 0);
}

#[test]
fn open_refuses_a_network_it_is_not_on_and_one_named_any() {
    let ray = daemon(home());
    let out = run(&ray, &["open", "hmoe"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "nestwork: no network named \"hmoe\" on this machine; its networks: \"home\"\n"
    );
    for cmd in ["open", "close"] {
        let out = run(&ray, &[cmd, "any"]);
        assert_eq!(out.status.code(), Some(2), "{cmd}");
        assert!(
            stderr(&out).contains("the network name \"any\" is reserved"),
            "{}",
            stderr(&out)
        );
    }
    assert!(changes(&ray).is_empty());
}

#[test]
fn deny_rule_blocks_open_until_override() {
    let ray = daemon(home());
    ray.add_rule(deny_tcp(22, "home"));
    ray.add_rule(deny_all("home"));
    let before = ray.firewall_rules();

    let out = run(&ray, &["open"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    let err = stderr(&out);
    assert!(
        err.contains(
            "  - rule 0: deny all traffic from any machine on network \"home\" (opening would \
             remove this one)\n"
        ) && err.contains("  - rule 1: deny TCP port 22 from any machine on network \"home\"\n"),
        "{err}"
    );
    assert!(
        err.contains("run `nestwork open <network> --override-deny` (network \"home\")"),
        "{err}"
    );
    assert!(changes(&ray).is_empty());
    assert_eq!(ray.firewall_rules(), before);

    let out = run(&ray, &["open", "--override-deny"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains(
            "Removed (the open rule took its place; `nestwork close` does not bring it back):\n  \
             - deny all traffic from any machine on network \"home\"\n"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "These deny rules stay, but no longer apply to machines on \"home\" (the open \
             rule comes first):\n  - deny TCP port 22 from any machine on network \"home\"\n"
        ),
        "{text}"
    );
    assert!(!text.contains("can come back"), "{text}");
    assert_open_rule(&changes(&ray)[0], "home");
    // Rayfish dropped the deny-all (same selector) and kept the TCP one after.
    let now: Vec<(String, String)> = ray
        .firewall_rules()
        .iter()
        .map(|r| (r.action.to_string(), r.protocol.to_string()))
        .collect();
    assert_eq!(
        &now[..2],
        [
            ("allow".into(), "any".into()),
            ("deny".into(), "tcp".into())
        ]
    );
}

#[test]
fn open_says_a_suggested_deny_can_come_back() {
    let ray = daemon(home());
    ray.add_rule(deny_all("home").suggested_by("home"));
    let out = run(&ray, &["open", "--override-deny"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("(suggested by network \"home\")"), "{text}");
    assert!(
        text.contains("A rule a network suggested can come back"),
        "{text}"
    );
}

#[test]
fn open_without_operator_rights_gives_the_hint() {
    let ray = daemon(home());
    ray.set_auth(Auth::NotOperator);
    let out = run(&ray, &["open"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("This user is not a Rayfish operator."),
        "{}",
        stderr(&out)
    );
    assert!(ray.firewall_rules().iter().all(|r| r.network != "home"));
}

#[test]
fn rayfish_not_running_exits_3() {
    let dir = TempHome::new().unwrap();
    let socket = stale_socket(dir.root());
    for args in [&["open", "home"][..], &["close", "home"], &["open"]] {
        let out = run_at(&socket, args, None);
        assert_eq!(out.status.code(), Some(3), "{args:?}: {}", stderr(&out));
    }
}

// ---------------------------------------------------------------------------
// close

#[test]
fn close_removes_the_open_rule_only() {
    let ray = daemon(home());
    assert_eq!(run(&ray, &["open"]).status.code(), Some(0));
    let _ = changes(&ray);
    let out = run(&ray, &["close"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "Closed \"home\": removed the open rule (it was rule 0).\n\
         Machines on \"home\" can no longer reach services on this machine.\n"
    );
    assert!(matches!(
        changes(&ray).as_slice(),
        [RayMessage::FirewallRemove { index: 0 }]
    ));
    // The seeded ICMP rule stays.
    assert!(ray.firewall_rules().iter().all(|r| r.network != "home"));

    // Nothing open any more.
    let out = run(&ray, &["close", "home"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "\"home\" was not open; nothing was removed.\n"
    );
    assert!(changes(&ray).is_empty());
}

#[test]
fn close_works_for_a_network_this_machine_left() {
    let ray = daemon(home());
    // Rayfish keeps a left network's rules (rf:src/daemon/network_registry.rs:958-970).
    ray.add_rule(FakeRule::open("office"));
    let out = run(&ray, &["close", "office"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stdout(&out).starts_with("Closed \"office\": removed the open rule (it was rule 0).\n"),
        "{}",
        stdout(&out)
    );
    assert!(ray.firewall_rules().iter().all(|r| r.network != "office"));
}

#[test]
fn close_lists_port_shares_left_and_exits_1() {
    let ray = daemon(home());
    ray.add_rule(
        FakeRule::new(Direction::In, FwAction::Allow, Protocol::Tcp)
            .ports(8080, 8080)
            .network("home"),
    );
    ray.add_rule(FakeRule::open("home"));
    let out = run(&ray, &["close"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(
        stdout(&out).starts_with("Closed \"home\""),
        "{}",
        stdout(&out)
    );
    let err = stderr(&out);
    assert!(
        err.contains("machines on \"home\" can still reach this machine because:\n")
            && err
                .contains("  - rule 0: allow TCP port 8080 from any machine on network \"home\"\n")
            && err.contains("`nestwork unshare <port> --network <network>`"),
        "{err}"
    );
    assert_no_name_in_commands(&err, &["home"]);
}

#[test]
fn close_shows_another_networks_open_rule_that_still_lets_a_machine_in() {
    // "desktop" is on "home" and "work"; "work" is open: closing "home"
    // leaves desktop able to reach every port (rf:src/firewall.rs:577-583).
    let mut on_both = peer(2, Some("desktop"), RayPeerState::Active);
    on_both.ipv6 = ipv6(2, 2);
    let status = home().network(network("work", RayRole::Member, vec![on_both]));
    let ray = daemon(status);
    ray.add_rule(FakeRule::open("work"));
    ray.add_rule(FakeRule::open("home"));
    let out = run(&ray, &["close", "home"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(
        stderr(&out).contains("allow all traffic from any machine on network \"work\""),
        "{}",
        stderr(&out)
    );
}

#[test]
fn close_without_operator_rights_gives_the_hint() {
    let ray = daemon(home());
    ray.add_rule(FakeRule::open("home"));
    ray.set_auth(Auth::NotOperator);
    let out = run(&ray, &["close"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("This user is not a Rayfish operator."),
        "{}",
        stderr(&out)
    );
    assert_eq!(ray.firewall_rules()[0].network, "home");
}

// ---------------------------------------------------------------------------
// join

fn join_sample() -> RayMessage {
    RayMessage::Join {
        network_key: String::new(),
        name: None,
        hostname: None,
        transport: None,
        invite: None,
        coordinator: None,
        auto_accept_firewall: false,
        auto_accept_files: false,
    }
}

/// After the join, Rayfish's `Status` lists "office".
fn joined_daemon() -> FakeRay {
    let ray = daemon(home().network(network(
        "office",
        RayRole::Member,
        vec![peer(5, Some("printer"), RayPeerState::Active)],
    )));
    ray.once(
        Kind::of(&join_sample()),
        Reply::joined("office", ipv6(9, 1)),
    );
    ray
}

fn join(ray: &FakeRay) -> Output {
    let code = invite_code(200, 7, 9);
    let out = run_at(ray.socket(), &["join"], Some(&format!("{code}\n")));
    assert!(!stdout(&out).contains(&code) && !stderr(&out).contains(&code));
    out
}

#[test]
fn join_opens_the_network_and_warns() {
    let ray = joined_daemon();
    let out = join(&ray);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.starts_with("Joined \"office\"."), "{text}");
    assert!(text.contains("Opened \"office\" to its machines"), "{text}");
    assert!(
        text.contains("Machines on \"office\" can now reach every service"),
        "{text}"
    );
    assert_eq!(text.contains(WINDOWS_LINE), cfg!(windows), "{text}");
    assert_no_name_in_commands(&text, &["office"]);
    let sent = changes(&ray);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_open_rule(&sent[0], "office");
}

#[test]
fn queued_join_opens_nothing_and_says_how() {
    let ray = daemon(home());
    ray.once(
        Kind::of(&join_sample()),
        Reply::ok("join request sent; waiting for approval"),
    );
    let out = join(&ray);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stdout(&out).contains(
            "Then, to let the machines on it reach every service here, run `nestwork open \
             <network>` (`nestwork status` shows its name)."
        ),
        "{}",
        stdout(&out)
    );
    assert!(changes(&ray).is_empty());
    assert!(!ray.request_kinds().iter().any(|k| k == "FirewallShow"));
}

#[test]
fn join_that_cannot_open_says_joined_and_exits_1() {
    // A deny rule on the joined network blocks the open.
    let ray = joined_daemon();
    ray.add_rule(deny_tcp(22, "office"));
    let out = join(&ray);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(
        stdout(&out).starts_with("Joined \"office\"."),
        "{}",
        stdout(&out)
    );
    let err = stderr(&out);
    assert!(
        err.starts_with("nestwork: joined \"office\", but did not open it to its machines. ")
            && err.contains("rule 0: deny TCP port 22")
            && err.contains("`nestwork open <network> --override-deny` (network \"office\")"),
        "{err}"
    );
    assert!(changes(&ray).is_empty());
}

#[test]
fn join_whose_open_times_out_says_joined_and_exits_1() {
    let ray = joined_daemon();
    ray.once(Kind::of(&RayMessage::FirewallShow), Reply::hang());
    let out = join(&ray);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(
        stdout(&out).starts_with("Joined \"office\"."),
        "{}",
        stdout(&out)
    );
    let err = stderr(&out);
    assert!(
        err.contains("joined \"office\", but could not open it to its machines: ")
            && err.contains("timed out")
            && err.contains("Try again with `nestwork open <network>` (network \"office\")."),
        "{err}"
    );
    assert!(changes(&ray).is_empty());
}

// ---------------------------------------------------------------------------
// invite create

#[test]
fn invite_create_opens_a_closed_network_and_prints_the_code_once() {
    let ray = daemon(home());
    let out = run(&ray, &["invite", "create", "home"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    let code = invite_code(200, 1, 1);
    assert_eq!(text.matches(&code).count(), 1, "{text}");
    assert!(!stderr(&out).contains(&code));
    assert!(text.contains("\nOpened \"home\" to its machines"), "{text}");
    assert!(text.contains("can now reach every service"), "{text}");
    let sent = changes(&ray);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_open_rule(&sent[0], "home");

    // Open already: the invite alone.
    let out = run(&ray, &["invite", "create", "home"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(!stdout(&out).contains("Opened"), "{}", stdout(&out));
    assert!(changes(&ray).is_empty());
}

#[test]
fn invite_create_blocked_by_deny_still_creates_the_invite() {
    let ray = daemon(home());
    ray.add_rule(deny_tcp(22, "home"));
    let out = run(&ray, &["invite", "create", "home"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let code = invite_code(200, 1, 1);
    assert_eq!(stdout(&out).matches(&code).count(), 1);
    let err = stderr(&out);
    assert!(!err.contains(&code));
    assert!(
        err.starts_with(
            "nestwork: the invite is ready, but \"home\" is not opened to its machines."
        ) && err.contains("--override-deny"),
        "{err}"
    );
    assert_no_name_in_commands(&err, &["home"]);
    assert!(changes(&ray).is_empty());
}
