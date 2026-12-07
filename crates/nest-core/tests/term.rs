//! Remote shell and exec (slice S7) against the testkit SSH server on `[::1]`.
//! The local terminal is a fake ([`FakeTerm`]): no real TTY, no Rayfish.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// fake Rayfish, test SSH server, engines or Unix sockets.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::ssh::{self, ConnectOptions, PtySpec, SshPeer, SshSession};
use nest_core::term::{
    self, Controls, LocalSignal, Outcome, RawMode, RemoteShell, SessionIo, TermSize,
};
use nest_testkit::fake_term::FakeTerm;
use nest_testkit::homes::TempHome;
use nest_testkit::ssh_server::{TestSshServer, TestSshServerBuilder, process_running};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::sync::mpsc;

const USER: &str = "alice";
/// Generous wait for anything that should happen at once (loaded CI box).
const WAIT: Duration = Duration::from_secs(20);

struct Rig {
    _home: TempHome,
    _tree: tempfile::TempDir,
    dir: std::path::PathBuf,
    srv: TestSshServer,
    session: SshSession,
}

async fn rig_with(builder: TestSshServerBuilder, opts: ConnectOptions) -> Rig {
    let home = TempHome::new().unwrap();
    let tree = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tree.path()).unwrap();
    let srv = builder
        .allow_user(USER)
        .home_dir(&dir)
        .start()
        .await
        .unwrap();
    let peer = SshPeer::new("ep-term-peer", Some(srv.ipv6()), "termpeer").with_port(srv.port());
    let session = ssh::connect_with(home.paths(), &peer, opts).await.unwrap();
    Rig {
        _home: home,
        _tree: tree,
        dir,
        srv,
        session,
    }
}

fn as_alice() -> ConnectOptions {
    ConnectOptions {
        user: Some(USER.into()),
        ..ConnectOptions::default()
    }
}

async fn rig() -> Rig {
    rig_with(TestSshServer::builder(), as_alice()).await
}

/// Our side of the session plus the test's ends: (io, stdin writer, stdout reader, stderr reader).
fn pipes() -> (
    SessionIo<DuplexStream, DuplexStream, DuplexStream>,
    DuplexStream,
    DuplexStream,
    DuplexStream,
) {
    let (stdin, stdin_w) = duplex(64 * 1024);
    let (stdout, stdout_r) = duplex(64 * 1024);
    let (stderr, stderr_r) = duplex(64 * 1024);
    (
        SessionIo {
            stdin,
            stdout,
            stderr,
        },
        stdin_w,
        stdout_r,
        stderr_r,
    )
}

/// Read into `seen` until it contains `needle` (fails after [`WAIT`]).
async fn read_until(r: &mut DuplexStream, seen: &mut Vec<u8>, needle: &[u8]) {
    let found = tokio::time::timeout(WAIT, async {
        let mut buf = [0u8; 4096];
        while !seen.windows(needle.len()).any(|w| w == needle) {
            let n = r.read(&mut buf).await.unwrap();
            assert!(n > 0, "stream ended before {needle:?}; got {seen:?}");
            seen.extend_from_slice(&buf[..n]);
        }
    })
    .await;
    assert!(
        found.is_ok(),
        "no {needle:?} within {WAIT:?}; got {:?}",
        String::from_utf8_lossy(seen)
    );
}

fn pty() -> PtySpec {
    term::pty_spec(
        Some("xterm-256color"),
        Some(TermSize {
            cols: 100,
            rows: 30,
        }),
    )
}

async fn bounded<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, f)
        .await
        .expect("session did not end in time")
}

#[tokio::test]
async fn shell_pty_echo_hi_resize_and_term_in_pty_req() {
    let r = rig().await;
    let t = FakeTerm::new();
    let raw = RawMode::new(t.clone());
    let (io, mut stdin, mut stdout, _stderr) = pipes();
    let (resize_tx, resize_rx) = mpsc::channel(4);
    let controls = Controls {
        resize: Some(resize_rx),
        ..Controls::default()
    };
    let spec = pty();
    let shell = term::open_shell(&r.session, Some(&spec), Some(&raw), io, controls);
    let driver = async {
        let mut seen = Vec::new();
        read_until(&mut stdout, &mut seen, b"$ ").await;
        assert_eq!(t.log(), ["enter"], "raw mode on once the shell started");
        stdin.write_all(b"echo hi\r").await.unwrap();
        read_until(&mut stdout, &mut seen, b"\r\nhi\r\n").await;

        resize_tx
            .send(TermSize {
                cols: 132,
                rows: 50,
            })
            .await
            .unwrap();
        let (rec, ok) = r
            .srv
            .wait_for(WAIT, |rec| !rec.window_changes.is_empty())
            .await;
        assert!(ok, "no window-change seen: {rec:?}");
        assert_eq!(
            (rec.window_changes[0].cols, rec.window_changes[0].rows),
            (132, 50)
        );
        stdin.write_all(b"exit 7\r").await.unwrap();
    };
    let (outcome, ()) = bounded(async { tokio::join!(shell, driver) }).await;
    assert_eq!(outcome.unwrap(), Outcome::Exited(7));
    assert_eq!(t.log(), ["enter", "leave"]);
    assert!(!raw.is_raw());
    let rec = r.srv.recorded();
    assert_eq!(rec.pty_requests.len(), 1);
    let req = &rec.pty_requests[0];
    assert_eq!(
        (req.term.as_str(), req.cols, req.rows),
        ("xterm-256color", 100, 30)
    );
}

#[tokio::test]
async fn shell_tilde_dot_at_line_start_disconnects_mid_line_does_not() {
    let r = rig().await;
    let t = FakeTerm::new();
    let raw = RawMode::new(t.clone());
    let (io, mut stdin, mut stdout, _stderr) = pipes();
    let spec = pty();
    let shell = term::open_shell(&r.session, Some(&spec), Some(&raw), io, Controls::default());
    let driver = async {
        let mut seen = Vec::new();
        read_until(&mut stdout, &mut seen, b"$ ").await;
        // Mid-line `~.` is text; `~~` at line start sends one `~`.
        stdin.write_all(b"echo a~.b\r").await.unwrap();
        read_until(&mut stdout, &mut seen, b"\r\na~.b\r\n").await;
        stdin.write_all(b"~~echo x\r").await.unwrap();
        // One `~` reached the shell: the stub echoes `~echo x` after its prompt.
        read_until(&mut stdout, &mut seen, b"$ ~echo x").await;
        // Split across writes: Enter, then `~`, then `.`.
        stdin.write_all(b"~").await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        stdin.write_all(b".").await.unwrap();
    };
    let (outcome, ()) = bounded(async { tokio::join!(shell, driver) }).await;
    let outcome = outcome.unwrap();
    assert_eq!(outcome, Outcome::Disconnected);
    assert_eq!(outcome.exit_code(), 255);
    assert_eq!(t.log(), ["enter", "leave"]);
}

#[tokio::test]
async fn shell_passes_nul_and_invalid_utf8_both_ways() {
    let r = rig().await;
    let (io, mut stdin, mut stdout, _stderr) = pipes();
    let spec = pty();
    let shell = term::open_shell(&r.session, Some(&spec), None, io, Controls::default());
    // The echo-PTY stub echoes typed bytes as they are.
    let raw_bytes: &[u8] = b"\x00\xff\xfe\xc3\x28\x80";
    let driver = async {
        let mut seen = Vec::new();
        read_until(&mut stdout, &mut seen, b"$ ").await;
        stdin.write_all(raw_bytes).await.unwrap();
        read_until(&mut stdout, &mut seen, raw_bytes).await;
        // Erase them (the stub handles DEL), then leave.
        stdin.write_all(&[0x7f; 6]).await.unwrap();
        stdin.write_all(b"exit 0\r").await.unwrap();
    };
    let (outcome, ()) = bounded(async { tokio::join!(shell, driver) }).await;
    assert_eq!(outcome.unwrap(), Outcome::Exited(0));
}

#[tokio::test]
async fn shell_peer_drop_restores_terminal_and_exits_255() {
    let r = rig().await;
    let t = FakeTerm::new();
    let raw = RawMode::new(t.clone());
    let (io, _stdin, mut stdout, _stderr) = pipes();
    let spec = pty();
    let shell = term::open_shell(&r.session, Some(&spec), Some(&raw), io, Controls::default());
    let driver = async {
        let mut seen = Vec::new();
        read_until(&mut stdout, &mut seen, b"$ ").await;
        r.srv.drop_connections();
    };
    let (outcome, ()) = bounded(async { tokio::join!(shell, driver) }).await;
    let outcome = outcome.unwrap();
    assert_eq!(outcome, Outcome::ConnectionLost);
    assert_eq!(outcome.exit_code(), 255);
    let msg = outcome.message(&r.session.peer().label()).unwrap();
    assert!(
        msg.contains("\"termpeer\"") && msg.contains("lost"),
        "{msg}"
    );
    assert_eq!(t.log(), ["enter", "leave"]);
    assert!(!raw.is_raw());
}

#[tokio::test]
async fn shell_local_sigterm_restores_terminal_with_143() {
    let r = rig().await;
    let t = FakeTerm::new();
    let raw = RawMode::new(t.clone());
    let (io, _stdin, mut stdout, _stderr) = pipes();
    let (stop_tx, stop_rx) = mpsc::channel(1);
    let controls = Controls {
        stop: Some(stop_rx),
        ..Controls::default()
    };
    let spec = pty();
    let shell = term::open_shell(&r.session, Some(&spec), Some(&raw), io, controls);
    let driver = async {
        let mut seen = Vec::new();
        read_until(&mut stdout, &mut seen, b"$ ").await;
        stop_tx.send(LocalSignal::Term).await.unwrap();
    };
    let (outcome, ()) = bounded(async { tokio::join!(shell, driver) }).await;
    let outcome = outcome.unwrap();
    assert_eq!(outcome, Outcome::Interrupted(LocalSignal::Term));
    assert_eq!(outcome.exit_code(), 143);
    assert_eq!(t.log(), ["enter", "leave"]);
}

#[tokio::test]
async fn shell_without_pty_uses_pipes_and_never_enters_raw_mode() {
    let r = rig().await;
    let t = FakeTerm::new();
    let raw = RawMode::new(t.clone());
    let (io, mut stdin, mut stdout, _stderr) = pipes();
    let shell = term::open_shell(&r.session, None, Some(&raw), io, Controls::default());
    let driver = async {
        stdin.write_all(b"echo hi\nexit 4\n").await.unwrap();
        let mut seen = Vec::new();
        read_until(&mut stdout, &mut seen, b"hi\n").await;
        assert_eq!(seen, b"hi\n", "no echo, no CRLF without a PTY");
    };
    let (outcome, ()) = bounded(async { tokio::join!(shell, driver) }).await;
    assert_eq!(outcome.unwrap(), Outcome::Exited(4));
    assert!(t.log().is_empty());
    let rec = r.srv.recorded();
    assert!(rec.pty_requests.is_empty());
    assert_eq!(rec.shells, 1);
}

#[tokio::test]
async fn exec_fast_output_does_not_block_input() {
    let r = rig().await;
    let (io, mut stdin, mut stdout, _stderr) = pipes();
    // Floods stdout until our line arrives on its stdin.
    let argv: Vec<String> = [
        "sh",
        "-c",
        "yes & read x; printf %s \"$x\" > marker; kill $!; exit 0",
    ]
    .map(String::from)
    .to_vec();
    let exec = term::exec(
        &r.session,
        RemoteShell::Posix,
        &argv,
        io,
        Controls::default(),
    );
    let driver = async {
        let mut total = 0usize;
        let mut buf = vec![0u8; 64 * 1024];
        // Let the flood run first, then type while it is still going.
        while total < (1 << 20) {
            total += stdout.read(&mut buf).await.unwrap();
        }
        stdin.write_all(b"hello\n").await.unwrap();
        // Keep draining until the command ends.
        loop {
            match stdout.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => total += n,
            }
        }
        total
    };
    let (outcome, total) = bounded(async { tokio::join!(exec, driver) }).await;
    assert_eq!(outcome.unwrap(), Outcome::Exited(0));
    assert!(total >= 1 << 20, "{total}");
    assert_eq!(fs::read(r.dir.join("marker")).unwrap(), b"hello");
}

#[tokio::test]
async fn exec_exit_signal_reports_name_and_128_plus_n() {
    let r = rig().await;
    #[cfg(target_os = "linux")]
    const USR2: u8 = 12;
    #[cfg(not(target_os = "linux"))]
    const USR2: u8 = 31;
    for (cmd, name, code) in [
        ("kill -KILL $$", "KILL", 137),
        ("kill -TERM $$", "TERM", 143),
        ("kill -USR2 $$", "USR2", 128 + USR2),
    ] {
        let (io, _stdin, _stdout, _stderr) = pipes();
        // `exec`: the remote shell becomes the process that dies (dash, the
        // Linux /bin/sh, does not exec the last command on its own).
        let argv = ["exec", "sh", "-c", cmd].map(String::from).to_vec();
        let outcome = bounded(term::exec(
            &r.session,
            RemoteShell::Posix,
            &argv,
            io,
            Controls::default(),
        ))
        .await
        .unwrap();
        assert_eq!(
            outcome,
            Outcome::Signaled {
                signal: name.into(),
                core_dumped: false
            },
            "{cmd}"
        );
        assert_eq!(outcome.exit_code(), code, "{cmd}");
        let msg = outcome.message("termpeer").unwrap();
        assert!(msg.contains(&format!("SIG{name}")), "{msg}");
    }
}

/// argv that writes its pid to `pid` in the remote home, then sleeps as that
/// same process (`exec` keeps it one process under dash too).
fn sleeper() -> Vec<String> {
    ["exec", "sh", "-c", "echo $$ > pid; exec sleep 60"]
        .map(String::from)
        .to_vec()
}

/// The pid the remote command wrote to `<dir>/pid`.
async fn remote_pid(dir: &Path) -> u32 {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Ok(text) = fs::read_to_string(dir.join("pid"))
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "remote command wrote no pid");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The remote process must be gone soon after the session ended
/// (the server hangs it up when our side closes the channel).
async fn assert_gone(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while process_running(pid) {
        assert!(
            Instant::now() < deadline,
            "remote process {pid} still runs after the session ended"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn exec_local_stop_signal_closes_session_and_remote_process() {
    let r = rig().await;
    let (io, _stdin, _stdout, _stderr) = pipes();
    let (stop_tx, stop_rx) = mpsc::channel(1);
    let controls = Controls {
        stop: Some(stop_rx),
        ..Controls::default()
    };
    let argv = sleeper();
    let started = Instant::now();
    let exec = term::exec(&r.session, RemoteShell::Posix, &argv, io, controls);
    let driver = async {
        let pid = remote_pid(&r.dir).await;
        stop_tx.send(LocalSignal::Term).await.unwrap();
        pid
    };
    // No outer bound: if the stop were ignored, `sleep 60` would end the
    // session after a minute with status 0 and the asserts below fail.
    let (outcome, pid) = tokio::join!(exec, driver);
    let outcome = outcome.unwrap();
    assert_eq!(outcome, Outcome::Interrupted(LocalSignal::Term));
    assert_eq!(outcome.exit_code(), 143);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert_gone(pid).await;
    assert!(r.srv.recorded().hangups.contains(&pid));
}

#[tokio::test]
async fn shell_tilde_dot_hangs_up_the_remote_process() {
    let r = rig().await;
    let (io, mut stdin, mut stdout, _stderr) = pipes();
    let spec = pty();
    let shell = term::open_shell(&r.session, Some(&spec), None, io, Controls::default());
    let driver = async {
        let mut seen = Vec::new();
        read_until(&mut stdout, &mut seen, b"$ ").await;
        stdin
            .write_all(b"exec sh -c 'echo $$ > pid; exec sleep 60'\r")
            .await
            .unwrap();
        let pid = remote_pid(&r.dir).await;
        stdin.write_all(b"~.").await.unwrap();
        pid
    };
    let (outcome, pid) = bounded(async { tokio::join!(shell, driver) }).await;
    assert_eq!(outcome.unwrap(), Outcome::Disconnected);
    assert_gone(pid).await;
}

#[tokio::test]
async fn exec_deadline_hangs_up_the_remote_process() {
    let r = rig().await;
    let (io, _stdin, _stdout, _stderr) = pipes();
    let controls = Controls {
        deadline: Some(Duration::from_secs(1)),
        ..Controls::default()
    };
    let argv = sleeper();
    let exec = term::exec(&r.session, RemoteShell::Posix, &argv, io, controls);
    let (outcome, pid) = bounded(async { tokio::join!(exec, remote_pid(&r.dir)) }).await;
    assert!(
        matches!(outcome, Err(NestError::Timeout { .. })),
        "{outcome:?}"
    );
    assert_gone(pid).await;
}

#[tokio::test]
async fn shell_tilde_dot_works_when_the_peer_grants_no_window() {
    // The peer never lets us send a byte: typed input queues up, but `~.`
    // must still be seen and end the session.
    let r = rig_with(TestSshServer::builder().never_grant_window(), as_alice()).await;
    let t = FakeTerm::new();
    let raw = RawMode::new(t.clone());
    let (io, mut stdin, mut stdout, _stderr) = pipes();
    let spec = pty();
    let shell = term::open_shell(&r.session, Some(&spec), Some(&raw), io, Controls::default());
    let driver = async {
        let mut seen = Vec::new();
        read_until(&mut stdout, &mut seen, b"$ ").await;
        stdin.write_all(b"echo stuck\r").await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        stdin.write_all(b"~.").await.unwrap();
    };
    let started = Instant::now();
    let (outcome, ()) = bounded(async { tokio::join!(shell, driver) }).await;
    assert_eq!(outcome.unwrap(), Outcome::Disconnected);
    assert_eq!(t.log(), ["enter", "leave"]);
    // The input queued before `~.` gets a short grace, not the op timeout.
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn shell_tilde_dot_sends_what_came_before_it_in_the_same_read() {
    // `echo typed-before<Enter>~.` pasted at once: the line still reaches the
    // peer, then the session disconnects.
    let r = rig().await;
    let (io, mut stdin, mut stdout, _stderr) = pipes();
    let spec = pty();
    let shell = term::open_shell(&r.session, Some(&spec), None, io, Controls::default());
    let driver = async {
        let mut seen = Vec::new();
        read_until(&mut stdout, &mut seen, b"$ ").await;
        stdin.write_all(b"echo typed-before\r~.").await.unwrap();
    };
    let (outcome, ()) = bounded(async { tokio::join!(shell, driver) }).await;
    assert_eq!(outcome.unwrap(), Outcome::Disconnected);
    let (rec, seen) = r
        .srv
        .wait_for(Duration::from_secs(5), |r| {
            r.pty_input.ends_with(b"echo typed-before\r")
        })
        .await;
    assert!(
        seen,
        "peer got {:?}",
        String::from_utf8_lossy(&rec.pty_input)
    );
}

/// A stdout that panics on its first write, after a delay (so the session has
/// already seen the exit status by then).
struct PanicLater(Option<std::pin::Pin<Box<tokio::time::Sleep>>>);

impl tokio::io::AsyncWrite for PanicLater {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        _buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let sleep = self
            .0
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(Duration::from_millis(500))));
        std::task::ready!(sleep.as_mut().poll(cx));
        panic!("test stdout panics");
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn exec_output_writer_panic_is_an_error_not_success() {
    let r = rig().await;
    let (stdin, _stdin_w) = duplex(64);
    let (stderr, _stderr_r) = duplex(64);
    let io = SessionIo {
        stdin,
        stdout: PanicLater(None),
        stderr,
    };
    let argv = ["echo", "hi"].map(String::from).to_vec();
    let outcome = bounded(term::exec(
        &r.session,
        RemoteShell::Posix,
        &argv,
        io,
        Controls::default(),
    ))
    .await;
    assert!(matches!(outcome, Err(NestError::Io(_))), "{outcome:?}");
}

/// An exec whose stdout reader never reads: output piles up locally.
fn stuck_stdout_pipes() -> (
    SessionIo<DuplexStream, DuplexStream, DuplexStream>,
    DuplexStream,
    DuplexStream,
) {
    let (stdin, stdin_w) = duplex(1024);
    let (stdout, stdout_r) = duplex(64);
    let (stderr, _stderr_r) = duplex(64);
    (
        SessionIo {
            stdin,
            stdout,
            stderr,
        },
        stdin_w,
        stdout_r,
    )
}

fn flood_argv() -> Vec<String> {
    ["exec", "sh", "-c", "echo $$ > pid; exec yes"]
        .map(String::from)
        .to_vec()
}

#[tokio::test]
async fn blocked_stdout_still_honors_the_deadline() {
    let r = rig().await;
    let (io, _stdin, _stdout_never_read) = stuck_stdout_pipes();
    let controls = Controls {
        deadline: Some(Duration::from_millis(500)),
        ..Controls::default()
    };
    let started = Instant::now();
    let argv = flood_argv();
    let exec = term::exec(&r.session, RemoteShell::Posix, &argv, io, controls);
    let (outcome, pid) = bounded(async { tokio::join!(exec, remote_pid(&r.dir)) }).await;
    assert!(
        matches!(outcome, Err(NestError::Timeout { .. })),
        "{outcome:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_gone(pid).await;
}

#[tokio::test]
async fn blocked_stdout_still_honors_a_stop_signal() {
    let r = rig().await;
    let (io, _stdin, _stdout_never_read) = stuck_stdout_pipes();
    let (stop_tx, stop_rx) = mpsc::channel(1);
    let controls = Controls {
        stop: Some(stop_rx),
        ..Controls::default()
    };
    let argv = flood_argv();
    let exec = term::exec(&r.session, RemoteShell::Posix, &argv, io, controls);
    let driver = async {
        let pid = remote_pid(&r.dir).await;
        // Let the local output queue fill up first.
        tokio::time::sleep(Duration::from_millis(300)).await;
        stop_tx.send(LocalSignal::Int).await.unwrap();
        pid
    };
    let (outcome, pid) = bounded(async { tokio::join!(exec, driver) }).await;
    assert_eq!(outcome.unwrap(), Outcome::Interrupted(LocalSignal::Int));
    assert_gone(pid).await;
}

#[tokio::test]
async fn exit_status_without_close_ends_after_the_op_timeout() {
    let r = rig_with(
        TestSshServer::builder().never_close_after_exit(),
        fast_ops(),
    )
    .await;
    let (io, ..) = pipes();
    let argv = ["sh", "-c", "exit 5"].map(String::from).to_vec();
    let started = Instant::now();
    let outcome = bounded(term::exec(
        &r.session,
        RemoteShell::Posix,
        &argv,
        io,
        Controls::default(),
    ))
    .await;
    assert_eq!(outcome.unwrap(), Outcome::Exited(5));
    let took = started.elapsed();
    // Waited for the close (300 ms op timeout), not much longer.
    assert!(
        took >= Duration::from_millis(250) && took < Duration::from_secs(5),
        "{took:?}"
    );
}

// ---- raw mode guard (unit level, fake terminal) ----

#[test]
fn raw_scope_restores_on_drop_and_once() {
    let t = FakeTerm::new();
    let raw = RawMode::new(t.clone());
    {
        let _s = raw.enter().unwrap();
        assert!(raw.is_raw());
    }
    assert!(!raw.is_raw());
    raw.restore();
    drop(raw);
    assert_eq!(t.log(), ["enter", "leave"]);
}

#[test]
fn raw_mode_restores_on_drop_without_scope_and_via_restorer() {
    let t = FakeTerm::new();
    let raw = RawMode::new(t.clone());
    std::mem::forget(raw.enter().unwrap());
    let r = raw.restorer();
    r.restore();
    r.restore();
    assert!(!raw.is_raw());
    std::mem::forget(raw.enter().unwrap());
    drop(raw);
    assert_eq!(t.log(), ["enter", "leave", "enter", "leave"]);
}

#[test]
fn raw_scope_restores_when_the_thread_panics() {
    let t = FakeTerm::new();
    let t2 = t.clone();
    let res = std::thread::spawn(move || {
        let raw = RawMode::new(t2);
        let _s = raw.enter().unwrap();
        panic!("boom");
    })
    .join();
    assert!(res.is_err());
    assert_eq!(t.log(), ["enter", "leave"]);
}

#[test]
fn failed_enter_is_not_raw() {
    let t = FakeTerm::failing();
    let raw = RawMode::new(t.clone());
    assert!(raw.enter().is_err());
    assert!(!raw.is_raw());
    assert!(t.log().iter().all(|e| *e != "enter"));
}

// ---- a hung server: every wait ends at a deadline ----

fn fast_ops() -> ConnectOptions {
    ConnectOptions {
        op_timeout: Duration::from_millis(300),
        ..as_alice()
    }
}

fn assert_timeout(r: Result<Outcome, NestError>, what: &str) {
    match r {
        Err(NestError::Timeout { op, .. }) => assert!(op.contains(what), "{op}"),
        other => panic!("{what}: want Timeout, got {other:?}"),
    }
}

#[tokio::test]
async fn hung_server_channel_open_times_out_for_shell_and_exec() {
    let r = rig_with(
        TestSshServer::builder().never_confirm_channel_opens(),
        fast_ops(),
    )
    .await;
    let t = FakeTerm::new();
    let raw = RawMode::new(t.clone());
    let started = Instant::now();
    let (io, ..) = pipes();
    let spec = pty();
    assert_timeout(
        term::open_shell(&r.session, Some(&spec), Some(&raw), io, Controls::default()).await,
        "session channel",
    );
    let (io, ..) = pipes();
    assert_timeout(
        term::exec(
            &r.session,
            RemoteShell::Posix,
            &["true".into()],
            io,
            Controls::default(),
        )
        .await,
        "session channel",
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(t.log().is_empty(), "raw mode only after the shell started");
}

#[tokio::test]
async fn hung_server_unanswered_requests_time_out() {
    let r = rig_with(TestSshServer::builder().never_answer_requests(), fast_ops()).await;
    let t = FakeTerm::new();
    let raw = RawMode::new(t.clone());
    let (io, ..) = pipes();
    let spec = pty();
    assert_timeout(
        term::open_shell(&r.session, Some(&spec), Some(&raw), io, Controls::default()).await,
        "starting a shell",
    );
    let (io, ..) = pipes();
    assert_timeout(
        term::exec(
            &r.session,
            RemoteShell::Posix,
            &["true".into()],
            io,
            Controls::default(),
        )
        .await,
        "starting a command",
    );
    assert!(t.log().is_empty());
}

#[tokio::test]
async fn hung_server_exec_that_never_finishes_hits_the_deadline() {
    let r = rig_with(TestSshServer::builder().never_finish_exec(), fast_ops()).await;
    let (io, ..) = pipes();
    let controls = Controls {
        deadline: Some(Duration::from_millis(300)),
        ..Controls::default()
    };
    let started = Instant::now();
    match term::exec(
        &r.session,
        RemoteShell::Posix,
        &["true".into()],
        io,
        controls,
    )
    .await
    {
        Err(NestError::Timeout { op, after }) => {
            assert!(op.contains("command on \"termpeer\""), "{op}");
            assert_eq!(after, Duration::from_millis(300));
        }
        other => panic!("want Timeout, got {other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(10));
}

// ---------------------------------------------------------------------------
// Windows peers (X-P): shell detection from the SFTP home, PowerShell exec
// ---------------------------------------------------------------------------

/// The home Windows OpenSSH's sftp-server reports (`/x:/users/test1` form).
const WINDOWS_HOME: &str = "/C:/Users/alice";

#[tokio::test]
async fn detect_shell_windows_shaped_home_is_powershell_with_one_sftp_call() {
    let r = rig_with(
        TestSshServer::builder().windows_peer(WINDOWS_HOME),
        as_alice(),
    )
    .await;
    assert_eq!(
        bounded(term::detect_shell(&r.session)).await,
        Some(RemoteShell::PowerShell)
    );
    assert_eq!(r.srv.recorded().subsystems, ["sftp"]);
}

#[tokio::test]
async fn detect_shell_unix_home_is_posix() {
    if nest_testkit::ssh_server::sftp_server_path().is_none() {
        eprintln!("skip: no OpenSSH sftp-server on this machine");
        return;
    }
    let r = rig().await;
    assert_eq!(
        bounded(term::detect_shell(&r.session)).await,
        Some(RemoteShell::Posix)
    );
}

#[tokio::test]
async fn detect_shell_without_sftp_is_unknown() {
    let r = rig_with(TestSshServer::builder().no_sftp(), as_alice()).await;
    assert_eq!(bounded(term::detect_shell(&r.session)).await, None);
    assert_eq!(r.srv.recorded().subsystems, ["sftp"]);
}

#[tokio::test]
async fn detect_shell_gives_up_within_the_op_timeout() {
    for builder in [
        TestSshServer::builder().never_answer_requests(),
        TestSshServer::builder().never_confirm_channel_opens(),
    ] {
        let r = rig_with(builder, fast_ops()).await;
        let started = Instant::now();
        assert_eq!(bounded(term::detect_shell(&r.session)).await, None);
        // One 300 ms op timeout bounds the whole probe; wide margin for CI.
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }
}

/// An executable `sh` stub that ignores `-c <text>` and exits `code`.
fn exit_stub(dir: &Path, code: u8) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(format!("exit{code}.sh"));
    fs::write(&path, format!("#!/bin/sh\nexit {code}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test]
async fn exec_on_a_windows_peer_sends_powershell_text_and_passes_the_status() {
    let stubs = tempfile::tempdir().unwrap();
    let r = rig_with(
        TestSshServer::builder()
            .windows_peer(WINDOWS_HOME)
            .login_shell(exit_stub(stubs.path(), 7)),
        as_alice(),
    )
    .await;
    let shell = bounded(term::detect_shell(&r.session)).await.unwrap();
    let argv: Vec<String> = ["cmd", "/c", "exit", "7", "it's $x"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let (io, ..) = pipes();
    let outcome = bounded(term::exec(
        &r.session,
        shell,
        &argv,
        io,
        Controls::default(),
    ))
    .await
    .unwrap();
    assert_eq!(outcome, Outcome::Exited(7));
    assert_eq!(outcome.exit_code(), 7);
    assert_eq!(
        r.srv.recorded().exec_commands,
        [
            "$LASTEXITCODE = $null; & 'cmd' '/c' 'exit' '7' 'it''s $x'; $nestworkOk = $?; \
          if ($null -ne $LASTEXITCODE) { exit $LASTEXITCODE }; if ($nestworkOk) { exit 0 }; \
          exit 1"
        ]
    );
}

#[tokio::test]
async fn exec_on_a_windows_peer_refuses_quotes_and_empty_args_before_sending() {
    let r = rig_with(
        TestSshServer::builder().windows_peer(WINDOWS_HOME),
        as_alice(),
    )
    .await;
    for argv in [vec!["echo", ""], vec!["echo", "say \"hi\""]] {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        let (io, ..) = pipes();
        let got = term::exec(
            &r.session,
            RemoteShell::PowerShell,
            &argv,
            io,
            Controls::default(),
        );
        match bounded(got).await {
            Err(NestError::Usage(msg)) => assert!(msg.contains("Windows PowerShell"), "{msg}"),
            other => panic!("{argv:?}: {other:?}"),
        }
    }
    let rec = r.srv.recorded();
    assert!(rec.exec_commands.is_empty(), "{:?}", rec.exec_commands);
    assert_eq!(rec.channel_opens, 0, "no channel opened");
}
