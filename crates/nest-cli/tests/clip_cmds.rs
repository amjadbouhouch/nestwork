//! `nestwork clip` as a real binary (slice S8): with no engine (saved
//! setting, exit 3) and against an in-process engine whose clipboard is a
//! `MemoryClipboard`. Moving text between engines is tested in
//! nest-core/tests/clip.rs. No Rayfish, no network, no real clipboard.

use std::process::{Output, Stdio};
use std::time::Duration;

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

    // Rayfish is down for this engine: push fails with its message, exit 1.
    let out = run(home, &["clip", "push", "desktop"]).await;
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("clipboard"),
        "{}",
        text(&out.stderr)
    );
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
