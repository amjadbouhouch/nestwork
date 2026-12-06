//! `nestwork trust-reset <peer>` (slice S3), black-box.

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::process::{Command, Output, Stdio};

use nest_core::config::NEST_HOME_ENV;
use nest_core::ssh::{self, ConnectOptions, SshPeer, Trust};
use nest_testkit::homes::TempHome;
use nest_testkit::ssh_server::TestSshServer;

fn trust_reset(home: &TempHome, peer: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_nestwork"))
        .args(["trust-reset", peer])
        .env("HOME", home.root().join("user home"))
        .env(NEST_HOME_ENV, home.paths().home())
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

async fn connect(home: &TempHome, srv: &TestSshServer) -> nest_core::Result<ssh::SshSession> {
    let peer = SshPeer::new("ep-desk", Some(srv.ipv6()), "desk").with_port(srv.port());
    ssh::connect_with(
        home.paths(),
        &peer,
        ConnectOptions {
            user: Some("u".into()),
            ..ConnectOptions::default()
        },
    )
    .await
}

async fn server(seed: u8) -> TestSshServer {
    TestSshServer::builder()
        .allow_user("u")
        .host_key_seed([seed; 32])
        .start()
        .await
        .unwrap()
}

#[tokio::test]
async fn trust_reset_then_next_connect_repins() {
    let home = TempHome::new().unwrap();
    let old = server(1).await;
    connect(&home, &old).await.unwrap();
    old.stop();

    let new = server(2).await;
    assert!(matches!(
        connect(&home, &new).await,
        Err(nest_core::NestError::HostKeyMismatch { .. })
    ));

    let out = trust_reset(&home, "desk");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains(&old.host_key_fingerprint()), "{stdout}");
    assert!(stdout.contains("\"desk\" (ep-desk)"), "{stdout}");

    let s = connect(&home, &new).await.unwrap();
    assert_eq!(
        s.trust(),
        &Trust::New {
            fingerprint: new.host_key_fingerprint()
        }
    );
    let mode = fs::metadata(home.paths().known_peers())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn unknown_peer_fails_and_creates_nothing() {
    let home = TempHome::new().unwrap();
    let out = trust_reset(&home, "nobody");
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("no pinned host key for \"nobody\""),
        "{}",
        text(&out.stderr)
    );
    assert!(!home.paths().home().exists());
}

#[test]
fn corrupt_file_is_named_and_left_alone() {
    let home = TempHome::new().unwrap();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(home.paths().home())
        .unwrap();
    fs::write(home.paths().known_peers(), "garbage = [").unwrap();
    fs::set_permissions(
        home.paths().known_peers(),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let out = trust_reset(&home, "desk");
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(
        err.contains("known_peers.toml") && err.contains("corrupt"),
        "{err}"
    );
    assert_eq!(
        fs::read_to_string(home.paths().known_peers()).unwrap(),
        "garbage = ["
    );
}

#[test]
fn missing_peer_argument_is_usage_error() {
    let home = TempHome::new().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nestwork"))
        .arg("trust-reset")
        .env(NEST_HOME_ENV, home.paths().home())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[tokio::test]
async fn prints_fingerprint_recomputed_from_key_and_a_clean_name() {
    let home = TempHome::new().unwrap();
    let srv = server(3).await;
    let peer = SshPeer::new("ep-x", Some(srv.ipv6()), "bad\x1b[2Jname").with_port(srv.port());
    ssh::connect_with(
        home.paths(),
        &peer,
        ConnectOptions {
            user: Some("u".into()),
            ..ConnectOptions::default()
        },
    )
    .await
    .unwrap();
    // A hand-edited (forged) fingerprint field must not be what we print.
    let real = srv.host_key_fingerprint();
    let text = fs::read_to_string(home.paths().known_peers()).unwrap();
    fs::write(
        home.paths().known_peers(),
        text.replace(&real, "SHA256:forged"),
    )
    .unwrap();

    let out = trust_reset(&home, "ep-x");
    assert_eq!(out.status.code(), Some(0), "{}", text_of(&out.stderr));
    let stdout = text_of(&out.stdout);
    assert!(
        stdout.contains(&real) && !stdout.contains("forged"),
        "{stdout}"
    );
    assert!(!stdout.contains('\x1b'), "{stdout:?}");
}

fn text_of(b: &[u8]) -> String {
    text(b)
}
