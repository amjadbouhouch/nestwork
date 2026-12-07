//! `nestwork trust-reset <peer>` (slice S3), black-box.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// fake Rayfish, test SSH server, engines or Unix sockets.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::process::{Command, Output, Stdio};

use std::sync::Arc;
use std::time::Duration;

use nest_core::NestError;
use nest_core::approvals::ApprovalStore;
use nest_core::clip::MemoryClipboard;
use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_core::identity::Identity;
use nest_core::ssh::{self, ConnectOptions, KnownPeers, SshPeer, Trust};
use nest_testkit::fake_ray::endpoint_hex;
use nest_testkit::homes::TempHome;
use nest_testkit::ssh_server::{TestSshServer, host_key_from_seed, sftp_server_path};
use nest_testkit::two_engines::{MeshNode, MeshSpec, mesh_pair};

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
    // Only a host key was pinned: nothing else is reported, no approvals file made.
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    assert!(!stdout.contains("engine key"), "{stdout}");
    assert!(!home.paths().approvals().exists());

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
        text(&out.stderr).contains("no pinned host key or engine key for \"nobody\""),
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

// ---------------------------------------------------------------------------
// Engine keys (pinned link keys in approvals.toml)

#[tokio::test]
async fn engine_key_only_is_forgotten_and_nothing_approved() {
    let home = TempHome::new().unwrap();
    let store = ApprovalStore::new(home.paths());
    let k = Identity::generate().unwrap().public_key();
    store
        .pin_server("ep-desk".into(), k, "desk".into())
        .await
        .unwrap();

    let out = trust_reset(&home, "DESK");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert_eq!(
        stdout,
        format!(
            "forgot engine key {} of \"desk\" (ep-desk); the next link pins the key it offers; \
             a key that is not on your approved list stays pending until `nestwork approve`\n",
            k.fingerprint()
        )
    );
    let d = store.load().await.unwrap();
    assert!(d.pinned.is_empty());
    assert!(d.approved.is_empty() && d.pending.is_empty());
    // No SSH host key was pinned, and none was created.
    assert!(!home.paths().known_peers().exists());

    // Again: nothing left.
    let out = trust_reset(&home, "desk");
    assert_eq!(out.status.code(), Some(1));
}

#[tokio::test]
async fn a_name_that_is_another_peers_id_prefix_resets_nothing() {
    let home = TempHome::new().unwrap();
    // Host keys: the victim, and a peer that named itself like the victim's id.
    let hosts = KnownPeers::new(home.paths());
    hosts
        .check_or_pin(
            "1a2b3c4d5e6f",
            "victim",
            host_key_from_seed([1; 32]).public_key(),
        )
        .unwrap();
    hosts
        .check_or_pin(
            "ffff0000aaaa",
            "1a2b3c4d",
            host_key_from_seed([2; 32]).public_key(),
        )
        .unwrap();
    // Engine keys, the same two.
    let store = ApprovalStore::new(home.paths());
    let (kv, ke) = (
        Identity::generate().unwrap().public_key(),
        Identity::generate().unwrap().public_key(),
    );
    store
        .pin_server("1a2b3c4d5e6f".into(), kv, "victim".into())
        .await
        .unwrap();
    store
        .pin_server("ffff0000aaaa".into(), ke, "1a2b3c4d".into())
        .await
        .unwrap();

    let out = trust_reset(&home, "1a2b3c4d");
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("1a2b3c4d5e6f") && err.contains("ffff0000aaaa"),
        "{err}"
    );
    assert!(text(&out.stdout).is_empty(), "{}", text(&out.stdout));
    assert_eq!(hosts.list().unwrap().len(), 2);
    assert_eq!(store.load().await.unwrap().pinned.len(), 2);

    // Only engine pins: the same refusal.
    std::fs::remove_file(home.paths().known_peers()).unwrap();
    let out = trust_reset(&home, "1a2b3c4d");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(store.load().await.unwrap().pinned.len(), 2);
}

#[tokio::test]
async fn ambiguity_across_the_two_files_resets_nothing() {
    let home = TempHome::new().unwrap();
    // Attacker: host key only, named like the start of the victim's id.
    let hosts = KnownPeers::new(home.paths());
    hosts
        .check_or_pin(
            "ffff0000aaaa",
            "1a2b3c4d",
            host_key_from_seed([2; 32]).public_key(),
        )
        .unwrap();
    // Victim: engine pin only (linked by clip/services, never SSH'd here).
    let store = ApprovalStore::new(home.paths());
    store
        .pin_server(
            "1a2b3c4d5e6f".into(),
            Identity::generate().unwrap().public_key(),
            "victim".into(),
        )
        .await
        .unwrap();
    let before = (
        fs::read(home.paths().known_peers()).unwrap(),
        fs::read(home.paths().approvals()).unwrap(),
    );
    for q in ["1a2b3c4d", "1A2B3C4D"] {
        let out = trust_reset(&home, q);
        let err = text(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{q}: {err}");
        assert!(err.contains("matches several machines"), "{err}");
        assert!(
            err.contains("1a2b3c4d5e6f") && err.contains("ffff0000aaaa"),
            "{err}"
        );
        assert!(!err.contains("victim"), "ids only: {err}");
        assert!(text(&out.stdout).is_empty(), "{}", text(&out.stdout));
    }
    assert_eq!(
        (
            fs::read(home.paths().known_peers()).unwrap(),
            fs::read(home.paths().approvals()).unwrap()
        ),
        before,
        "nothing written"
    );

    // The victim's full id wins outright, even though the attacker's name
    // is not involved: only the victim's engine pin goes.
    let out = trust_reset(&home, "1a2b3c4d5e6f");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(store.load().await.unwrap().pinned.is_empty());
    assert_eq!(hosts.list().unwrap().len(), 1);
}

#[tokio::test]
async fn an_exact_id_beats_a_peer_named_like_it() {
    let home = TempHome::new().unwrap();
    // The attacker named itself exactly the victim's endpoint id.
    let hosts = KnownPeers::new(home.paths());
    hosts
        .check_or_pin(
            "ffff0000aaaa",
            "1a2b3c4d5e6f",
            host_key_from_seed([2; 32]).public_key(),
        )
        .unwrap();
    let store = ApprovalStore::new(home.paths());
    store
        .pin_server(
            "1a2b3c4d5e6f".into(),
            Identity::generate().unwrap().public_key(),
            "victim".into(),
        )
        .await
        .unwrap();
    let out = trust_reset(&home, "1a2b3c4d5e6f");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let so = text(&out.stdout);
    assert!(
        so.contains("forgot engine key") && !so.contains("host key"),
        "{so}"
    );
    assert_eq!(hosts.list().unwrap().len(), 1, "attacker's host key kept");
}

#[tokio::test]
async fn the_same_machine_in_both_files_resolves_to_one() {
    let home = TempHome::new().unwrap();
    KnownPeers::new(home.paths())
        .check_or_pin(
            "abcdef0123456",
            "desk",
            host_key_from_seed([1; 32]).public_key(),
        )
        .unwrap();
    let store = ApprovalStore::new(home.paths());
    store
        .pin_server(
            "abcdef0123456".into(),
            Identity::generate().unwrap().public_key(),
            "desk".into(),
        )
        .await
        .unwrap();
    let out = trust_reset(&home, "ABCDEF01");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let so = text(&out.stdout);
    assert!(
        so.contains("forgot host key") && so.contains("forgot engine key"),
        "{so}"
    );
    assert!(KnownPeers::new(home.paths()).list().unwrap().is_empty());
    assert!(store.load().await.unwrap().pinned.is_empty());
}

#[tokio::test]
async fn host_key_match_picks_the_engine_pin_by_exact_endpoint_id() {
    let home = TempHome::new().unwrap();
    KnownPeers::new(home.paths())
        .check_or_pin("abcdef01", "desk", host_key_from_seed([1; 32]).public_key())
        .unwrap();
    // Another machine's engine pin, whose id starts with desk's id.
    let store = ApprovalStore::new(home.paths());
    store
        .pin_server(
            "abcdef01ffff".into(),
            Identity::generate().unwrap().public_key(),
            "other".into(),
        )
        .await
        .unwrap();
    let out = trust_reset(&home, "desk");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let so = text(&out.stdout);
    assert!(so.contains("forgot host key"), "{so}");
    assert!(!so.contains("engine key"), "{so}");
    assert_eq!(store.load().await.unwrap().pinned.len(), 1);
}

#[test]
fn broken_approvals_file_resets_nothing() {
    // The query is resolved in both files before anything is written, so a
    // file that cannot be read stops it with the host key still pinned.
    let home = TempHome::new().unwrap();
    KnownPeers::new(home.paths())
        .check_or_pin("abcdef01", "desk", host_key_from_seed([1; 32]).public_key())
        .unwrap();
    fs::write(home.paths().approvals(), "approved = 7").unwrap();
    fs::set_permissions(home.paths().approvals(), fs::Permissions::from_mode(0o600)).unwrap();
    let out = trust_reset(&home, "desk");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stdout).is_empty(), "{}", text(&out.stdout));
    let err = text(&out.stderr);
    assert!(err.contains("approvals.toml"), "{err}");
    assert_eq!(KnownPeers::new(home.paths()).list().unwrap().len(), 1);
}

/// `nestwork <args>` as machine `node`'s user, async: engines on this
/// runtime must keep answering.
async fn nestwork(node: &MeshNode, args: &[&str]) -> Output {
    tokio::time::timeout(
        Duration::from_secs(30),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_nestwork"))
            .args(args)
            .env("HOME", node.home().root().join("user home"))
            .env(NEST_HOME_ENV, node.home().paths().home())
            .env(NEST_RAY_SOCKET_ENV, node.ray().socket())
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("nestwork hung")
    .unwrap()
}

const A: MeshSpec = MeshSpec { seed: 1, name: "a" };
const B: MeshSpec = MeshSpec { seed: 2, name: "b" };

/// a and b approved on each other, a has pushed once (b's host key and
/// engine key pinned on a); then b's engine gets a new identity, as after
/// a reinstall (its approvals stay). Returns the mesh, a's clipboard and
/// the `nestwork trust-reset …` command a's push error tells the user to run.
async fn rekeyed_peer() -> (MeshNode, MeshNode, MemoryClipboard, String) {
    assert!(
        sftp_server_path().is_some(),
        "OpenSSH sftp-server not found: install it (Debian/Ubuntu: \
         `apt-get install openssh-sftp-server`; macOS ships /usr/libexec/sftp-server)"
    );
    let clip = MemoryClipboard::new();
    let c = clip.clone();
    let (a, mut b) = mesh_pair(
        A,
        move |cfg| cfg.clip.clipboard = Arc::new(c.clone()),
        B,
        |_| {},
    )
    .await;
    a.approve(b.key(), B).await;
    b.approve(a.key(), A).await;
    clip.copy("first");
    a.engine().clip_push("b").await.unwrap();
    let old = b.fingerprint();
    b.restart(|home| std::fs::remove_file(home.paths().identity_key()).unwrap())
        .await;
    assert_ne!(b.fingerprint(), old);

    clip.copy("second");
    let err = a.engine().clip_push("b").await.unwrap_err();
    assert!(matches!(err, NestError::EngineKeyMismatch { .. }), "{err}");
    let msg = err.to_string();
    let hint = msg
        .split("run `")
        .nth(1)
        .and_then(|h| h.split('`').next())
        .unwrap_or_else(|| panic!("no hint: {msg}"))
        .to_owned();
    assert_eq!(
        hint,
        format!("nestwork trust-reset {}", endpoint_hex(B.seed))
    );
    (a, b, clip, hint)
}

fn hint_args(hint: &str) -> Vec<&str> {
    hint.strip_prefix("nestwork ").unwrap().split(' ').collect()
}

/// After the reset: push works (b still approves a), b's new key is not
/// approved on a until `approve`, then `services b` works.
async fn after_reset_works_once_approved(a: &MeshNode, b: &MeshNode, clip: &MemoryClipboard) {
    clip.copy("third");
    a.engine().clip_push("b").await.unwrap();
    let new = b.fingerprint();
    // The new key is pinned but not trusted for answers: services refuses,
    // and lists it as pending.
    let out = nestwork(a, &["services", "b"]).await;
    let se = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{se}");
    assert!(se.contains("not approved here"), "{se}");
    let pending = a.engine().pending().await.unwrap();
    assert!(pending.iter().any(|p| p.fingerprint == new), "{pending:?}");
    let out = nestwork(a, &["approve", "--yes", &new]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = nestwork(a, &["services", "b"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).starts_with("PORT"),
        "{}",
        text(&out.stdout)
    );
}

#[tokio::test]
async fn same_engine_key_after_trust_reset_is_trusted_at_once() {
    assert!(
        sftp_server_path().is_some(),
        "OpenSSH sftp-server not found"
    );
    let (a, b) = mesh_pair(A, |_| {}, B, |_| {}).await;
    a.approve(b.key(), B).await;
    b.approve(a.key(), A).await;
    let out = nestwork(&a, &["services", "b"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = nestwork(&a, &["trust-reset", &endpoint_hex(B.seed)]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("forgot engine key"));
    // Approvals are keyed by engine key: b's unchanged key is still approved.
    let out = nestwork(&a, &["services", "b"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(a.engine().pending().await.unwrap().is_empty());
}

#[tokio::test]
async fn engine_key_change_then_trust_reset_with_the_engine_running() {
    let (a, b, clip, hint) = rekeyed_peer().await;
    let out = nestwork(&a, &hint_args(&hint)).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let so = text(&out.stdout);
    // Both pins of b went: its SSH host key and its old engine key.
    assert!(so.contains("forgot host key"), "{so}");
    assert!(so.contains("forgot engine key"), "{so}");
    assert!(
        a.engine()
            .approvals()
            .store()
            .load()
            .await
            .unwrap()
            .pinned
            .is_empty(),
        "the running engine's file has no pin left"
    );
    after_reset_works_once_approved(&a, &b, &clip).await;
}

#[tokio::test]
async fn engine_key_change_then_trust_reset_with_the_engine_stopped() {
    let (mut a, b, clip, hint) = rekeyed_peer().await;
    let ray = a.ray().socket().to_owned();
    let mut so = String::new();
    a.restart(|home| {
        let out = Command::new(env!("CARGO_BIN_EXE_nestwork"))
            .args(hint_args(&hint))
            .env("HOME", home.root().join("user home"))
            .env(NEST_HOME_ENV, home.paths().home())
            .env(NEST_RAY_SOCKET_ENV, &ray)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        so = text(&out.stdout);
    })
    .await;
    assert!(so.contains("forgot engine key"), "{so}");
    after_reset_works_once_approved(&a, &b, &clip).await;
}
