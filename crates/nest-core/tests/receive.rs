//! Auto-accept of files by a running engine (`ray::receive`, slice F-2)
//! against the strict fake daemon, in temp homes. The Downloads folder is a
//! temp folder (`ReceiveOptions::folder`); checks run every 50 ms.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nest_core::control::{ControlRequest, ControlResponse};
use nest_core::engine::EngineConfig;
use nest_core::ray::RayClient;
use nest_core::ray::mutate::{RayAdmin, SocketOwner};
use nest_core::ray::receive::{FilesSettings, NOT_ENOUGH_SPACE, ReceiveOptions, ReceiveView};
use nest_testkit::fake_ray::{FakeRay, FakeStatus, Kind, RayMessage, Reply, network, peer};
use nest_testkit::homes::TempHome;
use nest_testkit::two_engines::TestEngine;
use ray_proto::ipc::{NetworkRole, PeerState};

/// Generous for a loaded machine.
const PROMPT: Duration = Duration::from_secs(10);
const EVERY: Duration = Duration::from_millis(50);

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + PROMPT;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn roster(active: bool) -> FakeStatus {
    let mut s = FakeStatus::new(1).network(network(
        "home",
        NetworkRole::Member,
        vec![peer(2, Some("desktop"), PeerState::Active)],
    ));
    s.active = active;
    s
}

fn fake(active: bool) -> FakeRay {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(roster(active)));
    ray
}

fn options(socket: &Path, folder: &Path) -> ReceiveOptions {
    let admin = RayAdmin::new(RayClient::new(socket)).with_socket_owner(SocketOwner::CurrentUser);
    ReceiveOptions {
        folder: Some(folder.to_owned()),
        every: EVERY,
        every_down: Duration::from_millis(200),
        margin: 0,
        accept_wait: Duration::from_secs(5),
        ..ReceiveOptions::new(admin)
    }
}

fn configure(socket: &Path, folder: &Path) -> impl FnOnce(&mut EngineConfig) {
    let socket = socket.to_owned();
    let folder = folder.to_owned();
    move |cfg| {
        cfg.ray = RayClient::new(&socket).with_timeout(Duration::from_secs(2));
        cfg.receive = Some(options(&socket, &folder));
    }
}

async fn start(ray: &FakeRay, home: TempHome, folder: &Path) -> TestEngine {
    TestEngine::start_with(home, "me", configure(ray.socket(), folder))
        .await
        .unwrap()
}

fn accept_requests(ray: &FakeRay) -> usize {
    ray.request_kinds()
        .iter()
        .filter(|k| *k == "AcceptFile")
        .count()
}

/// The receiving as last published (empty until the first check).
fn receive_view(e: &TestEngine) -> ReceiveView {
    e.engine()
        .current_view()
        .receive
        .as_deref()
        .cloned()
        .unwrap_or_default()
}

/// Let a few checks run.
async fn some_checks() {
    tokio::time::sleep(EVERY * 8).await;
}

fn downloads() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("Downloads");
    (tmp, folder)
}

#[tokio::test]
async fn approval_off_saves_an_offer_into_downloads_and_marks_it() {
    let ray = fake(true);
    ray.set_accept_writes(true);
    let id = ray.add_incoming_file(2, "photo.jpg", 12);
    let (_tmp, folder) = downloads();
    let e = start(&ray, TempHome::new().unwrap(), &folder).await;
    until("the accept", || !ray.file_accepts().is_empty()).await;
    let accepts = ray.file_accepts();
    assert_eq!(accepts.len(), 1);
    assert_eq!(accepts[0].id, id);
    assert_eq!(
        accepts[0].output.as_deref(),
        Some(folder.to_str().unwrap()),
        "always an explicit folder: the user's Downloads"
    );
    let file = folder.join("photo.jpg");
    until("the file in the received list", || {
        receive_view(&e)
            .recent
            .iter()
            .any(|r| r.name == "photo.jpg")
    })
    .await;
    let v = receive_view(&e);
    assert_eq!(v.recent[0].path, file.to_string_lossy());
    assert!(v.recent[0].fresh);
    assert!(!v.require_approval);
    assert_eq!(v.notes, []);
    assert!(file.is_file());
    #[cfg(windows)]
    {
        let mut stream = file.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        assert_eq!(
            std::fs::read_to_string(PathBuf::from(stream)).unwrap(),
            nest_core::ray::receive::ZONE_IDENTIFIER
        );
    }
    #[cfg(target_os = "macos")]
    {
        let f = std::fs::File::open(&file).unwrap();
        let mut buf = [0u8; 256];
        let n = rustix::fs::fgetxattr(&f, "com.apple.quarantine", &mut buf[..]).unwrap();
        assert!(
            std::str::from_utf8(&buf[..n])
                .unwrap()
                .contains(";Nestwork;")
        );
    }
    some_checks().await;
    assert_eq!(accept_requests(&ray), 1, "accepted once");
    e.stop().await;
}

#[tokio::test]
async fn two_offers_at_once_and_a_third_waits_for_a_slot() {
    let ray = fake(true);
    // Each receive takes 1 s (Rayfish answers when the file is saved).
    ray.set_accept_delay(Duration::from_secs(1));
    let a = ray.add_incoming_file(2, "a.bin", 1);
    let b = ray.add_incoming_file(2, "b.bin", 1);
    let c = ray.add_incoming_file(2, "c.bin", 1);
    let (_tmp, folder) = downloads();
    let started = Instant::now();
    let e = start(&ray, TempHome::new().unwrap(), &folder).await;
    until("two accepts", || ray.file_accepts().len() == 2).await;
    // The two accepts run at once, so they reach Rayfish in either order.
    let mut first: Vec<u64> = ray.file_accepts().iter().map(|x| x.id).collect();
    first.sort_unstable();
    assert_eq!(first, [a, b], "the two oldest, at once");
    // While both receive, the third waits.
    tokio::time::sleep(Duration::from_millis(400)).await;
    if started.elapsed() < Duration::from_millis(900) {
        assert_eq!(ray.file_accepts().len(), 2, "the third waits for a slot");
    }
    until("the third accept", || ray.file_accepts().len() == 3).await;
    assert_eq!(ray.file_accepts()[2].id, c);
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "not before a slot was free"
    );
    e.stop().await;
}

#[tokio::test]
async fn free_space_below_the_margin_leaves_the_offer_waiting_with_the_reason() {
    let ray = fake(true);
    let id = ray.add_incoming_file(2, "big.iso", 10);
    let (_tmp, folder) = downloads();
    let e = TestEngine::start_with(TempHome::new().unwrap(), "me", |cfg| {
        configure(ray.socket(), &folder)(cfg);
        if let Some(r) = cfg.receive.as_mut() {
            // No volume has this much room.
            r.margin = u64::MAX;
        }
    })
    .await
    .unwrap();
    until("the reason", || receive_view(&e).note(id).is_some()).await;
    assert_eq!(receive_view(&e).note(id), Some(NOT_ENOUGH_SPACE));
    some_checks().await;
    assert_eq!(accept_requests(&ray), 0);
    assert_eq!(ray.incoming_files().len(), 1, "still waiting");
    e.stop().await;
}

#[tokio::test]
async fn a_failed_accept_is_left_waiting_with_the_reason_and_not_retried() {
    let ray = fake(true);
    ray.on(
        Kind::of(&RayMessage::AcceptFile {
            id: 0,
            output: None,
        }),
        Reply::error("cannot save the file: disk on fire"),
    );
    let id = ray.add_incoming_file(2, "a.txt", 3);
    let (_tmp, folder) = downloads();
    let e = start(&ray, TempHome::new().unwrap(), &folder).await;
    until("the reason", || receive_view(&e).note(id).is_some()).await;
    let note = receive_view(&e).note(id).unwrap().to_owned();
    assert!(note.contains("disk on fire"), "{note}");
    some_checks().await;
    assert_eq!(accept_requests(&ray), 1, "tried once, no retry loop");
    assert_eq!(
        ray.incoming_files().len(),
        1,
        "left waiting for a manual Accept"
    );
    e.stop().await;
}

#[tokio::test]
async fn an_engine_restart_tries_each_waiting_offer_once_again() {
    let ray = fake(true);
    ray.on(
        Kind::of(&RayMessage::AcceptFile {
            id: 0,
            output: None,
        }),
        Reply::error("cannot save the file: busy"),
    );
    ray.add_incoming_file(2, "a.txt", 3);
    let (_tmp, folder) = downloads();
    let e = start(&ray, TempHome::new().unwrap(), &folder).await;
    until("the first try", || accept_requests(&ray) == 1).await;
    some_checks().await;
    let home = e.stop().await;
    assert_eq!(accept_requests(&ray), 1);
    // The next run: once more, then never again.
    let e = start(&ray, home, &folder).await;
    until("the second try", || accept_requests(&ray) == 2).await;
    some_checks().await;
    assert_eq!(accept_requests(&ray), 2);
    e.stop().await;
}

#[tokio::test]
async fn offers_waiting_at_start_are_accepted_once() {
    let ray = fake(true);
    ray.add_incoming_file(2, "a.txt", 3);
    ray.add_incoming_file(2, "b.txt", 3);
    let (_tmp, folder) = downloads();
    let e = start(&ray, TempHome::new().unwrap(), &folder).await;
    until("both accepts", || ray.file_accepts().len() == 2).await;
    let home = e.stop().await;
    let e = start(&ray, home, &folder).await;
    some_checks().await;
    assert_eq!(accept_requests(&ray), 2, "nothing accepted twice");
    e.stop().await;
}

#[tokio::test]
async fn approval_on_accepts_nothing_and_switching_it_off_accepts_the_waiting_ones() {
    let ray = fake(true);
    ray.add_incoming_file(2, "a.txt", 3);
    ray.add_incoming_file(2, "b.txt", 3);
    let (_tmp, folder) = downloads();
    let home = TempHome::new().unwrap();
    std::fs::create_dir_all(home.root()).unwrap();
    FilesSettings {
        require_approval: true,
    }
    .save(home.paths())
    .unwrap();
    let e = start(&ray, home, &folder).await;
    until("the setting in the view", || {
        e.engine()
            .current_view()
            .receive
            .as_ref()
            .is_some_and(|r| r.require_approval)
    })
    .await;
    some_checks().await;
    assert_eq!(accept_requests(&ray), 0, "nothing accepted while on");
    // Off through the control protocol, as the app and the CLI do.
    match e
        .engine()
        .handle(ControlRequest::FilesApproval { on: false })
        .await
    {
        ControlResponse::Receive(v) => assert!(!v.require_approval),
        other => panic!("{other:?}"),
    }
    until("both accepts", || ray.file_accepts().len() == 2).await;
    assert!(!FilesSettings::load(e.paths()).unwrap().require_approval);
    // And on again: a new offer waits.
    e.engine().files_approval(true).await.unwrap();
    ray.add_incoming_file(2, "c.txt", 3);
    some_checks().await;
    assert_eq!(accept_requests(&ray), 2);
    e.stop().await;
}

#[tokio::test]
async fn a_corrupt_settings_file_means_approval_off() {
    let ray = fake(true);
    ray.add_incoming_file(2, "a.txt", 3);
    let (_tmp, folder) = downloads();
    let home = TempHome::new().unwrap();
    FilesSettings::default().save(home.paths()).unwrap();
    // Corrupt content in a private file: rewrite it through the same API by
    // saving, then appending garbage keeps the DACL / mode.
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(home.paths().files_settings())
            .unwrap();
        f.write_all(b"\n[[[ not toml").unwrap();
    }
    let e = start(&ray, home, &folder).await;
    until("the accept", || ray.file_accepts().len() == 1).await;
    let v = receive_view(&e);
    assert!(!v.require_approval);
    assert!(v.settings_error.unwrap().contains("approval off"));
    e.stop().await;
}

#[tokio::test]
async fn standby_makes_no_accept_attempt() {
    let ray = fake(false);
    ray.add_incoming_file(2, "a.txt", 3);
    let (_tmp, folder) = downloads();
    let e = start(&ray, TempHome::new().unwrap(), &folder).await;
    until("the pause reason", || {
        receive_view(&e).paused.as_deref() == Some("Rayfish is on standby")
    })
    .await;
    some_checks().await;
    assert_eq!(accept_requests(&ray), 0);
    assert_eq!(receive_view(&e).notes, [], "no error for standby");
    e.stop().await;
}

#[tokio::test]
async fn rayfish_down_makes_no_accept_attempt_and_no_error_spam() {
    let (_tmp, folder) = downloads();
    let home = TempHome::new().unwrap();
    let missing = home.root().join("no-rayfish.sock");
    let e = TestEngine::start_with(home, "me", configure(&missing, &folder))
        .await
        .unwrap();
    until("the pause reason", || {
        receive_view(&e).paused.as_deref() == Some("Rayfish does not answer")
    })
    .await;
    assert_eq!(receive_view(&e).notes, []);
    e.stop().await;
}

#[tokio::test]
async fn an_engine_without_auto_accept_shows_none_and_still_saves_the_setting() {
    let e = TestEngine::start("me").await.unwrap();
    assert_eq!(e.engine().view().await.receive, None);
    let v = e.engine().files_approval(true).await.unwrap();
    assert!(v.require_approval);
    assert!(FilesSettings::load(e.paths()).unwrap().require_approval);
    e.stop().await;
}
