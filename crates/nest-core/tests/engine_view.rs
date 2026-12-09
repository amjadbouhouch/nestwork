//! Engine view + `Watch` long-poll for the menu bar app. Slice S-M2.
//! Fake Rayfish (`FakeRay`) reached through a symlink in the temp home, so a
//! test can take "Rayfish" away and bring it back; no network, no daemon.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// fake Rayfish, test SSH server, engines or Unix sockets.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use nest_core::control::{
    ControlClient, ControlError, ControlErrorCode, ControlRequest, ControlResponse,
};
use nest_core::engine::{Engine, EngineView};
use nest_core::link::codec::{decode, encode};
use nest_testkit::fake_ray::{
    FakeRay, FakeStatus, Kind, RayConnType, RayPeerState, RayRole, Reply, connection, network, peer,
};
use nest_testkit::homes::TempHome;
use nest_testkit::two_engines::{TestEngine, TwoEngines};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// Generous bound for "promptly" on a loaded machine; every cap in these
/// tests is far above it unless the test is about the cap.
const PROMPT: Duration = Duration::from_secs(10);

/// Wait until `f` is true, up to 10 s.
async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + PROMPT;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn frame(body: &[u8]) -> Vec<u8> {
    let mut v = (body.len() as u32).to_be_bytes().to_vec();
    v.extend_from_slice(body);
    v
}

async fn send(s: &mut UnixStream, req: &ControlRequest) {
    s.write_all(&frame(&encode(req).unwrap())).await.unwrap();
}

async fn recv(s: &mut UnixStream) -> ControlResponse {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).await.unwrap();
    let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
    s.read_exact(&mut body).await.unwrap();
    decode(&body).unwrap()
}

/// A Rayfish status with one network holding these peers.
fn status_with(peers: &[(u8, &str)]) -> FakeStatus {
    FakeStatus::new(1).network(network(
        "home",
        RayRole::Member,
        peers
            .iter()
            .map(|(seed, name)| peer(*seed, Some(name), RayPeerState::Active))
            .collect(),
    ))
}

/// A status with one peer `desk` (seed 2) in `state`, linked over `conn`
/// with `rtt_ms` (no link when `state` is not active).
fn desk(state: RayPeerState, conn: RayConnType, rtt_ms: f64) -> FakeStatus {
    let mut p = peer(2, Some("desk"), state);
    if state == RayPeerState::Active {
        p.connection = Some(connection(conn, Some(rtt_ms)));
    }
    FakeStatus::new(1).network(network("home", RayRole::Member, vec![p]))
}

/// An engine whose Rayfish socket is `<home>/ray.sock`, a symlink to `ray`.
/// Polls every 100 ms while used; `watch_max_wait` as given.
struct Rig {
    ray: FakeRay,
    link: PathBuf,
    engine: TestEngine,
}

impl Rig {
    async fn start(status: FakeStatus, cap: Duration) -> Self {
        let ray = FakeRay::start();
        ray.on(Kind::status(), Reply::status(status));
        let home = TempHome::new().unwrap();
        let link = home.root().join("ray.sock");
        std::os::unix::fs::symlink(ray.socket(), &link).unwrap();
        let sock = link.clone();
        let engine = TestEngine::start_with(home, "a", |c| {
            c.ray = nest_core::ray::RayClient::new(sock).with_timeout(Duration::from_secs(2));
            c.poll_interval = Duration::from_millis(100);
            c.watch_max_wait = cap;
        })
        .await
        .unwrap();
        Self { ray, link, engine }
    }

    fn client(&self) -> ControlClient {
        ControlClient::new(self.engine.paths())
    }

    fn engine(&self) -> &Engine {
        self.engine.engine()
    }

    fn status_requests(&self) -> usize {
        self.ray
            .request_kinds()
            .iter()
            .filter(|k| k.as_str() == Kind::status().name())
            .count()
    }

    /// Rayfish goes away (socket path gone, as when the daemon stops).
    fn ray_down(&self) {
        std::fs::remove_file(&self.link).unwrap();
    }

    fn ray_up(&self) {
        std::os::unix::fs::symlink(self.ray.socket(), &self.link).unwrap();
    }
}

fn hostnames(v: &EngineView) -> Vec<String> {
    v.overview
        .as_ref()
        .map(|o| o.machines.iter().map(|m| m.name().to_owned()).collect())
        .unwrap_or_default()
}

/// Wait until the engine has read `n` control requests (a long-poll is in).
async fn requests_read(e: &Engine, n: u64) {
    until("requests read", || {
        e.control_stats().requests.load(Ordering::Relaxed) >= n
    })
    .await;
}

#[tokio::test]
async fn status_change_wakes_a_pending_watch_within_one_poll() {
    let rig = Rig::start(status_with(&[]), Duration::from_secs(20)).await;
    let c = rig.client();
    let v1 = c.overview().await.unwrap();
    assert!(v1.ray_error.is_none(), "{:?}", v1.ray_error);
    assert!(hostnames(&v1).is_empty());

    let watch = tokio::spawn({
        let c = c.clone();
        async move { c.watch(v1.version).await }
    });
    requests_read(rig.engine(), 2).await;
    let t = Instant::now();
    rig.ray
        .on(Kind::status(), Reply::status(status_with(&[(2, "desk")])));
    let v2 = tokio::time::timeout(PROMPT, watch)
        .await
        .expect("watch did not wake")
        .unwrap()
        .unwrap();
    assert!(t.elapsed() < PROMPT, "{:?}", t.elapsed());
    assert_eq!(v2.version, v1.version + 1);
    assert_eq!(hostnames(&v2), ["desk"]);
    // The overview request answers the same state.
    assert_eq!(c.overview().await.unwrap(), v2);
}

#[tokio::test]
async fn identical_status_does_not_bump_and_watch_returns_at_the_cap() {
    let cap = Duration::from_millis(600);
    let rig = Rig::start(status_with(&[(2, "desk")]), cap).await;
    let c = rig.client();
    let v1 = c.overview().await.unwrap();
    let polls = rig.status_requests();
    let t = Instant::now();
    // The client asks for a minute; the engine clamps it to its cap.
    let v2 = c
        .watch_for(v1.version, Duration::from_secs(60))
        .await
        .unwrap();
    let took = t.elapsed();
    assert_eq!(v2, v1, "same version, same content");
    assert!(took >= cap - Duration::from_millis(100), "{took:?}");
    assert!(took < PROMPT, "not clamped: {took:?}");
    // Rayfish was polled meanwhile (the open Watch counts as activity), so
    // "no bump" was decided on fresh, identical answers.
    assert!(
        rig.status_requests() >= polls + 2,
        "{} → {}",
        polls,
        rig.status_requests()
    );
}

#[tokio::test]
async fn rtt_alone_is_no_change_but_link_type_or_state_is() {
    use nest_core::ray::{Conn, Online};
    let cap = Duration::from_millis(600);
    let rig = Rig::start(desk(RayPeerState::Active, RayConnType::Direct, 4.0), cap).await;
    let c = rig.client();
    let v1 = c.overview().await.unwrap();
    let m = |v: &EngineView| v.overview.as_ref().unwrap().machines[0].clone();
    assert_eq!(m(&v1).rtt_ms, Some(4.0));

    // Only the RTT moves, over several polls: no bump, the cap is reached,
    // and the view keeps the RTT of the last change.
    rig.ray.on(
        Kind::status(),
        Reply::status(desk(RayPeerState::Active, RayConnType::Direct, 37.5)),
    );
    let polls = rig.status_requests();
    let t = Instant::now();
    let v2 = c.watch(v1.version).await.unwrap();
    assert!(
        t.elapsed() >= cap - Duration::from_millis(100),
        "{:?}",
        t.elapsed()
    );
    assert!(
        rig.status_requests() >= polls + 2,
        "Rayfish not polled meanwhile"
    );
    assert_eq!(v2, v1);
    assert_eq!(m(&v2).rtt_ms, Some(4.0), "RTT is as of the last change");

    // Direct → relay on the same machine: a change (with the RTT of now).
    rig.ray.on(
        Kind::status(),
        Reply::status(desk(RayPeerState::Active, RayConnType::Relay, 37.5)),
    );
    let v3 = c.watch_for(v2.version, PROMPT).await.unwrap();
    assert_eq!(v3.version, v2.version + 1);
    assert_eq!(
        (m(&v3).conn, m(&v3).rtt_ms),
        (Some(Conn::Relay), Some(37.5))
    );

    // Active → idle: a change.
    rig.ray.on(
        Kind::status(),
        Reply::status(desk(RayPeerState::Idle, RayConnType::Relay, 0.0)),
    );
    let v4 = c.watch_for(v3.version, PROMPT).await.unwrap();
    assert_eq!(v4.version, v3.version + 1);
    assert_eq!((m(&v4).state, m(&v4).conn), (Online::Unknown, None));
}

#[tokio::test]
async fn rayfish_down_bumps_once_and_back_bumps_again() {
    let cap = Duration::from_millis(800);
    let rig = Rig::start(status_with(&[(2, "desk")]), cap).await;
    let c = rig.client();
    let v1 = c.overview().await.unwrap();
    assert!(v1.overview.is_some() && v1.ray_error.is_none());

    rig.ray_down();
    let v2 = c.watch_for(v1.version, PROMPT).await.unwrap();
    assert_eq!(v2.version, v1.version + 1);
    assert!(v2.overview.is_none());
    let err = v2.ray_error.clone().expect("ray_error set");
    assert!(err.contains("not running"), "{err}");

    // Still down over several polls: no further bump.
    let t = Instant::now();
    let v3 = c.watch_for(v2.version, PROMPT).await.unwrap();
    assert!(t.elapsed() >= cap - Duration::from_millis(100));
    assert_eq!(v3, v2);

    rig.ray_up();
    let v4 = c.watch_for(v2.version, PROMPT).await.unwrap();
    assert_eq!(v4.version, v2.version + 1);
    assert!(v4.ray_error.is_none());
    assert_eq!(hostnames(&v4), ["desk"]);
}

#[tokio::test]
async fn since_in_the_future_or_from_another_run_returns_at_once() {
    let rig = Rig::start(status_with(&[]), Duration::from_secs(20)).await;
    let c = rig.client();
    // First call on a fresh engine: state computed before answering.
    let first = c.watch(0).await.unwrap();
    assert!(first.overview.is_some(), "{first:?}");
    for since in [u64::MAX, first.version + 1, first.version - 1] {
        let t = Instant::now();
        let v = c.watch(since).await.unwrap();
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "{since}: {:?}",
            t.elapsed()
        );
        assert_eq!(v.version, first.version);
    }
}

#[tokio::test]
async fn restarted_engine_versions_are_above_the_old_ones() {
    let home = TempHome::new().unwrap();
    let a = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    let old = ControlClient::new(a.paths()).overview().await.unwrap();
    let home = a.stop().await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let a = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    let new = ControlClient::new(a.paths()).overview().await.unwrap();
    assert!(
        new.version > old.version,
        "{} vs {}",
        new.version,
        old.version
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_watchers_all_wake_on_one_change() {
    let rig = Rig::start(status_with(&[]), Duration::from_secs(20)).await;
    let c = rig.client();
    let v1 = c.overview().await.unwrap();
    let watchers: Vec<_> = (0..5)
        .map(|_| {
            let c = c.clone();
            tokio::spawn(async move { c.watch(v1.version).await })
        })
        .collect();
    requests_read(rig.engine(), 6).await;
    rig.ray
        .on(Kind::status(), Reply::status(status_with(&[(2, "desk")])));
    for w in watchers {
        let v = tokio::time::timeout(PROMPT, w)
            .await
            .expect("a watcher did not wake")
            .unwrap()
            .unwrap();
        assert_eq!(v.version, v1.version + 1);
        assert_eq!(hostnames(&v), ["desk"]);
    }
}

#[tokio::test]
async fn approve_deny_revoke_and_new_pending_engine_bump_the_version() {
    let two = TwoEngines::start().await;
    let (a, b) = (&two.a, &two.b);
    let c = ControlClient::new(b.paths());
    let v0 = c.overview().await.unwrap();
    assert!(v0.pending_engines.is_empty());

    // a knocks: b lists it as pending (the link server writes approvals;
    // the poll loop notices within one poll).
    let w = tokio::spawn({
        let c = c.clone();
        async move { c.watch(v0.version).await }
    });
    requests_read(b.engine(), 2).await;
    assert!(a.dial(b).await.is_err());
    let v1 = tokio::time::timeout(PROMPT, w)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(v1.version, v0.version + 1);
    assert_eq!(v1.pending_engines.len(), 1);
    assert_eq!(v1.pending_engines[0].fingerprint, a.fingerprint());

    // deny → bump at once.
    let w = tokio::spawn({
        let c = c.clone();
        async move { c.watch(v1.version).await }
    });
    requests_read(b.engine(), 3).await;
    c.deny(&a.fingerprint()).await.unwrap();
    let v2 = tokio::time::timeout(PROMPT, w)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(v2.version, v1.version + 1);
    assert!(v2.pending_engines.is_empty());

    // approve (a denied engine may be approved) → bump; revoke → bump.
    c.approve(&a.fingerprint(), None).await.unwrap();
    let v3 = c.watch(v2.version).await.unwrap();
    assert_eq!((v3.version, v3.approved_engines), (v2.version + 1, 1));
    c.revoke(&a.fingerprint()).await.unwrap();
    let v4 = c.watch(v3.version).await.unwrap();
    assert_eq!((v4.version, v4.approved_engines), (v3.version + 1, 0));
    // No Rayfish in TwoEngines: its error is stable and never bumped.
    assert!(v4.ray_error.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_poll_holds_one_slot_and_does_not_starve_cli_requests() {
    let home = TempHome::new().unwrap();
    let e = TestEngine::start_with(home, "a", |c| {
        // Idle connections and the watch outlive the whole test.
        c.control.read_timeout = Duration::from_secs(60);
        c.watch_max_wait = Duration::from_secs(60);
    })
    .await
    .unwrap();
    let engine = e.engine().clone();
    let sock = e.paths().control_socket();
    let c = ControlClient::new(e.paths());
    let v = c.overview().await.unwrap();

    let mut watch = UnixStream::connect(&sock).await.unwrap();
    send(
        &mut watch,
        &ControlRequest::Watch {
            since: v.version,
            wait_ms: 0,
        },
    )
    .await;
    requests_read(&engine, 2).await;

    // Watch + 30 idle: a CLI call still gets the last slot and an answer.
    let mut held = Vec::new();
    for _ in 0..30 {
        held.push(UnixStream::connect(&sock).await.unwrap());
    }
    until("31 connections", || {
        engine.active_control_connections() == 31
    })
    .await;
    // A reply comes before the engine sees the client close, so the slot
    // is free again only a moment later: wait for it each time (Linux
    // accepts the next connect before that).
    let back_to_31 = || async {
        until("the CLI call's slot freed", || {
            engine.active_control_connections() == 31
        })
        .await
    };
    c.status().await.unwrap();
    back_to_31().await;
    c.pending().await.unwrap();
    back_to_31().await;

    // Watch + 31 idle = 32: the cap holds as before.
    held.push(UnixStream::connect(&sock).await.unwrap());
    until("32 connections", || {
        engine.active_control_connections() == 32
    })
    .await;
    let err = c.status().await.unwrap_err();
    assert!(err.to_string().contains("busy"), "{err}");
    assert_eq!(
        engine.control_stats().refused_busy.load(Ordering::Relaxed),
        1
    );

    // The held connections are served while the watch waits.
    for s in &mut held {
        send(s, &ControlRequest::Status).await;
    }
    for s in &mut held {
        let r = tokio::time::timeout(PROMPT, recv(s)).await.unwrap();
        assert!(matches!(r, ControlResponse::Status(_)), "{r:?}");
    }
    // The watch itself has not answered (nothing changed).
    let mut b = [0u8; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(200), watch.read(&mut b))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn watch_of_a_client_that_left_frees_its_slot_before_the_cap() {
    let home = TempHome::new().unwrap();
    let e = TestEngine::start_with(home, "a", |c| {
        c.watch_max_wait = Duration::from_secs(60);
    })
    .await
    .unwrap();
    let engine = e.engine().clone();
    let v = ControlClient::new(e.paths()).overview().await.unwrap();
    let mut s = UnixStream::connect(e.paths().control_socket())
        .await
        .unwrap();
    send(
        &mut s,
        &ControlRequest::Watch {
            since: v.version,
            wait_ms: 0,
        },
    )
    .await;
    requests_read(&engine, 2).await;
    assert_eq!(engine.active_control_connections(), 1);
    drop(s);
    until("the watch connection closed", || {
        engine.active_control_connections() == 0
    })
    .await;
    // The engine is no longer "in use" by it.
    until("no users", || engine.active_users() == 0).await;
}

#[tokio::test]
async fn engine_shutdown_ends_an_open_watch_promptly() {
    let home = TempHome::new().unwrap();
    let e = TestEngine::start_with(home, "a", |c| {
        c.watch_max_wait = Duration::from_secs(60);
    })
    .await
    .unwrap();
    let engine = e.engine().clone();
    let c = ControlClient::new(e.paths());
    let v = c.overview().await.unwrap();
    let over_socket = tokio::spawn({
        let c = c.clone();
        async move { c.watch(v.version).await }
    });
    let in_process = tokio::spawn({
        let engine = engine.clone();
        async move { engine.watch(v.version, Duration::from_secs(60)).await }
    });
    requests_read(&engine, 2).await;
    // The socket watch counts twice (connection + watch), the in-process one once.
    until("in-process watcher counted", || engine.active_users() >= 3).await;

    let t = Instant::now();
    e.stop().await;
    let socket_result = tokio::time::timeout(Duration::from_secs(5), over_socket)
        .await
        .expect("socket watch still open after shutdown")
        .unwrap();
    assert!(socket_result.is_err(), "{socket_result:?}");
    let view = tokio::time::timeout(Duration::from_secs(5), in_process)
        .await
        .expect("in-process watch still open after shutdown")
        .unwrap();
    assert_eq!(view.version, v.version);
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

/// The control request enum as engines before S-M2 had it (copied from
/// `control/mod.rs` at main 3dccea4), to act as an old engine.
#[derive(Debug, PartialEq, serde::Deserialize)]
#[serde(tag = "type")]
#[allow(dead_code)]
enum OldRequest {
    Status,
    Pending,
    Machines,
    Lookup {
        fingerprint: String,
    },
    Approve {
        fingerprint: String,
        #[serde(default)]
        name: Option<String>,
    },
    Deny {
        fingerprint: String,
    },
    Revoke {
        fingerprint: String,
    },
    ClipPush {
        #[serde(default)]
        peer: String,
    },
    ClipPull {
        #[serde(default)]
        peer: String,
    },
    ClipAuto {
        #[serde(default)]
        on: bool,
    },
    ClipStatus,
    ListServices {
        #[serde(default)]
        peer: String,
    },
    #[serde(other)]
    Unknown,
}

/// Serve `n` connections on `home`'s control socket as an engine from
/// before S-M2 would: an unknown request gets its Unsupported answer.
async fn old_engine(home: &TempHome, n: usize) -> tokio::task::JoinHandle<Vec<OldRequest>> {
    let paths = home.paths();
    std::fs::create_dir_all(paths.home()).unwrap();
    std::fs::set_permissions(
        paths.home(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    nest_core::control::server::prepare_run_dir(&paths.run_dir(), nix_uid(paths.home())).unwrap();
    let listener = tokio::net::UnixListener::bind(paths.control_socket()).unwrap();
    tokio::spawn(async move {
        let mut seen = Vec::new();
        for _ in 0..n {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut len = [0u8; 4];
            s.read_exact(&mut len).await.unwrap();
            let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
            s.read_exact(&mut body).await.unwrap();
            let req: OldRequest = decode(&body).unwrap();
            // What `Engine::handle` answered for `Unknown` before S-M2.
            let resp = ControlResponse::Error(ControlError::new(
                ControlErrorCode::Unsupported,
                "this engine does not know that request; is it older than the CLI?",
            ));
            s.write_all(&frame(&encode(&resp).unwrap())).await.unwrap();
            seen.push(req);
        }
        seen
    })
}

/// Owner uid of `p` (our uid; created just above).
fn nix_uid(p: &Path) -> u32 {
    std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(p).unwrap())
}

#[tokio::test]
async fn new_client_against_an_old_engine_gets_a_clear_error() {
    let home = TempHome::new().unwrap();
    let old = old_engine(&home, 2).await;
    let c = ControlClient::new(home.paths());
    for err in [
        c.watch(0).await.unwrap_err().to_string(),
        c.overview().await.unwrap_err().to_string(),
    ] {
        assert!(err.contains("older than this nestwork"), "{err}");
        assert!(err.contains("nestwork daemon"), "{err}");
    }
    // Both new requests were indeed unknown to the old enum.
    assert_eq!(
        old.await.unwrap(),
        [OldRequest::Unknown, OldRequest::Unknown]
    );
}

/// `Bridge` (NW-60): an engine older than the bridge answers Unsupported,
/// which the client reads as "no bridge" (`None`), not an error.
#[tokio::test]
async fn bridge_request_against_an_old_engine_is_none() {
    let home = TempHome::new().unwrap();
    let old = old_engine(&home, 1).await;
    let c = ControlClient::new(home.paths());
    assert_eq!(c.bridge().await.unwrap(), None);
    assert_eq!(old.await.unwrap(), [OldRequest::Unknown]);
}

/// `Bridge` on a current engine: it runs no IPv4 bridge off Windows (nor in
/// tests) and says so. Windows twin in `engine_pipe.rs`.
#[tokio::test]
async fn bridge_request_on_an_engine_without_the_bridge() {
    let e = TestEngine::start("a").await.unwrap();
    let s = ControlClient::new(e.paths())
        .bridge()
        .await
        .unwrap()
        .unwrap();
    assert!(!s.running && !s.checked && s.ports.is_empty(), "{s:?}");
}

#[tokio::test]
async fn unknown_request_from_a_newer_client_is_unsupported() {
    let e = TestEngine::start("a").await.unwrap();
    #[derive(serde::Serialize)]
    struct Newer {
        r#type: &'static str,
        since: u64,
    }
    let mut s = UnixStream::connect(e.paths().control_socket())
        .await
        .unwrap();
    s.write_all(&frame(
        &encode(&Newer {
            r#type: "WatchV2",
            since: 1,
        })
        .unwrap(),
    ))
    .await
    .unwrap();
    let ControlResponse::Error(err) = recv(&mut s).await else {
        panic!("not an error")
    };
    assert_eq!(err.code, ControlErrorCode::Unsupported);
    // The connection stays usable, as before.
    send(&mut s, &ControlRequest::Status).await;
    assert!(matches!(recv(&mut s).await, ControlResponse::Status(_)));
}
