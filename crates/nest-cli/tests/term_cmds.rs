//! `nestwork exec` and `nestwork shell` as a real binary (slice S7): the fake
//! Rayfish daemon answers `Status` and `FirewallSshShow`, the testkit SSH
//! server on `::1` runs the commands. stdin is never a terminal here; the
//! PTY path is covered in nest-core/tests/term.rs with a fake terminal.

use std::fs;
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_testkit::fake_ray::{
    FakeRay, FakeStatus, Kind, RayMessage, RayPeerState, RayRole, Reply, endpoint_hex, network,
    peer,
};
use nest_testkit::homes::TempHome;
use nest_testkit::ssh_server::TestSshServer;
use tokio::io::AsyncWriteExt;

const USER: &str = "alice";
/// A hostile self-chosen name: it must never reach our messages raw.
const EVIL_NAME: &str = "desk\x1b]0;pwn\x07\u{202E}top";

/// Rayfish `FirewallSshState` (rf:src/daemon/mesh/firewall.rs:885-889) with this port.
fn ssh_state(port: u16) -> Reply {
    Reply::with(move || RayMessage::FirewallSshState {
        enabled: true,
        port,
        networks: Vec::new(),
    })
}

/// Self = seed 1; "desktop" (seed 2) and a hostile name (seed 3), both at `ip`.
fn roster(ip: Ipv6Addr) -> FakeStatus {
    let mut desktop = peer(2, Some("desktop"), RayPeerState::Active);
    desktop.ipv6 = ip;
    let mut evil = peer(3, Some(EVIL_NAME), RayPeerState::Active);
    evil.ipv6 = ip;
    FakeStatus::new(1).network(network("home", RayRole::Member, vec![desktop, evil]))
}

struct Env {
    _tree: TempHome,
    home_dir: PathBuf,
    nest: TempHome,
    srv: TestSshServer,
    ray: FakeRay,
}

async fn env() -> Env {
    let tree = TempHome::new().unwrap();
    let home_dir = fs::canonicalize(tree.root()).unwrap().join("home");
    fs::create_dir(&home_dir).unwrap();
    let srv = TestSshServer::builder()
        .allow_user(USER)
        .home_dir(&home_dir)
        .start()
        .await
        .unwrap();
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(roster(Ipv6Addr::LOCALHOST)));
    ray.on(
        Kind::of(&RayMessage::FirewallSshShow),
        ssh_state(srv.port()),
    );
    Env {
        _tree: tree,
        home_dir,
        nest: TempHome::new().unwrap(),
        srv,
        ray,
    }
}

fn command(socket: &Path, nest: &TempHome, args: &[&str]) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_nestwork"));
    cmd.args(args)
        .env("HOME", nest.root())
        .env(NEST_HOME_ENV, nest.paths().home())
        .env(NEST_RAY_SOCKET_ENV, socket)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

impl Env {
    /// `nestwork <args>` as alice, stdin from `/dev/null`.
    async fn run(&self, args: &[&str]) -> Output {
        self.run_with_stdin(args, None).await
    }

    async fn run_with_stdin(&self, args: &[&str], input: Option<&[u8]>) -> Output {
        // `--user` goes before the peer: after it, it would be the command's.
        let mut argv = vec![args[0], "--user", USER];
        argv.extend(&args[1..]);
        let mut cmd = command(self.ray.socket(), &self.nest, &argv);
        if input.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn().expect("run nestwork");
        if let Some(bytes) = input {
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(bytes).await.unwrap();
            drop(stdin);
        }
        tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
            .await
            .expect("nestwork did not finish")
            .unwrap()
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[tokio::test]
async fn exec_exit_codes_pass_through() {
    let e = env().await;
    for (cmd, code) in [("exit 0", 0), ("exit 1", 1), ("exit 42", 42)] {
        let out = e.run(&["exec", "desktop", "--", "sh", "-c", cmd]).await;
        assert_eq!(
            out.status.code(),
            Some(code),
            "{cmd}: {}",
            text(&out.stderr)
        );
    }
    let out = e.run(&["exec", "desktop", "false"]).await;
    assert_eq!(out.status.code(), Some(1));
}

#[tokio::test]
async fn exec_keeps_stderr_separate() {
    let e = env().await;
    let out = e
        .run(&[
            "exec",
            "desktop",
            "--",
            "sh",
            "-c",
            "echo out; echo err >&2",
        ])
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(out.stdout, b"out\n");
    assert!(text(&out.stderr).contains("err\n"), "{}", text(&out.stderr));
    assert!(!text(&out.stdout).contains("err"));
}

#[tokio::test]
async fn exec_10_mib_output_is_intact() {
    let e = env().await;
    let mut data = Vec::with_capacity(10 << 20);
    let mut x: u32 = 0x1234_5678;
    while data.len() < 10 << 20 {
        // xorshift: every byte value, incl. 0x00 and invalid UTF-8.
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        data.extend_from_slice(&x.to_le_bytes());
    }
    fs::write(e.home_dir.join("big.bin"), &data).unwrap();
    let out = e.run(&["exec", "desktop", "--", "cat", "big.bin"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(out.stdout.len(), data.len());
    assert!(out.stdout == data, "10 MiB output differs");
}

#[tokio::test]
async fn exec_hostile_arguments_reach_the_program_unchanged() {
    let e = env().await;
    fs::write(e.home_dir.join("a b"), b"").unwrap();
    let hostile = [
        "a b",
        "$(touch pwned1)",
        "`touch pwned2`",
        "'; touch pwned3; '",
        "\"; touch pwned4; \"",
        "it's",
        "\\",
        "*",
        "~",
        "$HOME",
        "line1\nline2",
        "-n",
        "",
        "!!",
        "&& touch pwned5",
        "\x01\x1b[2J",
    ];
    // printf repeats its format for each argument: one NUL-terminated record each.
    let mut args = vec!["exec", "desktop", "--", "printf", "%s\\0"];
    args.extend(hostile);
    let out = e.run(&args).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let got: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
    let want: Vec<&[u8]> = hostile
        .iter()
        .map(|s| s.as_bytes())
        .chain([&b""[..]])
        .collect();
    assert_eq!(got, want);
    for n in 1..=5 {
        assert!(!e.home_dir.join(format!("pwned{n}")).exists(), "pwned{n}");
    }
    // The README example: `ls "a b" '$(x)'` gets exactly two arguments.
    let out = e.run(&["exec", "desktop", "--", "ls", "a b", "$(x)"]).await;
    assert_eq!(text(&out.stdout), "a b\n");
    assert_ne!(
        out.status.code(),
        Some(0),
        "`$(x)` is a missing file, not expanded"
    );
    let rec = e.srv.recorded();
    assert_eq!(rec.exec_commands.last().unwrap(), r#"'ls' 'a b' '$(x)'"#);
}

#[tokio::test]
async fn exec_without_command_is_usage_error_exit_2() {
    let e = env().await;
    for args in [&["exec", "desktop"][..], &["exec", "desktop", "--"][..]] {
        let out = e.run(args).await;
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    assert_eq!(e.srv.recorded().connections, 0, "nothing was sent");
}

#[tokio::test]
async fn exec_forwards_stdin_with_eof_and_raw_bytes_both_ways() {
    let e = env().await;
    let bytes: Vec<u8> = (0..=255u8).chain(*b"\x00\xff\xfe\xc3\x28").collect();
    let out = e
        .run_with_stdin(&["exec", "desktop", "--", "cat"], Some(&bytes))
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(out.stdout, bytes, "cat ends only if EOF was forwarded");
    let out = e
        .run_with_stdin(&["exec", "desktop", "--", "wc", "-c"], Some(&bytes))
        .await;
    assert_eq!(text(&out.stdout).trim(), bytes.len().to_string());
}

#[tokio::test]
async fn exec_remote_signal_is_named_and_exits_128_plus_n() {
    let e = env().await;
    let out = e
        // `exec`: the remote shell itself dies (dash does not exec the last command).
        .run(&["exec", "desktop", "--", "exec", "sh", "-c", "kill -TERM $$"])
        .await;
    assert_eq!(out.status.code(), Some(143), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(err.contains("killed by signal SIGTERM (15)"), "{err}");
}

#[tokio::test]
async fn exec_peer_drop_exits_255_with_message_and_no_raw_peer_text() {
    let e = env().await;
    // Reach the hostile-named peer by its endpoint id; its name lands only in messages.
    let id = endpoint_hex(3);
    let child = command(
        e.ray.socket(),
        &e.nest,
        &["exec", "--user", USER, &id, "--", "sleep", "60"],
    )
    .spawn()
    .unwrap();
    let (_, seen) = e
        .srv
        .wait_for(Duration::from_secs(20), |r| !r.exec_commands.is_empty())
        .await;
    assert!(seen, "command never started");
    e.srv.drop_connections();
    let out = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .expect("nestwork hung after the peer dropped")
        .unwrap();
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(255), "{err}");
    assert!(err.contains("lost"), "{err}");
    // S1 replaces control characters in hostnames with `?`; the label keeps the rest.
    assert!(
        err.contains("connection to \"desk?]0;pwn"),
        "sanitized label: {err}"
    );
    assert!(
        !err.contains('\x1b') && !err.contains('\x07') && !err.contains('\u{202E}'),
        "{err:?}"
    );
}

#[tokio::test]
async fn exec_user_not_allowed_is_ssh_auth_error() {
    let e = env().await;
    let out = command(
        e.ray.socket(),
        &e.nest,
        &["exec", "--user", "mallory", "desktop", "--", "true"],
    )
    .output()
    .await
    .unwrap();
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("ray ssh allow"), "{err}");
    assert!(err.contains("mallory"), "{err}");
    assert!(e.srv.recorded().exec_commands.is_empty());
}

#[tokio::test]
async fn shell_without_tty_falls_back_to_no_pty_with_warning() {
    let e = env().await;
    let out = e
        .run_with_stdin(&["shell", "desktop"], Some(b"echo hi\nexit 3\n"))
        .await;
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{err}");
    assert_eq!(text(&out.stdout), "hi\n");
    assert!(err.contains("stdin is not a terminal"), "{err}");
    assert!(err.contains("without a PTY"), "{err}");
    let rec = e.srv.recorded();
    assert!(rec.pty_requests.is_empty());
    assert_eq!(rec.shells, 1);
}

#[tokio::test]
async fn shell_exits_when_stdin_ends_without_waiting_for_more_input() {
    let e = env().await;
    // stdin at EOF at once: the remote shell reads EOF and exits 0.
    let out = e.run(&["shell", "desktop"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[tokio::test]
async fn exec_sigterm_ends_session_with_143() {
    let e = env().await;
    let child = command(
        e.ray.socket(),
        &e.nest,
        &["exec", "--user", USER, "desktop", "--", "sleep", "60"],
    )
    .spawn()
    .unwrap();
    let (_, seen) = e
        .srv
        .wait_for(Duration::from_secs(20), |r| !r.exec_commands.is_empty())
        .await;
    assert!(seen, "command never started");
    let pid = child.id().unwrap().to_string();
    let killed = tokio::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .await
        .unwrap();
    assert!(killed.success());
    let out = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .expect("nestwork ignored SIGTERM")
        .unwrap();
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(143), "{err}");
    assert!(err.contains("interrupted by SIGTERM"), "{err}");
}

#[tokio::test]
async fn exec_exits_without_waiting_for_stdin() {
    let e = env().await;
    let mut child = command(
        e.ray.socket(),
        &e.nest,
        &["exec", "--user", USER, "desktop", "--", "echo", "done"],
    )
    .stdin(Stdio::piped())
    .spawn()
    .unwrap();
    // Hold stdin open and silent: process exit must not wait on its read.
    let _stdin = child.stdin.take().unwrap();
    let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .expect("nestwork waited on stdin after the command ended")
        .unwrap();
    assert_eq!(status.code(), Some(0));
}
