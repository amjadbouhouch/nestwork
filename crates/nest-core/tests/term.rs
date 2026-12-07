//! Remote shell and exec (slice S7) against the testkit SSH server on `[::1]`.
//! The local terminal is a fake ([`FakeTerm`]): no real TTY, no Rayfish.

use std::fs;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::ssh::{self, ConnectOptions, PtySpec, SshPeer, SshSession};
use nest_core::term::{
    self, Controls, LocalSignal, Outcome, RawMode, SessionIo, TermSize, Terminal,
};
use nest_testkit::homes::TempHome;
use nest_testkit::ssh_server::{TestSshServer, TestSshServerBuilder};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::sync::mpsc;

const USER: &str = "alice";
/// Generous wait for anything that should happen at once (loaded CI box).
const WAIT: Duration = Duration::from_secs(20);

#[derive(Clone, Default)]
struct FakeTerm(Arc<Mutex<Vec<&'static str>>>);

impl FakeTerm {
    fn log(&self) -> Vec<&'static str> {
        self.0.lock().unwrap().clone()
    }
}

impl Terminal for FakeTerm {
    fn enter_raw(&self) -> io::Result<()> {
        self.0.lock().unwrap().push("enter");
        Ok(())
    }
    fn leave_raw(&self) -> io::Result<()> {
        self.0.lock().unwrap().push("leave");
        Ok(())
    }
}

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
    let t = FakeTerm::default();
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
    let t = FakeTerm::default();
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
        read_until(&mut stdout, &mut seen, b"~echo x").await;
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
    let t = FakeTerm::default();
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
    let t = FakeTerm::default();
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
    let t = FakeTerm::default();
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
    let exec = term::exec(&r.session, &argv, io, Controls::default());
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
        let outcome = bounded(term::exec(&r.session, &argv, io, Controls::default()))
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

#[tokio::test]
async fn exec_local_stop_signal_closes_session_with_128_plus_n() {
    let r = rig().await;
    let (io, _stdin, _stdout, _stderr) = pipes();
    let (stop_tx, stop_rx) = mpsc::channel(1);
    let controls = Controls {
        stop: Some(stop_rx),
        ..Controls::default()
    };
    let argv = ["sleep", "60"].map(String::from).to_vec();
    let started = Instant::now();
    let exec = term::exec(&r.session, &argv, io, controls);
    let driver = async {
        r.srv
            .wait_for(WAIT, |rec| !rec.exec_commands.is_empty())
            .await;
        stop_tx.send(LocalSignal::Term).await.unwrap();
    };
    let (outcome, ()) = bounded(async { tokio::join!(exec, driver) }).await;
    let outcome = outcome.unwrap();
    assert_eq!(outcome, Outcome::Interrupted(LocalSignal::Term));
    assert_eq!(outcome.exit_code(), 143);
    assert!(started.elapsed() < Duration::from_secs(30));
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
    let t = FakeTerm::default();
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
        term::exec(&r.session, &["true".into()], io, Controls::default()).await,
        "session channel",
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(t.log().is_empty(), "raw mode only after the shell started");
}

#[tokio::test]
async fn hung_server_unanswered_requests_time_out() {
    let r = rig_with(TestSshServer::builder().never_answer_requests(), fast_ops()).await;
    let t = FakeTerm::default();
    let raw = RawMode::new(t.clone());
    let (io, ..) = pipes();
    let spec = pty();
    assert_timeout(
        term::open_shell(&r.session, Some(&spec), Some(&raw), io, Controls::default()).await,
        "starting a shell",
    );
    let (io, ..) = pipes();
    assert_timeout(
        term::exec(&r.session, &["true".into()], io, Controls::default()).await,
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
    match term::exec(&r.session, &["true".into()], io, controls).await {
        Err(NestError::Timeout { op, after }) => {
            assert!(op.contains("command on \"termpeer\""), "{op}");
            assert_eq!(after, Duration::from_millis(300));
        }
        other => panic!("want Timeout, got {other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(10));
}
