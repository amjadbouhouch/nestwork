//! `nestwork coordinator` as a real binary against the strict fake Rayfish
//! daemon (slice C-1). Windows: the same tests against the fake's named
//! pipe.

use std::path::Path;
use std::process::{Command, Output, Stdio};

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_core::ray::client::OPERATOR_FIX;
use nest_core::ray::mutate::{TRUST_USER_SOCKET_ENV, TRUST_USER_SOCKET_WARNING};
use nest_testkit::fake_ray::{
    Auth, FakeRay, FakeStatus, Kind, RayMessage, RayPeerState, RayRole, Reply, endpoint_hex,
    network, peer, short_hex, stale_socket,
};
use nest_testkit::homes::TempHome;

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

/// Self = seed 1 (`laptop`): coordinator of "home" with `desktop` (online)
/// and `phone` (offline); member of "work" with `server`, its coordinator.
fn fake() -> FakeRay {
    let mut server = peer(3, Some("server"), RayPeerState::Idle);
    server.is_coordinator = true;
    let status = FakeStatus::new(1)
        .network(network(
            "home",
            RayRole::Coordinator,
            vec![
                peer(2, Some("desktop"), RayPeerState::Active),
                peer(4, Some("phone"), RayPeerState::Idle),
            ],
        ))
        .network(network("work", RayRole::Member, vec![server]));
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(status));
    ray
}

/// The admin requests sent, as "add|cancel|list <network> [<identity>]".
fn admin_requests(ray: &FakeRay) -> Vec<String> {
    ray.take_requests()
        .into_iter()
        .filter_map(|m| match m {
            RayMessage::AdminAdd { network, identity } => Some(format!("add {network} {identity}")),
            RayMessage::AdminCancel { network, identity } => {
                Some(format!("cancel {network} {identity}"))
            }
            RayMessage::AdminList { network } => Some(format!("list {network}")),
            _ => None,
        })
        .collect()
}

#[test]
fn add_an_online_device() {
    let ray = fake();
    let out = run_at(ray.socket(), &["coordinator", "add", "home", "desktop"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "\"desktop\" ({}) is now a coordinator of \"home\": it can add and remove devices \
             there.\nThis cannot be undone.\n",
            short_hex(2)
        )
    );
    assert_eq!(admin_requests(&ray), vec!["add home fd00::1:2".to_owned()]);
    assert_eq!(ray.admins("home").granted, vec![endpoint_hex(2)]);
}

#[test]
fn add_an_offline_device_waits_and_cancel_drops_it() {
    let ray = fake();
    let out = run_at(ray.socket(), &["coordinator", "add", "home", "phone"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "\"phone\" ({}) is offline. It becomes a coordinator of \"home\" when it comes online \
             while this machine is on: the grant waits here, and Rayfish tries again every 30 \
             seconds to 10 minutes. Keep this machine on until then.\n\
             To stop that before then: nestwork coordinator cancel NETWORK DEVICE\n",
            short_hex(4)
        )
    );
    assert_eq!(ray.admins("home").pending, vec![endpoint_hex(4)]);

    let out = run_at(ray.socket(), &["coordinator", "list", "home"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "NETWORK  DEVICE  ID          STATE\n\
             home     laptop  {}  coordinator (this machine)\n\
             home     phone   {}  waiting until it is online\n",
            short_hex(1),
            short_hex(4)
        )
    );

    let out = run_at(ray.socket(), &["coordinator", "cancel", "home", "phone"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "Canceled: \"phone\" ({}) will not get the key of \"home\".\n",
            short_hex(4)
        )
    );
    assert!(ray.admins("home").pending.is_empty());
    assert_eq!(
        admin_requests(&ray),
        vec![
            "add home fd00::1:4".to_owned(),
            "list home".to_owned(),
            "cancel home fd00::1:4".to_owned(),
        ]
    );
}

#[test]
fn not_a_coordinator_is_a_clear_error() {
    let ray = fake();
    let out = run_at(ray.socket(), &["coordinator", "add", "work", "server"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "nestwork: this machine does not coordinate \"work\", so it cannot make another device \
         a coordinator there; run this on a coordinator of \"work\"\n"
    );
    assert!(admin_requests(&ray).is_empty());
}

#[test]
fn this_machine_unknown_device_and_other_network_send_nothing() {
    let ray = fake();
    let out = run_at(ray.socket(), &["coordinator", "add", "home", "laptop"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        stderr(&out),
        "nestwork: \"laptop\" is this machine; it coordinates \"home\" already\n"
    );
    let out = run_at(ray.socket(), &["coordinator", "add", "home", "nobody"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("no machine named \"nobody\""),
        "{}",
        stderr(&out)
    );
    let out = run_at(ray.socket(), &["coordinator", "add", "home", "server"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("is not on network \"home\""),
        "{}",
        stderr(&out)
    );
    assert!(admin_requests(&ray).is_empty());
}

#[test]
fn a_coordinator_already_changes_nothing() {
    let ray = fake();
    ray.add_admin_grant("home", 2, false);
    let mut desktop = peer(2, Some("desktop"), RayPeerState::Active);
    desktop.is_coordinator = true;
    ray.on(
        Kind::status(),
        Reply::status(FakeStatus::new(1).network(network(
            "home",
            RayRole::Coordinator,
            vec![desktop],
        ))),
    );
    let out = run_at(ray.socket(), &["coordinator", "add", "home", "desktop"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "\"desktop\" ({}) is a coordinator of \"home\" already; nothing changed.\n",
            short_hex(2)
        )
    );
    assert!(admin_requests(&ray).is_empty());
}

#[test]
fn list_every_network_names_coordinators_made_elsewhere() {
    let ray = fake();
    ray.set_auth(Auth::Operator);
    let out = run_at(ray.socket(), &["coordinator", "list"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "NETWORK  DEVICE  ID          STATE\n\
             home     laptop  {}  coordinator (this machine)\n\
             work     server  {}  coordinator\n\
             This machine does not coordinate \"work\"; ask one of its coordinators to add devices there.\n",
            short_hex(1),
            short_hex(3)
        )
    );
}

#[test]
fn no_operator_rights_exits_1_with_the_fix() {
    let ray = fake();
    ray.set_auth(Auth::NotOperator);
    let out = run_at(ray.socket(), &["coordinator", "add", "home", "desktop"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains(OPERATOR_FIX), "{}", stderr(&out));
    assert!(ray.admins("home").granted.is_empty());
}

#[test]
fn list_without_operator_rights_still_shows_the_roster() {
    let ray = fake();
    ray.add_admin_grant("home", 4, true);
    ray.set_auth(Auth::NotOperator);
    let out = run_at(ray.socket(), &["coordinator", "list"]);
    // Not the whole list: exit 1, after every network is shown.
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.starts_with(&format!(
            "NETWORK  DEVICE  ID          STATE\n\
             home     laptop  {}  coordinator (this machine)\n\
             work     server  {}  coordinator\n\
             \"home\": the grants waiting for their device could not be read: ",
            short_hex(1),
            short_hex(3)
        )),
        "{text}"
    );
    assert!(text.contains(OPERATOR_FIX), "{text}");
    assert!(
        text.ends_with(
            "This machine does not coordinate \"work\"; ask one of its coordinators to add devices there.\n"
        ),
        "{text}"
    );
}

#[test]
fn rayfish_not_running_exits_3() {
    let dir = TempHome::new().unwrap();
    let out = run_at(
        &stale_socket(dir.root()),
        &["coordinator", "add", "home", "desktop"],
    );
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("Rayfish is not running"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn help_says_it_cannot_be_undone() {
    let out = Command::new(env!("CARGO_BIN_EXE_nestwork"))
        .args(["coordinator", "--help"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let help = stdout(&out);
    assert!(help.contains("This cannot be undone"), "{help}");
    assert!(help.contains("It can be a phone"), "{help}");
    for sub in ["add", "cancel", "list"] {
        assert!(help.contains(sub), "{help}");
    }
}
