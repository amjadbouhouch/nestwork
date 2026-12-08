//! The engine and its local control boundary, in temp homes. Slice S6.
//! No Rayfish (a socket path nothing listens on, or `FakeRay`), no network.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// fake Rayfish, test SSH server, engines or Unix sockets.
#![cfg(unix)]

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::approvals::ApprovalStore;
use nest_core::control::{ControlClient, ControlRequest, ControlResponse};
use nest_core::engine::{ApprovalsApi, Engine, EntryState};
use nest_testkit::fake_ray::{FakeRay, FakeStatus, Kind, Reply, endpoint_hex};
use nest_testkit::homes::TempHome;
use nest_testkit::two_engines::{TestEngine, TwoEngines};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// Our uid, as the owner of a file we just created.
fn uid() -> u32 {
    let t = tempfile::NamedTempFile::new().unwrap();
    std::fs::metadata(t.path()).unwrap().uid()
}

fn mode(p: &std::path::Path) -> u32 {
    std::fs::symlink_metadata(p).unwrap().mode() & 0o777
}

/// Wait until `f` is true, up to 10 s (generous for a loaded machine).
async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Frame `body` as the control protocol does.
fn frame(body: &[u8]) -> Vec<u8> {
    let mut v = (body.len() as u32).to_be_bytes().to_vec();
    v.extend_from_slice(body);
    v
}

/// Read until EOF (or 5 s); returns what arrived.
async fn read_to_eof(s: &mut UnixStream) -> Vec<u8> {
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf))
        .await
        .expect("server did not close the connection")
        .ok();
    buf
}

#[tokio::test]
async fn sockets_and_run_dir_are_private_and_status_round_trips() {
    let e = TestEngine::start("a").await.unwrap();
    let p = e.paths();
    assert_eq!(mode(&p.run_dir()), 0o700);
    assert_eq!(mode(&p.control_socket()), 0o600);
    assert_eq!(mode(&p.link_socket()), 0o600);
    assert_eq!(mode(&p.engine_lock()), 0o600);

    let st = ControlClient::new(p).status().await.unwrap();
    assert_eq!(st.fingerprint, e.fingerprint());
    assert_eq!(st.control_socket, p.control_socket());
    assert_eq!(st.link_socket, Some(p.link_socket()));
    assert!(!st.rayfish.reachable, "no Rayfish in tests");
    assert!(
        st.rayfish.detail.contains("not running"),
        "{:?}",
        st.rayfish
    );
    assert_eq!((st.approved, st.pending), (0, 0));
}

#[tokio::test]
async fn status_reports_rayfish_reachable_with_fake_daemon() {
    let ray = FakeRay::start();
    let home = TempHome::new().unwrap();
    let sock = ray.socket().to_owned();
    ray.on(Kind::status(), Reply::status(FakeStatus::new(1)));
    let e = TestEngine::start_with(home, "a", |c| {
        c.ray = nest_core::ray::RayClient::new(sock);
    })
    .await
    .unwrap();
    let st = e.engine().status().await.unwrap();
    assert!(st.rayfish.reachable, "{:?}", st.rayfish);
    assert_eq!(st.rayfish.endpoint_id, endpoint_hex(1));
    assert_eq!(st.rayfish.mesh_machines, Some(0));
}

#[tokio::test]
async fn second_engine_in_same_home_is_refused_as_already_running() {
    let a = TestEngine::start("a").await.unwrap();
    let paths = a.paths().clone();
    let cfg = TestEngine::config(a.home(), "a");
    let err = Engine::start(cfg).await.unwrap_err();
    assert!(
        matches!(err, NestError::EngineAlreadyRunning { .. }),
        "{err}"
    );
    assert!(err.to_string().contains("already running"));
    // The first engine is untouched and still answers.
    ControlClient::new(&paths).status().await.unwrap();
}

#[tokio::test]
async fn stale_sockets_from_a_killed_engine_are_removed_and_rebound() {
    let home = TempHome::new().unwrap();
    let a = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    let home = a.stop().await;
    let p = home.paths().clone();
    // A killed engine leaves both socket files behind with nobody listening.
    for s in [p.control_socket(), p.link_socket()] {
        drop(std::os::unix::net::UnixListener::bind(&s).unwrap());
        assert!(s.exists());
    }
    let a = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    ControlClient::new(a.paths()).status().await.unwrap();
    assert_eq!(mode(&p.control_socket()), 0o600);
}

#[tokio::test]
async fn run_dir_owned_by_another_uid_refuses_start() {
    // Tests cannot chown; the boundary's expected owner is changed instead,
    // so our own run/ counts as "owned by another uid".
    let home = TempHome::new().unwrap();
    let p = home.paths().clone();
    let mut cfg = TestEngine::config(&home, "a");
    cfg.boundary.set_owner_uid(uid() + 1);
    let err = Engine::start(cfg).await.expect_err("start must be refused");
    let msg = err.to_string();
    assert!(msg.contains("owned by uid"), "{msg}");
    assert!(msg.contains(&p.run_dir().display().to_string()), "{msg}");
    assert!(!p.control_socket().exists());
    assert!(!p.link_socket().exists());
}

#[tokio::test]
async fn run_dir_symlink_refuses_start() {
    let home = TempHome::new().unwrap();
    let p = home.paths().clone();
    std::fs::create_dir(p.home()).unwrap();
    std::fs::set_permissions(p.home(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let elsewhere = home.root().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&elsewhere, p.run_dir()).unwrap();
    let err = Engine::start(TestEngine::config(&home, "a"))
        .await
        .expect_err("start must be refused");
    assert!(err.to_string().contains("symlink"), "{err}");
    // NEST_HOME does not move run/, so its hint would not help (NW-17e).
    assert!(!err.to_string().contains("NEST_HOME"), "{err}");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    // A client is refused the same way.
    let err = ControlClient::new(&p)
        .status()
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("symlink") && err.contains("Remove the link"),
        "{err}"
    );
    assert!(!err.contains("NEST_HOME"), "{err}");
}

#[tokio::test]
async fn connection_from_another_uid_is_closed_without_reply() {
    let home = TempHome::new().unwrap();
    let other = uid() + 1;
    let e = TestEngine::start_with(home, "a", |c| {
        // Every peer looks like another user.
        c.boundary.set_peer_uid(Arc::new(move |_| Ok(other)));
    })
    .await
    .unwrap();
    let mut s = UnixStream::connect(e.paths().control_socket())
        .await
        .unwrap();
    // Send a valid request anyway; nothing may come back.
    let body = nest_core::link::codec::encode(&ControlRequest::Status).unwrap();
    let _ = s.write_all(&frame(&body)).await;
    assert!(read_to_eof(&mut s).await.is_empty(), "got a reply");
    let stats = e.engine().control_stats();
    assert_eq!(stats.refused_uid.load(Ordering::Relaxed), 1);
    assert_eq!(stats.requests.load(Ordering::Relaxed), 0, "a byte was read");
    // The client's call fails without a reply.
    let err = ControlClient::new(e.paths()).status().await.unwrap_err();
    assert!(err.to_string().contains("without a reply"), "{err}");
    // The link socket has the same check.
    let mut l = UnixStream::connect(e.paths().link_socket()).await.unwrap();
    assert!(read_to_eof(&mut l).await.is_empty());
    assert_eq!(
        e.engine().link_stats().refused_uid.load(Ordering::Relaxed),
        1
    );
}

#[tokio::test]
async fn credential_error_counts_as_another_uid() {
    let home = TempHome::new().unwrap();
    let e = TestEngine::start_with(home, "a", |c| {
        c.boundary
            .set_peer_uid(Arc::new(|_| Err(std::io::Error::other("no creds"))));
    })
    .await
    .unwrap();
    assert!(ControlClient::new(e.paths()).status().await.is_err());
    assert_eq!(
        e.engine()
            .control_stats()
            .refused_uid
            .load(Ordering::Relaxed),
        1
    );
}

#[tokio::test]
async fn garbage_or_oversize_frame_closes_that_connection_and_engine_lives() {
    let e = TestEngine::start("a").await.unwrap();
    let sock = e.paths().control_socket();

    // A frame whose body is not a request.
    let mut s = UnixStream::connect(&sock).await.unwrap();
    s.write_all(&frame(b"\xc1\xc1 not msgpack")).await.unwrap();
    assert!(read_to_eof(&mut s).await.is_empty());

    // Raw garbage: a header announcing 4 GiB.
    let mut s = UnixStream::connect(&sock).await.unwrap();
    s.write_all(&[0xff, 0xff, 0xff, 0xff, 1, 2, 3])
        .await
        .unwrap();
    assert!(read_to_eof(&mut s).await.is_empty());

    // Just over the request cap, body never sent: closed at once.
    let mut s = UnixStream::connect(&sock).await.unwrap();
    s.write_all(&(nest_core::control::MAX_REQUEST as u32 + 1).to_be_bytes())
        .await
        .unwrap();
    assert!(read_to_eof(&mut s).await.is_empty());

    // An unknown request type is answered, not dropped.
    #[derive(serde::Serialize)]
    struct Future {
        r#type: &'static str,
    }
    let mut s = UnixStream::connect(&sock).await.unwrap();
    let body = nest_core::link::codec::encode(&Future { r#type: "Teleport" }).unwrap();
    s.write_all(&frame(&body)).await.unwrap();
    s.shutdown().await.unwrap();
    let reply = read_to_eof(&mut s).await;
    let resp: ControlResponse = nest_core::link::codec::decode(&reply[4..]).unwrap();
    assert!(
        matches!(&resp, ControlResponse::Error(err) if err.message.contains("does not know")),
        "{resp:?}"
    );

    // The engine still serves.
    ControlClient::new(e.paths()).status().await.unwrap();
}

#[tokio::test]
async fn silent_client_is_dropped_after_the_read_timeout() {
    let home = TempHome::new().unwrap();
    let e = TestEngine::start_with(home, "a", |c| {
        c.control.read_timeout = Duration::from_millis(300);
    })
    .await
    .unwrap();
    let mut s = UnixStream::connect(e.paths().control_socket())
        .await
        .unwrap();
    let t = Instant::now();
    assert!(read_to_eof(&mut s).await.is_empty());
    assert!(
        t.elapsed() >= Duration::from_millis(250),
        "{:?}",
        t.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_33rd_concurrent_control_connection_is_refused_cleanly() {
    let home = TempHome::new().unwrap();
    let e = TestEngine::start_with(home, "a", |c| {
        // Long enough that the 32 idle connections stay open meanwhile.
        c.control.read_timeout = Duration::from_secs(30);
    })
    .await
    .unwrap();
    let sock = e.paths().control_socket();
    let mut held = Vec::new();
    for _ in 0..32 {
        held.push(UnixStream::connect(&sock).await.unwrap());
    }
    let engine = e.engine().clone();
    until("32 connections served", || {
        engine.active_control_connections() == 32
    })
    .await;

    // The 33rd gets a "busy" answer and is closed; nothing is read from it.
    let err = ControlClient::new(e.paths()).status().await.unwrap_err();
    assert!(err.to_string().contains("busy"), "{err}");
    assert_eq!(
        engine.control_stats().refused_busy.load(Ordering::Relaxed),
        1
    );

    // The 32 others work.
    let body = nest_core::link::codec::encode(&ControlRequest::Status).unwrap();
    for s in &mut held {
        s.write_all(&frame(&body)).await.unwrap();
    }
    for s in &mut held {
        let mut len = [0u8; 4];
        tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut len))
            .await
            .unwrap()
            .unwrap();
        let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
        s.read_exact(&mut body).await.unwrap();
        let resp: ControlResponse = nest_core::link::codec::decode(&body).unwrap();
        assert!(matches!(resp, ControlResponse::Status(_)), "{resp:?}");
    }
    // Freed slots are reused.
    drop(held);
    until("connections closed", || {
        engine.active_control_connections() == 0
    })
    .await;
    ControlClient::new(e.paths()).status().await.unwrap();
}

#[tokio::test]
async fn engine_not_running_is_engine_unavailable() {
    let home = TempHome::new().unwrap();
    let err = ControlClient::new(home.paths()).status().await.unwrap_err();
    assert!(matches!(err, NestError::EngineUnavailable { .. }), "{err}");
    // After a clean stop too (sockets removed).
    let a = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    let home = a.stop().await;
    assert!(!home.paths().control_socket().exists());
    assert!(!home.paths().link_socket().exists());
    let err = ControlClient::new(home.paths()).status().await.unwrap_err();
    assert!(matches!(err, NestError::EngineUnavailable { .. }), "{err}");
}

/// Dropping the handle (no `shutdown`) still removes both sockets: the accept
/// tasks are cancelled, close their listeners and remove their own files.
#[tokio::test]
async fn dropped_engine_handle_removes_its_sockets() {
    let home = TempHome::new().unwrap();
    let p = home.paths().clone();
    let handle = Engine::start(TestEngine::config(&home, "a")).await.unwrap();
    assert!(p.control_socket().exists() && p.link_socket().exists());
    drop(handle);
    until("sockets removed", || {
        !p.control_socket().exists() && !p.link_socket().exists()
    })
    .await;
}

#[tokio::test]
async fn two_engines_link_only_after_approval() {
    let two = TwoEngines::start().await;
    let (a, b) = (&two.a, &two.b);

    // Before approval: refused, and a is listed as pending on b.
    let err = a.dial(b).await.err().expect("must be refused");
    assert!(matches!(err, NestError::NotApproved { .. }), "{err}");
    let pending = ControlClient::new(b.paths()).pending().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].fingerprint, a.fingerprint());
    assert_eq!(pending[0].name, "a");
    assert!(pending[0].name_is_claimed);
    assert!(pending[0].first_seen > 0);

    // b approves a (through the control socket); a may now link to b.
    let entry = ControlClient::new(b.paths())
        .approve(&a.fingerprint(), None)
        .await
        .unwrap();
    assert_eq!(entry.state, EntryState::Approved);
    let mut link = a.dial(b).await.unwrap();
    link.ping().await.unwrap();
    // Clipboard (S8): b's test clipboard is empty, so no text comes back.
    assert_eq!(link.clipboard_get().await.unwrap().text, None);
    link.close().await;

    // The other direction still needs b approved on a.
    assert!(matches!(
        b.dial(a).await.err().unwrap(),
        NestError::NotApproved { .. }
    ));
    two.approve_each_other().await;
    b.dial(a).await.unwrap().ping().await.unwrap();
    a.dial(b).await.unwrap().ping().await.unwrap();
    let machines = ControlClient::new(a.paths()).machines().await.unwrap();
    assert_eq!(machines.len(), 1);
    assert_eq!(machines[0].fingerprint, b.fingerprint());
}

#[tokio::test]
async fn deny_and_revoke_through_control_cut_the_link() {
    let two = TwoEngines::start().await;
    let (a, b) = (&two.a, &two.b);
    two.approve_each_other().await;
    let mut open = a.dial(b).await.unwrap();
    open.ping().await.unwrap();
    let c = ControlClient::new(b.paths());
    let e = c.revoke(&a.fingerprint()).await.unwrap();
    assert_eq!(e.state, EntryState::Denied);
    // The open connection is cut at its next request; new ones are refused.
    assert!(open.ping().await.is_err());
    assert!(a.dial(b).await.is_err());
    assert!(c.machines().await.unwrap().is_empty());
}

#[tokio::test]
async fn approve_unknown_or_short_fingerprint_is_a_clear_error() {
    let e = TestEngine::start("a").await.unwrap();
    let other = TestEngine::start("x").await.unwrap();
    let c = ControlClient::new(e.paths());
    let err = c.approve(&other.fingerprint(), None).await.unwrap_err();
    assert!(matches!(err, NestError::UnknownEngine { .. }), "{err}");
    assert!(err.to_string().contains("nestwork pending"), "{err}");
    assert!(err.to_string().contains(&other.fingerprint()), "{err}");
    let err = c.lookup("nest:AB").await.unwrap_err();
    assert!(err.to_string().contains("at least 8"), "{err}");
}

#[tokio::test]
async fn approve_while_engine_down_works_and_engine_sees_it() {
    let two = TwoEngines::start().await;
    let a_fp = two.a.fingerprint();
    // a asks b; b lists it as pending.
    assert!(two.a.dial(&two.b).await.is_err());
    let TwoEngines { a, b } = two;
    let b_home = b.stop().await;

    // Engine down: the CLI path works on the file (with the file lock).
    let err = ControlClient::new(b_home.paths())
        .pending()
        .await
        .unwrap_err();
    assert!(matches!(err, NestError::EngineUnavailable { .. }));
    let offline = ApprovalsApi::new(ApprovalStore::new(b_home.paths()));
    assert_eq!(
        offline.lookup(&a_fp).await.unwrap().state,
        EntryState::Pending
    );
    offline.approve(&a_fp, None).await.unwrap();

    let b = TestEngine::start_with(b_home, "b", |_| {}).await.unwrap();
    a.dial(&b).await.unwrap().ping().await.unwrap();

    // While it runs, a change made on the file by another store (another
    // process) is seen at the next admission: one snapshot refresh.
    offline.revoke(&a_fp).await.unwrap();
    assert!(a.dial(&b).await.is_err());
    offline.approve(&a_fp, None).await.unwrap();
    a.dial(&b).await.unwrap().ping().await.unwrap();
}

#[tokio::test]
async fn rayfish_is_polled_only_while_the_engine_is_used() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(FakeStatus::new(1)));
    let sock = ray.socket().to_owned();
    let home = TempHome::new().unwrap();
    let e = TestEngine::start_with(home, "a", |c| {
        c.ray = nest_core::ray::RayClient::new(sock);
        c.poll_interval = Duration::from_millis(50);
    })
    .await
    .unwrap();
    let status_count = || {
        ray.request_kinds()
            .iter()
            .filter(|k| k.as_str() == Kind::status().name())
            .count()
    };
    // Idle: no polling at all.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(status_count(), 0, "polled while idle");

    // In use: polled repeatedly.
    let guard = e.engine().activity();
    until("several polls", || status_count() >= 3).await;
    drop(guard);
    // Idle again: at most one in-flight poll finishes, then nothing.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let settled = status_count();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(status_count(), settled, "polled after the last user left");
    assert_eq!(e.engine().active_users(), 0);
}

#[tokio::test]
async fn shutdown_does_not_wait_for_a_silent_rayfish() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::hang());
    let sock = ray.socket().to_owned();
    let home = TempHome::new().unwrap();
    let e = TestEngine::start_with(home, "a", |c| {
        // Far longer than shutdown's own wait for each task (5 s): a poll
        // stuck on this request would show as a slow shutdown.
        c.ray = nest_core::ray::RayClient::new(sock).with_timeout(Duration::from_secs(60));
        c.poll_interval = Duration::from_millis(50);
    })
    .await
    .unwrap();
    let guard = e.engine().activity();
    until("the poll's Rayfish request", || {
        ray.request_kinds()
            .iter()
            .any(|k| k.as_str() == Kind::status().name())
    })
    .await;
    drop(guard);
    let t = Instant::now();
    e.stop().await;
    let took = t.elapsed();
    assert!(
        took < Duration::from_secs(3),
        "shutdown waited {took:?} for Rayfish"
    );
}

#[tokio::test]
async fn link_identity_is_learned_from_rayfish_when_not_given() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(FakeStatus::new(1)));
    let sock = ray.socket().to_owned();
    let home = TempHome::new().unwrap();
    let e = TestEngine::start_with(home, "a", |c| {
        c.ray = nest_core::ray::RayClient::new(sock);
        c.local = None;
    })
    .await
    .unwrap();
    assert_eq!(e.engine().local_info().endpoint_id, "");
    // A link connection makes the engine ask Rayfish who it is.
    let mut s = UnixStream::connect(e.paths().link_socket()).await.unwrap();
    s.write_all(&[0, 0, 0, 0]).await.unwrap();
    let engine = e.engine().clone();
    until("local info learned", || {
        !engine.local_info().endpoint_id.is_empty()
    })
    .await;
    assert_eq!(engine.local_info().endpoint_id, endpoint_hex(1));
}
