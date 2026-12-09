use std::net::{IpAddr, Ipv4Addr};

use tokio::io::duplex;

use super::*;
use crate::ray::model::{Machine, MachineNetwork, NetworkInfo};

const MESH: &str = "200:1234::1";
const MESH2: &str = "201:abcd::2";

fn ip6(s: &str) -> Ipv6Addr {
    s.parse().unwrap()
}

fn overview(active: bool, mine: &[&str], machines: Vec<Machine>) -> Overview {
    Overview {
        endpoint_id: "ff".repeat(32),
        short_id: "ffffffffff".into(),
        active,
        daemon_version: String::new(),
        networks: mine
            .iter()
            .enumerate()
            .map(|(i, ip)| NetworkInfo {
                name: format!("net{i}"),
                role: "member".into(),
                my_ipv6: ip6(ip),
                my_hostname: None,
                peers: 0,
                online: 0,
                incompatible: None,
                pending_requests: 0,
            })
            .collect(),
        pending_networks: Vec::new(),
        inactive_networks: Vec::new(),
        machines,
    }
}

fn machine(n: u8, state: Online, ip: &str) -> Machine {
    Machine {
        endpoint_id: format!("{n:02x}").repeat(32),
        short_id: format!("{n:02x}").repeat(5),
        hostname: None,
        networks: vec![MachineNetwork {
            name: "net0".into(),
            ipv6: ip6(ip),
            is_coordinator: false,
            hostname: None,
        }],
        state,
        conn: None,
        rtt_ms: None,
        is_coordinator: false,
        own_device: false,
        user_identity: None,
        incompatible: false,
    }
}

fn id(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

// -- words ------------------------------------------------------------------

#[test]
fn replies_map_exactly_to_the_four_words() {
    for os in [
        DeviceOs::Macos,
        DeviceOs::Windows,
        DeviceOs::Linux,
        DeviceOs::Other,
    ] {
        assert_eq!(DeviceOs::from_reply(os.reply()), Some(os));
    }
    for bad in [
        &b""[..],
        b"macos",
        b"macos\n\n",
        b"MACOS\n",
        b" linux\n",
        b"linux\r\n",
        b"windows 11\n",
        b"unknown\n",
        b"other\nx",
    ] {
        assert_eq!(DeviceOs::from_reply(bad), None, "{bad:?}");
    }
    assert_eq!(DeviceOs::Unknown.label(), None);
    assert_eq!(DeviceOs::Macos.label(), Some("macOS"));
    assert!(DeviceOs::current() != DeviceOs::Unknown);
    let current = DeviceOs::current();
    if cfg!(target_os = "macos") {
        assert_eq!(current, DeviceOs::Macos);
    } else if cfg!(windows) {
        assert_eq!(current, DeviceOs::Windows);
    } else if cfg!(target_os = "linux") {
        assert_eq!(current, DeviceOs::Linux);
    }
}

#[test]
fn every_reply_fits_the_client_cap() {
    for os in [
        DeviceOs::Macos,
        DeviceOs::Windows,
        DeviceOs::Linux,
        DeviceOs::Other,
    ] {
        assert!(os.reply().len() <= MAX_REPLY);
    }
    assert!(REQUEST.len() <= MAX_REQUEST);
}

#[test]
fn an_unknown_word_from_a_newer_engine_decodes_as_unknown() {
    #[derive(Serialize)]
    struct Newer {
        os: &'static str,
    }
    #[derive(Deserialize)]
    struct Ours {
        os: DeviceOs,
    }
    let bytes = rmp_serde::to_vec_named(&Newer { os: "plan9" }).unwrap();
    let ours: Ours = rmp_serde::from_slice(&bytes).unwrap();
    assert_eq!(ours.os, DeviceOs::Unknown);
    let bytes = rmp_serde::to_vec_named(&Newer { os: "windows" }).unwrap();
    let ours: Ours = rmp_serde::from_slice(&bytes).unwrap();
    assert_eq!(ours.os, DeviceOs::Windows);
}

// -- addresses ----------------------------------------------------------------

#[test]
fn listens_on_own_mesh_addresses_only_and_none_on_standby() {
    let o = overview(true, &[MESH, MESH2, MESH, "fd00::1", "::", "::1"], vec![]);
    assert_eq!(
        listen_addrs(Some(&o)),
        [ip6(MESH), ip6(MESH2)].into_iter().collect()
    );
    let standby = overview(false, &[MESH], vec![]);
    assert!(listen_addrs(Some(&standby)).is_empty());
    assert!(listen_addrs(None).is_empty());
}

#[test]
fn accepts_mesh_peers_only() {
    let p = |ip: IpAddr| SocketAddr::new(ip, 50_000);
    assert!(accepts(&p(IpAddr::V6(ip6(MESH)))));
    assert!(accepts(&p(IpAddr::V6(ip6("3ff:ffff::1")))));
    assert!(!accepts(&p(IpAddr::V6(ip6("::1")))));
    assert!(!accepts(&p(IpAddr::V6(ip6("fd00::1")))));
    assert!(!accepts(&p(IpAddr::V6(ip6("400::1")))));
    assert!(!accepts(&p(IpAddr::V6(ip6("::ffff:10.0.0.1")))));
    assert!(!accepts(&p(IpAddr::V4(Ipv4Addr::LOCALHOST))));
}

// -- server: one connection over a duplex ---------------------------------------

async fn answer_to(request: &[u8], limit: Duration) -> (bool, Vec<u8>) {
    let (mut client, server) = duplex(256);
    let task = tokio::spawn(answer(server, DeviceOs::Linux, limit));
    client.write_all(request).await.unwrap();
    let answered = task.await.unwrap();
    let mut out = Vec::new();
    let _ = timeout(Duration::from_secs(5), client.read_to_end(&mut out)).await;
    (answered, out)
}

#[tokio::test]
async fn answers_the_exact_request_with_one_line() {
    let (ok, out) = answer_to(REQUEST, REQUEST_TIMEOUT).await;
    assert!(ok);
    assert_eq!(out, b"linux\n");
}

#[tokio::test]
async fn any_other_request_is_closed_without_a_reply() {
    for bad in [
        &b"nestwork-os/2\n"[..],
        b"NESTWORK-OS/1\n",
        b"nestwork-os/1\r\n",
        b"nestwork-os/1\nextra",
        b"x\n",
        b"\n",
        &[b'a'; MAX_REQUEST],
        &[b'a'; MAX_REQUEST * 4],
    ] {
        let (ok, out) = answer_to(bad, REQUEST_TIMEOUT).await;
        assert!(!ok, "{bad:?}");
        assert!(out.is_empty(), "{bad:?}");
    }
}

#[tokio::test]
async fn a_request_without_newline_that_ends_is_refused() {
    let (mut client, server) = duplex(256);
    let task = tokio::spawn(answer(server, DeviceOs::Linux, REQUEST_TIMEOUT));
    client
        .write_all(&REQUEST[..REQUEST.len() - 1])
        .await
        .unwrap();
    client.shutdown().await.unwrap();
    assert!(!task.await.unwrap());
}

#[tokio::test]
async fn a_silent_or_slow_client_is_cut_at_the_limit() {
    let limit = Duration::from_millis(200);
    let (_client, server) = duplex(256);
    let started = Instant::now();
    assert!(!answer(server, DeviceOs::Linux, limit).await);
    let took = started.elapsed();
    assert!(took >= limit, "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");

    // Half the request, then nothing: same.
    let (mut client, server) = duplex(256);
    client.write_all(&REQUEST[..5]).await.unwrap();
    assert!(!answer(server, DeviceOs::Linux, limit).await);
}

// -- server and client over real loopback sockets ----------------------------

fn test_opts(os: DeviceOs) -> ServeOptions {
    ServeOptions {
        port: 0,
        os,
        request_timeout: Duration::from_millis(500),
        max_connections: MAX_CONNECTIONS,
        rescan: Duration::from_millis(50),
        accept_error_pause: Duration::from_millis(1),
        mesh_only: false,
    }
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn served(
    opts: ServeOptions,
    addrs: Arc<Mutex<BTreeSet<Ipv6Addr>>>,
) -> (ServerHandle, CancellationToken) {
    let cancel = CancellationToken::new();
    let (handle, _task) = serve(
        move || {
            let a = addrs.lock().unwrap().clone();
            async move { a }
        },
        opts,
        cancel.clone(),
    );
    (handle, cancel)
}

#[tokio::test]
async fn client_reads_the_server_word_over_loopback() {
    let addrs = Arc::new(Mutex::new([Ipv6Addr::LOCALHOST].into_iter().collect()));
    let (handle, cancel) = served(test_opts(DeviceOs::Windows), addrs).await;
    until("bound", || !handle.bound().is_empty()).await;
    let at = *handle.bound().iter().next().unwrap();
    assert_eq!(
        ask(at, CONNECT_TIMEOUT, REPLY_TIMEOUT).await,
        Some(DeviceOs::Windows)
    );
    cancel.cancel();
    until("closed", || handle.bound().is_empty()).await;
    assert_eq!(ask(at, CONNECT_TIMEOUT, REPLY_TIMEOUT).await, None);
}

#[tokio::test]
async fn mesh_only_server_listens_on_no_loopback_and_wildcard_address() {
    let addrs = Arc::new(Mutex::new(
        [Ipv6Addr::LOCALHOST, Ipv6Addr::UNSPECIFIED]
            .into_iter()
            .collect(),
    ));
    let mut opts = test_opts(DeviceOs::Linux);
    opts.mesh_only = true;
    let (handle, cancel) = served(opts, addrs.clone()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(handle.bound().is_empty());
    cancel.cancel();

    // Even in test mode, `::` is never bound.
    let (handle, cancel) = served(test_opts(DeviceOs::Linux), addrs).await;
    until("bound", || !handle.bound().is_empty()).await;
    assert!(
        handle
            .bound()
            .iter()
            .all(|a| a.ip() == IpAddr::V6(Ipv6Addr::LOCALHOST)),
        "{:?}",
        handle.bound()
    );
    cancel.cancel();
}

#[tokio::test]
async fn mesh_only_server_closes_a_loopback_client_without_reply() {
    // Bound on ::1 by hand, as the server would bind a mesh address; the
    // accept loop with mesh_only refuses the ::1 client.
    let (listener, at) = bind(Ipv6Addr::LOCALHOST, 0).unwrap();
    let mut opts = test_opts(DeviceOs::Linux);
    opts.mesh_only = true;
    let token = CancellationToken::new();
    tokio::spawn(accept_loop(
        listener,
        Arc::new(Semaphore::new(4)),
        opts,
        token.clone(),
    ));
    assert_eq!(ask(at, CONNECT_TIMEOUT, REPLY_TIMEOUT).await, None);
    token.cancel();
}

#[tokio::test]
async fn address_gone_closes_the_listener_and_a_new_one_is_bound() {
    let addrs = Arc::new(Mutex::new([Ipv6Addr::LOCALHOST].into_iter().collect()));
    let (handle, cancel) = served(test_opts(DeviceOs::Macos), addrs.clone()).await;
    until("bound", || !handle.bound().is_empty()).await;
    let at = *handle.bound().iter().next().unwrap();

    // Standby: no address.
    addrs.lock().unwrap().clear();
    handle.rescan();
    until("closed", || handle.bound().is_empty()).await;
    assert_eq!(ask(at, CONNECT_TIMEOUT, REPLY_TIMEOUT).await, None);

    // Back: bound again.
    addrs.lock().unwrap().insert(Ipv6Addr::LOCALHOST);
    handle.rescan();
    until("bound again", || !handle.bound().is_empty()).await;
    let at = *handle.bound().iter().next().unwrap();
    assert_eq!(
        ask(at, CONNECT_TIMEOUT, REPLY_TIMEOUT).await,
        Some(DeviceOs::Macos)
    );
    cancel.cancel();
}

#[tokio::test]
async fn a_failed_bind_is_tried_again_and_serves_nothing_meanwhile() {
    // Hold a port, then ask the server for the same address and port.
    let blocker = std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    let port = blocker.local_addr().unwrap().port();
    let mut opts = test_opts(DeviceOs::Linux);
    opts.port = port;
    let addrs = Arc::new(Mutex::new([Ipv6Addr::LOCALHOST].into_iter().collect()));
    let (handle, cancel) = served(opts, addrs).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(handle.bound().is_empty());
    drop(blocker);
    until("bound after the port was freed", || {
        !handle.bound().is_empty()
    })
    .await;
    cancel.cancel();
}

#[tokio::test]
async fn more_than_the_cap_at_once_are_closed_without_reply() {
    let addrs = Arc::new(Mutex::new([Ipv6Addr::LOCALHOST].into_iter().collect()));
    let mut opts = test_opts(DeviceOs::Linux);
    opts.request_timeout = Duration::from_secs(5);
    let (handle, cancel) = served(opts, addrs).await;
    until("bound", || !handle.bound().is_empty()).await;
    let at = *handle.bound().iter().next().unwrap();

    // Four silent clients hold every slot.
    let mut held = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        held.push(TcpStream::connect(at).await.unwrap());
    }
    // Give the server time to accept them all.
    tokio::time::sleep(Duration::from_millis(300)).await;
    // A fifth gets no answer (closed at once, well before its own limit).
    let started = Instant::now();
    assert_eq!(ask(at, CONNECT_TIMEOUT, Duration::from_secs(4)).await, None);
    assert!(started.elapsed() < Duration::from_secs(3));

    // Slots free again: answered.
    drop(held);
    let mut answered = None;
    for _ in 0..50 {
        answered = ask(at, CONNECT_TIMEOUT, REPLY_TIMEOUT).await;
        if answered.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(answered, Some(DeviceOs::Linux));
    cancel.cancel();
}

// -- client against hand-made servers ------------------------------------------

/// A one-shot server on `::1` that reads the request and writes `reply`
/// after `delay`.
async fn fake(reply: &'static [u8], delay: Duration) -> SocketAddr {
    let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; REQUEST.len()];
        let _ = s.read_exact(&mut buf).await;
        assert_eq!(&buf, REQUEST);
        tokio::time::sleep(delay).await;
        let _ = s.write_all(reply).await;
        let _ = s.shutdown().await;
        // Keep the socket a moment so a client still reading sees EOF.
        tokio::time::sleep(Duration::from_millis(100)).await;
    });
    at
}

#[tokio::test]
async fn client_takes_exact_lines_only() {
    let ok = fake(b"macos\n", Duration::ZERO).await;
    assert_eq!(
        ask(ok, CONNECT_TIMEOUT, REPLY_TIMEOUT).await,
        Some(DeviceOs::Macos)
    );
    for bad in [
        &b"macos"[..],
        b"Windows\n",
        b"linux\nlinux\n",
        b"0123456789abcdefghij\n",
        b"",
    ] {
        let at = fake(bad, Duration::ZERO).await;
        assert_eq!(
            ask(at, CONNECT_TIMEOUT, REPLY_TIMEOUT).await,
            None,
            "{bad:?}"
        );
    }
}

#[tokio::test]
async fn client_gives_up_on_a_slow_server() {
    let at = fake(b"linux\n", Duration::from_secs(3)).await;
    let started = Instant::now();
    assert_eq!(
        ask(at, CONNECT_TIMEOUT, Duration::from_millis(200)).await,
        None
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn client_without_a_listener_gets_none() {
    let free = std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    let at = free.local_addr().unwrap();
    drop(free);
    assert_eq!(ask(at, CONNECT_TIMEOUT, REPLY_TIMEOUT).await, None);
}

// -- when to ask ----------------------------------------------------------------

const PEER_IP: &str = "200:1::5";

#[test]
fn asks_a_peer_once_when_it_connects_and_shows_the_answer() {
    let mut book = ProbeBook::default();
    let t0 = Instant::now();
    let o = overview(true, &[MESH], vec![machine(1, Online::Online, PEER_IP)]);
    assert_eq!(book.plan(Some(&o), t0), vec![(id(1), ip6(PEER_IP))]);
    // Still connected: not again, neither while running nor after.
    assert!(book.plan(Some(&o), t0 + Duration::from_secs(1)).is_empty());
    book.finish(&id(1), Some(DeviceOs::Windows));
    assert!(
        book.plan(Some(&o), t0 + Duration::from_secs(600))
            .is_empty()
    );
    assert_eq!(
        book.shown(),
        [(id(1), DeviceOs::Windows)].into_iter().collect()
    );
}

#[test]
fn a_reconnect_asks_again_but_not_within_a_minute() {
    let mut book = ProbeBook::default();
    let t0 = Instant::now();
    let on = overview(true, &[MESH], vec![machine(1, Online::Online, PEER_IP)]);
    let idle = overview(true, &[MESH], vec![machine(1, Online::Unknown, PEER_IP)]);
    assert_eq!(book.plan(Some(&on), t0).len(), 1);
    book.finish(&id(1), None);
    assert!(book.shown().is_empty());

    // Drops and reconnects after 10 s: due, but the minute is not over.
    let t = |s| t0 + Duration::from_secs(s);
    assert!(book.plan(Some(&idle), t(5)).is_empty());
    assert!(book.plan(Some(&on), t(10)).is_empty());
    assert!(book.plan(Some(&on), t(59)).is_empty());
    // The minute is over and it is still connected: asked.
    assert_eq!(book.plan(Some(&on), t(60)).len(), 1);
    book.finish(&id(1), Some(DeviceOs::Linux));
    // Idle keeps the answer.
    assert!(book.plan(Some(&idle), t(70)).is_empty());
    assert_eq!(book.shown().len(), 1);
}

#[test]
fn a_reconnect_that_drops_before_the_minute_is_not_asked() {
    let mut book = ProbeBook::default();
    let t0 = Instant::now();
    let t = |s| t0 + Duration::from_secs(s);
    let on = overview(true, &[MESH], vec![machine(1, Online::Online, PEER_IP)]);
    let idle = overview(true, &[MESH], vec![machine(1, Online::Unknown, PEER_IP)]);
    assert_eq!(book.plan(Some(&on), t(0)).len(), 1);
    book.finish(&id(1), None);
    book.plan(Some(&idle), t(5));
    book.plan(Some(&on), t(10));
    book.plan(Some(&idle), t(20));
    assert!(book.plan(Some(&idle), t(100)).is_empty());
}

#[test]
fn never_more_than_two_at_once() {
    let mut book = ProbeBook::default();
    let t0 = Instant::now();
    let o = overview(
        true,
        &[MESH],
        (1..=5)
            .map(|n| machine(n, Online::Online, &format!("200:1::{n}")))
            .collect(),
    );
    let first = book.plan(Some(&o), t0);
    assert_eq!(first.len(), MAX_PROBES);
    assert!(book.plan(Some(&o), t0).is_empty());
    book.finish(&first[0].0, Some(DeviceOs::Macos));
    let next = book.plan(Some(&o), t0);
    assert_eq!(next.len(), 1);
    assert!(!first.iter().any(|f| f.0 == next[0].0));
}

#[test]
fn idle_and_offline_peers_are_not_asked() {
    let mut book = ProbeBook::default();
    let o = overview(
        true,
        &[MESH],
        vec![
            machine(1, Online::Unknown, PEER_IP),
            machine(2, Online::Offline, "200:1::6"),
        ],
    );
    assert!(book.plan(Some(&o), Instant::now()).is_empty());
}

#[test]
fn offline_peer_loses_its_answer_and_unlisted_peers_are_forgotten() {
    let mut book = ProbeBook::default();
    let t0 = Instant::now();
    let on = overview(
        true,
        &[MESH],
        vec![
            machine(1, Online::Online, PEER_IP),
            machine(2, Online::Online, "200:1::6"),
        ],
    );
    for (pid, _) in book.plan(Some(&on), t0) {
        book.finish(&pid, Some(DeviceOs::Linux));
    }
    assert_eq!(book.shown().len(), 2);
    let later = overview(true, &[MESH], vec![machine(1, Online::Offline, PEER_IP)]);
    book.plan(Some(&later), t0 + Duration::from_secs(1));
    assert!(book.shown().is_empty());
    assert_eq!(book.peers.len(), 1);
}

#[test]
fn standby_forgets_every_answer_and_asks_nobody() {
    let mut book = ProbeBook::default();
    let t0 = Instant::now();
    let on = overview(true, &[MESH], vec![machine(1, Online::Online, PEER_IP)]);
    let standby = overview(false, &[MESH], vec![machine(1, Online::Online, PEER_IP)]);
    assert_eq!(book.plan(Some(&on), t0).len(), 1);
    book.finish(&id(1), Some(DeviceOs::Windows));
    assert!(
        book.plan(Some(&standby), t0 + Duration::from_secs(1))
            .is_empty()
    );
    assert!(book.shown().is_empty());
    // Back after the minute: asked again.
    assert_eq!(book.plan(Some(&on), t0 + Duration::from_secs(61)).len(), 1);
}

#[test]
fn an_answer_arriving_after_standby_or_disconnect_is_dropped() {
    let mut book = ProbeBook::default();
    let t0 = Instant::now();
    let on = overview(true, &[MESH], vec![machine(1, Online::Online, PEER_IP)]);
    let standby = overview(false, &[MESH], vec![]);
    let idle = overview(true, &[MESH], vec![machine(1, Online::Unknown, PEER_IP)]);
    assert_eq!(book.plan(Some(&on), t0).len(), 1);
    book.plan(Some(&standby), t0);
    book.finish(&id(1), Some(DeviceOs::Windows));
    assert!(book.shown().is_empty());

    let mut book = ProbeBook::default();
    assert_eq!(book.plan(Some(&on), t0).len(), 1);
    book.plan(Some(&idle), t0);
    book.finish(&id(1), Some(DeviceOs::Windows));
    assert!(book.shown().is_empty());
    assert_eq!(book.running, 0);
}

#[test]
fn no_reading_changes_nothing_and_a_non_mesh_address_is_not_dialed() {
    let mut book = ProbeBook::default();
    assert!(book.plan(None, Instant::now()).is_empty());
    let o = overview(true, &[MESH], vec![machine(1, Online::Online, "fd00::7")]);
    assert!(book.plan(Some(&o), Instant::now()).is_empty());
    assert!(book.shown().is_empty());
    assert_eq!(book.running, 0);
}

#[test]
fn finish_for_an_unknown_or_idle_peer_changes_nothing() {
    let mut book = ProbeBook::default();
    book.finish(&id(9), Some(DeviceOs::Linux));
    assert!(book.shown().is_empty());
    assert_eq!(book.running, 0);
}

// -- `nestwork services` ---------------------------------------------------------

#[test]
fn scans_never_list_the_os_answer_as_a_service() {
    use crate::services::{Listening, ScanSkip, is_device_os_listener};
    let l = |ip: &str, port: u16| Listening {
        socket: SocketAddr::new(ip.parse().unwrap(), port),
        pid: 1,
        name: "x".into(),
        path: String::new(),
    };
    let none = ScanSkip::default();
    assert!(none.skips(&l(MESH, PORT)));
    assert!(none.skips(&l(MESH2, PORT)));
    // Only that port, only on a mesh address: anything else is a service.
    assert!(!none.skips(&l(MESH, PORT + 1)));
    assert!(!none.skips(&l("::", PORT)));
    assert!(!none.skips(&l("0.0.0.0", PORT)));
    assert!(!none.skips(&l("::1", PORT)));
    assert!(!none.skips(&l("fd00::1", PORT)));
    assert!(is_device_os_listener(&SocketAddr::new(
        IpAddr::V6(ip6(MESH)),
        PORT
    )));
    assert!(!is_device_os_listener(&SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        PORT
    )));
}

// -- review round 1 ------------------------------------------------------------

#[tokio::test]
async fn one_limit_covers_reading_the_request_and_writing_the_reply() {
    // A 1-byte pipe: the request gets through, the reply blocks because the
    // client never reads. The whole exchange ends at one limit, not two.
    let limit = Duration::from_millis(300);
    let (mut client, server) = duplex(1);
    let started = Instant::now();
    let task = tokio::spawn(answer(server, DeviceOs::Windows, limit));
    client.write_all(REQUEST).await.unwrap();
    assert!(!task.await.unwrap());
    let took = started.elapsed();
    assert!(took >= limit, "{took:?}");
    assert!(took < limit * 2 - Duration::from_millis(50), "{took:?}");
    drop(client);
}

/// An acceptor that always fails, counting its calls.
struct Failing(Arc<std::sync::atomic::AtomicU32>);

impl Accept for Failing {
    fn accept(&self) -> impl Future<Output = std::io::Result<(TcpStream, SocketAddr)>> + Send {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async { Err(std::io::Error::other("no descriptors")) }
    }
}

#[tokio::test]
async fn an_accept_loop_that_keeps_failing_gives_up_and_cancels_its_token() {
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let token = CancellationToken::new();
    let done = timeout(
        Duration::from_secs(5),
        accept_loop(
            Failing(calls.clone()),
            Arc::new(Semaphore::new(4)),
            test_opts(DeviceOs::Linux),
            token.clone(),
        ),
    )
    .await;
    assert!(done.is_ok(), "the loop must end on its own");
    assert!(token.is_cancelled());
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        MAX_ACCEPT_ERRORS
    );
}

#[test]
fn a_listener_that_gave_up_is_bound_again_at_the_next_check() {
    let wanted: BTreeSet<Ipv6Addr> = [Ipv6Addr::LOCALHOST].into_iter().collect();
    let live = CancellationToken::new();
    assert!(keeps_listener(&wanted, &Ipv6Addr::LOCALHOST, &live));
    // The accept loop cancelled its token: dropped, so the address is bound
    // again in the same check.
    let gave_up = CancellationToken::new();
    gave_up.cancel();
    assert!(!keeps_listener(&wanted, &Ipv6Addr::LOCALHOST, &gave_up));
    // An address no longer wanted: dropped.
    assert!(!keeps_listener(
        &BTreeSet::new(),
        &Ipv6Addr::LOCALHOST,
        &live
    ));
}

#[test]
fn a_connected_peer_without_an_answer_is_asked_again_every_five_minutes() {
    let mut book = ProbeBook::default();
    let t0 = Instant::now();
    let t = |s| t0 + Duration::from_secs(s);
    let on = overview(true, &[MESH], vec![machine(1, Online::Online, PEER_IP)]);
    assert_eq!(book.plan(Some(&on), t(0)).len(), 1);
    book.finish(&id(1), None);
    // Still connected: not before five minutes after the ask.
    for s in [1, 60, 120, 299] {
        assert!(book.plan(Some(&on), t(s)).is_empty(), "{s}");
    }
    assert_eq!(book.plan(Some(&on), t(300)).len(), 1);
    book.finish(&id(1), None);
    assert!(book.plan(Some(&on), t(599)).is_empty());
    assert_eq!(book.plan(Some(&on), t(600)).len(), 1);
    // An answer stops the retries.
    book.finish(&id(1), Some(DeviceOs::Windows));
    assert!(book.plan(Some(&on), t(10_000)).is_empty());
    assert_eq!(book.shown().len(), 1);
}

#[test]
fn retries_keep_the_two_at_once_cap() {
    let mut book = ProbeBook::default();
    let t0 = Instant::now();
    let o = overview(
        true,
        &[MESH],
        (1..=3)
            .map(|n| machine(n, Online::Online, &format!("200:1::{n}")))
            .collect(),
    );
    let mut asked = book.plan(Some(&o), t0);
    assert_eq!(asked.len(), MAX_PROBES);
    for (pid, _) in asked.drain(..) {
        book.finish(&pid, None);
    }
    let third = book.plan(Some(&o), t0 + Duration::from_secs(61));
    assert_eq!(third.len(), 1);
    // At the retry time the two failed ones are due while the third still
    // runs: only one more starts.
    let retry = book.plan(Some(&o), t0 + RETRY_INTERVAL);
    assert_eq!(retry.len(), 1);
}

#[test]
fn a_peer_that_reconnects_after_a_failed_ask_waits_only_the_minute() {
    let mut book = ProbeBook::default();
    let t0 = Instant::now();
    let t = |s| t0 + Duration::from_secs(s);
    let on = overview(true, &[MESH], vec![machine(1, Online::Online, PEER_IP)]);
    let idle = overview(true, &[MESH], vec![machine(1, Online::Unknown, PEER_IP)]);
    assert_eq!(book.plan(Some(&on), t(0)).len(), 1);
    book.finish(&id(1), None);
    book.plan(Some(&idle), t(30));
    assert_eq!(book.plan(Some(&on), t(61)).len(), 1);
}
