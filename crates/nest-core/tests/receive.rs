//! Auto-accept of files by a running engine (`ray::receive`, slice F-2)
//! against the strict fake daemon, in temp homes. The Downloads folder is a
//! temp folder (`ReceiveOptions::folder`); checks run every 50 ms.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nest_core::control::{ControlRequest, ControlResponse};
use nest_core::engine::EngineConfig;
use nest_core::ray::RayClient;
use nest_core::ray::mutate::{RayAdmin, SocketOwner};
use nest_core::ray::receive::{
    FilesSettings, NEEDS_OK, NOT_ENOUGH_SPACE, ReceiveOptions, ReceiveView, too_many_from,
};
use nest_testkit::fake_ray::{
    FakeRay, FakeStatus, Kind, RayMessage, Reply, network, peer, short_hex,
};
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

/// The mark Nestwork leaves on a received file, as this OS reads it
/// (Linux has none: true).
fn has_mark(file: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut stream = file.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        std::fs::read_to_string(PathBuf::from(stream))
            .ok()
            .as_deref()
            == Some(nest_core::ray::receive::ZONE_IDENTIFIER)
    }
    #[cfg(target_os = "macos")]
    {
        let f = std::fs::File::open(file).unwrap();
        let mut buf = [0u8; 256];
        rustix::fs::fgetxattr(&f, "com.apple.quarantine", &mut buf[..])
            .is_ok_and(|n| String::from_utf8_lossy(&buf[..n]).contains(";Nestwork;"))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = file;
        true
    }
}

/// Review F-2 r1 #1: a receive still running when the accept's wait ends
/// is marked once Rayfish lists it done, at the canonical path Rayfish
/// lists (`\\?\C:\…` on Windows; through the link on Unix).
#[tokio::test]
async fn a_slow_receive_is_marked_when_rayfish_lists_it_done() {
    let ray = fake(true);
    ray.set_accept_writes(true);
    ray.set_accept_delay(Duration::from_millis(1500));
    let id = ray.add_incoming_file(2, "movie.mkv", 40);
    let (tmp, folder) = downloads();
    // Unix: Downloads is a link to the real folder, so the listed path
    // differs from the one Nestwork names (as `\\?\` does on Windows).
    #[cfg(unix)]
    {
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &folder).unwrap();
    }
    #[cfg(not(unix))]
    let _ = &tmp;
    let e = TestEngine::start_with(TempHome::new().unwrap(), "me", |cfg| {
        configure(ray.socket(), &folder)(cfg);
        if let Some(r) = cfg.receive.as_mut() {
            r.accept_wait = Duration::from_millis(200);
        }
    })
    .await
    .unwrap();
    until("the accept", || !ray.file_accepts().is_empty()).await;
    assert_eq!(ray.file_accepts()[0].id, id);
    let file = folder.join("movie.mkv");
    until("the file in the received list", || {
        receive_view(&e)
            .recent
            .iter()
            .any(|r| r.name == "movie.mkv")
    })
    .await;
    let list = RayClient::new(ray.socket()).list_files(None).await.unwrap();
    let listed = list
        .transfers
        .iter()
        .find_map(|t| t.destination.clone())
        .expect("listed done");
    assert_ne!(listed, file, "Rayfish lists it canonical");
    assert_eq!(listed, std::fs::canonicalize(&file).unwrap());
    let v = receive_view(&e);
    assert_eq!(v.recent[0].path, file.to_string_lossy());
    assert!(!v.recent[0].unmarked);
    assert!(has_mark(&file));
    e.stop().await;
}

/// A receive the app or the CLI accepted and left running is followed by
/// the engine (`FilesWatch`), into the folder that accept named.
#[tokio::test]
async fn a_receive_the_app_left_running_is_marked_by_the_engine() {
    let ray = fake(true);
    ray.set_accept_writes(true);
    let (_tmp, folder) = downloads();
    let home = TempHome::new().unwrap();
    std::fs::create_dir_all(home.root()).unwrap();
    FilesSettings {
        require_approval: true,
    }
    .save(home.paths())
    .unwrap();
    let e = start(&ray, home, &folder).await;
    ray.set_accept_delay(Duration::from_millis(1500));
    let id = ray.add_incoming_file(2, "notes.pdf", 7);
    let picked = folder.parent().unwrap().join("picked");
    let admin =
        RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser);
    let (got, watch) = admin
        .accept_file_watched(id, &picked, Duration::from_millis(200))
        .await
        .unwrap();
    assert!(
        matches!(got, nest_core::ray::transfer::Accepted::Receiving),
        "{got:?}"
    );
    assert_eq!(watch.folder, picked);
    match e
        .engine()
        .handle(ControlRequest::FilesWatch { watch })
        .await
    {
        ControlResponse::Receive(_) => {}
        other => panic!("{other:?}"),
    }
    until("the file in the received list", || {
        receive_view(&e)
            .recent
            .iter()
            .any(|r| r.name == "notes.pdf")
    })
    .await;
    let file = picked.join("notes.pdf");
    assert_eq!(receive_view(&e).recent[0].path, file.to_string_lossy());
    assert!(has_mark(&file));
    e.stop().await;
}

/// Review F-2 r1 #3: names Windows' shell acts on, and names with
/// direction controls, wait for a click whatever the setting.
#[tokio::test]
async fn a_risky_name_waits_for_an_ok() {
    let ray = fake(true);
    let lnk = ray.add_incoming_file(2, "Documents.LNK. ", 3);
    let bidi = ray.add_incoming_file(2, "invoice\u{202e}fdp.exe", 3);
    let fine = ray.add_incoming_file(2, "a.txt", 3);
    let (_tmp, folder) = downloads();
    let e = start(&ray, TempHome::new().unwrap(), &folder).await;
    until("the accept", || !ray.file_accepts().is_empty()).await;
    until("the reasons", || {
        let v = receive_view(&e);
        v.note(lnk).is_some() && v.note(bidi).is_some()
    })
    .await;
    some_checks().await;
    let v = receive_view(&e);
    assert_eq!(v.note(lnk), Some(NEEDS_OK));
    assert_eq!(v.note(bidi), Some(NEEDS_OK));
    let accepted: Vec<u64> = ray.file_accepts().iter().map(|a| a.id).collect();
    assert_eq!(accepted, [fine]);
    assert_eq!(ray.incoming_files().len(), 2, "both still waiting");
    e.stop().await;
}

/// Review F-2 r1 #6: at most 100 files per sender per hour; zero-byte
/// files count.
#[tokio::test]
async fn a_sender_gets_a_hundred_files_an_hour() {
    let ray = fake(true);
    let ids: Vec<u64> = (0..101)
        .map(|i| ray.add_incoming_file(2, &format!("f{i}.bin"), 0))
        .collect();
    let (_tmp, folder) = downloads();
    let e = TestEngine::start_with(TempHome::new().unwrap(), "me", |cfg| {
        configure(ray.socket(), &folder)(cfg);
        if let Some(r) = cfg.receive.as_mut() {
            r.max_accepts = 200;
        }
    })
    .await
    .unwrap();
    let last = ids[100];
    until("the reason", || receive_view(&e).note(last).is_some()).await;
    some_checks().await;
    // Named as the file list names the sender (its name once the engine
    // read the roster, its short id before).
    let note = receive_view(&e).note(last).unwrap().to_owned();
    assert!(
        [too_many_from("desktop"), too_many_from(&short_hex(2))].contains(&note),
        "{note}"
    );
    until("a hundred accepts", || ray.file_accepts().len() == 100).await;
    some_checks().await;
    assert_eq!(ray.file_accepts().len(), 100);
    assert_eq!(ray.incoming_files().len(), 1);
    e.stop().await;
}
