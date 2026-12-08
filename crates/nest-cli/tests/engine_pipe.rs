//! `nestwork daemon` and the engine commands over the Windows control pipe,
//! as a real binary in temp homes. Slice X-W1 (Windows twin of the daemon
//! tests in `engine_cmds.rs`). No Rayfish, no network, no admin.
//!
//! A test cannot send Ctrl-C to a child console without FFI, so the daemon is
//! killed here (`TerminateProcess`): the "killed engine" case. The clean
//! Ctrl-C stop is a manual check.

#![cfg(windows)]

use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use nest_core::config::NEST_HOME_ENV;
use nest_core::control::ControlClient;
use nest_testkit::homes::TempHome;
use tokio::process::{Child, Command};

/// `nestwork <args>` for the home at `home`, stdin empty.
fn nestwork(home: &TempHome, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nestwork"));
    cmd.args(args)
        .env(NEST_HOME_ENV, home.paths().home())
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

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// Start `nestwork daemon` and wait until its pipe answers.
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

async fn kill(mut child: Child) {
    child.kill().await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .expect("killed daemon did not exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_serves_engine_status_and_pending_over_the_pipe() {
    let home = TempHome::new().unwrap();
    let daemon = start_daemon(&home).await;
    let fingerprint = ControlClient::new(home.paths())
        .status()
        .await
        .unwrap()
        .fingerprint;

    let out = run(&home, &["engine", "status"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("Engine:       running"), "{text}");
    assert!(text.contains(&fingerprint), "{text}");
    assert!(text.contains(r"Control:      \\.\pipe\nestwork-"), "{text}");
    assert!(
        text.contains("Link:         none (nest-link is not yet on Windows)"),
        "{text}"
    );

    let out = run(&home, &["pending"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("No engines are waiting for approval."),
        "{}",
        stdout(&out)
    );

    // A second daemon for the same home is refused; the first still answers.
    let out = run(&home, &["daemon"]).await;
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(stderr(&out).contains("already running"), "{}", stderr(&out));
    ControlClient::new(home.paths()).status().await.unwrap();
    kill(daemon).await;
}

/// A killed engine leaves `run/control.pipe` behind; its pipe died with it,
/// so the engine commands say "not running" (exit 3), and the next daemon
/// starts on a new pipe.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn killed_daemon_is_not_running_and_the_next_one_starts() {
    let home = TempHome::new().unwrap();
    let p = home.paths().clone();
    let daemon = start_daemon(&home).await;
    let first = ControlClient::new(&p)
        .status()
        .await
        .unwrap()
        .control_socket;
    kill(daemon).await;
    assert!(p.control_pipe().exists(), "a kill runs no cleanup");

    let out = run(&home, &["engine", "status"]).await;
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("not running"), "{err}");
    assert!(err.contains("nestwork daemon"), "{err}");
    // The approval commands fall back to the file, as with no engine at all.
    let out = run(&home, &["machines"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("engine not running; using the approvals file"),
        "{}",
        stderr(&out)
    );

    let daemon = start_daemon(&home).await;
    let out = run(&home, &["engine", "status"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let second = ControlClient::new(&p)
        .status()
        .await
        .unwrap()
        .control_socket;
    assert_ne!(first, second, "a new start picks a new pipe name");
    kill(daemon).await;
}
