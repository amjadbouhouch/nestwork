//! `nestwork status`, `peers [--json]` and `ping` run as a real binary
//! against the fake Rayfish daemon. Slice S1.
//!
//! Golden files live in `tests/golden/`. To regenerate after a deliberate
//! output change: `UPDATE_GOLDEN=1 cargo test -p nest-cli --test ray_cmds`,
//! then review the diff.
//!
//! Windows (X-W2): the same tests against the fake's named pipe (the test
//! build of `nestwork` has nest-core's `test-boundary`; a shipped one
//! ignores `NEST_RAY_SOCKET`).

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_testkit::fake_ray::{
    Direction, FakeRay, FakeRule, FakeStatus, FwAction, Kind, Protocol, Reply, endpoint_hex,
    incompatible, ipv6, network, peer, short_hex, stale_socket,
};
use nest_testkit::fake_ray::{
    RayMessage as IpcMessage, RayPeerState as PeerState, RayRole as NetworkRole,
};
use nest_testkit::homes::TempHome;

fn nestwork(socket: &Path, args: &[&str]) -> Output {
    let home = TempHome::new().unwrap();
    Command::new(env!("CARGO_BIN_EXE_nestwork"))
        .args(args)
        .env("HOME", home.root())
        .env(NEST_HOME_ENV, home.paths().home())
        .env(NEST_RAY_SOCKET_ENV, socket)
        .stdin(Stdio::null())
        .output()
        .expect("run nestwork")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn golden_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name)
}

/// Compare `actual` with `tests/golden/<name>`; endpoint ids are fixed by seed,
/// so the files are byte-stable.
fn assert_golden(name: &str, actual: &str) {
    let path = golden_path(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e} (run with UPDATE_GOLDEN=1)", path.display()));
    assert_eq!(actual, want, "output differs from {}", path.display());
}

/// Self = seed 1 ("laptop"). Machines:
/// - desktop (2): home Active/direct + work Idle/coordinator → one row, both networks
/// - seed 3: no hostname, Idle → short id, unknown
/// - nas (4): Offline, own device
/// - oldbox (5): incompatible
///
/// Plus an incompatible network, a pending join, and an unrestored network.
fn full_status() -> FakeStatus {
    let mut home = network(
        "home",
        NetworkRole::Coordinator,
        vec![
            peer(2, Some("desktop"), PeerState::Active),
            peer(3, None, PeerState::Idle),
            {
                let mut nas = peer(4, Some("nas"), PeerState::Offline);
                nas.is_own_device = true;
                nas
            },
        ],
    );
    home.pending_requests = 2;

    let mut desktop_on_work = peer(2, Some("desktop"), PeerState::Idle);
    desktop_on_work.ipv6 = ipv6(2, 2);
    desktop_on_work.is_coordinator = true;
    let mut oldbox = peer(5, Some("oldbox"), PeerState::Offline);
    oldbox.ipv6 = ipv6(2, 5);
    oldbox.incompatible = true;
    let mut work = network("work", NetworkRole::Member, vec![desktop_on_work, oldbox]);
    work.my_ipv6 = ipv6(2, 1);

    let mut lab = incompatible(network("lab", NetworkRole::Member, vec![]), 4, 3);
    lab.my_ipv6 = ipv6(3, 1);

    let mut s = FakeStatus::new(1).network(home).network(work).network(lab);
    s.pending_networks = vec!["club".into()];
    s.inactive_networks = vec![("old".into(), Some("coordinator unreachable".into()))];
    s
}

fn daemon(status: FakeStatus) -> FakeRay {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(status));
    ray
}

#[test]
fn status_golden() {
    let ray = daemon(full_status());
    let out = nestwork(ray.socket(), &["status"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_golden("status.txt", &stdout(&out));
}

/// Slice L3: the ACCESS column, the closed-network hint and the left-over
/// rule note, from the fake's `FirewallShow`.
#[test]
fn status_shows_which_networks_are_open() {
    let ray = daemon(full_status());
    ray.add_rule(FakeRule::open("home"));
    ray.add_rule(FakeRule::open("lab").suggested_by("lab"));
    // Left from a network this machine is not on.
    ray.add_rule(FakeRule::open("gone"));
    // The OS answer's rule (M-R6) on `work` only.
    ray.add_rule(
        FakeRule::new(Direction::In, FwAction::Allow, Protocol::Tcp)
            .ports(47318, 47318)
            .network("work"),
    );
    let out = nestwork(ray.socket(), &["status"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert_golden("status-access.txt", &text);
    // Spot checks, so a bad golden update cannot hide them.
    let row = |n: &str| {
        text.lines()
            .find(|l| l.starts_with(&format!("{n} ")))
            .unwrap_or_else(|| panic!("no row for {n}:\n{text}"))
            .to_owned()
    };
    assert!(row("home").contains(" open "), "{text}");
    assert!(row("work").contains(" closed"), "{text}");
    assert!(
        row("lab").contains(" open (suggested by the network) "),
        "{text}"
    );
    assert!(
        text.contains("\nClosed: \"work\".\nMachines on a closed network reach only"),
        "{text}"
    );
    assert!(text.contains("Left-over open rule for \"gone\""), "{text}");
    assert!(
        text.contains(
            "System info port (TCP 47318): open to \"work\"; no rule for \"home\", \"lab\" yet."
        ),
        "{text}"
    );
    // Not a share: `work` stays closed.
    assert!(row("work").contains(" closed"), "{text}");
    assert_no_name_in_commands(&text, &["home", "work", "lab", "gone", "club", "old"]);
}

/// No backticked span (a command the user may paste) holds one of `names`
/// as a word; the same check as nest-cli's render tests
/// (`cmd::status::assert_no_name_in_commands`).
fn assert_no_name_in_commands(out: &str, names: &[&str]) {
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

/// `status` never fails because of the firewall read: a broken or hanging
/// `FirewallShow` gives `?` and no hint; everything else prints as before.
#[test]
fn status_survives_a_failed_firewall_read() {
    for reply in [Reply::garbage(), Reply::close(), Reply::hang()] {
        let ray = daemon(full_status());
        ray.on(Kind::of(&IpcMessage::FirewallShow), reply);
        let out = nestwork(ray.socket(), &["status"]);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let text = stdout(&out);
        for n in ["home", "work", "lab"] {
            let row = text.lines().find(|l| l.starts_with(n)).unwrap();
            // NETWORK ROLE ADDRESS PEERS ONLINE ACCESS
            assert_eq!(row.split_whitespace().nth(5), Some("?"), "{row}\n{text}");
        }
        assert!(
            text.contains("Cannot tell which networks are open (ACCESS ?): "),
            "{text}"
        );
        assert!(!text.contains("nestwork open"), "{text}");
        assert!(!text.contains("closed network"), "{text}");
        assert!(!text.contains("Left-over"), "{text}");
        assert!(text.contains("Waiting for approval to join: club"));
        assert!(text.contains("  old: coordinator unreachable"));
        assert!(text.contains("4 machine(s) on your networks"), "{text}");
        assert!(text.contains("2 join request(s) waiting"), "{text}");
    }
}

#[test]
fn peers_golden() {
    let ray = daemon(full_status());
    let out = nestwork(ray.socket(), &["peers"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert_golden("peers.txt", &text);
    // Spot checks of the must-work cases, so a bad golden update cannot hide them.
    let desktop: Vec<&str> = text.lines().filter(|l| l.contains("desktop")).collect();
    assert_eq!(desktop.len(), 1, "desktop must be one row:\n{text}");
    assert!(desktop[0].contains("home, work") && desktop[0].contains("online"));
    assert!(
        text.lines()
            .any(|l| l.starts_with(&short_hex(3)) && l.contains("unknown"))
    );
    assert!(
        text.lines()
            .any(|l| l.starts_with("oldbox") && l.contains("INCOMPATIBLE"))
    );
}

#[test]
fn peers_json_golden() {
    let ray = daemon(full_status());
    let out = nestwork(ray.socket(), &["peers", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_golden("peers.json", &stdout(&out));
}

#[test]
fn zero_networks_says_no_networks_yet() {
    let ray = daemon(FakeStatus::new(1));
    for args in [&["status"][..], &["peers"][..]] {
        let out = nestwork(ray.socket(), args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", stderr(&out));
        assert!(stdout(&out).contains("No networks yet"), "{}", stdout(&out));
    }
    let out = nestwork(ray.socket(), &["status"]);
    assert_golden("status-empty.txt", &stdout(&out));
    let out = nestwork(ray.socket(), &["peers", "--json"]);
    assert_eq!(stdout(&out), "{\n  \"machines\": []\n}\n");
}

#[test]
fn networks_without_peers() {
    let ray = daemon(FakeStatus::new(1).network(network("home", NetworkRole::Coordinator, vec![])));
    let out = nestwork(ray.socket(), &["peers"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), "No other machines on your networks yet.\n");
}

#[test]
fn socket_missing_exits_3_rayfish_not_running() {
    let dir = TempHome::new().unwrap();
    for cmd in ["status", "peers"] {
        let out = nestwork(&dir.root().join("none.sock"), &[cmd]);
        assert_eq!(out.status.code(), Some(3), "{cmd}");
        assert!(
            stderr(&out).contains("Rayfish is not running"),
            "{}",
            stderr(&out)
        );
    }
    let out = nestwork(&dir.root().join("none.sock"), &["ping", "desktop"]);
    assert_eq!(out.status.code(), Some(3));
}

#[test]
fn connection_refused_exits_3() {
    let dir = TempHome::new().unwrap();
    let out = nestwork(&stale_socket(dir.root()), &["status"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("Rayfish is not running"));
}

#[test]
fn broken_daemon_replies_exit_1_without_panic() {
    for reply in [
        Reply::garbage(),
        Reply::oversize(),
        Reply::close(),
        Reply::ok("wrong variant"),
    ] {
        let ray = FakeRay::start();
        ray.on(Kind::status(), reply);
        let out = nestwork(ray.socket(), &["peers"]);
        let err = stderr(&out);
        assert_eq!(out.status.code(), Some(1), "{err}");
        assert!(err.contains("protocol error"), "{err}");
        assert!(!err.contains("panicked"), "{err}");
    }
}

#[test]
fn hostile_hostname_is_cleaned_in_output() {
    let ray = daemon(FakeStatus::new(1).network(network(
        "home",
        NetworkRole::Member,
        vec![peer(2, Some("evil\x1b]0;pwned\x07"), PeerState::Active)],
    )));
    let out = nestwork(ray.socket(), &["peers"]);
    let text = stdout(&out);
    assert!(!text.contains('\x1b') && !text.contains('\x07'), "{text:?}");
    assert!(text.contains("evil?]0;pwned?"), "{text}");
}

#[test]
fn ping_shows_loss_and_sends_endpoint_id() {
    let ray = daemon(full_status());
    ray.on(
        Kind::ping(),
        Reply::ping("desktop", "home", vec![Some(10.0), None, Some(20.0)]),
    );
    let out = nestwork(ray.socket(), &["ping", "desktop", "-c", "3", "-i", "0"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_golden("ping-loss.txt", &stdout(&out));
    let pings: Vec<_> = ray
        .take_requests()
        .into_iter()
        .filter_map(|m| match m {
            IpcMessage::Ping {
                peer,
                count,
                interval_ms,
            } => Some((peer, count, interval_ms)),
            _ => None,
        })
        .collect();
    // The full endpoint id, never the mesh IPv6 (Rayfish rejects that).
    assert_eq!(pings, [(endpoint_hex(2), 3, 0)]);
}

#[test]
fn ping_with_no_replies_exits_1() {
    let ray = daemon(full_status());
    ray.on(Kind::ping(), Reply::ping("nas", "home", vec![None, None]));
    let out = nestwork(ray.socket(), &["ping", "nas", "-c", "2", "-i", "0"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("2 sent, 0 received, 100% loss"));
    assert!(stderr(&out).contains("peer nas is offline or unreachable"));
}

#[test]
fn ping_unknown_peer_exits_1_without_pinging() {
    let ray = daemon(full_status());
    let out = nestwork(ray.socket(), &["ping", "printer"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("no machine named \"printer\""),
        "{}",
        stderr(&out)
    );
    assert_eq!(ray.request_kinds(), ["Status"]);
}

#[test]
fn ping_ambiguous_name_lists_both() {
    let ray = daemon(
        FakeStatus::new(1)
            .network(network(
                "home",
                NetworkRole::Member,
                vec![peer(2, Some("pi"), PeerState::Active)],
            ))
            .network(network(
                "work",
                NetworkRole::Member,
                vec![peer(3, Some("pi"), PeerState::Idle)],
            )),
    );
    let out = nestwork(ray.socket(), &["ping", "pi"]);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("matches several machines"), "{err}");
    assert!(
        err.contains(&format!("pi ({}, on home)", short_hex(2))),
        "{err}"
    );
    assert!(
        err.contains(&format!("pi ({}, on work)", short_hex(3))),
        "{err}"
    );
    assert_eq!(ray.request_kinds(), ["Status"]);
}

#[test]
fn ping_count_out_of_range_is_usage_error() {
    let ray = daemon(full_status());
    let out = nestwork(ray.socket(), &["ping", "desktop", "-c", "0"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(ray.connections(), 0);
}

#[test]
fn long_names_cut_in_table_kept_in_json_reasons_capped() {
    let long = "h".repeat(80);
    let mut s = FakeStatus::new(1).network(network(
        "home",
        NetworkRole::Member,
        vec![peer(2, Some(&long), PeerState::Active)],
    ));
    s.inactive_networks = vec![("old".into(), Some("r".repeat(1000)))];
    let ray = daemon(s);

    let table = stdout(&nestwork(ray.socket(), &["peers"]));
    assert!(!table.contains(&long), "{table}");
    assert!(table.contains(&format!("{}…", "h".repeat(63))), "{table}");

    let json = stdout(&nestwork(ray.socket(), &["peers", "--json"]));
    assert!(
        json.contains(&format!("\"hostname\": \"{long}\"")),
        "{json}"
    );

    let status = stdout(&nestwork(ray.socket(), &["status"]));
    let reason = status.lines().find(|l| l.starts_with("  old: ")).unwrap();
    assert_eq!(reason.trim_start_matches("  old: ").chars().count(), 301);
}
