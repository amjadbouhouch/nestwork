//! `nestwork daemon`, `engine status`, `pending`, `approve`, `deny`, `revoke`,
//! `machines` as a real binary, in temp homes. Slice S6.
//! No Rayfish (a socket path nothing listens on), no network, no sudo.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// fake Rayfish, test SSH server, engines or Unix sockets.
#![cfg(unix)]

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_core::control::ControlClient;
use nest_testkit::homes::TempHome;
use nest_testkit::two_engines::{TestEngine, TwoEngines};
use tokio::process::{Child, Command};

/// `nestwork <args>` for the home at `home`, stdin empty unless given.
fn nestwork(home: &TempHome, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nestwork"));
    cmd.args(args)
        .env("HOME", home.root().join("user home"))
        .env(NEST_HOME_ENV, home.paths().home())
        .env(NEST_RAY_SOCKET_ENV, home.root().join("no-rayfish.sock"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

async fn run(home: &TempHome, args: &[&str]) -> Output {
    tokio::time::timeout(Duration::from_secs(30), nestwork(home, args).output())
        .await
        .expect("nestwork hung")
        .expect("run nestwork")
}

/// Run with `input` on stdin.
async fn run_with_input(home: &TempHome, args: &[&str], input: &str) -> Output {
    use tokio::io::AsyncWriteExt;
    let mut child = nestwork(home, args).stdin(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).await.unwrap();
    drop(stdin);
    tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .expect("nestwork hung")
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// Start `nestwork daemon` and wait until its control socket answers.
async fn start_daemon(home: &TempHome) -> Child {
    let mut child = nestwork(home, &["daemon"]).spawn().unwrap();
    let client = ControlClient::new(home.paths());
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if client.status().await.is_ok() {
            return child;
        }
        if let Some(st) = child.try_wait().unwrap() {
            let out = child.wait_with_output().await.unwrap();
            panic!("daemon exited early ({st}): {}", stderr(&out));
        }
        assert!(Instant::now() < deadline, "daemon never became ready");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn signal(child: &Child, sig: &str) {
    let pid = child.id().expect("child running").to_string();
    let st = std::process::Command::new("kill")
        .args([sig, &pid])
        .status()
        .unwrap();
    assert!(st.success());
}

async fn wait_exit(child: Child) -> Output {
    tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
        .await
        .expect("daemon did not exit")
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_sigint_removes_both_sockets_and_exits_0() {
    let home = TempHome::new().unwrap();
    let p = home.paths().clone();
    let child = start_daemon(&home).await;
    assert!(p.control_socket().exists() && p.link_socket().exists());
    signal(&child, "-INT");
    let out = wait_exit(child).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("Engine stopped."), "{}", stdout(&out));
    assert!(!p.control_socket().exists(), "control.sock left behind");
    assert!(!p.link_socket().exists(), "link.sock left behind");
    // The lock was released: a new daemon starts.
    let child = start_daemon(&home).await;
    signal(&child, "-TERM");
    assert_eq!(wait_exit(child).await.status.code(), Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_daemon_reports_already_running() {
    let home = TempHome::new().unwrap();
    let first = start_daemon(&home).await;
    let out = run(&home, &["daemon"]).await;
    assert_ne!(out.status.code(), Some(0));
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("already running"), "{}", stderr(&out));
    // The first one is untouched.
    ControlClient::new(home.paths()).status().await.unwrap();
    signal(&first, "-INT");
    assert_eq!(wait_exit(first).await.status.code(), Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn killed_daemon_leaves_stale_sockets_and_next_daemon_rebinds() {
    let home = TempHome::new().unwrap();
    let p = home.paths().clone();
    let mut child = start_daemon(&home).await;
    child.kill().await.unwrap(); // SIGKILL: no cleanup runs
    let _ = child.wait().await;
    assert!(
        p.control_socket().exists(),
        "SIGKILL should leave the socket"
    );
    assert!(p.link_socket().exists());
    let child = start_daemon(&home).await;
    let out = run(&home, &["engine", "status"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    signal(&child, "-INT");
    assert_eq!(wait_exit(child).await.status.code(), Some(0));
}

#[tokio::test]
async fn engine_status_without_engine_exits_3() {
    let home = TempHome::new().unwrap();
    let out = run(&home, &["engine", "status"]).await;
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("not running"), "{err}");
    assert!(err.contains("nestwork daemon"), "{err}");
    // Asking touched nothing on disk.
    assert!(!home.paths().home().exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_status_shows_identity_sockets_rayfish_and_counts() {
    let home = TempHome::new().unwrap();
    let p = home.paths().clone();
    let child = start_daemon(&home).await;
    let out = run(&home, &["engine", "status"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    let fp = ControlClient::new(&p).status().await.unwrap().fingerprint;
    for want in [
        "Engine:       running".to_owned(),
        format!("Fingerprint:  {fp}"),
        format!("Control:      {}", p.control_socket().display()),
        format!("Link:         {}", p.link_socket().display()),
        "Rayfish:      not reachable".to_owned(),
        "Machines:     0 approved".to_owned(),
        "Pending:      0 waiting".to_owned(),
    ] {
        assert!(text.contains(&want), "{want:?} missing in\n{text}");
    }
    signal(&child, "-INT");
    assert_eq!(wait_exit(child).await.status.code(), Some(0));
}

#[tokio::test]
async fn approve_unknown_fingerprint_names_nestwork_pending() {
    let home = TempHome::new().unwrap();
    let out = run(
        &home,
        &["approve", "--yes", "nest:AAAA-BBBB-CCCC-DDDD-EEEE"],
    )
    .await;
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("nestwork pending"), "{err}");
    assert!(err.contains("nest:AAAA-BBBB-CCCC-DDDD-EEEE"), "{err}");
    // deny and revoke of an unknown engine fail the same way, and none of
    // the three created the home or the lock file on this fresh machine.
    for cmd in ["deny", "revoke"] {
        let out = run(&home, &[cmd, "nest:AAAA-BBBB-CCCC-DDDD-EEEE"]).await;
        assert_eq!(out.status.code(), Some(1), "{cmd}: {}", stderr(&out));
        assert!(
            stderr(&out).contains("nestwork pending"),
            "{}",
            stderr(&out)
        );
    }
    assert!(
        !home.paths().home().exists(),
        "a failed lookup wrote to disk"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_deny_or_revoke_writes_nothing() {
    let home = TempHome::new().unwrap();
    write_twins(home.paths().home());
    let lock = home.paths().approvals_lock();
    // Revoking a pending engine is refused before the lock file is created.
    let out = run(&home, &["revoke", TWIN_FPS[0]]).await;
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("use `nestwork deny`"),
        "{}",
        stderr(&out)
    );
    assert!(!lock.exists());
    // A real change does create it.
    let out = run(&home, &["deny", TWIN_FPS[0]]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(lock.exists());
}

/// Two real keys whose fingerprints share their first 8 characters
/// (`IT7EZ4DD`; found by a birthday search over SHA-256, ~2^20 keys).
const TWIN_KEYS: [&str; 2] = [
    "ed25519:TGVKCPTS5OHXU7TDMW2QGMJDLDRSGJ5QQKCKVYKE2KVSSI6XQQEA",
    "ed25519:6HOVAX3NYCXHRBVTIOO7QITUHEN7T3LJNLCVRZJP4CE43KNC6OQQ",
];
const TWIN_FPS: [&str; 2] = [
    "nest:IT7E-Z4DD-6UO2-SSAK-6HE7",
    "nest:IT7E-Z4DD-FYPP-FBS3-SH2D",
];

/// Write an approvals file with both twin keys pending (0600 in a 0700 home).
fn write_twins(home: &Path) {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(home)
        .unwrap();
    let mut text = String::new();
    for (i, k) in TWIN_KEYS.iter().enumerate() {
        text.push_str(&format!(
            "[[pending]]\nkey = \"{k}\"\nname = \"twin{i}\"\nendpoint_id = \"\"\nfirst_seen = 1\nlast_seen = 1\n\n"
        ));
    }
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(home.join("approvals.toml"))
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approve_ambiguous_prefix_lists_candidates_by_full_fingerprint() {
    let home = TempHome::new().unwrap();
    write_twins(home.paths().home());
    let check = |out: Output| {
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        let err = stderr(&out);
        assert!(err.contains("matches 2 engines"), "{err}");
        for fp in TWIN_FPS {
            assert!(err.contains(fp), "{fp} missing: {err}");
        }
        assert!(
            !err.contains("twin"),
            "claimed names are not candidates: {err}"
        );
    };
    // Engine down: answered from the file.
    check(run(&home, &["approve", "nest:IT7E-Z4DD"]).await);
    // Engine up: the same answer over the control socket.
    let child = start_daemon(&home).await;
    check(run(&home, &["approve", "it7ez4dd"]).await);
    // A longer prefix picks one; it is shown and confirmed before approval.
    let out = run_with_input(&home, &["approve", "nest:IT7E-Z4DD-F"], "y\n").await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stdout(&out).contains(&format!("fingerprint:  {}", TWIN_FPS[1])),
        "{}",
        stdout(&out)
    );
    assert!(stdout(&out).contains(&format!("Approved {}", TWIN_FPS[1])));
    signal(&child, "-INT");
    assert_eq!(wait_exit(child).await.status.code(), Some(0));
}

#[tokio::test]
async fn approve_yes_with_a_prefix_is_a_usage_error() {
    let home = TempHome::new().unwrap();
    write_twins(home.paths().home());
    let before = std::fs::read(home.paths().approvals()).unwrap();
    for prefix in ["nest:IT7E-Z4DD-6UO2", "it7ez4dd6uo2ssak6he"] {
        let out = run(&home, &["approve", "--yes", prefix]).await;
        assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
        assert!(
            stderr(&out).contains("full fingerprint"),
            "{}",
            stderr(&out)
        );
    }
    assert_eq!(std::fs::read(home.paths().approvals()).unwrap(), before);
    // The full fingerprint, any case and without dashes, is accepted.
    let full = TWIN_FPS[0].to_lowercase().replace('-', "");
    let out = run(&home, &["approve", "--yes", &full]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains(&format!("Approved {}", TWIN_FPS[0])));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approve_shows_what_it_approves_and_asks_first() {
    let home = TempHome::new().unwrap();
    write_twins(home.paths().home());
    // No answer (stdin empty) is "no": nothing changes.
    let out = run(&home, &["approve", TWIN_FPS[0]]).await;
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains(&format!("fingerprint:  {}", TWIN_FPS[0])),
        "{text}"
    );
    assert!(text.contains("claimed name: \"twin0\""), "{text}");
    assert!(text.contains("not verified"), "{text}");
    assert!(
        text.contains("first seen:   1970-01-01 00:00 UTC"),
        "{text}"
    );
    assert!(text.contains("[y/N]"), "{text}");
    assert!(text.contains("Not approved"), "{text}");
    let out = run(&home, &["machines"]).await;
    assert!(
        stdout(&out).contains("No approved machines"),
        "{}",
        stdout(&out)
    );
    // "n" is no.
    let out = run_with_input(&home, &["approve", TWIN_FPS[0]], "n\n").await;
    assert_eq!(out.status.code(), Some(1));
    // "y" approves exactly the engine shown.
    let out = run_with_input(&home, &["approve", TWIN_FPS[0]], "y\n").await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let out = run(&home, &["machines"]).await;
    let text = stdout(&out);
    assert!(text.contains(TWIN_FPS[0]), "{text}");
    assert!(!text.contains(TWIN_FPS[1]), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn approve_while_engine_down_then_running_engine_accepts() {
    let two = TwoEngines::start().await;
    let a_fp = two.a.fingerprint();
    assert!(two.a.dial(&two.b).await.is_err(), "not approved yet");
    let TwoEngines { a, b } = two;
    let b_home = b.stop().await;

    // CLI with b's engine down: pending, then approve by 8-char prefix.
    let out = run(&b_home, &["pending"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains(&a_fp), "{}", stdout(&out));
    assert!(
        stderr(&out).contains("engine not running"),
        "{}",
        stderr(&out)
    );
    let prefix = &a_fp[..14];
    let out = run_with_input(&b_home, &["approve", prefix], "y\n").await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stdout(&out).contains(&format!("Approved {a_fp}")),
        "{}",
        stdout(&out)
    );

    // b starts again and lets a in.
    let b = TestEngine::start_with(b_home, "b", |_| {}).await.unwrap();
    a.dial(&b).await.unwrap().ping().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pending_approve_machines_revoke_deny_through_running_engine() {
    let two = TwoEngines::start().await;
    let c = TestEngine::start("c").await.unwrap();
    let (a, b) = (&two.a, &two.b);
    assert!(a.dial(b).await.is_err());
    assert!(c.dial(b).await.is_err());
    let home = b.home();

    let out = run(home, &["pending"]).await;
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(!stderr(&out).contains("engine not running"));
    assert!(
        text.contains(&a.fingerprint()) && text.contains(&c.fingerprint()),
        "{text}"
    );
    assert!(
        text.contains("CLAIMED NAME") && text.contains("\"a\""),
        "{text}"
    );

    let out = run(
        home,
        &["approve", "--yes", "--name", "laptop", &a.fingerprint()],
    )
    .await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    a.dial(b).await.unwrap().ping().await.unwrap();
    let out = run(home, &["machines"]).await;
    assert!(stdout(&out).contains("\"laptop\""), "{}", stdout(&out));
    // Approving again with another name does not rename, and says so.
    let out = run(
        home,
        &["approve", "--yes", "--name", "desk", &a.fingerprint()],
    )
    .await;
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("name was not changed"),
        "{}",
        stdout(&out)
    );
    assert!(stdout(&run(home, &["machines"]).await).contains("\"laptop\""));

    let out = run(home, &["deny", &c.fingerprint()]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(c.dial(b).await.is_err());
    let out = run(home, &["pending"]).await;
    assert!(
        stdout(&out).contains("No engines are waiting"),
        "{}",
        stdout(&out)
    );

    let out = run(home, &["revoke", &a.fingerprint()]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(a.dial(b).await.is_err());
    // Wrong list: revoking a denied engine is an error.
    let out = run(home, &["revoke", &c.fingerprint()]).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("already denied"), "{}", stderr(&out));
}
