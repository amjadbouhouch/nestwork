//! `nestwork clip` as a real binary (slice S8): with no engine (saved
//! setting, exit 3) and against an in-process engine whose clipboard is a
//! `MemoryClipboard`. Moving text between engines is tested in
//! nest-core/tests/clip.rs. No Rayfish, no network, no real clipboard.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// fake Rayfish, test SSH server, engines or Unix sockets.
#![cfg(unix)]

use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::Duration;

use nest_core::clip::{MemoryClipboard, concealed};
use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_testkit::homes::TempHome;
use nest_testkit::two_engines::TestEngine;
use tokio::process::Command;

async fn run(home: &TempHome, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nestwork"));
    cmd.args(args)
        .env("HOME", home.root().join("user home"))
        .env(NEST_HOME_ENV, home.paths().home())
        .env(NEST_RAY_SOCKET_ENV, home.root().join("no-rayfish.sock"))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .expect("nestwork hung")
        .expect("run nestwork")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[tokio::test]
async fn auto_setting_is_saved_when_no_engine_runs() {
    let home = TempHome::new().unwrap();
    let out = run(&home, &["clip", "status"]).await;
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("Auto sync:   off (saved)"));

    let out = run(&home, &["clip", "auto", "on"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("is on (saved"),
        "{}",
        text(&out.stdout)
    );
    // Warned where this OS has no concealed check (Linux), not on macOS.
    assert_eq!(
        text(&out.stderr).contains("passwords included"),
        !concealed::SUPPORTED,
        "{}",
        text(&out.stderr)
    );
    let out = run(&home, &["clip", "status"]).await;
    assert!(text(&out.stdout).contains("Auto sync:   on (saved)"));

    // The engine starts with the saved setting.
    let eng = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    assert!(eng.engine().clip_status().auto);
}

#[tokio::test]
async fn push_and_pull_need_the_engine() {
    let home = TempHome::new().unwrap();
    for args in [["clip", "push", "desktop"], ["clip", "pull", "desktop"]] {
        let out = run(&home, &args).await;
        assert_eq!(out.status.code(), Some(3), "{args:?}");
        assert!(
            text(&out.stderr).contains("nestwork daemon"),
            "{}",
            text(&out.stderr)
        );
    }
    // Nothing was created by failing.
    assert!(!home.paths().home().exists());
}

#[tokio::test]
async fn auto_and_status_go_through_the_running_engine() {
    let eng = TestEngine::start("a").await.unwrap();
    let home = eng.home();
    let out = run(home, &["clip", "auto", "on"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "Automatic clipboard sync is on.\n");
    assert!(eng.engine().clip_status().auto);

    let out = run(home, &["clip", "status"]).await;
    let s = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(s.contains("Auto sync:   on"), "{s}");
    assert!(s.contains("Clipboard:   memory"), "{s}");
    assert!(s.contains("Limit:       262144 bytes"), "{s}");
    assert!(s.contains("Sent:        0 (last: none)"), "{s}");

    let out = run(home, &["clip", "auto", "off"]).await;
    assert_eq!(out.status.code(), Some(0));
    assert!(!eng.engine().clip_status().auto);

    // No warning: this engine's clipboard tells password-manager copies apart.
    let out = run(home, &["clip", "auto", "on"]).await;
    assert!(
        !text(&out.stderr).contains("Warning"),
        "{}",
        text(&out.stderr)
    );
}

#[tokio::test]
async fn auto_on_warns_where_passwords_cannot_be_told_apart() {
    let eng = TestEngine::start_with(TempHome::new().unwrap(), "a", |cfg| {
        cfg.clip.clipboard = Arc::new(MemoryClipboard::new().without_concealed_check());
    })
    .await
    .unwrap();
    let out = run(eng.home(), &["clip", "auto", "on"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(err.contains("every copy, passwords included"), "{err}");
    assert!(err.contains("they can read this clipboard"), "{err}");
    let out = run(eng.home(), &["clip", "status"]).await;
    assert!(
        text(&out.stdout).contains("cannot tell password-manager copies apart"),
        "{}",
        text(&out.stdout)
    );
    // Turning it off does not warn.
    let out = run(eng.home(), &["clip", "auto", "off"]).await;
    assert!(text(&out.stderr).is_empty(), "{}", text(&out.stderr));
}

#[tokio::test]
async fn push_and_pull_exit_3_when_the_engine_cannot_reach_rayfish() {
    let clip = MemoryClipboard::new();
    let c = clip.clone();
    let eng = TestEngine::start_with(TempHome::new().unwrap(), "a", move |cfg| {
        cfg.clip.clipboard = Arc::new(c);
    })
    .await
    .unwrap();
    // Text to send, so push gets as far as looking the peer up in Rayfish.
    clip.copy("ready to go");
    for args in [["clip", "push", "desktop"], ["clip", "pull", "desktop"]] {
        let out = run(eng.home(), &args).await;
        let err = text(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{args:?}: {err}");
        assert!(err.contains("Rayfish is not running"), "{args:?}: {err}");
    }
    assert_eq!(eng.engine().clip_status().sent, 0);
}

#[tokio::test]
async fn bad_usage_exits_2() {
    let home = TempHome::new().unwrap();
    for args in [
        &["clip"][..],
        &["clip", "auto", "maybe"],
        &["clip", "push"],
        &["clip", "pull", "a", "b"],
    ] {
        let out = run(&home, args).await;
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
    assert!(!home.paths().home().exists());
}
