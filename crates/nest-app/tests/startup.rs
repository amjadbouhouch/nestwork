//! The app binary (`nestwork-app`; `Nestwork` inside the .app) before Tauri starts: options, no startup work, and the
//! single-instance lock. None of these paths open a window or need a display.
#![cfg(target_os = "macos")]

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use nest_core::Paths;
use nest_core::control::server::AppLock;

const BIN: &str = env!("CARGO_BIN_EXE_nestwork-app");

/// Run the binary with its own HOME and NEST_HOME (env set on the child only).
/// Fails the test instead of hanging if it is still running after 20 s
/// (e.g. it got past the lock and started the event loop).
fn run(home: &Path, args: &[&str]) -> Output {
    let mut child = Command::new(BIN)
        .args(args)
        .env("HOME", home.join("user"))
        .env("NEST_HOME", home.join("nest"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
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
fn engine_flag_is_reserved_exit_2_and_touches_no_files() {
    let t = tmp();
    let out = run(t.path(), &["--engine"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("not yet implemented"));
    assert_eq!(entries(t.path()), 0);
}

#[test]
fn unknown_argument_is_a_usage_error() {
    let t = tmp();
    let out = run(t.path(), &["--bogus"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("unexpected argument"));
    assert_eq!(entries(t.path()), 0);
}

#[test]
fn second_instance_exits_0_while_the_lock_is_held() {
    let t = tmp();
    let paths = Paths::at(t.path().join("nest")).unwrap();
    let _first = AppLock::try_acquire(&paths).unwrap().expect("lock");
    let out = run(t.path(), &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("already running"));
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
