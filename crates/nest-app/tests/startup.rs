//! The app binary (`nestwork-app`; `Nestwork` inside the .app) before Tauri starts: options, no startup work, the
//! single-instance lock, and `--engine` (the engine LaunchAgent, S-M4). None of these paths open a window or need a
//! display; none needs a Rayfish daemon (NEST_RAY_SOCKET points at nothing, as the CLI daemon tests do).
#![cfg(target_os = "macos")]

use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use nest_core::Paths;
use nest_core::config::NEST_RAY_SOCKET_ENV;
use nest_core::control::server::{AppLock, InstanceLock, prepare_run_dir};

const BIN: &str = env!("CARGO_BIN_EXE_nestwork-app");

/// The binary with its own HOME, NEST_HOME and a Rayfish socket path nothing
/// listens on (env set on the child only).
fn command(home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .env("HOME", home.join("user"))
        .env("NEST_HOME", home.join("nest"))
        .env(NEST_RAY_SOCKET_ENV, home.join("no-rayfish.sock"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// Run the binary (see [`command`]). Fails the test instead of hanging if it
/// is still running after 20 s (e.g. it got past the lock and started the
/// event loop).
fn run(home: &Path, args: &[&str]) -> Output {
    wait(command(home, args).spawn().unwrap(), args)
}

fn wait(mut child: Child, args: &[&str]) -> Output {
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("Nestwork {args:?} did not exit within 20 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

fn tmp() -> tempfile::TempDir {
    tempfile::Builder::new().prefix("nw").tempdir().unwrap()
}

fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn help_and_version_print_and_touch_no_files() {
    let t = tmp();
    let help = run(t.path(), &["--help"]);
    assert!(help.status.success(), "{help:?}");
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: Nestwork"));
    let version = run(t.path(), &["--version"]);
    assert!(version.status.success(), "{version:?}");
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        format!("Nestwork {}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(entries(t.path()), 0, "startup created files");
}

#[test]
fn unknown_argument_is_a_usage_error() {
    let t = tmp();
    let out = run(t.path(), &["--bogus"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("unexpected argument"));
    assert_eq!(entries(t.path()), 0);
}

/// A second start exits 0 while another app holds the lock. By hand it
/// first asks that app to open its window (M-R3); a login start (the app
/// agent's `--autostart`, or an agent from before M-R3, seen by launchd's
/// job name) asks nothing.
#[test]
fn second_instance_exits_0_while_the_lock_is_held() {
    let t = tmp();
    let paths = Paths::at(t.path().join("nest")).unwrap();
    let first = AppLock::try_acquire(&paths).unwrap().expect("lock");
    let by_hand = wait(
        command(t.path(), &[])
            .env_remove("XPC_SERVICE_NAME")
            .spawn()
            .unwrap(),
        &[],
    );
    assert_eq!(by_hand.status.code(), Some(0), "{by_hand:?}");
    assert!(stderr(&by_hand).contains("already running"), "{by_hand:?}");
    assert!(first.take_open_request().unwrap(), "no open request");

    for (args, job) in [
        (&["--autostart"][..], None),
        (&[][..], Some("app.nestwork.Nestwork.app")),
    ] {
        let mut cmd = command(t.path(), args);
        cmd.env_remove("XPC_SERVICE_NAME");
        if let Some(job) = job {
            cmd.env("XPC_SERVICE_NAME", job);
        }
        let out = wait(cmd.spawn().unwrap(), args);
        assert_eq!(out.status.code(), Some(0), "{args:?} {job:?}: {out:?}");
        assert!(stderr(&out).contains("already running"), "{out:?}");
        assert!(
            !paths.app_open_request().exists(),
            "{args:?} {job:?}: a login start asked for a window"
        );
    }
}

#[test]
fn unusable_home_fails_with_exit_1_before_any_window() {
    let t = tmp();
    // NEST_HOME is a symlink: refused like every secret dir.
    std::fs::create_dir(t.path().join("real")).unwrap();
    std::os::unix::fs::symlink(t.path().join("real"), t.path().join("nest")).unwrap();
    let out = run(t.path(), &[]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("symlink"),
        "{out:?}"
    );
    assert_eq!(entries(&t.path().join("real")), 0);
}

#[test]
fn app_binary_name_does_not_collide_with_the_cli_on_apfs() {
    // Default APFS is case-insensitive: a bin named `Nestwork` would be the
    // same file as nest-cli's `nestwork` in target/debug.
    let name = Path::new(BIN).file_name().unwrap().to_str().unwrap();
    assert!(!name.eq_ignore_ascii_case("nestwork"), "{name}");
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn kill(child: &Child, sig: &str) {
    let st = Command::new("kill")
        .args([sig, &child.id().to_string()])
        .status()
        .unwrap();
    assert!(st.success());
}

/// Start `--engine` and wait until its control socket accepts a connection.
fn start_engine(t: &Path) -> Child {
    let mut child = command(t, &["--engine"]).spawn().unwrap();
    let control = Paths::at(t.join("nest")).unwrap().control_socket();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if UnixStream::connect(&control).is_ok() {
            return child;
        }
        if child.try_wait().unwrap().is_some() {
            panic!("engine exited early: {:?}", child.wait_with_output());
        }
        assert!(Instant::now() < deadline, "engine never became ready");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn engine_stops_cleanly_on_sigterm_and_sigint_and_removes_sockets() {
    let t = tmp();
    let p = Paths::at(t.path().join("nest")).unwrap();
    for sig in ["-TERM", "-INT"] {
        let child = start_engine(t.path());
        assert!(p.control_socket().exists() && p.link_socket().exists());
        kill(&child, sig);
        let out = wait(child, &["--engine"]);
        assert_eq!(out.status.code(), Some(0), "{sig}: {}", stderr(&out));
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("Nestwork engine stopped."),
            "{out:?}"
        );
        assert!(
            !p.control_socket().exists(),
            "{sig}: control.sock left behind"
        );
        assert!(!p.link_socket().exists(), "{sig}: link.sock left behind");
    }
    // No app lock, no Tauri: the engine mode never took the app lock.
    assert!(!p.app_lock().exists());
}

#[test]
fn engine_exits_0_when_another_engine_holds_the_lock() {
    // As with a terminal `nestwork daemon` running: launchd must not respawn
    // the agent (KeepAlive {SuccessfulExit=false}).
    let t = tmp();
    let p = Paths::at(t.path().join("nest")).unwrap();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(p.home())
        .unwrap();
    prepare_run_dir(&p.run_dir(), own_uid(&p)).unwrap();
    let _held = InstanceLock::acquire(&p).unwrap();
    let out = run(t.path(), &["--engine"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let err = stderr(&out);
    assert!(err.contains("already running"), "{err}");
    assert_eq!(err.lines().count(), 1, "one line: {err}");
    assert!(!p.control_socket().exists());
}

#[test]
fn engine_with_an_unusable_home_exits_1() {
    let t = tmp();
    std::fs::create_dir(t.path().join("real")).unwrap();
    std::os::unix::fs::symlink(t.path().join("real"), t.path().join("nest")).unwrap();
    let out = run(t.path(), &["--engine"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(stderr(&out).contains("symlink"), "{out:?}");
    assert_eq!(entries(&t.path().join("real")), 0);
}

/// Our uid, read from the home we just created.
fn own_uid(p: &Paths) -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p.home()).unwrap().uid()
}
