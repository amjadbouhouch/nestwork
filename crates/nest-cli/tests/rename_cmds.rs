//! `nestwork rename` as a real binary against the strict fake Rayfish
//! daemon (slice R-1). Windows: the same tests against the fake's named
//! pipe.

use std::path::Path;
use std::process::{Command, Output, Stdio};

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_core::ray::client::OPERATOR_FIX;
use nest_core::ray::mutate::{TRUST_USER_SOCKET_ENV, TRUST_USER_SOCKET_WARNING};
use nest_testkit::fake_ray::{
    Auth, FakeRay, FakeStatus, Kind, RayMessage, RayPeerState, RayRole, Reply, network, peer,
    stale_socket,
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

/// Self = seed 1, `laptop` on both: coordinator of "home" (with
/// `desktop`), member of "work".
fn fake() -> FakeRay {
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(
            FakeStatus::new(1)
                .network(network(
                    "home",
                    RayRole::Coordinator,
                    vec![peer(2, Some("desktop"), RayPeerState::Active)],
                ))
                .network(network("work", RayRole::Member, vec![])),
        ),
    );
    ray
}

/// The `SetHostname` requests, as (network, hostname).
fn renames(ray: &FakeRay) -> Vec<(String, String)> {
    ray.take_requests()
        .into_iter()
        .filter_map(|m| match m {
            RayMessage::SetHostname { network, hostname } => Some((network, hostname)),
            _ => None,
        })
        .collect()
}

fn pair(network: &str, hostname: &str) -> (String, String) {
    (network.to_owned(), hostname.to_owned())
}

#[test]
fn folds_the_name_and_renames_on_every_network() {
    let ray = fake();
    let out = run_at(ray.socket(), &["rename", "Tower PC"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "Name: tower-pc (from \"Tower PC\")\n\
         home: laptop -> tower-pc\n\
         work: laptop -> tower-pc\n"
    );
    assert_eq!(stderr(&out), "");
    assert_eq!(
        renames(&ray),
        vec![pair("home", "tower-pc"), pair("work", "tower-pc")]
    );
}

#[test]
fn network_flag_renames_on_one_network() {
    let ray = fake();
    let out = run_at(ray.socket(), &["rename", "tower", "--network", "work"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), "work: laptop -> tower\n");
    assert_eq!(renames(&ray), vec![pair("work", "tower")]);
}

#[test]
fn a_clash_shows_the_name_rayfish_gave() {
    let ray = fake();
    let out = run_at(ray.socket(), &["rename", "desktop"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "home: laptop -> desktop-1 (Rayfish added a number: another device there is named desktop)\n\
         work: laptop -> desktop\n"
    );
}

#[test]
fn one_network_refusing_exits_1_and_says_which() {
    let ray = fake();
    ray.fail_hostname_save("work");
    let out = run_at(ray.socket(), &["rename", "tower"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stdout(&out),
        "home: laptop -> tower\n\
         work: kept laptop: Rayfish: could not save hostname: fake ray: disk full\n"
    );
    assert_eq!(
        stderr(&out),
        "nestwork: 1 of 2 networks kept the old name; run the command again to retry\n"
    );
}

#[test]
fn the_same_name_sends_nothing() {
    let ray = fake();
    let out = run_at(ray.socket(), &["rename", "Laptop"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "Name: laptop (from \"Laptop\")\n\
         home: laptop (unchanged)\n\
         work: laptop (unchanged)\n"
    );
    assert!(renames(&ray).is_empty());
}

#[test]
fn a_name_with_nothing_usable_exits_2_and_sends_nothing() {
    let ray = fake();
    let out = run_at(ray.socket(), &["rename", "!!!"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("cannot be a name"),
        "{}",
        stderr(&out)
    );
    assert!(ray.take_requests().is_empty());
}

#[test]
fn no_operator_rights_give_the_rights_message() {
    let ray = fake();
    ray.set_auth(Auth::NotOperator);
    let out = run_at(ray.socket(), &["rename", "tower"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    assert!(stderr(&out).contains(OPERATOR_FIX), "{}", stderr(&out));
    assert!(ray.hostnames_set().is_empty());
}

#[test]
fn rayfish_not_running_exits_3() {
    let dir = TempHome::new().unwrap();
    let out = run_at(&stale_socket(dir.root()), &["rename", "tower"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(
        stderr(&out).contains("Rayfish is not running"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn help_explains_the_fold() {
    let out = run_at(Path::new("/nonexistent"), &["rename", "--help"]);
    assert_eq!(out.status.code(), Some(0));
    let help = stdout(&out);
    assert!(help.contains("Change this machine's name"), "{help}");
    assert!(help.contains("<name>.<network>.ray"), "{help}");
    assert!(help.contains("--network"), "{help}");
}
