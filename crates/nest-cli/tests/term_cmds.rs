//! `nestwork exec` and `nestwork shell` as a real binary (slice S7): the fake
//! Rayfish daemon answers `Status` and `FirewallSshShow`, the testkit SSH
//! server on `::1` runs the commands. stdin is never a terminal here; the
//! PTY path is covered in nest-core/tests/term.rs with a fake terminal.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// fake Rayfish, test SSH server, engines or Unix sockets.
#![cfg(unix)]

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
use nest_testkit::ssh_server::{
    TestSshServer, TestSshServerBuilder, process_running, process_state,
};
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
    env_with(TestSshServer::builder()).await
}

async fn env_with(builder: TestSshServerBuilder) -> Env {
    let tree = TempHome::new().unwrap();
    let home_dir = fs::canonicalize(tree.root()).unwrap().join("home");
    fs::create_dir(&home_dir).unwrap();
    let srv = builder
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

/// Arguments that would run something, expand, or end a quote if quoted wrong.
const HOSTILE: &[&str] = &[
    "a b",
    "$(touch pwned1)",
    "`touch pwned2`",
    "'; touch pwned3; '",
    "\"; touch pwned4; \"",
    "it's",
    "\\",
    "a\\",
    "\\'; touch pwned6 #",
    "\\\\'\\",
    "*",
    "~",
    "$HOME",
    "-n",
    "",
    "&& touch pwned5",
    "\x01\x1b[2J",
    // csh/tcsh history: `!#` is "the line so far" even inside single quotes.
    "!#",
    "a!!b",
    "!",
    "x!",
    "!-2",
    "!$",
    "\\!",
    "';touch pwned1;'!#",
];

/// Run `printf '%s\0' <args>` on the peer and check each argument arrived as
/// one NUL-terminated record, unchanged, and nothing ran.
async fn assert_args_arrive(e: &Env, args: &[&str]) {
    let mut argv = vec!["exec", "desktop", "--", "printf", "%s\\0"];
    argv.extend(args);
    let out = e.run(&argv).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let got: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
    let want: Vec<&[u8]> = args
        .iter()
        .map(|s| s.as_bytes())
        .chain([&b""[..]])
        .collect();
    assert_eq!(got, want);
    for n in 1..=6 {
        assert!(!e.home_dir.join(format!("pwned{n}")).exists(), "pwned{n}");
    }
}

#[tokio::test]
async fn exec_hostile_arguments_reach_the_program_unchanged() {
    let e = env().await;
    fs::write(e.home_dir.join("a b"), b"").unwrap();
    assert_args_arrive(&e, HOSTILE).await;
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

/// The test server runs exec commands as `<shell> -c`, like Rayfish with the
/// login shell from passwd (rf:src/ssh/session_env.rs:100-103).
async fn hostile_args_under(shell: &str) {
    if !Path::new(shell).is_file() {
        // The Linux proof image installs tcsh and fish and sets
        // NW_REQUIRE_FISH=1: there a missing shell is a failure.
        assert!(
            std::env::var_os("NW_REQUIRE_FISH").is_none(),
            "{shell} is not installed"
        );
        println!("{shell}: skipped, not installed");
        return;
    }
    let e = env_with(TestSshServer::builder().login_shell(shell)).await;
    assert_args_arrive(&e, HOSTILE).await;
    assert_newlines_refused(&e).await;
    println!(
        "{}: ran",
        Path::new(shell).file_name().unwrap().to_string_lossy()
    );
}

/// The csh line-by-line injection: line 2 of the `-c` text is balanced and
/// would run. Refused before anything is dialed.
async fn assert_newlines_refused(e: &Env) {
    let before = e.srv.recorded().connections;
    for argv in [
        &[
            "exec",
            "desktop",
            "--",
            "printf",
            "x\n; touch pwned1; echo ",
            "\ny",
        ][..],
        &["exec", "desktop", "--", "printf", "%s", "a\rb"][..],
    ] {
        let out = e.run(argv).await;
        let err = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{err}");
        assert!(
            err.contains("newline or carriage return") && err.contains("script"),
            "{err}"
        );
    }
    assert_eq!(e.srv.recorded().connections, before, "nothing dialed");
    assert!(!e.home_dir.join("pwned1").exists());
}

#[tokio::test]
async fn exec_newline_in_an_argument_is_refused_with_exit_2() {
    let e = env().await;
    assert_newlines_refused(&e).await;
}

#[tokio::test]
async fn exec_hostile_arguments_under_tcsh() {
    hostile_args_under("/bin/tcsh").await;
}

#[tokio::test]
async fn exec_hostile_arguments_under_fish() {
    for fish in [
        "/usr/bin/fish",
        "/usr/local/bin/fish",
        "/opt/homebrew/bin/fish",
    ] {
        if Path::new(fish).is_file() {
            return hostile_args_under(fish).await;
        }
    }
    // The Linux proof image installs fish; NW_REQUIRE_FISH=1 makes a missing
    // fish a failure instead of a skip.
    assert!(
        std::env::var_os("NW_REQUIRE_FISH").is_none(),
        "fish is not installed"
    );
    println!("fish: skipped, not installed");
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
    assert_eq!(out.status.code(), Some(255), "{err}");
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
        &[
            "exec", "--user", USER, "desktop", "--", "exec", "sh", "-c", SLEEPER,
        ],
    )
    .spawn()
    .unwrap();
    let remote = remote_pid(&e.home_dir).await;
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
    assert_gone(remote).await;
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

/// Writes its pid to `pid` in the remote home, then sleeps as that process.
const SLEEPER: &str = "echo $$ > pid; exec sleep 60";

async fn remote_pid(dir: &Path) -> u32 {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(t) = fs::read_to_string(dir.join("pid"))
            && let Ok(pid) = t.trim().parse()
        {
            return pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "remote command never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn assert_gone(pid: u32) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if !process_running(pid) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "remote process {pid} still runs"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---- failures after argument parsing exit 255 (OpenSSH convention) ----

#[tokio::test]
async fn exec_connect_failure_exits_255() {
    let e = env().await;
    e.srv.stop();
    let out = e.run(&["exec", "desktop", "--", "true"]).await;
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(255), "{err}");
    assert!(
        err.contains("offline or unreachable") || err.contains("desktop"),
        "{err}"
    );
    let out = e.run_with_stdin(&["shell", "desktop"], Some(b"")).await;
    assert_eq!(out.status.code(), Some(255), "{}", text(&out.stderr));
}

#[tokio::test]
async fn exec_rayfish_not_running_exits_255() {
    let e = env().await;
    let nest = TempHome::new().unwrap();
    let missing = nest.root().join("no-daemon.sock");
    for sub in [
        &["exec", "--user", USER, "desktop", "--", "true"][..],
        &["shell", "desktop"][..],
    ] {
        let out = command(&missing, &nest, sub).output().await.unwrap();
        assert_eq!(
            out.status.code(),
            Some(255),
            "{sub:?}: {}",
            text(&out.stderr)
        );
    }
    assert_eq!(e.srv.recorded().connections, 0);
}

#[tokio::test]
async fn exec_timeout_exits_255_and_hangs_up_the_remote_process() {
    let e = env().await;
    let started = std::time::Instant::now();
    let out = e
        .run(&[
            "exec",
            "desktop",
            "--timeout",
            "1",
            "--",
            "exec",
            "sh",
            "-c",
            SLEEPER,
        ])
        .await;
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(255), "{err}");
    assert!(err.contains("timed out"), "{err}");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    assert_gone(remote_pid(&e.home_dir).await).await;
}

#[tokio::test]
async fn exec_usage_errors_exit_2() {
    let e = env().await;
    for args in [
        &["exec", "desktop"][..],
        &["exec", "--timeout", "0", "desktop", "--", "true"][..],
        &["shell"][..],
    ] {
        let out = command(e.ray.socket(), &e.nest, args)
            .output()
            .await
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
}

#[tokio::test]
async fn exec_message_to_a_closed_stderr_keeps_the_exit_code() {
    let e = env().await;
    let mut child = command(
        e.ray.socket(),
        &e.nest,
        &[
            "exec",
            "--user",
            USER,
            "desktop",
            "--",
            "exec",
            "sh",
            "-c",
            "kill -TERM $$",
        ],
    )
    .spawn()
    .unwrap();
    // Nobody reads stderr: the "killed by signal" line hits EPIPE.
    drop(child.stderr.take());
    let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.code(), Some(143));
}

#[tokio::test]
async fn exec_timeout_ends_even_when_stdout_is_never_read() {
    // `nestwork exec --timeout 2 p -- yes | sleep 3600`: stdout fills up and
    // its write blocks; the deadline must still end the process.
    let e = env().await;
    let mut child = command(
        e.ray.socket(),
        &e.nest,
        &[
            "exec",
            "--user",
            USER,
            "--timeout",
            "2",
            "desktop",
            "--",
            "yes",
        ],
    )
    .spawn()
    .unwrap();
    let _stdout_never_read = child.stdout.take().unwrap();
    let started = std::time::Instant::now();
    let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .expect("nestwork hung on a blocked stdout")
        .unwrap();
    assert_eq!(status.code(), Some(255));
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
}

// ---- local signals ----

async fn send_signal(sig: &str, pid: u32) {
    let ok = tokio::process::Command::new("kill")
        .args([&format!("-{sig}"), &pid.to_string()])
        .status()
        .await
        .unwrap()
        .success();
    assert!(ok, "kill -{sig} {pid}");
}

#[tokio::test]
async fn exec_sigquit_ends_session_with_131() {
    let e = env().await;
    let child = command(
        e.ray.socket(),
        &e.nest,
        &[
            "exec", "--user", USER, "desktop", "--", "exec", "sh", "-c", SLEEPER,
        ],
    )
    .spawn()
    .unwrap();
    let remote = remote_pid(&e.home_dir).await;
    send_signal("QUIT", child.id().unwrap()).await;
    let out = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .expect("nestwork ignored SIGQUIT")
        .unwrap();
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(131), "{err}");
    assert!(err.contains("interrupted by SIGQUIT"), "{err}");
    assert_gone(remote).await;
}

#[tokio::test]
async fn exec_second_signal_exits_at_once_when_the_close_hangs() {
    // The peer never handles our close, so after the first SIGTERM the
    // session waits up to the op timeout (15 s) for it.
    let e = env_with(TestSshServer::builder().never_answer_close()).await;
    let child = command(
        e.ray.socket(),
        &e.nest,
        &[
            "exec", "--user", USER, "desktop", "--", "exec", "sh", "-c", SLEEPER,
        ],
    )
    .spawn()
    .unwrap();
    let remote = remote_pid(&e.home_dir).await;
    let pid = child.id().unwrap();
    send_signal("TERM", pid).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = std::time::Instant::now();
    send_signal("TERM", pid).await;
    let out = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .expect("nestwork never exited")
        .unwrap();
    let took = started.elapsed();
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(143), "{err}");
    assert!(err.contains("SIGTERM again"), "{err}");
    assert!(took < Duration::from_secs(5), "{took:?}");
    // Nobody hung it up (the peer is stuck); clean up.
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &remote.to_string()])
        .status();
}

#[tokio::test]
async fn shell_without_a_terminal_stops_on_sigtstp() {
    let e = env().await;
    let mut child = command(
        e.ray.socket(),
        &e.nest,
        &["shell", "--user", USER, "desktop"],
    )
    .stdin(Stdio::piped())
    // Own process group, whose parent (this test) is outside it: the kernel
    // discards SIGTSTP for an orphaned process group, which the test runner's
    // group may be.
    .process_group(0)
    .spawn()
    .unwrap();
    let _stdin = child.stdin.take().unwrap();
    let (_, started) = e
        .srv
        .wait_for(Duration::from_secs(20), |r| r.shells > 0)
        .await;
    assert!(started, "shell never started");
    let pid = child.id().unwrap();
    send_signal("TSTP", pid).await;
    // Default action: stopped, not ended (no raw terminal to protect).
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match process_state(pid) {
            Some('T') => break,
            state => assert!(
                std::time::Instant::now() < deadline,
                "nestwork not stopped: {state:?}, {:?}",
                child.try_wait()
            ),
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    child.kill().await.unwrap();
}

// ---------------------------------------------------------------------------
// Windows peers (X-P). The testkit server answers SFTP like Windows OpenSSH's
// sftp-server (home `/C:/Users/alice`); there is no PowerShell here, so the
// exec text is checked as recorded and a stub login shell supplies the status.
// ---------------------------------------------------------------------------

const WINDOWS_HOME: &str = "/C:/Users/alice";

/// stderr without the first-connection "new host key … (pinned)" notice.
fn stderr_after_pinning(out: &Output) -> String {
    text(&out.stderr)
        .lines()
        .filter(|l| !l.starts_with("nestwork: new host key "))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// An executable `sh` stub that ignores `-c <text>` and exits `code`.
fn exit_stub(dir: &Path, code: u8) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(format!("exit{code}.sh"));
    fs::write(&path, format!("#!/bin/sh\nexit {code}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test]
async fn exec_windows_peer_gets_powershell_and_its_exit_status() {
    let stubs = TempHome::new().unwrap();
    let e = env_with(
        TestSshServer::builder()
            .windows_peer(WINDOWS_HOME)
            .login_shell(exit_stub(stubs.root(), 7)),
    )
    .await;
    let out = e.run(&["exec", "desktop", "--", "hostname"]).await;
    let err = stderr_after_pinning(&out);
    assert_eq!(out.status.code(), Some(7), "{err}");
    assert_eq!(err, "", "no note when the peer type is known");
    let rec = e.srv.recorded();
    assert_eq!(
        rec.exec_commands,
        ["$LASTEXITCODE = $null; & 'hostname'; $nestworkOk = $?; \
          if ($null -ne $LASTEXITCODE) { exit $LASTEXITCODE }; if ($nestworkOk) { exit 0 }; \
          exit 1"]
    );
    // Detection: one SFTP session for the run, before the exec.
    assert_eq!(rec.subsystems, ["sftp"]);
}

#[tokio::test]
async fn exec_windows_peer_hostile_arguments_are_powershell_literals() {
    let stubs = TempHome::new().unwrap();
    let e = env_with(
        TestSshServer::builder()
            .windows_peer(WINDOWS_HOME)
            .login_shell(exit_stub(stubs.root(), 0)),
    )
    .await;
    let out = e
        .run(&[
            "exec",
            "desktop",
            "--",
            "prog",
            "$env:X",
            "`$(calc)",
            "a;b|c&d",
            "(x){y}@z#w",
            "it's",
            "x\u{2019}; calc; \u{2018}",
            "-Recurse",
            "日本 🦀",
        ])
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        e.srv.recorded().exec_commands,
        [
            "$LASTEXITCODE = $null; & 'prog' '$env:X' '`$(calc)' 'a;b|c&d' '(x){y}@z#w' \
          'it''s' 'x\u{2019}\u{2019}; calc; \u{2018}\u{2018}' '-Recurse' '日本 🦀'; \
          $nestworkOk = $?; if ($null -ne $LASTEXITCODE) { exit $LASTEXITCODE }; \
          if ($nestworkOk) { exit 0 }; exit 1"
        ]
    );
}

#[tokio::test]
async fn exec_windows_peer_refuses_double_quote_and_empty_args_with_255() {
    let e = env_with(TestSshServer::builder().windows_peer(WINDOWS_HOME)).await;
    for (args, want) in [
        (
            &["exec", "desktop", "--", "echo", "say \"hi\""][..],
            "double quote",
        ),
        (&["exec", "desktop", "--", "echo", ""][..], "is empty"),
        (
            &["exec", "desktop", "--", "dir", "C:\\My Files\\"][..],
            "backslash",
        ),
    ] {
        let out = e.run(args).await;
        let err = stderr_after_pinning(&out);
        assert_eq!(out.status.code(), Some(255), "{args:?}: {err}");
        assert!(err.starts_with("nestwork: word "), "{err}");
        assert!(
            err.contains(want) && err.contains("PowerShell 5.1"),
            "{err}"
        );
        assert_eq!(err.lines().count(), 1, "{err}");
    }
    assert!(e.srv.recorded().exec_commands.is_empty(), "nothing ran");
}

#[tokio::test]
async fn exec_unix_peer_still_passes_double_quotes_and_empty_args() {
    let e = env().await;
    assert_args_arrive(&e, &["", "say \"hi\"", "C:\\My Files\\"]).await;
}

#[tokio::test]
async fn exec_unknown_peer_type_quotes_for_unix_with_a_note() {
    let e = env_with(TestSshServer::builder().no_sftp()).await;
    let out = e
        .run(&["exec", "desktop", "--", "printf", "%s", "a b", "$x"])
        .await;
    let err = stderr_after_pinning(&out);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(text(&out.stdout), "a b$x");
    assert_eq!(
        err,
        "nestwork: could not tell whether \"desktop\" runs Windows (no SFTP answer); \
         quoting the command for a Unix shell\n"
    );
    assert_eq!(e.srv.recorded().exec_commands, ["'printf' '%s' 'a b' '$x'"]);
    // The note names a hostile peer by its sanitized label only.
    let id = endpoint_hex(3);
    let out = e.run(&["exec", &id, "--", "true"]).await;
    let err = stderr_after_pinning(&out);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("\"desk?]0;pwn"), "{err}");
    assert!(
        !err.contains('\x1b') && !err.contains('\x07') && !err.contains('\u{202E}'),
        "{err:?}"
    );
}
