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
    Canceled, CanceledOffer, FilesSettings, LIKE_CANCELED, NEEDS_OK, NOT_ENOUGH_SPACE,
    ReceiveCanceled, ReceiveOptions, ReceiveView, cancel_file, change_canceled, read_canceled,
    too_many_from,
};
use nest_core::ray::transfer::TransferState;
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

// ---------------------------------------------------------------------------
// F-3: queued offers; Cancel on a receive

fn admin_for(ray: &FakeRay) -> RayAdmin {
    RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser)
}

/// The id of the receive Rayfish lists (the first incoming transfer).
async fn receive_id(ray: &FakeRay) -> u64 {
    admin_for(ray)
        .client()
        .list_files(None)
        .await
        .unwrap()
        .transfers
        .iter()
        .find(|t| !t.outgoing)
        .map(|t| t.id)
        .expect("a receive is listed")
}

fn kinds_after(ray: &FakeRay, first: &str) -> Vec<String> {
    let kinds = ray.request_kinds();
    let at = kinds.iter().position(|k| k == first).expect("sent");
    kinds[at..].to_vec()
}

async fn cancel_through_engine(e: &TestEngine, id: u64) -> ReceiveCanceled {
    match e.engine().handle(ControlRequest::FilesCancel { id }).await {
        ControlResponse::Canceled(c) => c,
        other => panic!("{other:?}"),
    }
}

async fn cancel_offer_through_engine(e: &TestEngine, id: u64) -> ReceiveCanceled {
    match e
        .engine()
        .handle(ControlRequest::FilesCancelOffer { id })
        .await
    {
        ControlResponse::Canceled(c) => c,
        other => panic!("{other:?}"),
    }
}

fn rejects(ray: &FakeRay) -> usize {
    ray.request_kinds()
        .iter()
        .filter(|k| *k == "RejectFile")
        .count()
}

/// The incoming transfers Rayfish lists, by id.
async fn receive_ids(ray: &FakeRay) -> Vec<u64> {
    admin_for(ray)
        .client()
        .list_files(None)
        .await
        .unwrap()
        .transfers
        .iter()
        .filter(|t| !t.outgoing)
        .map(|t| t.id)
        .collect()
}

/// Owner report 2026-12-11: the third of three files sat under "waiting
/// for you" with no reason. It is queued (no question) and saved when a
/// slot frees.
#[tokio::test]
async fn approval_off_a_third_offer_is_queued_and_saved_when_a_slot_frees() {
    let ray = fake(true);
    ray.set_accept_delay(Duration::from_secs(1));
    ray.add_incoming_file(2, "a.jpg", 1);
    ray.add_incoming_file(2, "b.jpg", 1);
    let c = ray.add_incoming_file(2, "c.jpg", 1);
    let (_tmp, folder) = downloads();
    let e = start(&ray, TempHome::new().unwrap(), &folder).await;
    until("the third queued", || receive_view(&e).is_queued(c)).await;
    let v = receive_view(&e);
    assert_eq!(v.queued, [c]);
    assert_eq!(v.note(c), None, "not a question, no reason");
    until("the third accepted", || ray.file_accepts().len() == 3).await;
    assert_eq!(ray.file_accepts()[2].id, c, "saved with no click");
    until("no longer queued", || receive_view(&e).queued.is_empty()).await;
    e.stop().await;
}

/// Decision F-3: Cancel on a receive stops it (`CancelTransfer`) and drops
/// it (`RejectFile` on its offer once Rayfish lists it waiting again); the
/// engine never accepts that offer again, also while it waits to be
/// rejected.
#[tokio::test]
async fn canceling_a_receive_rejects_its_offer_and_the_engine_never_takes_it_again() {
    let ray = fake(true);
    // The receive keeps moving; its offer comes back a while after the
    // cancel's answer, while the engine checks every 50 ms.
    ray.set_accept_delay(Duration::from_secs(60));
    ray.set_cancel_return_delay(Duration::from_millis(300));
    let offer = ray.add_incoming_file(2, "movie.mkv", 50);
    let (_tmp, folder) = downloads();
    let e = start(&ray, TempHome::new().unwrap(), &folder).await;
    until("the accept", || accept_requests(&ray) == 1).await;
    let id = receive_id(&ray).await;
    assert_ne!(id, offer, "the transfer id is not the offer id");
    assert_eq!(
        cancel_through_engine(&e, id).await,
        ReceiveCanceled::Rejected { offer }
    );
    let after: Vec<String> = kinds_after(&ray, "CancelTransfer")
        .into_iter()
        .filter(|k| k == "CancelTransfer" || k == "RejectFile" || k == "AcceptFile")
        .collect();
    assert_eq!(after, ["CancelTransfer", "RejectFile"]);
    let rejected: Vec<u64> = ray
        .take_requests()
        .iter()
        .filter_map(|r| match r {
            RayMessage::RejectFile { id } => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(rejected, [offer], "the offer id, not the transfer id");
    assert_eq!(ray.file_cancels(), [id]);
    assert!(ray.incoming_files().is_empty(), "dropped");
    some_checks().await;
    some_checks().await;
    // The log was taken above: no accept since.
    assert_eq!(accept_requests(&ray), 0, "never accepted again");
    assert_eq!(ray.file_accepts().len(), 1);
    e.stop().await;
}

/// Review F-3 r1 #2: the canceled offer is remembered in the home; the
/// engine retries its reject at each check, and the next engine run never
/// saves it either.
#[tokio::test]
async fn a_failed_reject_leaves_the_canceled_offer_waiting_with_a_reason_never_taken() {
    let ray = fake(true);
    ray.set_accept_delay(Duration::from_secs(60));
    ray.on(
        Kind::of(&RayMessage::RejectFile { id: 0 }),
        Reply::error("permission denied: busy"),
    );
    let offer = ray.add_incoming_file(2, "movie.mkv", 50);
    let (_tmp, folder) = downloads();
    let e = start(&ray, TempHome::new().unwrap(), &folder).await;
    until("the accept", || accept_requests(&ray) == 1).await;
    let id = receive_id(&ray).await;
    match cancel_through_engine(&e, id).await {
        ReceiveCanceled::RejectFailed { offer: o, why } => {
            assert_eq!(o, offer);
            assert!(why.contains("busy"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(ray.incoming_files().len(), 1, "it waits");
    until("the reason", || receive_view(&e).note(offer).is_some()).await;
    let note = receive_view(&e).note(offer).unwrap().to_owned();
    assert!(
        note.starts_with("Canceled; Nestwork could not reject it"),
        "{note}"
    );
    assert!(!receive_view(&e).is_queued(offer), "a question, not queued");
    let kept = read_canceled(e.paths()).unwrap();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].id, Some(offer));
    // Across many checks: never accepted on its own; the reject is tried
    // again.
    let tried = rejects(&ray);
    for _ in 0..4 {
        some_checks().await;
    }
    assert_eq!(accept_requests(&ray), 1);
    assert!(rejects(&ray) > tried + 2, "rejected again at each check");
    assert!(receive_view(&e).note(offer).is_some());
    // The next engine run: still never saved on its own, rejected again.
    let home = e.stop().await;
    let tried = rejects(&ray);
    let e = start(&ray, home, &folder).await;
    until("a reject after the restart", || rejects(&ray) > tried).await;
    for _ in 0..4 {
        some_checks().await;
    }
    assert_eq!(accept_requests(&ray), 1, "not taken after a restart");
    let note = receive_view(&e).note(offer).unwrap().to_owned();
    assert!(
        note.starts_with("Canceled; Nestwork could not reject it"),
        "{note}"
    );
    assert_eq!(ray.incoming_files().len(), 1);
    e.stop().await;
}

/// Review F-3 r1 #2: an offer canceled in an earlier run (or by the CLI
/// with no engine) whose reject failed: the next engine never accepts it,
/// rejects it, and forgets the entry once Rayfish no longer lists it. An
/// entry for an offer id no longer listed is dropped; one whose id now
/// names another file (sender, name or size differ) does not hold it.
#[tokio::test]
async fn a_restart_rejects_a_remembered_canceled_offer_and_never_accepts_it() {
    let ray = fake(true);
    // The first reject fails: the offer stays listed across a check.
    ray.once(
        Kind::of(&RayMessage::RejectFile { id: 0 }),
        Reply::error("permission denied: busy"),
    );
    let offer = ray.add_incoming_file(2, "movie.mkv", 50);
    let other = ray.add_incoming_file(2, "other.txt", 7);
    let (_tmp, folder) = downloads();
    let home = TempHome::new().unwrap();
    let peer = short_hex(2);
    change_canceled(home.paths(), |list| {
        list.push(CanceledOffer {
            id: Some(offer),
            peer: peer.clone(),
            name: "movie.mkv".into(),
            size: 50,
            at: 1,
        });
        // The same id as `other`, another file: not it.
        list.push(CanceledOffer {
            id: Some(other),
            peer: peer.clone(),
            name: "not-other.txt".into(),
            size: 7,
            at: 1,
        });
        list.push(CanceledOffer {
            id: Some(999),
            peer: peer.clone(),
            name: "gone.bin".into(),
            size: 1,
            at: 1,
        });
    })
    .unwrap();
    let e = start(&ray, home, &folder).await;
    until("the remembered offer rejected", || {
        ray.incoming_files().iter().all(|f| f.id != offer)
    })
    .await;
    until("the other offer saved", || ray.file_accepts().len() == 1).await;
    assert_eq!(ray.file_accepts()[0].id, other, "only the other file");
    until("the list emptied", || {
        read_canceled(e.paths()).is_ok_and(|l| l.is_empty())
    })
    .await;
    assert!(!e.paths().files_canceled().exists(), "no empty file left");
    let log = ray.take_requests();
    let accepted: Vec<u64> = log
        .iter()
        .filter_map(|r| match r {
            RayMessage::AcceptFile { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(accepted, [other], "never an accept of the canceled offer");
    let rejected = log
        .iter()
        .filter(|r| matches!(r, RayMessage::RejectFile { id } if *id == offer))
        .count();
    assert!(rejected >= 2, "rejected again after a failure: {rejected}");
    e.stop().await;
}

#[tokio::test]
async fn a_receive_that_finished_before_cancel_is_not_rejected() {
    let ray = fake(true);
    let (_tmp, folder) = downloads();
    let home = TempHome::new().unwrap();
    std::fs::create_dir_all(home.root()).unwrap();
    FilesSettings {
        require_approval: true,
    }
    .save(home.paths())
    .unwrap();
    let e = start(&ray, home, &folder).await;
    let offer = ray.add_incoming_file(2, "a.txt", 3);
    admin_for(&ray).accept_file(offer, &folder).await.unwrap();
    let id = receive_id(&ray).await;
    assert_eq!(
        cancel_through_engine(&e, id).await,
        ReceiveCanceled::FinishedFirst
    );
    let kinds = ray.request_kinds();
    assert!(
        !kinds
            .iter()
            .any(|k| k == "CancelTransfer" || k == "RejectFile"),
        "{kinds:?}"
    );
    e.stop().await;
}

/// The CLI and the app with no engine running: the same stop and reject.
#[tokio::test]
async fn without_an_engine_cancel_stops_the_receive_and_rejects_its_offer() {
    let ray = fake(true);
    ray.set_accept_delay(Duration::from_secs(60));
    let offer = ray.add_incoming_file(2, "movie.mkv", 50);
    let admin = admin_for(&ray);
    let (_tmp, folder) = downloads();
    let got = admin
        .accept_file_waiting(offer, &folder, Duration::from_millis(200))
        .await
        .unwrap();
    assert!(matches!(got, nest_core::ray::transfer::Accepted::Receiving));
    let id = receive_id(&ray).await;
    let home = TempHome::new().unwrap();
    assert_eq!(
        cancel_file(Some(home.paths()), &admin, id).await.unwrap(),
        Canceled::Receive(ReceiveCanceled::Rejected { offer })
    );
    assert!(ray.incoming_files().is_empty());
    assert_eq!(ray.file_cancels(), [id]);
    // A send is canceled as before, and says it was moving.
    let send = ray.add_outgoing_transfer(2, "out.bin", 10, 5, "transferring");
    match cancel_file(None, &admin, send).await.unwrap() {
        Canceled::Send { moving, .. } => assert!(moving),
        other => panic!("{other:?}"),
    }
    // Nothing by that id.
    assert!(cancel_file(None, &admin, 999_999).await.is_err());
}

/// A receive Rayfish lists as moving, canceled by the receiving machine:
/// Rayfish answers at once; the receive stays listed moving until its task
/// ends; then the transfer fails with "receive canceled", the offer is back
/// under its own id and the accept that waits for it gets Rayfish's error
/// (the fake models rf:src/daemon/file_service.rs:1700-1712, 330-354;
/// rf:src/daemon/file_service/receive.rs:279-287, 354-357).
#[tokio::test]
async fn the_fake_returns_a_canceled_receives_offer_like_rayfish() {
    let ray = fake(true);
    ray.set_accept_delay(Duration::from_secs(30));
    ray.set_cancel_return_delay(Duration::from_millis(500));
    let offer = ray.add_incoming_file(2, "movie.mkv", 50);
    let admin = admin_for(&ray);
    let (_tmp, folder) = downloads();
    let waiting = {
        let admin = admin.clone();
        let folder = folder.clone();
        tokio::spawn(async move {
            admin
                .accept_file_waiting(offer, &folder, Duration::from_secs(5))
                .await
        })
    };
    until("the receive listed", || {
        ray.request_kinds().iter().any(|k| k == "AcceptFile")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let list = admin.client().list_files(None).await.unwrap();
    let t = list.transfers.iter().find(|t| !t.outgoing).unwrap().clone();
    let stopped_at = Instant::now();
    let said = admin.stop_receive(&t).await.unwrap();
    assert!(said.contains("the offer stays"), "{said}");
    // Until the task ends: still moving, the offer not back; a second
    // cancel is answered the same.
    let list = admin.client().list_files(None).await.unwrap();
    assert!(list.waiting_file(offer).is_none());
    let now = list.transfers.iter().find(|x| x.id == t.id).unwrap();
    assert_eq!(now.state, TransferState::Transferring);
    let again = admin.stop_receive(&t).await.unwrap();
    assert!(again.contains("the offer stays"), "{again}");
    // Then: failed, the offer back, the accept's error, long before the
    // accept's own 30 s.
    let err = waiting.await.unwrap().unwrap_err().to_string();
    assert!(err.contains("receive canceled"), "{err}");
    let took = stopped_at.elapsed();
    assert!(took >= Duration::from_millis(450), "{took:?}");
    assert!(took < Duration::from_secs(10), "{took:?}");
    let list = admin.client().list_files(None).await.unwrap();
    assert_eq!(list.waiting_file(offer).map(|f| f.id), Some(offer));
    let now = list.transfers.iter().find(|x| x.id == t.id).unwrap();
    assert_eq!(now.state, TransferState::Failed);
    assert_eq!(now.error.as_deref(), Some("receive canceled"));
    assert_eq!(ray.file_cancels(), [t.id, t.id]);
    // Stopping it again: Rayfish has no such receive (any more).
    let failed = list.transfers.iter().find(|x| x.id == t.id).unwrap();
    assert!(admin.stop_receive(failed).await.is_err());
}

/// Review F-3 r1 #1: an offer like the receive (same sender, name and
/// size) arrives while the receive is being canceled, before its own offer
/// is back. The cancel rejects the receive's own offer (the lower id, once
/// the receive stopped), never the newcomer; the newcomer waits with a
/// reason and is never saved on its own.
#[tokio::test]
async fn a_lookalike_offer_arriving_during_a_cancel_is_not_the_one_rejected() {
    let ray = fake(true);
    ray.set_accept_delay(Duration::from_secs(60));
    ray.set_cancel_return_delay(Duration::from_millis(800));
    let offer = ray.add_incoming_file(2, "movie.mkv", 50);
    let (_tmp, folder) = downloads();
    let e = std::sync::Arc::new(start(&ray, TempHome::new().unwrap(), &folder).await);
    until("the accept", || accept_requests(&ray) == 1).await;
    let id = receive_id(&ray).await;
    let canceling = {
        let e = e.clone();
        tokio::spawn(async move { cancel_through_engine(&e, id).await })
    };
    until("the stop", || !ray.file_cancels().is_empty()).await;
    let lookalike = ray.add_incoming_file(2, "movie.mkv", 50);
    assert!(lookalike > offer);
    assert_eq!(
        canceling.await.unwrap(),
        ReceiveCanceled::Rejected { offer }
    );
    let waiting: Vec<u64> = ray.incoming_files().iter().map(|f| f.id).collect();
    assert_eq!(waiting, [lookalike], "the newcomer is kept");
    until("its reason", || receive_view(&e).note(lookalike).is_some()).await;
    assert_eq!(receive_view(&e).note(lookalike), Some(LIKE_CANCELED));
    for _ in 0..4 {
        some_checks().await;
    }
    assert_eq!(
        accept_requests(&ray),
        1,
        "the newcomer is not saved on its own"
    );
    std::sync::Arc::into_inner(e).unwrap().stop().await;
}

/// Review F-3 r1 #1: two identical receives (same sender, name, size)
/// canceled at once reject two different offers (each reject is slow, so
/// both cancels see both offers waiting).
#[tokio::test]
async fn two_identical_receives_canceled_at_once_reject_both_offers() {
    let ray = fake(true);
    ray.set_accept_delay(Duration::from_secs(60));
    ray.set_cancel_return_delay(Duration::from_millis(300));
    let first = ray.add_incoming_file(2, "movie.mkv", 50);
    let second = ray.add_incoming_file(2, "movie.mkv", 50);
    let (_tmp, folder) = downloads();
    let e = start(&ray, TempHome::new().unwrap(), &folder).await;
    until("both accepted", || accept_requests(&ray) == 2).await;
    let deadline = Instant::now() + PROMPT;
    let ids = loop {
        let ids = receive_ids(&ray).await;
        if ids.len() == 2 {
            break ids;
        }
        assert!(Instant::now() < deadline, "both receives listed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    ray.on(
        Kind::of(&RayMessage::RejectFile { id: 0 }),
        Reply::ok("declined movie.mkv").delay(Duration::from_millis(400)),
    );
    ray.take_requests();
    let (a, b) = tokio::join!(
        cancel_through_engine(&e, ids[0]),
        cancel_through_engine(&e, ids[1])
    );
    let mut offers: Vec<u64> = [a, b]
        .into_iter()
        .map(|c| match c {
            ReceiveCanceled::Rejected { offer } => offer,
            other => panic!("{other:?}"),
        })
        .collect();
    offers.sort_unstable();
    assert_eq!(offers, [first, second]);
    let mut rejected: Vec<u64> = ray
        .take_requests()
        .iter()
        .filter_map(|r| match r {
            RayMessage::RejectFile { id } => Some(*id),
            _ => None,
        })
        .collect();
    rejected.sort_unstable();
    rejected.dedup();
    assert_eq!(rejected, [first, second], "each offer rejected");
    some_checks().await;
    assert_eq!(accept_requests(&ray), 0, "neither accepted again");
    e.stop().await;
}

/// Review F-3 r1 #4: Cancel on a queued offer marks it before the reject,
/// so the slot that frees at that moment never starts it; it is rejected.
#[tokio::test]
async fn canceling_a_queued_offer_rejects_it_and_a_freed_slot_never_takes_it() {
    let ray = fake(true);
    ray.set_accept_delay(Duration::from_millis(600));
    ray.add_incoming_file(2, "a.jpg", 1);
    ray.add_incoming_file(2, "b.jpg", 1);
    let c = ray.add_incoming_file(2, "c.jpg", 1);
    let (_tmp, folder) = downloads();
    let e = start(&ray, TempHome::new().unwrap(), &folder).await;
    until("the third queued", || receive_view(&e).is_queued(c)).await;
    // The reject is slow: the two receives end (and free their slots)
    // while it runs.
    ray.once(
        Kind::of(&RayMessage::RejectFile { id: 0 }),
        Reply::ok("declined c.jpg").delay(Duration::from_millis(1500)),
    );
    assert_eq!(
        cancel_offer_through_engine(&e, c).await,
        ReceiveCanceled::Rejected { offer: c }
    );
    assert!(!receive_view(&e).is_queued(c));
    some_checks().await;
    assert_eq!(accept_requests(&ray), 2, "never accepted");
    assert!(ray.file_accepts().iter().all(|a| a.id != c));
    e.stop().await;
}

/// F-2's "tried" set holds only offers the engine accepted itself. A
/// receive accepted by a click (or the CLI) and canceled comes back as an
/// offer the engine never tried: the cancel's hold keeps it from being
/// accepted on its own while it waits to be rejected, and after.
#[tokio::test]
async fn a_canceled_receive_accepted_by_hand_is_not_taken_by_the_engine() {
    let ray = fake(true);
    ray.set_accept_delay(Duration::from_secs(60));
    ray.set_cancel_return_delay(Duration::from_millis(200));
    let (_tmp, folder) = downloads();
    let home = TempHome::new().unwrap();
    std::fs::create_dir_all(home.root()).unwrap();
    FilesSettings {
        require_approval: true,
    }
    .save(home.paths())
    .unwrap();
    // The cancel looks for the offer every second while the engine checks
    // every 50 ms: many checks see the offer waiting again before the
    // cancel finds it (without the hold, the engine takes it: the cancel
    // then finds nothing and says NotListed).
    let e = TestEngine::start_with(home, "me", |cfg| {
        configure(ray.socket(), &folder)(cfg);
        if let Some(r) = cfg.receive.as_mut() {
            r.cancel_poll = Duration::from_secs(1);
        }
    })
    .await
    .unwrap();
    let offer = ray.add_incoming_file(2, "movie.mkv", 50);
    let got = admin_for(&ray)
        .accept_file_waiting(offer, &folder, Duration::from_millis(200))
        .await
        .unwrap();
    assert!(matches!(got, nest_core::ray::transfer::Accepted::Receiving));
    e.engine().files_approval(false).await.unwrap();
    let id = receive_id(&ray).await;
    // Reject slowly, so checks run while the offer waits again.
    ray.once(
        Kind::of(&RayMessage::RejectFile { id: 0 }),
        Reply::ok("declined movie.mkv").delay(Duration::from_millis(500)),
    );
    assert_eq!(
        cancel_through_engine(&e, id).await,
        ReceiveCanceled::Rejected { offer }
    );
    some_checks().await;
    assert_eq!(accept_requests(&ray), 1, "only the click's accept");
    e.stop().await;
}
