//! The testkit SSH server's handlers, driven through `nest_core::ssh`.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// the test SSH server is Unix only.
#![cfg(unix)]

use std::time::Duration;

use nest_core::ssh::{self, ConnectOptions, SshPeer, SshSession};
use nest_testkit::homes::TempHome;
use nest_testkit::ssh_server::{PtyRequest, TestSshServer, WindowChange, sftp_server_path};
use russh::ChannelMsg;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const WAIT: Duration = Duration::from_secs(5);

async fn session(srv: &TestSshServer, home: &TempHome) -> SshSession {
    let peer = SshPeer::new("ep-srv", Some(srv.ipv6()), "srv").with_port(srv.port());
    ssh::connect_with(
        home.paths(),
        &peer,
        ConnectOptions {
            user: Some("u".into()),
            ..ConnectOptions::default()
        },
    )
    .await
    .unwrap()
}

/// Read channel data until `needle` shows up (or the channel ends / times out).
async fn read_until(ch: &mut russh::Channel<russh::client::Msg>, needle: &[u8]) -> Vec<u8> {
    let mut got = Vec::new();
    let _ = tokio::time::timeout(WAIT, async {
        while let Some(msg) = ch.wait().await {
            if let ChannelMsg::Data { data } = msg {
                got.extend_from_slice(&data);
                if got.windows(needle.len()).any(|w| w == needle) {
                    break;
                }
            }
        }
    })
    .await;
    got
}

#[tokio::test]
async fn unknown_user_is_rejected_and_any_user_mode_accepts() {
    let home = TempHome::new().unwrap();
    let strict = TestSshServer::builder()
        .allow_user("x")
        .start()
        .await
        .unwrap();
    let peer = SshPeer::new("ep-a", Some(strict.ipv6()), "a").with_port(strict.port());
    let opts = ConnectOptions {
        user: Some("u".into()),
        ..ConnectOptions::default()
    };
    assert!(
        ssh::connect_with(home.paths(), &peer, opts.clone())
            .await
            .is_err()
    );

    let open = TestSshServer::builder()
        .allow_any_user()
        .start()
        .await
        .unwrap();
    let peer = SshPeer::new("ep-b", Some(open.ipv6()), "b").with_port(open.port());
    assert!(ssh::connect_with(home.paths(), &peer, opts).await.is_ok());
}

#[tokio::test]
async fn exec_pipes_stdin_and_runs_in_home_dir() {
    let home = TempHome::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let srv = TestSshServer::builder()
        .allow_user("u")
        .home_dir(dir.path())
        .start()
        .await
        .unwrap();
    let s = session(&srv, &home).await;

    let out = s.exec("pwd -P; echo \"$HOME\"", 4096, WAIT).await.unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let real = dir.path().canonicalize().unwrap();
    assert_eq!(
        text,
        format!("{}\n{}\n", real.display(), dir.path().display())
    );

    let mut ch = s.open_session().await.unwrap();
    ch.exec(true, "cat").await.unwrap();
    ch.data(&b"hello\0\xff"[..]).await.unwrap();
    ch.eof().await.unwrap();
    let mut got = Vec::new();
    let mut status = None;
    while let Some(msg) = ch.wait().await {
        match msg {
            ChannelMsg::Data { data } => got.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            _ => {}
        }
    }
    assert_eq!(got, b"hello\0\xff");
    assert_eq!(status, Some(0));
    assert_eq!(srv.recorded().exec_commands.len(), 2);
}

#[tokio::test]
async fn pty_shell_stub_echoes_runs_lines_and_records_window_changes() {
    let home = TempHome::new().unwrap();
    let srv = TestSshServer::builder()
        .allow_user("u")
        .start()
        .await
        .unwrap();
    let s = session(&srv, &home).await;
    let mut ch = s.open_session().await.unwrap();
    ch.request_pty(true, "xterm-256color", 80, 24, 0, 0, &[])
        .await
        .unwrap();
    ch.request_shell(true).await.unwrap();
    ch.data(&b"echo hi\r"[..]).await.unwrap();
    let out = read_until(&mut ch, b"hi\r\n$ ").await;
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("echo hi\r\n"), "echo missing: {text:?}");
    assert!(text.contains("\r\nhi\r\n$ "), "output missing: {text:?}");

    ch.window_change(120, 40, 0, 0).await.unwrap();
    let (rec, ok) = srv.wait_for(WAIT, |r| !r.window_changes.is_empty()).await;
    assert!(ok, "{rec:?}");
    assert_eq!(
        rec.window_changes,
        vec![WindowChange {
            cols: 120,
            rows: 40
        }]
    );
    assert_eq!(
        rec.pty_requests,
        vec![PtyRequest {
            term: "xterm-256color".into(),
            cols: 80,
            rows: 24
        }]
    );

    ch.data(&b"exit 7\r"[..]).await.unwrap();
    let mut status = None;
    let _ = tokio::time::timeout(WAIT, async {
        while let Some(msg) = ch.wait().await {
            if let ChannelMsg::ExitStatus { exit_status } = msg {
                status = Some(exit_status);
            }
        }
    })
    .await;
    assert_eq!(status, Some(7));
}

#[tokio::test]
async fn shell_without_pty_runs_sh_with_pipes() {
    let home = TempHome::new().unwrap();
    let srv = TestSshServer::builder()
        .allow_user("u")
        .start()
        .await
        .unwrap();
    let s = session(&srv, &home).await;
    let mut ch = s.open_session().await.unwrap();
    ch.request_shell(true).await.unwrap();
    ch.data(&b"echo piped; exit 4\n"[..]).await.unwrap();
    let mut got = Vec::new();
    let mut status = None;
    while let Some(msg) = ch.wait().await {
        match msg {
            ChannelMsg::Data { data } => got.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            _ => {}
        }
    }
    assert_eq!(got, b"piped\n");
    assert_eq!(status, Some(4));
}

#[tokio::test]
async fn sftp_subsystem_talks_to_real_sftp_server() {
    if sftp_server_path().is_none() {
        eprintln!("skip: no OpenSSH sftp-server on this machine");
        return;
    }
    let home = TempHome::new().unwrap();
    let srv = TestSshServer::builder()
        .allow_user("u")
        .start()
        .await
        .unwrap();
    let s = session(&srv, &home).await;
    let mut stream = s.open_subsystem("sftp").await.unwrap();
    // SSH_FXP_INIT, version 3: uint32 len=5, byte 1, uint32 3.
    stream
        .write_all(&[0, 0, 0, 5, 1, 0, 0, 0, 3])
        .await
        .unwrap();
    let mut head = [0u8; 9];
    tokio::time::timeout(WAIT, stream.read_exact(&mut head))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head[4], 2, "want SSH_FXP_VERSION, got {head:?}");
    assert_eq!(u32::from_be_bytes([head[5], head[6], head[7], head[8]]), 3);
    assert_eq!(srv.recorded().subsystems, vec!["sftp".to_string()]);
}

#[tokio::test]
async fn unknown_subsystem_is_refused() {
    let home = TempHome::new().unwrap();
    let srv = TestSshServer::builder()
        .allow_user("u")
        .start()
        .await
        .unwrap();
    let s = session(&srv, &home).await;
    assert!(s.open_subsystem("nope").await.is_err());
}

#[tokio::test]
async fn direct_tcpip_reaches_a_loopback_service() {
    let home = TempHome::new().unwrap();
    let srv = TestSshServer::builder()
        .allow_user("u")
        .start()
        .await
        .unwrap();
    let echo = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = echo.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut sock, _) = echo.accept().await.unwrap();
        let (mut r, mut w) = sock.split();
        let _ = tokio::io::copy(&mut r, &mut w).await;
    });
    let s = session(&srv, &home).await;
    let ch = s.open_direct_tcpip("127.0.0.1", port).await.unwrap();
    let mut stream = ch.into_stream();
    stream.write_all(b"ping").await.unwrap();
    let mut buf = [0u8; 4];
    tokio::time::timeout(WAIT, stream.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"ping");
    assert_eq!(
        srv.recorded().direct_tcpip,
        vec![("127.0.0.1".to_string(), u32::from(port))]
    );

    // Closed port → channel refused, fast. A freed port can be taken by a
    // parallel test before we dial it, so try a few fresh ones; one must be
    // refused. (A bound but not listening socket would keep the port, but
    // macOS then drops the SYN and the dial only times out.)
    let mut refused = false;
    for _ in 0..5 {
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let started = std::time::Instant::now();
        if s.open_direct_tcpip("127.0.0.1", closed).await.is_err() {
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "refusal must be fast"
            );
            refused = true;
            break;
        }
    }
    assert!(refused, "a closed port must refuse the channel");
}

#[tokio::test]
async fn direct_streamlocal_reaches_a_unix_socket() {
    let home = TempHome::new().unwrap();
    let srv = TestSshServer::builder()
        .allow_user("u")
        .start()
        .await
        .unwrap();
    let sock_path = home.root().join("link.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let (mut r, mut w) = sock.split();
        let _ = tokio::io::copy(&mut r, &mut w).await;
    });
    let s = session(&srv, &home).await;
    let path = sock_path.to_str().unwrap();
    let mut stream = s.open_direct_streamlocal(path).await.unwrap().into_stream();
    stream.write_all(b"link").await.unwrap();
    let mut buf = [0u8; 4];
    tokio::time::timeout(WAIT, stream.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"link");
    assert_eq!(srv.recorded().direct_streamlocal, vec![path.to_string()]);

    assert!(
        s.open_direct_streamlocal(home.root().join("missing.sock").to_str().unwrap())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn stop_refuses_new_connections() {
    let home = TempHome::new().unwrap();
    let srv = TestSshServer::builder()
        .allow_user("u")
        .start()
        .await
        .unwrap();
    let peer = SshPeer::new("ep-stop", Some(srv.ipv6()), "stop").with_port(srv.port());
    srv.stop();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let err = ssh::connect_with(
        home.paths(),
        &peer,
        ConnectOptions {
            user: Some("u".into()),
            connect_timeout: Duration::from_secs(2),
            ..ConnectOptions::default()
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, nest_core::NestError::PeerOffline { .. }),
        "{err:?}"
    );
}

#[tokio::test]
async fn windows_peer_sftp_stub_answers_realpath_with_the_windows_home() {
    let home = TempHome::new().unwrap();
    let srv = TestSshServer::builder()
        .allow_user("u")
        .windows_peer("/C:/Users/u")
        .start()
        .await
        .unwrap();
    let s = session(&srv, &home).await;
    let sftp = nest_core::files::Sftp::start(&s).await.unwrap();
    assert_eq!(sftp.home().await.unwrap(), "/C:/Users/u");
    // Anything else is OP_UNSUPPORTED, an error, never a hang.
    let err = tokio::time::timeout(WAIT, sftp.list("/C:/Users", 10))
        .await
        .unwrap();
    assert!(err.is_err(), "{err:?}");
}

#[tokio::test]
async fn windows_peer_refuses_exec_requests_like_rayfish_on_windows() {
    let home = TempHome::new().unwrap();
    let srv = TestSshServer::builder()
        .allow_user("u")
        .windows_peer("/C:/Users/u")
        .start()
        .await
        .unwrap();
    let s = session(&srv, &home).await;
    // rf:src/ssh_windows.rs:534-541: over 32 000 bytes or a NUL → channel-failure.
    for bad in ["x".repeat(32_001), "a\0b".to_string()] {
        assert!(s.start_exec(&bad).await.is_err(), "{} bytes", bad.len());
    }
    let ok = s
        .exec(&"x".repeat(32_000), 1024, WAIT)
        .await
        .expect("32 000 bytes are accepted");
    assert!(ok.exit_status.is_some());
}

#[tokio::test]
async fn no_sftp_refuses_the_subsystem() {
    let home = TempHome::new().unwrap();
    let srv = TestSshServer::builder()
        .allow_user("u")
        .no_sftp()
        .start()
        .await
        .unwrap();
    let s = session(&srv, &home).await;
    assert!(s.open_subsystem("sftp").await.is_err());
}
