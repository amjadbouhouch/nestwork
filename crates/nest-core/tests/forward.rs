//! `forward::local` (slice S9) through the testkit SSH server on `[::1]`,
//! which serves `direct-tcpip` like Rayfish: it connects to `host:port`
//! from the server machine and refuses the channel when that fails
//! (rf:src/ssh.rs:789-844). No Rayfish, no sudo, loopback only.

use std::net::{Ipv4Addr, SocketAddr, TcpListener as StdListener};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::forward::{self, ForwardEnd, ForwardEvent, ForwardOptions, LocalForward};
use nest_core::ssh::{self, ConnectOptions, SshPeer, SshSession};
use nest_testkit::homes::TempHome;
use nest_testkit::ssh_server::TestSshServer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const USER: &str = "alice";
/// Generous bound for anything that should be quick, on a loaded machine.
const T: Duration = Duration::from_secs(10);

/// Echo server on `127.0.0.1:<ephemeral>`: every connection gets its bytes back.
async fn echo_server() -> u16 {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

/// A port nothing listens on (bound, then closed).
fn closed_port() -> u16 {
    let l = StdListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    l.local_addr().unwrap().port()
}

struct Env {
    _home: TempHome,
    srv: TestSshServer,
    session: Arc<SshSession>,
}

async fn env_with(srv: TestSshServer, op_timeout: Duration) -> Env {
    let home = TempHome::new().unwrap();
    let peer = SshPeer::new("ep-forward-peer", Some(srv.ipv6()), "desk").with_port(srv.port());
    let session = ssh::connect_with(
        home.paths(),
        &peer,
        ConnectOptions {
            user: Some(USER.into()),
            op_timeout,
            ..ConnectOptions::default()
        },
    )
    .await
    .unwrap();
    Env {
        _home: home,
        srv,
        session: Arc::new(session),
    }
}

async fn env() -> Env {
    let srv = TestSshServer::builder()
        .allow_user(USER)
        .start()
        .await
        .unwrap();
    env_with(srv, ssh::DEFAULT_OP_TIMEOUT).await
}

impl Env {
    async fn forward(&self, remote_port: u16, max: usize) -> LocalForward {
        let listener = forward::bind_local(0).unwrap();
        forward::local_with(
            self.session.clone(),
            remote_port,
            listener,
            ForwardOptions {
                max_connections: max,
            },
        )
        .unwrap()
    }
}

async fn connect(f: &LocalForward) -> TcpStream {
    tokio::time::timeout(T, TcpStream::connect(f.local_addr()))
        .await
        .unwrap()
        .unwrap()
}

/// Write `msg` and read the same number of bytes back.
async fn echo(s: &mut TcpStream, msg: &[u8]) -> Vec<u8> {
    s.write_all(msg).await.unwrap();
    read_n(s, msg.len()).await
}

async fn read_n(s: &mut TcpStream, n: usize) -> Vec<u8> {
    let mut buf = vec![0; n];
    tokio::time::timeout(T, s.read_exact(&mut buf))
        .await
        .expect("echo timed out")
        .unwrap();
    buf
}

/// Read until EOF or error; true if the stream closed within `T`.
async fn closes(s: &mut TcpStream) -> bool {
    let mut buf = [0u8; 64];
    loop {
        match tokio::time::timeout(T, s.read(&mut buf)).await {
            Err(_) => return false,
            Ok(Ok(0)) | Ok(Err(_)) => return true,
            Ok(Ok(_)) => {}
        }
    }
}

/// Next event matching `pred`, within `T`.
async fn event(f: &mut LocalForward, pred: impl Fn(&ForwardEvent) -> bool) -> ForwardEvent {
    tokio::time::timeout(T, async {
        loop {
            let ev = f.next_event().await.expect("forward ended");
            if pred(&ev) {
                return ev;
            }
        }
    })
    .await
    .expect("event did not come")
}

#[tokio::test]
async fn forward_reaches_echo_server_on_peer_loopback() {
    let e = env().await;
    let port = echo_server().await;
    let mut f = e.forward(port, 8).await;
    assert_eq!(f.local_addr().ip(), Ipv4Addr::LOCALHOST);
    let mut c = connect(&f).await;
    assert_eq!(echo(&mut c, b"hello over mesh").await, b"hello over mesh");
    // The peer was asked for its own loopback, at the remote port.
    let rec = e.srv.recorded();
    assert_eq!(
        rec.direct_tcpip,
        vec![("127.0.0.1".to_owned(), u32::from(port))]
    );
    drop(c);
    let closed = event(&mut f, |ev| matches!(ev, ForwardEvent::Closed { .. })).await;
    assert_eq!(
        closed,
        ForwardEvent::Closed {
            id: 1,
            sent: 15,
            received: 15
        }
    );
    assert_eq!(f.stop().await, ForwardEnd::Stopped);
}

#[tokio::test]
async fn forward_two_connections_at_once_both_work() {
    let e = env().await;
    let port = echo_server().await;
    let f = e.forward(port, 8).await;
    let mut a = connect(&f).await;
    let mut b = connect(&f).await;
    // Both open before either is used; interleave and check no mix-up.
    a.write_all(b"first-").await.unwrap();
    b.write_all(b"second-").await.unwrap();
    b.write_all(b"B").await.unwrap();
    a.write_all(b"A").await.unwrap();
    assert_eq!(read_n(&mut b, 8).await, b"second-B");
    assert_eq!(read_n(&mut a, 7).await, b"first-A");
    let (rec, ok) = e.srv.wait_for(T, |r| r.direct_tcpip.len() == 2).await;
    assert!(ok, "{rec:?}");
}

#[tokio::test]
async fn forward_dropped_connection_does_not_stop_the_listener() {
    let e = env().await;
    let port = echo_server().await;
    let mut f = e.forward(port, 8).await;

    // Client side drops mid-stream: closed with echoed data unread, so the
    // OS resets the connection.
    let mut gone = connect(&f).await;
    gone.write_all(&[7u8; 64 * 1024]).await.unwrap();
    assert_eq!(read_n(&mut gone, 1).await, [7]);
    drop(gone);
    event(&mut f, |ev| {
        matches!(ev, ForwardEvent::Closed { id: 1, .. })
    })
    .await;

    // Peer side refuses (nothing listens there): that connection fails…
    let mut f2 = e.forward(closed_port(), 8).await;
    let mut refused = connect(&f2).await;
    assert!(closes(&mut refused).await);
    let failed = event(&mut f2, |ev| matches!(ev, ForwardEvent::Failed { .. })).await;
    assert!(
        matches!(&failed, ForwardEvent::Failed { error, .. } if error.contains("refused")),
        "{failed:?}"
    );

    // …and both listeners still serve new connections.
    let mut again = connect(&f).await;
    assert_eq!(echo(&mut again, b"still here").await, b"still here");
    let mut again2 = connect(&f2).await;
    assert!(closes(&mut again2).await);
    event(&mut f2, |ev| {
        matches!(ev, ForwardEvent::Failed { id: 2, .. })
    })
    .await;
}

#[tokio::test]
async fn forward_hung_server_open_hits_deadline() {
    let srv = TestSshServer::builder()
        .allow_user(USER)
        .never_confirm_channel_opens()
        .start()
        .await
        .unwrap();
    let e = env_with(srv, Duration::from_millis(300)).await;
    let mut f = e.forward(echo_server().await, 8).await;
    let started = Instant::now();
    let mut c = connect(&f).await;
    assert!(closes(&mut c).await, "the local connection must be closed");
    let failed = event(&mut f, |ev| matches!(ev, ForwardEvent::Failed { .. })).await;
    let ForwardEvent::Failed { error, .. } = &failed else {
        unreachable!()
    };
    assert!(error.contains("timed out"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    // The listener is still up: the next connection gets the same deadline.
    let mut c2 = connect(&f).await;
    assert!(closes(&mut c2).await);
    event(&mut f, |ev| {
        matches!(ev, ForwardEvent::Failed { id: 2, .. })
    })
    .await;
}

#[tokio::test]
async fn forward_over_cap_connection_is_refused_others_keep_working() {
    let e = env().await;
    let port = echo_server().await;
    let mut f = e.forward(port, 1).await;
    let mut held = connect(&f).await;
    assert_eq!(echo(&mut held, b"x").await, b"x");
    let mut extra = connect(&f).await;
    assert!(closes(&mut extra).await);
    assert_eq!(
        event(&mut f, |ev| matches!(ev, ForwardEvent::Refused { .. })).await,
        ForwardEvent::Refused { id: 2, max: 1 }
    );
    assert_eq!(echo(&mut held, b"y").await, b"y");
    // A slot frees when a connection ends.
    drop(held);
    event(&mut f, |ev| {
        matches!(ev, ForwardEvent::Closed { id: 1, .. })
    })
    .await;
    let mut next = connect(&f).await;
    assert_eq!(echo(&mut next, b"z").await, b"z");
}

#[tokio::test]
async fn forward_local_port_busy_is_an_error() {
    let taken = StdListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    let err = forward::bind_local(port).unwrap_err();
    assert!(
        err.to_string().contains("already in use") && err.to_string().contains("--local"),
        "{err}"
    );
    // A wildcard listener on the port blocks it too (no SO_REUSEADDR sharing).
    let wild = StdListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = wild.local_addr().unwrap().port();
    assert!(forward::bind_local(port).is_err());
}

#[tokio::test]
async fn forward_listens_on_loopback_only() {
    let e = env().await;
    let l = forward::bind_local(0).unwrap();
    assert_eq!(l.local_addr().unwrap().ip(), Ipv4Addr::LOCALHOST);
    let wild = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await.unwrap();
    let err =
        forward::local_with(e.session.clone(), 22, wild, ForwardOptions::default()).unwrap_err();
    assert!(matches!(err, NestError::Usage(_)), "{err}");
    let any = forward::bind_local(0).unwrap();
    let err =
        forward::local_with(e.session.clone(), 0, any, ForwardOptions::default()).unwrap_err();
    assert!(matches!(err, NestError::Usage(_)), "{err}");
}

#[tokio::test]
async fn forward_ends_when_the_session_drops() {
    let e = env().await;
    let port = echo_server().await;
    let mut f = e.forward(port, 8).await;
    let mut c = connect(&f).await;
    assert_eq!(echo(&mut c, b"a").await, b"a");
    e.srv.drop_connections();
    let end = tokio::time::timeout(T, async {
        while f.next_event().await.is_some() {}
        f.ended().await
    })
    .await
    .expect("forward did not notice the session closed");
    assert_eq!(end, ForwardEnd::SessionClosed);
    assert!(closes(&mut c).await);
    // The local port is free again.
    let addr: SocketAddr = f.local_addr();
    assert!(TcpStream::connect(addr).await.is_err());
}

#[tokio::test]
async fn forward_stop_closes_open_connections() {
    let e = env().await;
    let port = echo_server().await;
    let mut f = e.forward(port, 8).await;
    let mut c = connect(&f).await;
    assert_eq!(echo(&mut c, b"a").await, b"a");
    assert_eq!(f.stop().await, ForwardEnd::Stopped);
    assert!(closes(&mut c).await);
    assert!(TcpStream::connect(f.local_addr()).await.is_err());
}
