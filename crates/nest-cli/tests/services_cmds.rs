//! `nestwork services`, `share`, `unshare` and `forward` as a real binary.
//! Slice S9. The strict fake Rayfish daemon answers `Status`,
//! `FirewallShow/Add/Remove` and `FirewallSshShow`; the testkit SSH server
//! on `::1` serves `direct-tcpip`. Listeners the tests bind in this process
//! are what the child's scan sees.

use std::net::{Ipv4Addr, Ipv6Addr, TcpListener as StdListener};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_core::ray::mutate::TRUST_USER_SOCKET_ENV;
use nest_testkit::fake_ray::{
    Auth, FakeRay, FakeStatus, Kind, RayMessage, RayPeerState, RayRole, Reply, endpoint_hex,
    endpoint_id, network, peer, short_hex,
};
use nest_testkit::homes::TempHome;
use nest_testkit::ssh_server::TestSshServer;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const USER: &str = "alice";
const T: Duration = Duration::from_secs(15);

fn run_at(socket: &Path, args: &[&str]) -> Output {
    let home = TempHome::new().unwrap();
    Command::new(env!("CARGO_BIN_EXE_nestwork"))
        .args(args)
        .env("HOME", home.root())
        .env(NEST_HOME_ENV, home.paths().home())
        .env(NEST_RAY_SOCKET_ENV, socket)
        .env(TRUST_USER_SOCKET_ENV, "1")
        .stdin(Stdio::null())
        .output()
        .expect("run nestwork")
}

fn run(ray: &FakeRay, args: &[&str]) -> Output {
    run_at(ray.socket(), args)
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// stderr without the test-only socket-trust warning.
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr)
        .lines()
        .filter(|l| !l.contains(TRUST_USER_SOCKET_ENV))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Self = seed 1; "desktop" (seed 2, paired to Rayfish user seed 9) on "home".
fn home_roster() -> FakeStatus {
    let mut desktop = peer(2, Some("desktop"), RayPeerState::Active);
    desktop.user_identity = Some(endpoint_id(9));
    FakeStatus::new(1).network(network("home", RayRole::Member, vec![desktop]))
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

/// `FirewallAdd` as text fields: (direction, action, protocol, port, peer, network).
type Add = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn add_fields(m: &RayMessage) -> Add {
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
    (
        direction.to_string(),
        action.to_string(),
        protocol.to_string(),
        port.clone(),
        peer.clone(),
        network.clone(),
    )
}

/// The host has an IPv6 loopback address (checked once).
fn has_ipv6_loopback() -> bool {
    static HAS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS.get_or_init(|| StdListener::bind((Ipv6Addr::LOCALHOST, 0)).is_ok())
}

fn wildcard_listener() -> (StdListener, u16) {
    let l = StdListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let p = l.local_addr().unwrap().port();
    (l, p)
}

// ---------------------------------------------------------------------------
// share

#[test]
fn share_sends_exact_add_and_does_not_duplicate() {
    let ray = daemon(home_roster());
    let (_l, port) = wildcard_listener();
    let p = port.to_string();
    let out = run(&ray, &["share", &p]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    eprintln!("sample share output:\n{text}");
    assert!(
        text.contains(&format!(
            "inbound allow TCP {port}, network \"home\", from any machine on \"home\""
        )),
        "{text}"
    );
    assert!(text.contains(&format!("[fd00::1:1]:{port}")), "{text}");
    let sent = changes(&ray);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        add_fields(&sent[0]),
        (
            "in".into(),
            "allow".into(),
            "tcp".into(),
            Some(p.clone()),
            None,
            Some("home".into())
        )
    );
    // Persistence and the way back; no network name inside the command.
    assert!(
        text.contains(&format!(
            "also across restarts, until you remove it with `nestwork unshare {port} \
             --network <network>` (network \"home\")"
        )),
        "{text}"
    );

    // Again: already there, nothing sent.
    let again = run(&ray, &["share", &p]);
    assert_eq!(again.status.code(), Some(0), "{}", stderr(&again));
    assert!(
        stdout(&again).contains("already open"),
        "{}",
        stdout(&again)
    );
    assert!(changes(&ray).is_empty());
}

#[test]
fn share_shows_the_rule_before_sending_it() {
    let ray = daemon(home_roster());
    // The daemon refuses the change (caller is not the operator): whatever
    // reached stdout was printed before the request went out.
    ray.set_auth(Auth::NotOperator);
    let (_l, port) = wildcard_listener();
    let out = run(&ray, &["share", &port.to_string()]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    let text = stdout(&out);
    assert!(
        text.contains(&format!("inbound allow TCP {port}, network \"home\"")),
        "{text}"
    );
    assert!(!text.contains("Done"), "{text}");
    // In order: status, firewall read (duplicate and deny check), then the add.
    let kinds = ray.request_kinds();
    let at = |k: &str| {
        kinds
            .iter()
            .position(|x| x == k)
            .unwrap_or_else(|| panic!("{kinds:?}"))
    };
    assert!(at("Status") < at("FirewallShow"), "{kinds:?}");
    assert!(at("FirewallShow") < at("FirewallAdd"), "{kinds:?}");
    assert_eq!(kinds.iter().filter(|k| *k == "FirewallAdd").count(), 1);
}

#[test]
fn share_refuses_to_replace_a_deny_rule_without_flag() {
    let ray = daemon(home_roster());
    let (_l, port) = wildcard_listener();
    let p = port.to_string();
    // Inbound default allow, and a deny rule that keeps this port closed.
    ray.set_firewall_defaults(true, false);
    ray.add_deny_rule(port, Some("home"));
    let before = ray.firewall_rules();

    let out = run(&ray, &["share", &p]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    let err = stderr(&out);
    assert!(
        err.contains("deny rule")
            && err.contains("--replace-deny")
            && err.contains("cannot bring it back"),
        "{err}"
    );
    assert!(changes(&ray).is_empty());
    assert_eq!(ray.firewall_rules(), before);

    // With the flag: replaced, and the output says unshare will not restore it.
    let out = run(&ray, &["share", &p, "--replace-deny"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("will not bring the deny back"),
        "{}",
        stdout(&out)
    );
    let sent = changes(&ray);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(add_fields(&sent[0]).1, "allow");
    assert!(
        ray.firewall_rules()
            .iter()
            .all(|r| r.action.to_string() != "deny")
    );

    // Unsharing removes the allow, but the default policy now lets it in.
    let out = run(&ray, &["unshare", &p]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    let err = stderr(&out);
    assert!(
        err.contains("removed 1 rule(s)") && err.contains("inbound default policy is allow"),
        "{err}"
    );
    assert!(!stdout(&out).contains("Done"));
    assert_eq!(changes(&ray).len(), 1);
}

#[test]
fn share_refuses_network_named_any() {
    let ray = daemon(FakeStatus::new(1).network(network(
        "any",
        RayRole::Member,
        vec![peer(2, Some("desktop"), RayPeerState::Active)],
    )));
    let (_l, port) = wildcard_listener();
    for args in [vec!["share", "x"], vec!["share", "x", "--network", "any"]] {
        let args: Vec<String> = args
            .iter()
            .map(|a| a.replace('x', &port.to_string()))
            .collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run(&ray, &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(
            stderr(&out).contains("named \"any\" cannot be shared"),
            "{}",
            stderr(&out)
        );
    }
    assert!(changes(&ray).is_empty());
}

#[test]
fn share_with_peer_sends_endpoint_id() {
    let ray = daemon(home_roster());
    let (_l, port) = wildcard_listener();
    let p = port.to_string();
    let out = run(&ray, &["share", &p, "--peer", "desktop"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains("every device of that machine's Rayfish user"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "nestwork unshare {port} --network <network> --peer {}",
            short_hex(2)
        )),
        "{text}"
    );
    let sent = changes(&ray);
    assert_eq!(
        sent.iter().map(add_fields).collect::<Vec<_>>(),
        vec![(
            "in".into(),
            "allow".into(),
            "tcp".into(),
            Some(p.clone()),
            Some(endpoint_hex(2)),
            Some("home".into())
        )]
    );
    // Rayfish keyed it on the peer's user identity.
    let rules = ray.firewall_rules();
    assert_eq!(rules[0].peer, short_hex(9));
    // Same share again is recognised by that user id: nothing sent.
    let again = run(&ray, &["share", &p, "--peer", "desktop"]);
    assert!(
        stdout(&again).contains("already open"),
        "{}",
        stdout(&again)
    );
    assert!(changes(&ray).is_empty());
}

#[test]
fn share_refuses_loopback_only_port_with_forward_hint() {
    let ray = daemon(home_roster());
    let lo = StdListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let lo6 = StdListener::bind((Ipv6Addr::LOCALHOST, lo.local_addr().unwrap().port()));
    let port = lo.local_addr().unwrap().port();
    let out = run(&ray, &["share", &port.to_string()]);
    drop(lo6);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    let err = stderr(&out);
    assert!(err.contains("loopback only"), "{err}");
    assert!(
        err.contains(&format!("`nestwork forward {}:{port}`", short_hex(1))),
        "{err}"
    );
    assert!(err.contains("Nothing was changed"), "{err}");
    assert!(changes(&ray).is_empty());
}

#[test]
fn share_with_several_networks_needs_network_flag() {
    let status = home_roster().network(network(
        "work",
        RayRole::Member,
        vec![peer(3, Some("nas"), RayPeerState::Idle)],
    ));
    let ray = daemon(status);
    let (_l, port) = wildcard_listener();
    let p = port.to_string();
    let out = run(&ray, &["share", &p]);
    assert_eq!(out.status.code(), Some(2), "{}", stdout(&out));
    let err = stderr(&out);
    assert!(
        err.contains("several networks") && err.contains("--network"),
        "{err}"
    );
    assert!(changes(&ray).is_empty());

    // With it: that network only.
    let out = run(&ray, &["share", &p, "--network", "work"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let sent = changes(&ray);
    assert_eq!(add_fields(&sent[0]).5, Some("work".into()));
    // A peer must be on the chosen network.
    let out = run(
        &ray,
        &["share", &p, "--network", "work", "--peer", "desktop"],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("not on network"), "{}", stderr(&out));
    assert!(changes(&ray).is_empty());
}

#[test]
fn share_and_unshare_reject_bad_ports_as_usage() {
    let ray = daemon(home_roster());
    for cmd in ["share", "unshare"] {
        for bad in ["0", "65536", "http", "-1"] {
            let out = run(&ray, &[cmd, bad]);
            assert_eq!(out.status.code(), Some(2), "{cmd} {bad}");
        }
    }
    assert!(ray.take_requests().is_empty());
}

// ---------------------------------------------------------------------------
// unshare

#[test]
fn unshare_removes_only_the_shared_rule() {
    let ray = daemon(home_roster());
    let (_l, port) = wildcard_listener();
    let p = port.to_string();
    assert_eq!(run(&ray, &["share", &p]).status.code(), Some(0));
    let _ = changes(&ray);
    // Firewall now: [share (0), icmp default (1)].
    let out = run(&ray, &["unshare", &p]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains(&format!("inbound allow TCP {port}, network \"home\"")),
        "{text}"
    );
    assert!(
        text.contains(&format!("Done. Nothing else lets TCP port {port} in.")),
        "{text}"
    );
    let sent = changes(&ray);
    assert!(
        matches!(sent.as_slice(), [RayMessage::FirewallRemove { index: 0 }]),
        "{sent:?}"
    );
    let rules = ray.firewall_rules();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].protocol.to_string(), "icmp");
}

#[test]
fn unshare_without_matching_rule_sends_nothing() {
    let ray = daemon(home_roster());
    let (_l, port) = wildcard_listener();
    let p = port.to_string();
    let out = run(&ray, &["unshare", &p]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(
        stderr(&out).contains(&format!("no Nestwork share for TCP port {port}")),
        "{}",
        stderr(&out)
    );
    assert!(changes(&ray).is_empty());

    // A share for any peer on "home" does not match a narrower request, and
    // the message says it still lets the port in.
    assert_eq!(run(&ray, &["share", &p]).status.code(), Some(0));
    let _ = changes(&ray);
    let out = run(&ray, &["unshare", &p, "--peer", "desktop"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("still reachable") && stderr(&out).contains("from any machine"),
        "{}",
        stderr(&out)
    );
    assert!(changes(&ray).is_empty());
    let out = run(&ray, &["unshare", &p, "--network", "work"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(changes(&ray).is_empty());
}

/// Rayfish matches a rule's network against every network the peer shares
/// with us (rf:src/firewall.rs:577-583): a "home" rule still lets in a
/// machine that is on "work" and "home".
#[test]
fn unshare_network_counts_rules_on_networks_its_machines_share() {
    let (_l, port) = wildcard_listener();
    let p = port.to_string();
    let both = || {
        let mut desktop = peer(2, Some("desktop"), RayPeerState::Active);
        desktop.user_identity = Some(endpoint_id(9));
        desktop
    };

    // "desktop" is on both networks: unsharing on "work" leaves "home" open
    // to it.
    let status = FakeStatus::new(1)
        .network(network("home", RayRole::Member, vec![both()]))
        .network(network("work", RayRole::Member, vec![both()]));
    let ray = daemon(status);
    for net in ["home", "work"] {
        let out = run(&ray, &["share", &p, "--network", net]);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    }
    let _ = changes(&ray);
    let out = run(&ray, &["unshare", &p, "--network", "work"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(!stdout(&out).contains("Done"), "{}", stdout(&out));
    let err = stderr(&out);
    assert!(
        err.contains(&format!(
            "removed 1 rule(s), but TCP port {port} is still reachable"
        )),
        "{err}"
    );
    assert!(
        err.contains(&format!("inbound allow TCP {port}, network \"home\"")),
        "names the home rule: {err}"
    );
    let rules = ray.firewall_rules();
    assert!(
        rules.iter().any(|r| r.network == "home" && r.port == p),
        "home rule kept: {rules:?}"
    );
    assert!(!rules.iter().any(|r| r.network == "work"), "{rules:?}");

    // Nobody on "work" is on "home": the home rule does not count, and the
    // "Done." line names the scope it checked.
    let status = FakeStatus::new(1)
        .network(network("home", RayRole::Member, vec![both()]))
        .network(network(
            "work",
            RayRole::Member,
            vec![peer(3, Some("nas"), RayPeerState::Idle)],
        ));
    let ray = daemon(status);
    for net in ["home", "work"] {
        assert_eq!(
            run(&ray, &["share", &p, "--network", net]).status.code(),
            Some(0)
        );
    }
    let _ = changes(&ray);
    let out = run(&ray, &["unshare", &p, "--network", "work"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stdout(&out).contains(&format!(
            "Done. Nothing else lets TCP port {port} in from machines on network \"work\"."
        )),
        "{}",
        stdout(&out)
    );
}

#[test]
fn unshare_never_removes_a_default_or_suggested_rule() {
    let ray = daemon(home_roster());
    let (_l, port) = wildcard_listener();
    let p = port.to_string();
    // A network suggestion (appended) and the mesh SSH passthrough (first),
    // as Rayfish places them: [ssh (0), icmp default (1), suggested (2)].
    ray.add_suggested_rule("home", port);
    ray.add_ssh_passthrough_rule(port);
    let before = ray.firewall_rules();
    assert_eq!(before[0].suggested_by.as_deref(), Some("ssh"));
    assert_eq!(before[1].protocol.to_string(), "icmp");
    assert_eq!(before[2].suggested_by.as_deref(), Some("home"));

    // Only those: nothing to remove, and the message says what keeps it open.
    let out = run(&ray, &["unshare", &p]);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(
        err.contains("rule 0:") && err.contains("mesh SSH passthrough"),
        "{err}"
    );
    assert!(
        err.contains("rule 2:") && err.contains("suggested by network \"home\""),
        "{err}"
    );
    assert!(err.contains("cannot remove them for good"), "{err}");
    assert!(
        err.contains("`ray firewall auto-accept <network> off`"),
        "{err}"
    );
    assert!(err.contains("`ray ssh off`"), "{err}");
    assert!(
        err.contains("also stops `nestwork shell`, `exec`, `ls`, `cat` and `forward`"),
        "{err}"
    );
    assert!(
        !err.contains("`ray firewall auto-accept home"),
        "no network name in a command: {err}"
    );
    assert!(changes(&ray).is_empty());
    assert_eq!(ray.firewall_rules(), before);

    // With a share added (first): only the share goes; the port stays open
    // through the others, so no "Done." and exit 1.
    assert_eq!(
        run(&ray, &["share", &p, "--peer", "desktop"]).status.code(),
        Some(0)
    );
    let _ = changes(&ray);
    let out = run(&ray, &["unshare", &p]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(!stdout(&out).contains("Done"), "{}", stdout(&out));
    assert!(
        stderr(&out).contains(&format!(
            "removed 1 rule(s), but TCP port {port} is still reachable"
        )),
        "{}",
        stderr(&out)
    );
    let sent = changes(&ray);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        matches!(sent.as_slice(), [RayMessage::FirewallRemove { index: 0 }]),
        "{sent:?}"
    );
    assert_eq!(ray.firewall_rules(), before);

    // There is no flag to remove suggested rules.
    let out = run(&ray, &["unshare", &p, "--suggested-by", "home"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(changes(&ray).is_empty());
    assert_eq!(ray.firewall_rules(), before);
}

// ---------------------------------------------------------------------------
// services

#[test]
fn services_lists_ports_with_bind_and_mesh_reach() {
    let ray = daemon(home_roster());
    let (_w, wport) = wildcard_listener();
    let (_s, sport) = wildcard_listener();
    let lo = StdListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let lport = lo.local_addr().unwrap().port();
    assert_eq!(
        run(&ray, &["share", &sport.to_string()]).status.code(),
        Some(0)
    );

    let out = run(&ray, &["services"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    let row = |p: u16| {
        text.lines()
            .find(|l| l.starts_with(&format!("{p} ")))
            .unwrap_or_else(|| panic!("no row for {p}:\n{text}"))
            .to_owned()
    };
    eprintln!(
        "sample services rows:\n{}\n{}\n{}",
        row(sport),
        row(wport),
        row(lport)
    );
    assert!(row(wport).contains("wildcard") && row(wport).ends_with("not shared"));
    assert!(
        row(sport).ends_with("shared: any peer on \"home\""),
        "{}",
        row(sport)
    );
    assert!(row(lport).contains("loopback") && row(lport).ends_with("no (loopback only)"));
    assert!(
        text.contains(&format!("nestwork forward {}:<port>", short_hex(1))),
        "{text}"
    );
}

#[test]
fn services_without_rayfish_still_lists() {
    let tmp = TempHome::new().unwrap();
    let lo = StdListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let lport = lo.local_addr().unwrap().port();
    let out = run_at(&tmp.root().join("none.sock"), &["services"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.lines()
            .any(|l| l.starts_with(&format!("{lport} ")) && l.ends_with('?')),
        "{text}"
    );
    assert!(text.contains("Rayfish is not running"), "{text}");
}

#[test]
fn services_peer_not_available_yet_exits_2() {
    let ray = daemon(home_roster());
    let out = run(&ray, &["services", "desktop"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("not available yet"),
        "{}",
        stderr(&out)
    );
}

// ---------------------------------------------------------------------------
// forward

/// Echo server on `127.0.0.1:<ephemeral>`.
async fn echo_server() -> u16 {
    let l = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

/// "desktop" at `::1`, mesh SSH on the test server's port.
async fn ssh_env() -> (TestSshServer, FakeRay, TempHome) {
    let srv = TestSshServer::builder()
        .allow_user(USER)
        .start()
        .await
        .unwrap();
    let mut desktop = peer(2, Some("desktop"), RayPeerState::Active);
    desktop.ipv6 = Ipv6Addr::LOCALHOST;
    let ray = daemon(FakeStatus::new(1).network(network("home", RayRole::Member, vec![desktop])));
    let port = srv.port();
    ray.on(
        Kind::of(&RayMessage::FirewallSshShow),
        Reply::with(move || RayMessage::FirewallSshState {
            enabled: true,
            port,
            networks: Vec::new(),
        }),
    );
    (srv, ray, TempHome::new().unwrap())
}

fn forward_cmd(ray: &FakeRay, home: &TempHome, args: &[&str]) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_nestwork"));
    cmd.arg("forward")
        .args(args)
        .args(["--user", USER])
        .env("HOME", home.root())
        .env(NEST_HOME_ENV, home.paths().home())
        .env(NEST_RAY_SOCKET_ENV, ray.socket())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

#[tokio::test]
async fn forward_cli_reaches_echo_server_and_stops_on_ctrl_c() {
    if !has_ipv6_loopback() {
        eprintln!(
            "skipped: needs IPv6 loopback (::1); the test SSH server and the peer address are there"
        );
        return;
    }
    let (srv, ray, home) = ssh_env().await;
    let echo = echo_server().await;
    let mut child = forward_cmd(&ray, &home, &[&format!("desktop:{echo}"), "--local", "0"])
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let first = tokio::time::timeout(T, lines.next_line())
        .await
        .expect("no output")
        .unwrap()
        .expect("forward exited early");
    eprintln!("sample forward output: {first}");
    let addr = first
        .strip_prefix("Forwarding ")
        .and_then(|r| r.split(' ').next())
        .unwrap_or_else(|| panic!("{first}"));
    assert!(addr.starts_with("127.0.0.1:"), "{first}");
    let port = addr.rsplit(':').next().unwrap();
    // IPv6 loopback on the same port, so no other user can take it.
    let v6 = format!("[::1]:{port}");
    assert!(
        first.contains(&format!("{addr} and {v6} to port {echo} on desktop")),
        "{first}"
    );
    let warning = tokio::time::timeout(T, lines.next_line())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        warning.as_deref(),
        Some("Other users of this machine can connect to it while it runs.")
    );

    // Two connections at once through the binary, one per address.
    let mut a = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut b = tokio::net::TcpStream::connect(&v6).await.unwrap();
    a.write_all(b"ping-a").await.unwrap();
    b.write_all(b"ping-b").await.unwrap();
    let mut buf = [0u8; 6];
    tokio::time::timeout(T, b.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"ping-b");
    tokio::time::timeout(T, a.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"ping-a");
    assert_eq!(srv.recorded().direct_tcpip.len(), 2);

    // Ctrl-C: clean stop, exit 0.
    let pid = child.id().unwrap().to_string();
    let killed = Command::new("kill").args(["-INT", &pid]).status().unwrap();
    assert!(killed.success());
    let status = tokio::time::timeout(T, child.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.code(), Some(0));
    let rest = lines.next_line().await.unwrap();
    assert_eq!(rest.as_deref(), Some("Stopped."));
    let mut eof = [0u8; 1];
    assert!(matches!(
        tokio::time::timeout(T, a.read(&mut eof)).await.unwrap(),
        Ok(0) | Err(_)
    ));
}

#[tokio::test]
async fn forward_cli_local_port_busy_is_an_error() {
    let (srv, ray, home) = ssh_env().await;
    let taken = StdListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let busy = taken.local_addr().unwrap().port().to_string();
    let out = forward_cmd(&ray, &home, &["desktop:5432", "--local", &busy])
        .output()
        .await
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("already in use"), "{err}");
    // Failed before any SSH work.
    assert_eq!(srv.recorded().connections, 0);
}

#[tokio::test]
async fn forward_cli_closed_remote_port_fails_that_connection_only() {
    let (_srv, ray, home) = ssh_env().await;
    // A freed port can be taken by a parallel test before the peer dials it
    // (see 7157b7f): try up to 5 fresh ones; one must be refused, fast.
    for _ in 0..5 {
        let closed = StdListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut child = forward_cmd(&ray, &home, &[&format!("desktop:{closed}"), "--local", "0"])
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut err = BufReader::new(child.stderr.take().unwrap()).lines();
        let first = tokio::time::timeout(T, out.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let addr = first
            .strip_prefix("Forwarding ")
            .unwrap()
            .split(' ')
            .next()
            .unwrap()
            .to_owned();
        let mut c = tokio::net::TcpStream::connect(&addr).await.unwrap();
        let started = std::time::Instant::now();
        let mut b = [0u8; 1];
        let closed_fast = matches!(
            tokio::time::timeout(Duration::from_secs(3), c.read(&mut b)).await,
            Ok(Ok(0) | Err(_))
        );
        if !closed_fast {
            continue; // the port was taken: the connection opened
        }
        let line = loop {
            let l = tokio::time::timeout(T, err.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if l.contains("connection") {
                break l;
            }
        };
        assert!(
            line.contains(&format!("connection 1 to port {closed} failed"))
                && line.contains("refused"),
            "{line}"
        );
        assert!(started.elapsed() < Duration::from_secs(3));
        // The listener still accepts after the failure.
        let again = tokio::net::TcpStream::connect(&addr).await;
        assert!(again.is_ok(), "listener stopped: {again:?}");
        assert!(
            child.try_wait().unwrap().is_none(),
            "forward must keep running"
        );
        return;
    }
    panic!("a closed port must refuse the channel");
}

#[test]
fn forward_bad_target_is_usage() {
    let ray = daemon(home_roster());
    for bad in [
        "desktop:0",
        "desktop:65536",
        "desktop:web",
        "desktop",
        "desktop:22 ",
    ] {
        let out = run(&ray, &["forward", bad]);
        assert_eq!(out.status.code(), Some(2), "{bad}");
    }
    let out = run(&ray, &["forward", "desktop:22", "--bind", "0.0.0.0"]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "there is no flag to bind elsewhere"
    );
    assert!(ray.take_requests().is_empty());
}
