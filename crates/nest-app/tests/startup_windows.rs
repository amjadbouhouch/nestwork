//! The app binary on Windows (X-WA1) before Tauri starts: options, no
//! startup work, the single-instance lock, and `--engine` (what the tray app
//! starts). Windows twin of `startup.rs`. None of these paths open a window
//! or a tray icon; none reaches the real Rayfish service: `NEST_RAY_SOCKET`
//! names a test pipe nothing serves (a test build has nest-core's
//! `test-boundary`, so the override is honored).
//!
//! A test cannot send Ctrl-C to a child without a console, so an engine is
//! killed here (`TerminateProcess`), as the app's own engine is ended at
//! sign-out; the clean Ctrl-C stop is a manual check (docs/manual-tests.md).

#![cfg(windows)]

use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_core::control::client::ControlClient;
use nest_core::control::server::AppLock;
use nest_testkit::homes::TempHome;

const BIN: &str = env!("CARGO_BIN_EXE_nestwork-app");

/// The binary for `home`, with a Rayfish pipe nothing serves and its logs
/// (`%LOCALAPPDATA%\Nestwork\Logs`) inside `home`, never the user's (env set
/// on the child only; a relative `home` gives a relative `LOCALAPPDATA`,
/// which the app ignores).
fn command(home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .env(NEST_HOME_ENV, home)
        .env("LOCALAPPDATA", home.join("LocalAppData"))
        .env(
            NEST_RAY_SOCKET_ENV,
            format!(r"\\.\pipe\nestwork-test-no-rayfish-{}", std::process::id()),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn run(home: &Path, args: &[&str]) -> Output {
    wait(command(home, args).spawn().unwrap(), args)
}

/// Fails the test instead of hanging if the binary is still running after
/// 20 s (e.g. it got past the lock and started the event loop).
fn wait(mut child: Child, args: &[&str]) -> Output {
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("nestwork-app {args:?} did not exit within 20 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn engine_answers(home: &TempHome) -> bool {
    let client = ControlClient::new(home.paths());
    runtime().block_on(async {
        matches!(
            tokio::time::timeout(Duration::from_secs(3), client.status()).await,
            Ok(Ok(_))
        )
    })
}

/// Start `--engine` and wait until its control pipe answers.
fn start_engine(home: &TempHome) -> Child {
    let mut child = command(home.paths().home(), &["--engine"]).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if engine_answers(home) {
            return child;
        }
        if child.try_wait().unwrap().is_some() {
            panic!("engine exited early: {:?}", child.wait_with_output());
        }
        assert!(Instant::now() < deadline, "engine never became ready");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn kill(mut child: Child) -> Output {
    child.kill().unwrap();
    wait(child, &["--engine"])
}

#[test]
fn help_and_version_print_and_touch_no_files() {
    let t = TempHome::new().unwrap();
    let home = t.root().join("nest");
    let help = run(&home, &["--help"]);
    assert!(help.status.success(), "{help:?}");
    let text = stdout(&help);
    assert!(text.contains("Usage: nestwork-app"), "{text}");
    assert!(text.contains("--autostart"), "{text}");
    assert!(
        text.contains("quitting the app leaves\nthe engine running"),
        "{text}"
    );
    let version = run(&home, &["--version"]);
    assert!(version.status.success(), "{version:?}");
    assert_eq!(
        stdout(&version).trim(),
        format!("Nestwork {}", env!("CARGO_PKG_VERSION"))
    );
    assert!(!home.exists(), "startup created the home");
}

#[test]
fn unknown_or_extra_arguments_are_usage_errors() {
    let t = TempHome::new().unwrap();
    let home = t.root().join("nest");
    for args in [
        &["--bogus"][..],
        &["-psn_0_1"],
        &["--autostart", "--engine"],
    ] {
        let out = run(&home, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(stderr(&out).contains("Usage: nestwork-app"), "{out:?}");
    }
    assert!(!home.exists());
}

/// What the Run value starts at sign-in, and a second start of the app:
/// exit 0 at once while another app holds the lock, no tray. By hand it
/// first asks that app to open its window (M-R3); `--autostart` asks
/// nothing.
#[test]
fn second_instance_and_autostart_exit_0_while_the_lock_is_held() {
    let t = TempHome::new().unwrap();
    let first = AppLock::try_acquire(t.paths()).unwrap().expect("lock");
    for (args, asks) in [(&[][..], true), (&["--autostart"], false)] {
        let out = run(t.paths().home(), args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {out:?}");
        assert!(stderr(&out).contains("already running"), "{out:?}");
        assert_eq!(first.take_open_request().unwrap(), asks, "{args:?}");
    }
}

#[test]
fn unusable_home_fails_with_exit_1_before_any_window() {
    let t = TempHome::new().unwrap();
    // NEST_HOME must be absolute: refused before anything is created.
    for args in [&[][..], &["--engine"]] {
        let out = run(Path::new(r"relative\nest"), args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        assert!(stderr(&out).contains("absolute"), "{out:?}");
    }
    assert_eq!(entries(t.root()), 0);

    // The tray app has no console: the same line also goes to its log.
    let local = t.root().join("LocalAppData");
    let out = wait(
        command(Path::new(r"relative\nest"), &[])
            .env("LOCALAPPDATA", &local)
            .spawn()
            .unwrap(),
        &[],
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let log = std::fs::read_to_string(local.join(r"Nestwork\Logs\app.log")).unwrap();
    assert!(
        log.starts_with("Nestwork: ") && log.contains("absolute"),
        "{log:?}"
    );
}

/// The engine the app starts: it serves its pipe; killed (as at sign-out),
/// the next `--engine` starts on a new pipe, which is what the app does
/// when the engine stops answering.
#[test]
fn engine_serves_its_pipe_and_a_killed_engine_can_be_started_again() {
    let t = TempHome::new().unwrap();
    let p = t.paths().clone();
    let engine = start_engine(&t);
    assert!(p.control_pipe().exists());
    let first = std::fs::read(p.control_pipe()).unwrap();
    // No app lock: the engine mode never takes it.
    assert!(!p.app_lock().exists());
    kill(engine);
    assert!(!engine_answers(&t), "killed engine still answers");

    let engine = start_engine(&t);
    assert_ne!(
        std::fs::read(p.control_pipe()).unwrap(),
        first,
        "a new pipe record"
    );
    let out = kill(engine);
    assert!(
        stdout(&out).contains("Nestwork engine running (fingerprint "),
        "{out:?}"
    );
    assert!(
        stdout(&out).contains(r"control \\.\pipe\nestwork-"),
        "{out:?}"
    );
}

/// A second engine for one home (the app started one while another runs,
/// e.g. a terminal `nestwork daemon`): one line, exit 0, and the first
/// still answers. The app reads exit 0 as "another engine holds the lock"
/// (`nest_ui::agents::windows::start_failure`).
#[test]
fn engine_exits_0_when_another_engine_holds_the_lock() {
    let t = TempHome::new().unwrap();
    let engine = start_engine(&t);
    let out = run(t.paths().home(), &["--engine"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let err = stderr(&out);
    assert!(err.contains("already running"), "{err}");
    assert_eq!(err.lines().count(), 1, "one line: {err}");
    assert!(engine_answers(&t), "the first engine still answers");
    kill(engine);
}

#[test]
fn app_binary_is_named_for_the_run_value() {
    // The Run value names `nestwork-app.exe` (nest_ui::agents::windows).
    let name = Path::new(BIN).file_name().unwrap().to_str().unwrap();
    assert_eq!(name, nest_ui::agents::windows::APP_EXE_NAME);
}
