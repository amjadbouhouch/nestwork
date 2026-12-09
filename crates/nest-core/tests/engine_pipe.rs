//! The engine behind its Windows control pipe, in temp homes. Slice X-W1.
//! Windows twins of the control-boundary tests in `engine.rs` and
//! `engine_view.rs` (Unix sockets there). No Rayfish, no network, no admin.
//!
//! The client-side checks (impostor pid or proof, stale or damaged
//! `run/control.pipe`) are unit tests in `control/client.rs`; the pipe itself
//! (DACL, remote clients, first instance, identification-level client) in
//! `control/transport/pipe.rs`.

#![cfg(windows)]

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::control::transport::pipe::{Listener, PIPE_PREFIX, PROOF_LEN, Stream, random_name};
use nest_core::control::{ControlClient, ControlRequest, ControlResponse};
use nest_core::engine::{Engine, EngineHandle};
use nest_core::link::codec::{decode, encode};
use nest_testkit::homes::TempHome;
use nest_testkit::two_engines::TestEngine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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

/// The pipe record as the client reads it (msgpack named map).
#[derive(serde::Deserialize)]
struct Record {
    name: String,
    pid: u32,
    proof: Vec<u8>,
}

fn record(engine: &Engine) -> Record {
    decode(&std::fs::read(engine.paths().control_pipe()).unwrap()).unwrap()
}

/// A raw connection to `engine`'s pipe, past the engine's proof (checked:
/// the first 32 bytes are the record's).
async fn connect(engine: &Engine) -> Stream {
    let name = engine.control_endpoint().to_str().unwrap().to_owned();
    let mut s = Stream::connect(&name, Duration::from_secs(5))
        .await
        .unwrap();
    let mut proof = [0u8; PROOF_LEN];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut proof))
        .await
        .expect("no proof from the engine")
        .unwrap();
    assert_eq!(proof.as_slice(), record(engine).proof.as_slice());
    s
}

/// Read until EOF (or 5 s); returns what arrived.
async fn read_to_eof(s: &mut Stream) -> Vec<u8> {
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf))
        .await
        .expect("server did not close the connection")
        .ok();
    buf
}

async fn recv(s: &mut Stream) -> ControlResponse {
    let mut len = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut len))
        .await
        .expect("no reply")
        .unwrap();
    let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
    s.read_exact(&mut body).await.unwrap();
    decode(&body).unwrap()
}

/// The pipe record's pid; its name is the engine's pipe and its proof 32
/// bytes.
fn record_pid(e: &TestEngine) -> u32 {
    let r = record(e.engine());
    assert_eq!(r.name, e.engine().control_endpoint().to_str().unwrap());
    assert_eq!(r.proof.len(), PROOF_LEN);
    r.pid
}

#[tokio::test]
async fn status_and_pending_round_trip_over_the_pipe() {
    let e = TestEngine::start("a").await.unwrap();
    let name = e.engine().control_endpoint().to_str().unwrap().to_owned();
    assert!(name.starts_with(PIPE_PREFIX), "{name}");
    assert_eq!(record_pid(&e), std::process::id());

    let c = ControlClient::new(e.paths());
    let st = c.status().await.unwrap();
    assert_eq!(st.fingerprint, e.fingerprint());
    assert_eq!(st.pid, std::process::id());
    assert_eq!(st.control_socket.to_str(), Some(name.as_str()));
    assert_eq!(st.link_socket, None, "no link socket yet");
    assert!(!st.rayfish.reachable, "no Rayfish in tests");
    assert_eq!((st.approved, st.pending), (0, 0));
    assert!(c.pending().await.unwrap().is_empty());
    assert!(c.machines().await.unwrap().is_empty());
}

/// `Bridge` (NW-60): a test engine runs no IPv4 bridge (`ipv4_bridge` is off
/// in `EngineConfig::new`, so tests never listen on a mesh address) and says
/// so. Twin of `engine_view.rs`'s Unix test.
#[tokio::test]
async fn bridge_request_on_an_engine_without_the_bridge() {
    let e = TestEngine::start("a").await.unwrap();
    let s = ControlClient::new(e.paths())
        .bridge()
        .await
        .unwrap()
        .unwrap();
    assert!(!s.running && !s.checked && s.ports.is_empty(), "{s:?}");
    assert_eq!(e.engine().bridge(), s);
}

#[tokio::test]
async fn every_start_gets_a_new_random_pipe_name() {
    let a = TestEngine::start("a").await.unwrap();
    let first = a.engine().control_endpoint().to_owned();
    let home = a.stop().await;
    let a = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    assert_ne!(a.engine().control_endpoint(), first);
    ControlClient::new(a.paths()).status().await.unwrap();
}

#[tokio::test]
async fn second_engine_in_same_home_is_refused_as_already_running() {
    let a = TestEngine::start("a").await.unwrap();
    let record = std::fs::read(a.paths().control_pipe()).unwrap();
    let err = Engine::start(TestEngine::config(a.home(), "a"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, NestError::EngineAlreadyRunning { .. }),
        "{err}"
    );
    assert!(err.to_string().contains("control.pipe"), "{err}");
    // The first engine's record is untouched and it still answers.
    assert_eq!(std::fs::read(a.paths().control_pipe()).unwrap(), record);
    ControlClient::new(a.paths()).status().await.unwrap();
}

/// Another process made a pipe under the engine's name first: the start
/// fails (first-instance flag) and writes no record that could lead a client
/// there.
#[tokio::test]
async fn taken_pipe_name_fails_the_start_clearly() {
    let name = random_name().unwrap();
    let squatter = Listener::bind(&name).await.unwrap();
    let home = TempHome::new().unwrap();
    let p = home.paths().clone();
    let mut cfg = TestEngine::config(&home, "a");
    cfg.boundary.set_pipe_name(name.clone());
    let err = Engine::start(cfg).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("another process already has a pipe"), "{msg}");
    assert!(msg.contains(&name), "{msg}");
    assert!(!p.control_pipe().exists(), "a record was written");
    let err = ControlClient::new(&p).status().await.unwrap_err();
    assert!(matches!(err, NestError::EngineUnavailable { .. }), "{err}");
    drop(squatter);
    // The lock was released: a normal start works.
    let e = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    ControlClient::new(e.paths()).status().await.unwrap();
}

/// A reparse point planted at `run/control.pipe` is not written through:
/// the start fails and the junction's target stays empty.
#[tokio::test]
async fn junction_at_the_record_path_refuses_the_start() {
    let home = TempHome::new().unwrap();
    let p = home.paths().clone();
    let a = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    let home = a.stop().await;
    let target = home.root().join("elsewhere");
    std::fs::create_dir(&target).unwrap();
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(p.control_pipe())
        .arg(&target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J failed: {status}");
    let err = Engine::start(TestEngine::config(&home, "a"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("junction"), "{err}");
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    let err = ControlClient::new(&p).status().await.unwrap_err();
    assert!(err.to_string().contains("junction"), "{err}");
}

#[tokio::test]
async fn stopped_or_dropped_engine_removes_its_record_and_pipe() {
    let home = TempHome::new().unwrap();
    let a = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    let name = a.engine().control_endpoint().to_str().unwrap().to_owned();
    let home = a.stop().await;
    let p = home.paths().clone();
    assert!(!p.control_pipe().exists());
    let err = Stream::connect(&name, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound, "{err}");
    let err = ControlClient::new(&p).status().await.unwrap_err();
    assert!(matches!(err, NestError::EngineUnavailable { .. }), "{err}");

    // Dropping the handle (no `shutdown`) cleans up too.
    let handle: EngineHandle = Engine::start(TestEngine::config(&home, "a")).await.unwrap();
    assert!(p.control_pipe().exists());
    drop(handle);
    until("record removed", || !p.control_pipe().exists()).await;
}

#[tokio::test]
async fn garbage_or_oversize_frame_closes_that_connection_and_engine_lives() {
    let e = TestEngine::start("a").await.unwrap();

    let mut s = connect(e.engine()).await;
    s.write_all(&frame(b"\xc1\xc1 not msgpack")).await.unwrap();
    assert!(read_to_eof(&mut s).await.is_empty());

    let mut s = connect(e.engine()).await;
    s.write_all(&[0xff, 0xff, 0xff, 0xff, 1, 2, 3])
        .await
        .unwrap();
    assert!(read_to_eof(&mut s).await.is_empty());

    let mut s = connect(e.engine()).await;
    s.write_all(&(nest_core::control::MAX_REQUEST as u32 + 1).to_be_bytes())
        .await
        .unwrap();
    assert!(read_to_eof(&mut s).await.is_empty());

    // An unknown request type is answered, not dropped.
    #[derive(serde::Serialize)]
    struct Future {
        r#type: &'static str,
    }
    let mut s = connect(e.engine()).await;
    s.write_all(&frame(&encode(&Future { r#type: "Teleport" }).unwrap()))
        .await
        .unwrap();
    let resp = recv(&mut s).await;
    assert!(
        matches!(&resp, ControlResponse::Error(err) if err.message.contains("does not know")),
        "{resp:?}"
    );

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
    let mut s = connect(e.engine()).await;
    let t = Instant::now();
    assert!(read_to_eof(&mut s).await.is_empty());
    let took = t.elapsed();
    assert!(took >= Duration::from_millis(250), "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
    until("connection closed", || {
        e.engine().active_control_connections() == 0
    })
    .await;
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
    let engine = e.engine().clone();
    let mut held = Vec::new();
    for _ in 0..32 {
        held.push(connect(&engine).await);
    }
    until("32 connections served", || {
        engine.active_control_connections() == 32
    })
    .await;

    // The 33rd gets a "busy" answer and is closed; nothing is read from it.
    let requests = engine.control_stats().requests.load(Ordering::Relaxed);
    let err = ControlClient::new(e.paths()).status().await.unwrap_err();
    assert!(err.to_string().contains("busy"), "{err}");
    assert_eq!(
        engine.control_stats().refused_busy.load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        engine.control_stats().requests.load(Ordering::Relaxed),
        requests
    );

    // The 32 others work.
    let body = encode(&ControlRequest::Status).unwrap();
    for s in &mut held {
        s.write_all(&frame(&body)).await.unwrap();
    }
    for s in &mut held {
        let resp = recv(s).await;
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

/// S1: a burst of extra connections over the cap (8 at once, more than the
/// 4 "busy" writers): each is refused (busy, or closed before the proof),
/// none is read, and the engine keeps serving the 32 and new clients.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_burst_over_the_cap_is_refused_and_the_engine_stays_responsive() {
    let home = TempHome::new().unwrap();
    let e = TestEngine::start_with(home, "a", |c| {
        c.control.read_timeout = Duration::from_secs(30);
    })
    .await
    .unwrap();
    let engine = e.engine().clone();
    let mut held = Vec::new();
    for _ in 0..32 {
        held.push(connect(&engine).await);
    }
    until("32 connections served", || {
        engine.active_control_connections() == 32
    })
    .await;
    let requests = engine.control_stats().requests.load(Ordering::Relaxed);

    let mut burst = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let paths = e.paths().clone();
        burst.spawn(async move { ControlClient::new(&paths).status().await });
    }
    let mut busy = 0;
    while let Some(r) = burst.join_next().await {
        let msg = r.unwrap().unwrap_err().to_string();
        if msg.contains("busy") {
            busy += 1;
        } else {
            // No writer slot: closed before the proof.
            assert!(msg.contains("did not prove"), "{msg}");
        }
    }
    assert!(busy >= 1, "no extra connection was told busy");
    assert_eq!(
        engine.control_stats().refused_busy.load(Ordering::Relaxed),
        8
    );
    assert_eq!(
        engine.control_stats().requests.load(Ordering::Relaxed),
        requests,
        "a refused connection was read"
    );

    // The 32 still work, and a new client is served once they leave.
    let body = encode(&ControlRequest::Status).unwrap();
    for s in &mut held {
        s.write_all(&frame(&body)).await.unwrap();
        let resp = recv(s).await;
        assert!(matches!(resp, ControlResponse::Status(_)), "{resp:?}");
    }
    drop(held);
    until("connections closed", || {
        engine.active_control_connections() == 0
    })
    .await;
    let t = Instant::now();
    ControlClient::new(e.paths()).status().await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

/// A long-poll whose client left frees its slot at once, not at the cap
/// (`client_gone` reads the pipe on Windows).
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
    let mut s = connect(&engine).await;
    let req = ControlRequest::Watch {
        since: v.version,
        wait_ms: 0,
    };
    s.write_all(&frame(&encode(&req).unwrap())).await.unwrap();
    until("watch read", || {
        engine.control_stats().requests.load(Ordering::Relaxed) >= 2
    })
    .await;
    assert_eq!(engine.active_control_connections(), 1);
    drop(s);
    until("the watch connection closed", || {
        engine.active_control_connections() == 0
    })
    .await;
    until("no users", || engine.active_users() == 0).await;
}

/// A connection from our own user is served (the DACL let it in); the pid
/// the engine sees is the client's.
#[tokio::test]
async fn own_user_is_served_and_the_server_pid_is_the_engines() {
    let e = TestEngine::start("a").await.unwrap();
    let mut s = connect(e.engine()).await;
    assert_eq!(s.server_process_id().unwrap(), std::process::id());
    s.write_all(&frame(&encode(&ControlRequest::Pending).unwrap()))
        .await
        .unwrap();
    let resp = recv(&mut s).await;
    assert!(
        matches!(&resp, ControlResponse::Entries { entries } if entries.is_empty()),
        "{resp:?}"
    );
    assert_eq!(
        e.engine()
            .control_stats()
            .refused_uid
            .load(Ordering::Relaxed),
        0
    );
}
