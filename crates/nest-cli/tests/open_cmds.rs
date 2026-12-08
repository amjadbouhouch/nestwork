//! `nestwork open`, `close`, and the open that `join` and `invite create`
//! do, as a real binary against the strict fake Rayfish daemon. Slice L2.
//!
//! The fake models `FirewallShow/Add/Remove` as Rayfish v0.5.21 does
//! (same-selector drop and insert at index 0, rf:src/daemon/mesh/firewall.rs:89-100;
//! rules kept for a network the node is not on, rf:src/daemon/mesh/firewall.rs:69-77).
//!
//! Windows: the same tests against the fake's named pipe; the warning has
//! its Windows line there.
//!
//! This computer's own firewall (slice L5): these test builds check it only
//! through shims (`NEST_TEST_HOST_FW`, nest-core `test-boundary`), never
//! the real firewall; without shims nothing is checked and no hint shows.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_core::ray::mutate::{TRUST_USER_SOCKET_ENV, TRUST_USER_SOCKET_WARNING};
use nest_core::services::host_fw::{HOST_FW_TEST_ENV, WINDOWS_RULE_SCRIPT};
use nest_testkit::fake_ray::{
    Auth, Direction, FakeRay, FakeRule, FakeStatus, FwAction, Kind, Protocol, RayMessage,
    RayPeerState, RayRole, Reply, invite_code, ipv6, network, peer, stale_socket,
};
use nest_testkit::homes::TempHome;

fn run_at(socket: &Path, args: &[&str], stdin: Option<&str>) -> Output {
    run_with_fw(socket, args, stdin, None)
}

/// `run_at` with the host-firewall shim directory `fw` (see [`FwShims`]).
fn run_with_fw(socket: &Path, args: &[&str], stdin: Option<&str>, fw: Option<&Path>) -> Output {
    let home = TempHome::new().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nestwork"));
    cmd.args(args)
        .env("HOME", home.root())
        .env(NEST_HOME_ENV, home.paths().home())
        .env(NEST_RAY_SOCKET_ENV, socket)
        .env(TRUST_USER_SOCKET_ENV, "1")
        .env_remove(HOST_FW_TEST_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = fw {
        cmd.env(HOST_FW_TEST_ENV, dir);
    }
    let mut child = cmd.spawn().expect("run nestwork");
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
                            are reachable too (they ask for a password unless that was turned off).";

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
        "Already open to every machine on \"home\" (rule 0); nothing changed.\n"
    );
    assert!(changes(&ray).is_empty());
}

#[test]
fn open_on_several_networks_needs_a_name() {
    let ray = daemon(two_networks());
    for cmd in ["open", "close"] {
        let out = run(&ray, &[cmd]);
        assert_eq!(out.status.code(), Some(2), "{}", stdout(&out));
        assert_eq!(
            stderr(&out),
            format!(
                "nestwork: this machine is on several networks (\"home\", \"work\"); name one: \
                 `nestwork {cmd} <network>`\n"
            )
        );
    }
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
             delete this one)\n"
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
         Machines on \"home\" can no longer reach any service here (pings may still get \
         through).\n"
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
        err.starts_with(
            "nestwork: joined \"office\", but \"office\" is not opened to its machines. "
        ) && err.contains("rule 0: deny TCP port 22")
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
        err.contains("joined \"office\", but could not open \"office\" to its machines: ")
            && err.contains("timed out")
            && err.contains("Try again with `nestwork open <network>` (network \"office\")."),
        "{err}"
    );
    assert!(changes(&ray).is_empty());
}

#[test]
fn join_whose_open_lacks_operator_rights_gives_the_hint_and_exits_1() {
    let ray = joined_daemon();
    // Only the firewall change is refused, as Rayfish refuses a mutation
    // from a user who is not the operator (rf:src/daemon/ipc_dispatch.rs:15-43).
    ray.once(
        Kind::of(&add_sample()),
        Reply::error(nest_testkit::fake_ray::NOT_OPERATOR_MESSAGE),
    );
    let out = join(&ray);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(stdout(&out).starts_with("Joined \"office\"."));
    let err = stderr(&out);
    assert!(
        err.contains("This user is not a Rayfish operator.")
            && err.contains("Try again with `nestwork open <network>` (network \"office\")."),
        "{err}"
    );
}

#[test]
fn join_of_a_network_whose_name_nestwork_refuses_gives_the_rename_step() {
    // The coordinator chose the name; Rayfish accepts it, Nestwork's name
    // check does not (lowercase a-z, digits, '-').
    let ray = daemon(home());
    ray.once(
        Kind::of(&join_sample()),
        Reply::joined("Office", ipv6(9, 1)),
    );
    let out = join(&ray);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(stdout(&out).starts_with("Joined \"Office\"."));
    let err = stderr(&out);
    assert!(
        err.contains(
            "Rename it on this machine with `ray rename <network> <new-name>` (network \
             \"Office\"), then run `nestwork open <new-name>`."
        ) && !err.contains("Try again"),
        "{err}"
    );
    assert_no_name_in_commands(&err, &["Office"]);
    assert!(changes(&ray).is_empty());
}

fn add_sample() -> RayMessage {
    RayMessage::FirewallAdd {
        direction: Direction::In,
        action: FwAction::Allow,
        protocol: Protocol::Any,
        port: None,
        peer: None,
        network: None,
    }
}

// ---------------------------------------------------------------------------
// open when the network is open only in a way that may not last (L2 r1 I2)

#[test]
fn open_sends_the_rule_when_open_only_by_suggestion_default_or_firewall_off() {
    type Seed = fn(&FakeRay);
    const KEEPS: &str = "the new rule keeps it that way if that changes.\n";
    let cases: [(&str, Seed, String); 3] = [
        (
            "suggestion",
            |r| {
                r.add_rule(FakeRule::open("home").suggested_by("home"));
            },
            // Same selector as the open rule: Rayfish deleted it
            // (rf:src/daemon/mesh/firewall.rs:97-98), so it is not "kept".
            "They could already reach every service here, because of the network's own \
             suggestion (rule 1). That rule had the same shape as this machine's open rule, \
             so Rayfish replaced it with the open rule: the suggestion is gone, and `nestwork \
             close` does not bring it back. It comes back if the network sends it again: \
             Rayfish then adds it at the end of the list if this machine accepts that \
             network's suggestions automatically, else it waits for review (`ray firewall \
             pending <network>`).\n"
                .to_owned(),
        ),
        (
            "default allow",
            |r| {
                r.set_firewall_defaults(true, false);
            },
            format!(
                "They could already reach every service here, because this machine's firewall \
                 lets every network in by default; {KEEPS}"
            ),
        ),
        (
            "firewall off",
            |r| {
                r.set_firewall_defaults(false, true);
            },
            format!(
                "They could already reach every service here, because the Rayfish firewall is \
                 off; {KEEPS}"
            ),
        ),
    ];
    for (what, seed, says) in cases {
        let ray = daemon(home());
        seed(&ray);
        let out = run(&ray, &["open"]);
        assert_eq!(out.status.code(), Some(0), "{what}: {}", stderr(&out));
        let text = stdout(&out);
        assert!(text.contains(&says), "{what}: {text}");
        assert!(
            !ray.firewall_rules()
                .iter()
                .any(|r| r.suggested_by.is_some()),
            "{what}: the suggestion should be gone"
        );
        assert!(
            text.contains("can now reach every service"),
            "{what}: {text}"
        );
        let sent = changes(&ray);
        assert_eq!(sent.len(), 1, "{what}: {sent:?}");
        assert_open_rule(&sent[0], "home");
        // Now it is our rule: nothing more is sent, also with the firewall off.
        let again = run(&ray, &["open"]);
        assert_eq!(
            stdout(&again),
            "Already open to every machine on \"home\" (rule 0); nothing changed.\n",
            "{what}"
        );
        assert!(changes(&ray).is_empty(), "{what}");

        // With a deny rule: refused without the flag, like a closed network.
        let ray = daemon(home());
        seed(&ray);
        ray.add_rule(deny_tcp(22, "home"));
        let out = run(&ray, &["open"]);
        assert_eq!(out.status.code(), Some(1), "{what}: {}", stdout(&out));
        assert!(stderr(&out).contains("--override-deny"), "{what}");
        assert!(changes(&ray).is_empty(), "{what}");
        let out = run(&ray, &["open", "--override-deny"]);
        assert_eq!(out.status.code(), Some(0), "{what}: {}", stderr(&out));
        assert!(
            stdout(&out).contains("These deny rules stay, but no longer apply"),
            "{what}: {}",
            stdout(&out)
        );
        assert_open_rule(&changes(&ray)[0], "home");
    }
}

// ---------------------------------------------------------------------------
// close: mesh SSH by shape (L2 r1 I1), a close that stops half way (S5)

#[test]
fn close_of_a_network_named_ssh_reports_its_suggestion_and_exits_1() {
    let ray = daemon(FakeStatus::new(1).network(network(
        "ssh",
        RayRole::Member,
        vec![peer(2, Some("desktop"), RayPeerState::Active)],
    )));
    // The real mesh SSH passthrough rule, our open rule, and an allow-all
    // the network "ssh" suggested (shown `suggested_by: "ssh"`,
    // rf:src/firewall.rs:1215-1218). The fake keeps both origins as "ssh"
    // and `add_ssh_passthrough_rule` drops every such rule, so it goes first.
    ray.add_ssh_passthrough_rule(22);
    ray.add_rule(FakeRule::open("ssh"));
    ray.add_rule(FakeRule::open("ssh").suggested_by("ssh"));
    let out = run(&ray, &["close"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    let err = stderr(&out);
    assert!(
        err.contains(
            "allow all traffic from any machine on network \"ssh\" (suggested by network \"ssh\")"
        ),
        "{err}"
    );
    assert!(err.contains("Mesh SSH (rule 0) stays reachable"), "{err}");
    assert!(
        !stdout(&out).contains("can no longer reach"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn close_that_stops_half_way_says_so_and_exits_1() {
    let ray = daemon(home());
    // A hand-edited firewall.toml can hold two open rules
    // (rf:src/firewall.rs:931-939).
    ray.load_rules(vec![FakeRule::open("home"), FakeRule::open("home")]);
    let remove = || RayMessage::FirewallRemove { index: 0 };
    ray.once(Kind::of(&remove()), Reply::ok("rule removed"));
    ray.once(Kind::of(&remove()), Reply::error("firewall busy"));
    let out = run(&ray, &["close"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(
        stdout(&out).starts_with("Closed \"home\": removed the open rule (it was rule 1).\n"),
        "{}",
        stdout(&out)
    );
    let err = stderr(&out);
    assert!(
        err.contains("removed 1 open rule(s) for \"home\", then stopped: Rayfish: firewall busy")
            && err.contains("Run `nestwork close <network>` again (network \"home\")"),
        "{err}"
    );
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

// ---------------------------------------------------------------------------
// this computer's own firewall (slice L5)

/// What the host-firewall shims answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fw {
    /// Windows: the rule is missing and the firewall on for Public. Linux:
    /// ufw is active. The check says it may block.
    Blocks,
    /// Windows: the rule is there. Linux: neither service is active.
    RulePresent,
    /// Windows: the rule is missing but the firewall is off for Public.
    /// Linux: as `RulePresent`.
    FirewallOff,
}

/// A shim directory for `NEST_TEST_HOST_FW`: `shim.ps1` (Windows),
/// `systemctl`, `ufw.conf` and `if_inet6` (Linux; every fake network's
/// address of this machine is on `rayfish3`).
struct FwShims {
    home: TempHome,
}

impl FwShims {
    fn new(fw: Fw) -> Self {
        let home = TempHome::new().unwrap();
        let dir = home.root().join("fw");
        std::fs::create_dir_all(&dir).unwrap();
        let ps = match fw {
            Fw::Blocks => "'nestwork-host-fw rule=missing public=1'\n",
            Fw::RulePresent => "'nestwork-host-fw rule=present public=1'\n",
            Fw::FirewallOff => "'nestwork-host-fw rule=missing public=0'\n",
        };
        std::fs::write(dir.join("shim.ps1"), ps).unwrap();
        let systemctl = match fw {
            Fw::Blocks => {
                "if [ \"$2\" = ufw ]; then echo active; exit 0; fi\necho inactive\nexit 3\n"
            }
            _ => "echo inactive\nexit 3\n",
        };
        std::fs::write(dir.join("systemctl"), systemctl).unwrap();
        std::fs::write(dir.join("ufw.conf"), "ENABLED=yes\n").unwrap();
        let mut if_inet6 = String::from("00000000000000000000000000000001 01 80 10 80       lo\n");
        for net in [1, 9] {
            let hex: String = ipv6(net, 1)
                .octets()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if_inet6.push_str(&format!("{hex} 07 40 00 c0 rayfish3\n"));
        }
        std::fs::write(dir.join("if_inet6"), if_inet6).unwrap();
        Self { home }
    }

    fn dir(&self) -> std::path::PathBuf {
        self.home.root().join("fw")
    }
}

fn run_fw(ray: &FakeRay, args: &[&str], fw: Fw) -> Output {
    let shims = FwShims::new(fw);
    run_with_fw(ray.socket(), args, None, Some(&shims.dir()))
}

/// The line that shows the host-firewall hint on this OS (none on macOS).
fn hint_line() -> Option<&'static str> {
    if cfg!(windows) {
        Some("To add the rule, run this once in PowerShell opened as Administrator:\n")
    } else if cfg!(target_os = "linux") {
        Some("    sudo ufw allow in on rayfish3\n")
    } else {
        None
    }
}

/// Asserts the hint is in `text` exactly when `shown` (and this OS has one).
fn assert_hint(text: &str, shown: bool) {
    match hint_line() {
        Some(line) => {
            assert_eq!(text.matches(line).count(), usize::from(shown), "{text}");
            assert_eq!(text.contains("may block your machines"), shown, "{text}");
        }
        None => assert!(!text.contains("may block"), "{text}"),
    }
    if shown && cfg!(windows) {
        // The fixed script, line by line, indented.
        for line in WINDOWS_RULE_SCRIPT.lines() {
            assert!(text.contains(&format!("    {line}\n")), "{line}\n{text}");
        }
    }
}

#[test]
fn open_shows_the_host_firewall_hint_only_when_the_check_says_so() {
    for (fw, shown) in [
        (Fw::Blocks, true),
        (Fw::RulePresent, false),
        (Fw::FirewallOff, false),
    ] {
        let ray = daemon(home());
        let out = run_fw(&ray, &["open"], fw);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let text = stdout(&out);
        if fw == Fw::Blocks {
            eprintln!("sample open output with the hint:\n{text}");
        }
        assert_hint(&text, shown);
        assert_no_name_in_commands(&text, &["home"]);
        if shown && hint_line().is_some() {
            // After the warning, set apart by a blank line.
            assert!(text.contains("(network \"home\").\n\n"), "{text}");
        }
        // Already open: nothing opened, no hint.
        let again = run_fw(&ray, &["open"], fw);
        assert_eq!(again.status.code(), Some(0), "{}", stderr(&again));
        assert_hint(&stdout(&again), false);
    }
    // No shims (a test build checks nothing): no hint.
    let ray = daemon(home());
    let out = run(&ray, &["open"]);
    assert!(!stdout(&out).contains("may block"), "{}", stdout(&out));
}

#[test]
fn join_shows_the_host_firewall_hint_only_when_the_check_says_so() {
    for (fw, shown) in [(Fw::Blocks, true), (Fw::RulePresent, false)] {
        let ray = joined_daemon();
        let code = invite_code(200, 7, 9);
        let shims = FwShims::new(fw);
        let out = run_with_fw(
            ray.socket(),
            &["join"],
            Some(&format!("{code}\n")),
            Some(&shims.dir()),
        );
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let text = stdout(&out);
        assert!(!text.contains(&code));
        assert!(text.contains("Opened \"office\" to its machines"), "{text}");
        assert_hint(&text, shown);
        assert_no_name_in_commands(&text, &["office", "home"]);
    }
}

#[test]
fn join_that_cannot_open_shows_no_host_firewall_hint() {
    let ray = joined_daemon();
    ray.add_rule(deny_all("office"));
    let code = invite_code(200, 7, 9);
    let shims = FwShims::new(Fw::Blocks);
    let out = run_with_fw(
        ray.socket(),
        &["join"],
        Some(&format!("{code}\n")),
        Some(&shims.dir()),
    );
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(!stdout(&out).contains("may block"), "{}", stdout(&out));
    assert!(!stderr(&out).contains("may block"), "{}", stderr(&out));
}

#[test]
fn invite_create_shows_the_host_firewall_hint_only_when_the_check_says_so() {
    for (fw, shown) in [
        (Fw::Blocks, true),
        (Fw::RulePresent, false),
        (Fw::FirewallOff, false),
    ] {
        let ray = daemon(home());
        let out = run_fw(&ray, &["invite", "create", "home"], fw);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let text = stdout(&out);
        assert_eq!(text.matches(&invite_code(200, 1, 1)).count(), 1, "{text}");
        assert!(text.contains("\nOpened \"home\" to its machines"), "{text}");
        assert_hint(&text, shown);
        assert_no_name_in_commands(&text, &["home"]);
        // Open already: the invite, and the hint when the check says so.
        let out = run_fw(&ray, &["invite", "create", "home"], fw);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        assert!(!stdout(&out).contains("Opened"), "{}", stdout(&out));
        assert_hint(&stdout(&out), shown);
    }
}

#[test]
fn invite_create_blocked_by_deny_shows_no_host_firewall_hint() {
    let ray = daemon(home());
    ray.add_rule(deny_tcp(22, "home"));
    let out = run_fw(&ray, &["invite", "create", "home"], Fw::Blocks);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(!stdout(&out).contains("may block"), "{}", stdout(&out));
}

#[test]
fn status_shows_the_host_firewall_hint_once() {
    for (fw, shown) in [
        (Fw::Blocks, true),
        (Fw::RulePresent, false),
        (Fw::FirewallOff, false),
    ] {
        let ray = daemon(two_networks());
        let out = run_fw(&ray, &["status"], fw);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let text = stdout(&out);
        if fw == Fw::Blocks {
            eprintln!("sample status output with the hint:\n{text}");
        }
        assert_hint(&text, shown);
        // ("work" is inside "network": substring check, so "home" only.)
        assert_no_name_in_commands(&text, &["home"]);
    }
}

#[test]
fn status_checks_the_host_firewall_only_on_a_network() {
    for (status, on_a_network) in [(FakeStatus::new(1), false), (two_networks(), true)] {
        let shims = FwShims::new(Fw::Blocks);
        let dir = shims.dir();
        // Each shim leaves a `ran` file next to itself when it runs.
        let ps = std::fs::read_to_string(dir.join("shim.ps1")).unwrap();
        std::fs::write(
            dir.join("shim.ps1"),
            format!("New-Item -ItemType File -Force -Path (Join-Path $PSScriptRoot 'ran') | Out-Null\n{ps}"),
        )
        .unwrap();
        let sh = std::fs::read_to_string(dir.join("systemctl")).unwrap();
        std::fs::write(
            dir.join("systemctl"),
            format!(": > \"${{0%/*}}/ran\"\n{sh}"),
        )
        .unwrap();
        let ray = daemon(status);
        let out = run_with_fw(ray.socket(), &["status"], None, Some(&dir));
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let ran = dir.join("ran").exists();
        assert_eq!(
            ran,
            on_a_network && hint_line().is_some(),
            "{}",
            stdout(&out)
        );
        assert_hint(&stdout(&out), on_a_network);
    }
}
