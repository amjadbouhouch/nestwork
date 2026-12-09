//! The IPv4 bridge's sockets (NW-60), on every OS. Loopback only: the
//! test source says the "mesh address" is `::1` and the program's address
//! is `127.0.0.1`, so nothing here listens on a wildcard or mesh address
//! (no Windows Firewall prompt). The engine uses the same code with
//! Rayfish's state (`RaySource`), on Windows only.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nest_core::services::bridge::BridgeStatus;
use nest_core::services::bridge::run::{self, BridgeHandle, Options, Snapshot, Source};
use nest_core::services::bridge::winfw::{BlockRule, Rules};
use nest_core::services::{Service, classify};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

/// Generous for a loaded CI machine; every wait below ends as soon as its
/// condition holds.
const DEADLINE: Duration = Duration::from_secs(15);

/// A [`Source`] whose answer the test sets; it panics once told to.
#[derive(Clone)]
struct TestSource {
    snap: Arc<Mutex<Result<Snapshot, String>>>,
    panic: Arc<AtomicBool>,
}

impl TestSource {
    fn new(snap: Snapshot) -> Self {
        Self {
            snap: Arc::new(Mutex::new(Ok(snap))),
            panic: Arc::default(),
        }
    }
    fn set(&self, snap: Result<Snapshot, String>) {
        *self.snap.lock().unwrap() = snap;
    }
}

impl Source for TestSource {
    async fn snapshot(
        &self,
        _held: &std::collections::BTreeSet<SocketAddr>,
    ) -> Result<Snapshot, String> {
        assert!(
            !self.panic.load(Ordering::SeqCst),
            "test source told to panic"
        );
        self.snap.lock().unwrap().clone()
    }
}

/// A program on `127.0.0.1:<port>` that echoes until end of stream, then
/// closes. Counts the connections it accepted.
struct Echo {
    port: u16,
    accepted: Arc<AtomicUsize>,
}

/// A free port below the bridge's floor (32768) on both `127.0.0.1` and
/// `[::1]`, with the program's listener on `127.0.0.1`. OS-picked ports are
/// above the floor on every OS, so pick one here.
async fn low_port_listener() -> TcpListener {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let seed = std::process::id() as usize
        + std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos() as usize);
    for _ in 0..2000 {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let port = 20000 + ((seed + n * 7919) % 12000) as u16;
        if std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, port)).is_err() {
            continue;
        }
        if let Ok(l) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            return l;
        }
    }
    panic!("no free port below 32768 on loopback");
}

async fn echo() -> Echo {
    let l = low_port_listener().await;
    let port = l.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let n = accepted.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            n.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(k) => {
                            if s.write_all(&buf[..k]).await.is_err() {
                                return;
                            }
                        }
                    }
                }
                let _ = s.shutdown().await;
            });
        }
    });
    Echo { port, accepted }
}

/// What a scan would report for a program on `0.0.0.0:<port>` only.
fn v4_only(port: u16) -> Service {
    classify([(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port),
        None,
    )])
    .remove(0)
}

/// Bridge every listed port on `::1`, going on to `127.0.0.1`.
fn snapshot(ports: &[u16]) -> Snapshot {
    Snapshot {
        enabled: true,
        open_addrs: vec![Ipv6Addr::LOCALHOST],
        mesh_addrs: vec![Ipv6Addr::LOCALHOST],
        services: ports.iter().map(|p| v4_only(*p)).collect(),
        firewall: Some(Rules::none()),
        upstream: Some(Ipv4Addr::LOCALHOST),
        ..Snapshot::default()
    }
}

fn test_options() -> Options {
    Options {
        rescan: Duration::from_millis(50),
        // Test connections come from `::1`.
        mesh_peers_only: false,
        ..Options::default()
    }
}

struct Running {
    handle: BridgeHandle,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

fn start(source: &TestSource, opts: Options) -> Running {
    let cancel = CancellationToken::new();
    let (handle, task) = run::spawn(source.clone(), opts, cancel.clone());
    Running {
        handle,
        cancel,
        task,
    }
}

/// Wait until the bridge's status satisfies `f`, checking again at once.
async fn until(r: &Running, what: &str, f: impl Fn(&BridgeStatus) -> bool) -> BridgeStatus {
    let start = Instant::now();
    loop {
        r.handle.rescan();
        let s = r.handle.status();
        if s.checked && f(&s) {
            return s;
        }
        assert!(
            start.elapsed() < DEADLINE,
            "timed out waiting for {what}: {s:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn bridged(port: u16) -> impl Fn(&BridgeStatus) -> bool {
    move |s| s.bridges(port)
}

fn not_bridged(port: u16) -> impl Fn(&BridgeStatus) -> bool {
    move |s| !s.bridges(port)
}

async fn dial(port: u16) -> std::io::Result<TcpStream> {
    TcpStream::connect((Ipv6Addr::LOCALHOST, port)).await
}

/// Write `msg` and read it back through the bridge.
async fn round_trip(s: &mut TcpStream, msg: &[u8]) {
    s.write_all(msg).await.unwrap();
    let mut got = vec![0u8; msg.len()];
    tokio::time::timeout(DEADLINE, s.read_exact(&mut got))
        .await
        .expect("echo in time")
        .unwrap();
    assert_eq!(got, msg);
}

/// The stream is closed by the other side (end of stream or reset) in time.
async fn closed(s: &mut TcpStream) {
    let mut buf = [0u8; 16];
    let r = tokio::time::timeout(DEADLINE, s.read(&mut buf))
        .await
        .expect("closed in time");
    assert!(matches!(r, Ok(0) | Err(_)), "{r:?}");
}

/// Nothing listens on `[::1]:<port>` any more.
async fn refused(port: u16) {
    let start = Instant::now();
    while dial(port).await.is_ok() {
        assert!(start.elapsed() < DEADLINE, "[::1]:{port} still listens");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn bridges_a_port_and_stops_when_the_program_goes() {
    let e = echo().await;
    let source = TestSource::new(snapshot(&[e.port]));
    let r = start(&source, test_options());
    let s = until(&r, "bridged", bridged(e.port)).await;
    assert_eq!(s.ports[0].addrs, vec![Ipv6Addr::LOCALHOST]);
    assert!(s.enabled && s.host_ipv4 && !s.failed);

    let mut c = dial(e.port).await.unwrap();
    round_trip(&mut c, b"hello over the bridge").await;
    // Large enough to need several buffers both ways.
    let big: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
    round_trip(&mut c, &big).await;
    assert_eq!(e.accepted.load(Ordering::SeqCst), 1);

    // The program stops listening: the listener and its connection close.
    source.set(Ok(snapshot(&[])));
    until(&r, "unbridged", not_bridged(e.port)).await;
    closed(&mut c).await;
    refused(e.port).await;

    r.cancel.cancel();
    tokio::time::timeout(DEADLINE, r.task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn closing_the_network_closes_listener_and_connections() {
    let e = echo().await;
    let source = TestSource::new(snapshot(&[e.port]));
    let r = start(&source, test_options());
    until(&r, "bridged", bridged(e.port)).await;
    let mut c = dial(e.port).await.unwrap();
    round_trip(&mut c, b"x").await;

    // No open network any more (`nestwork close`): nothing to listen on.
    source.set(Ok(Snapshot {
        open_addrs: vec![],
        ..snapshot(&[e.port])
    }));
    let s = until(&r, "unbridged", not_bridged(e.port)).await;
    assert!(s.open_addrs.is_empty() && s.ports.is_empty());
    closed(&mut c).await;
    refused(e.port).await;
    r.cancel.cancel();
}

#[tokio::test]
async fn off_failed_or_no_ipv4_bridges_nothing() {
    let e = echo().await;
    let source = TestSource::new(snapshot(&[e.port]));
    let r = start(&source, test_options());
    until(&r, "bridged", bridged(e.port)).await;

    // The setting off.
    source.set(Ok(Snapshot::default()));
    let s = until(&r, "off", |s| !s.enabled).await;
    assert!(s.ports.is_empty() && !s.failed);
    refused(e.port).await;

    // Back on, then a check that fails: everything closed.
    source.set(Ok(snapshot(&[e.port])));
    until(&r, "bridged again", bridged(e.port)).await;
    source.set(Err("rayfish: not running".into()));
    let s = until(&r, "failed", |s| s.failed).await;
    assert!(s.ports.is_empty());
    refused(e.port).await;

    // No IPv4 address to go on to: nothing held.
    source.set(Ok(Snapshot {
        upstream: None,
        ..snapshot(&[e.port])
    }));
    let s = until(&r, "no ipv4", |s| !s.failed && !s.host_ipv4).await;
    assert!(s.ports.is_empty(), "{s:?}");
    refused(e.port).await;

    // Rayfish on standby: nothing, even with an open address reported.
    source.set(Ok(Snapshot {
        standby: true,
        ..snapshot(&[e.port])
    }));
    let s = until(&r, "standby", |s| s.standby).await;
    assert!(s.ports.is_empty() && s.open_addrs.is_empty(), "{s:?}");
    refused(e.port).await;
    r.cancel.cancel();
}

#[tokio::test]
async fn reports_too_many_and_cannot_listen() {
    let a = echo().await;
    let b = echo().await;
    let (low, high) = (a.port.min(b.port), a.port.max(b.port));
    // Something else holds `[::1]:<high>` already.
    let squatter = std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, high)).unwrap();

    let source = TestSource::new(snapshot(&[low, high]));
    let r = start(
        &source,
        Options {
            max_ports: 1,
            ..test_options()
        },
    );
    let s = until(&r, "low bridged", bridged(low)).await;
    assert_eq!(s.too_many, vec![high]);
    assert!(s.cannot_listen.is_empty());

    // With room for both, the taken one cannot be listened on.
    r.cancel.cancel();
    let r = start(&source, test_options());
    let s = until(&r, "cannot listen", |s| s.cannot_listen == vec![high]).await;
    assert!(s.bridges(low) && !s.bridges(high), "{s:?}");
    drop(squatter);
    // Tried again at the next check.
    until(&r, "high bridged", bridged(high)).await;
    r.cancel.cancel();
}

#[tokio::test]
async fn per_port_limit_waits_and_total_limit_closes() {
    let e = echo().await;
    let source = TestSource::new(snapshot(&[e.port]));
    let r = start(
        &source,
        Options {
            max_connections_per_port: 1,
            ..test_options()
        },
    );
    until(&r, "bridged", bridged(e.port)).await;
    let mut first = dial(e.port).await.unwrap();
    round_trip(&mut first, b"1").await;
    // The second waits in the backlog: not passed on while the first is open.
    let mut second = dial(e.port).await.unwrap();
    second.write_all(b"2").await.unwrap();
    let mut one = [0u8; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(500), second.read_exact(&mut one))
            .await
            .is_err(),
        "the second connection was carried past the per-port limit"
    );
    assert_eq!(e.accepted.load(Ordering::SeqCst), 1);
    drop(first);
    tokio::time::timeout(DEADLINE, second.read_exact(&mut one))
        .await
        .expect("carried once the first closed")
        .unwrap();
    assert_eq!(&one, b"2");
    r.cancel.cancel();

    // Total limit: a connection past it is closed at once.
    let e = echo().await;
    let source = TestSource::new(snapshot(&[e.port]));
    let r = start(
        &source,
        Options {
            max_connections: 1,
            ..test_options()
        },
    );
    until(&r, "bridged", bridged(e.port)).await;
    let mut first = dial(e.port).await.unwrap();
    round_trip(&mut first, b"1").await;
    let mut second = dial(e.port).await.unwrap();
    closed(&mut second).await;
    round_trip(&mut first, b"still").await;
    assert_eq!(e.accepted.load(Ordering::SeqCst), 1);
    r.cancel.cancel();
}

#[tokio::test]
async fn idle_connections_close_and_end_of_stream_passes_on() {
    let e = echo().await;
    let source = TestSource::new(snapshot(&[e.port]));
    let r = start(
        &source,
        Options {
            idle_timeout: Duration::from_millis(300),
            ..test_options()
        },
    );
    until(&r, "bridged", bridged(e.port)).await;

    // Our end of stream reaches the program, which closes: we see its end.
    let mut c = dial(e.port).await.unwrap();
    c.write_all(b"bye").await.unwrap();
    c.shutdown().await.unwrap();
    let mut got = Vec::new();
    tokio::time::timeout(DEADLINE, c.read_to_end(&mut got))
        .await
        .expect("end of stream in time")
        .unwrap();
    assert_eq!(got, b"bye");

    // Silent both ways past the idle timeout: closed.
    let mut c = dial(e.port).await.unwrap();
    round_trip(&mut c, b"x").await;
    let quiet = Instant::now();
    closed(&mut c).await;
    assert!(
        quiet.elapsed() >= Duration::from_millis(200),
        "closed before the idle timeout: {:?}",
        quiet.elapsed()
    );
    r.cancel.cancel();
}

/// With the engine's options, a connection from outside the mesh range
/// (here `::1`) is closed before the program sees it.
#[tokio::test]
async fn only_mesh_peers_are_carried() {
    let e = echo().await;
    let source = TestSource::new(snapshot(&[e.port]));
    let r = start(
        &source,
        Options {
            rescan: Duration::from_millis(50),
            ..Options::default()
        },
    );
    until(&r, "bridged", bridged(e.port)).await;
    let mut c = dial(e.port).await.unwrap();
    let _ = c.write_all(b"x").await;
    closed(&mut c).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(e.accepted.load(Ordering::SeqCst), 0);
    r.cancel.cancel();
}

/// Stopping the engine (its token) closes every listener.
#[tokio::test]
async fn cancel_closes_everything() {
    let e = echo().await;
    let source = TestSource::new(snapshot(&[e.port]));
    let r = start(&source, test_options());
    until(&r, "bridged", bridged(e.port)).await;
    let mut c = dial(e.port).await.unwrap();
    round_trip(&mut c, b"x").await;
    r.cancel.cancel();
    tokio::time::timeout(DEADLINE, r.task)
        .await
        .unwrap()
        .unwrap();
    closed(&mut c).await;
    refused(e.port).await;
}

/// I4: the check loop panics: its listeners and connections close anyway,
/// and the status says the bridge stopped.
#[tokio::test]
async fn a_panic_closes_everything() {
    let e = echo().await;
    let source = TestSource::new(snapshot(&[e.port]));
    let r = start(&source, test_options());
    until(&r, "bridged", bridged(e.port)).await;
    let mut c = dial(e.port).await.unwrap();
    round_trip(&mut c, b"x").await;
    source.panic.store(true, Ordering::SeqCst);
    r.handle.rescan();
    let ended = tokio::time::timeout(DEADLINE, r.task).await.expect("ends");
    assert!(ended.unwrap_err().is_panic());
    let s = r.handle.status();
    assert!(s.running && s.stopped && s.ports.is_empty(), "{s:?}");
    closed(&mut c).await;
    refused(e.port).await;
}

/// J1: one peer address gets at most its limit; a connection past it is
/// closed at once, and the next one is carried once one ends.
#[tokio::test]
async fn per_peer_limit_closes() {
    let e = echo().await;
    let source = TestSource::new(snapshot(&[e.port]));
    let r = start(
        &source,
        Options {
            max_connections_per_peer: 1,
            ..test_options()
        },
    );
    until(&r, "bridged", bridged(e.port)).await;
    let mut first = dial(e.port).await.unwrap();
    round_trip(&mut first, b"1").await;
    let mut second = dial(e.port).await.unwrap();
    closed(&mut second).await;
    assert_eq!(e.accepted.load(Ordering::SeqCst), 1);
    drop(first);
    // The slot frees once the bridge sees the first one end.
    let start = Instant::now();
    loop {
        let mut third = dial(e.port).await.unwrap();
        third.write_all(b"3").await.unwrap();
        let mut one = [0u8; 1];
        if let Ok(Ok(_)) =
            tokio::time::timeout(Duration::from_millis(500), third.read_exact(&mut one)).await
        {
            assert_eq!(&one, b"3");
            break;
        }
        assert!(start.elapsed() < DEADLINE, "per-peer slot never freed");
    }
    r.cancel.cancel();
}

/// I1: unknown Windows Firewall rules bridge nothing; a block rule for the
/// port stops it from being bridged (and closes a bridged one).
#[tokio::test]
async fn windows_firewall_unknown_or_blocking_bridges_nothing() {
    let e = echo().await;
    let source = TestSource::new(Snapshot {
        firewall: None,
        ..snapshot(&[e.port])
    });
    let r = start(&source, test_options());
    let s = until(&r, "firewall unknown", |s| s.firewall_unknown).await;
    assert!(s.ports.is_empty(), "{s:?}");
    refused(e.port).await;

    source.set(Ok(snapshot(&[e.port])));
    until(&r, "bridged", bridged(e.port)).await;
    let mut c = dial(e.port).await.unwrap();
    round_trip(&mut c, b"x").await;

    let blocking = Rules {
        private_on: true,
        block_all: false,
        rules: vec![BlockRule {
            protocol: 6,
            local_ports: e.port.to_string(),
            profiles: 2,
            program: String::new(),
        }],
    };
    source.set(Ok(Snapshot {
        firewall: Some(blocking),
        ..snapshot(&[e.port])
    }));
    let s = until(&r, "blocked", |s| s.firewall_blocked == vec![e.port]).await;
    assert!(!s.bridges(e.port));
    closed(&mut c).await;
    refused(e.port).await;
    r.cancel.cancel();
}

/// I3: an address this machine no longer has (here TEST-NET-1) cannot be
/// bound, so the connection closes at once: nothing is sent towards it.
#[tokio::test]
async fn a_gone_host_address_closes_at_once() {
    let e = echo().await;
    let source = TestSource::new(Snapshot {
        upstream: Some("192.0.2.1".parse().unwrap()),
        ..snapshot(&[e.port])
    });
    let r = start(&source, test_options());
    until(&r, "bridged", bridged(e.port)).await;
    let mut c = dial(e.port).await.unwrap();
    let at = Instant::now();
    closed(&mut c).await;
    // Well under the 10 s connect timeout.
    assert!(at.elapsed() < Duration::from_secs(5), "{:?}", at.elapsed());
    r.cancel.cancel();
}

/// I5: both directions move on their own. The program pushes data the
/// client does not read yet; the client's own bytes still reach it.
#[tokio::test]
async fn directions_do_not_wait_for_each_other() {
    let l = low_port_listener().await;
    let port = l.local_addr().unwrap().port();
    let (got_tx, got_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let (mut rd, mut wr) = s.into_split();
        tokio::spawn(async move {
            let chunk = vec![7u8; 64 * 1024];
            // Far more than every buffer on the way can hold.
            for _ in 0..1024 {
                if wr.write_all(&chunk).await.is_err() {
                    return;
                }
            }
        });
        let mut buf = [0u8; 4];
        if rd.read_exact(&mut buf).await.is_ok() && &buf == b"ping" {
            let _ = got_tx.send(());
        }
    });
    let source = TestSource::new(snapshot(&[port]));
    let r = start(&source, test_options());
    until(&r, "bridged", bridged(port)).await;
    let mut c = dial(port).await.unwrap();
    // Let the program fill the buffers towards us.
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.write_all(b"ping").await.unwrap();
    tokio::time::timeout(DEADLINE, got_rx)
        .await
        .expect("the program got our bytes while its own were stuck")
        .unwrap();
    r.cancel.cancel();
}
