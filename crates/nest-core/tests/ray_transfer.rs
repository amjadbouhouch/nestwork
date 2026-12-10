//! Sending, listing, accepting and rejecting files (`ray::transfer`)
//! against the strict fake daemon, which checks each send the way Rayfish
//! does on this OS (Unix: `SendFileFd` with the open descriptor; Windows:
//! `SendFileBegin` and its chunks). Slice F-1 (apm NW-69).

use std::path::Path;
use std::time::Duration;

use nest_core::NestError;
use nest_core::ray::RayClient;
use nest_core::ray::client::OPERATOR_FIX;
use nest_core::ray::mutate::{RayAdmin, SocketOwner};
use nest_core::ray::transfer::{Accepted, SEND_CHUNK_BYTES, find_machine_for_send};
use nest_testkit::fake_ray::{
    Auth, FakeRay, FakeStatus, Kind, Reply, endpoint_hex, network, peer, short_hex,
};
use ray_proto::ipc::{IpcMessage, NetworkRole, PeerState};

/// Self = seed 1; "desktop" (2) is connected, "laptop" (3) idle.
fn roster() -> FakeStatus {
    FakeStatus::new(1).network(network(
        "home",
        NetworkRole::Member,
        vec![
            peer(2, Some("desktop"), PeerState::Active),
            peer(3, Some("laptop"), PeerState::Idle),
        ],
    ))
}

fn fake_with(r: FakeStatus) -> FakeRay {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(r));
    ray
}

fn admin(ray: &FakeRay) -> RayAdmin {
    RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser)
}

fn file(dir: &Path, name: &str, data: &[u8]) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

fn send_kind() -> &'static str {
    if cfg!(windows) {
        "SendFileBegin"
    } else {
        "SendFileFd"
    }
}

#[tokio::test]
async fn a_file_goes_to_the_machine_by_full_id_with_its_bytes() {
    let ray = fake_with(roster());
    let dir = tempfile::tempdir().unwrap();
    let path = file(dir.path(), "notes.txt", b"hello mesh");
    let sent = admin(&ray)
        .send_file(&endpoint_hex(2), &path)
        .await
        .unwrap();
    assert_eq!(sent.name, "notes.txt");
    assert_eq!(sent.size, 10);
    assert!(
        sent.message.starts_with("sending notes.txt"),
        "{}",
        sent.message
    );
    let got = ray.files_sent();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].peer, endpoint_hex(2), "the full id goes to Rayfish");
    assert_eq!(got[0].filename, "notes.txt", "only the last component");
    assert_eq!(got[0].data, b"hello mesh");
    assert_eq!(ray.request_kinds(), ["Status", send_kind()]);
}

#[tokio::test]
async fn a_large_file_arrives_whole() {
    let ray = fake_with(roster());
    let dir = tempfile::tempdir().unwrap();
    // More than two chunks on Windows, not a multiple of the chunk size.
    let data: Vec<u8> = (0..SEND_CHUNK_BYTES * 2 + 1234)
        .map(|i| (i % 251) as u8)
        .collect();
    let path = file(dir.path(), "big.bin", &data);
    let sent = admin(&ray)
        .send_file(&endpoint_hex(3), &path)
        .await
        .unwrap();
    assert_eq!(sent.size, data.len() as u64);
    // laptop is idle: Rayfish queues it.
    assert!(
        sent.message.starts_with("queued big.bin"),
        "{}",
        sent.message
    );
    assert_eq!(ray.files_sent()[0].data, data);
    let list = admin(&ray).client().list_files(None).await.unwrap();
    assert_eq!(list.queued.len(), 1);
    assert_eq!(list.queued[0].to.id, short_hex(3));
}

#[tokio::test]
async fn local_problems_send_nothing() {
    let ray = fake_with(roster());
    let dir = tempfile::tempdir().unwrap();
    let a = admin(&ray);
    match a.send_file(&endpoint_hex(2), dir.path()).await {
        Err(NestError::Usage(m)) => assert!(m.contains("not a regular file"), "{m}"),
        other => panic!("{other:?}"),
    }
    match a
        .send_file(&endpoint_hex(2), &dir.path().join("missing"))
        .await
    {
        Err(NestError::NotFound { .. }) => {}
        other => panic!("{other:?}"),
    }
    assert!(ray.request_kinds().is_empty(), "{:?}", ray.request_kinds());
}

#[tokio::test]
async fn an_id_not_on_the_networks_is_refused_after_status() {
    let ray = fake_with(roster());
    let dir = tempfile::tempdir().unwrap();
    let path = file(dir.path(), "a.txt", b"x");
    for key in [endpoint_hex(9), "desktop".to_owned(), endpoint_hex(1)] {
        match admin(&ray).send_file(&key, &path).await {
            Err(NestError::NoMatch(_)) => {}
            other => panic!("{key}: {other:?}"),
        }
    }
    assert!(ray.files_sent().is_empty());
    assert_eq!(ray.request_kinds(), ["Status", "Status", "Status"]);
}

#[tokio::test]
async fn a_peer_named_after_the_id_blocks_the_send() {
    let r = FakeStatus::new(1).network(network(
        "home",
        NetworkRole::Member,
        vec![
            peer(2, Some("desktop"), PeerState::Active),
            peer(4, Some(&endpoint_hex(2)), PeerState::Active),
        ],
    ));
    let ray = fake_with(r);
    let dir = tempfile::tempdir().unwrap();
    let path = file(dir.path(), "a.txt", b"x");
    match admin(&ray).send_file(&endpoint_hex(2), &path).await {
        Err(NestError::Protocol(m)) => assert!(m.contains("nothing was sent"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert!(ray.files_sent().is_empty());
}

#[tokio::test]
async fn a_non_operator_gets_the_operator_hint() {
    let ray = fake_with(roster());
    ray.set_auth(Auth::NotOperator);
    let dir = tempfile::tempdir().unwrap();
    // Several chunks on Windows: the refusal comes after `SendFileBegin`,
    // before Rayfish reads them; it must still be what the user sees.
    let data = vec![7u8; SEND_CHUNK_BYTES * 3];
    let path = file(dir.path(), "a.bin", &data);
    match admin(&ray).send_file(&endpoint_hex(2), &path).await {
        Err(NestError::RayPermission { hint }) => assert_eq!(hint, OPERATOR_FIX),
        other => panic!("{other:?}"),
    }
    assert!(ray.files_sent().is_empty());
}

#[tokio::test]
async fn listing_names_the_peers_and_cleans_the_names() {
    let ray = fake_with(roster());
    let id = ray.add_incoming_file(2, "photo\u{1b}[2J.jpg", 2048);
    ray.add_incoming_file(7, "other.txt", 1);
    let client = RayClient::new(ray.socket());
    let overview = client.overview().await.unwrap();
    let list = client.list_files(Some(&overview)).await.unwrap();
    assert_eq!(list.waiting.len(), 2);
    let w = &list.waiting[0];
    assert_eq!(w.id, id);
    assert_eq!(w.name, "photo?[2J.jpg");
    assert_eq!(w.size, 2048);
    assert_eq!(w.from.id, short_hex(2));
    assert_eq!(w.from.name.as_deref(), Some("desktop"));
    assert_eq!(w.from.key.as_deref(), Some(endpoint_hex(2).as_str()));
    assert_eq!(list.waiting[1].from.name, None, "not on our networks");
    assert_eq!(list.waiting[1].from.label(), short_hex(7));
}

#[tokio::test]
async fn accept_names_our_downloads_folder_and_reports_the_path() {
    let ray = fake_with(roster());
    let id = ray.add_incoming_file(2, "report.pdf", 5);
    let into = tempfile::tempdir().unwrap();
    let got = admin(&ray).accept_file(id, into.path()).await.unwrap();
    let want = into
        .path()
        .join("report.pdf")
        .to_string_lossy()
        .into_owned();
    match got {
        Accepted::Saved {
            path,
            message,
            file,
            marked,
        } => {
            assert_eq!(path.as_deref(), Some(want.as_str()));
            assert_eq!(message, format!("saved to {want}"));
            // F-2: the exact file, inside the folder asked for.
            assert_eq!(file, Some(into.path().join("report.pdf")));
            // This fake wrote no file there: the mark failed, and says so.
            assert_eq!(marked, Some(false));
        }
        other => panic!("{other:?}"),
    }
    let accepts = ray.file_accepts();
    assert_eq!(accepts.len(), 1);
    assert_eq!(
        accepts[0].output.as_deref(),
        Some(into.path().to_str().unwrap())
    );
    assert!(ray.incoming_files().is_empty());
    assert_eq!(ray.request_kinds(), ["ListFiles", "AcceptFile"]);
}

#[tokio::test]
async fn accept_and_reject_only_send_listed_ids() {
    let ray = fake_with(roster());
    ray.add_incoming_file(2, "a.txt", 1);
    let into = tempfile::tempdir().unwrap();
    let a = admin(&ray);
    for result in [
        a.accept_file(99, into.path()).await.map(|_| ()),
        a.reject_file(99).await.map(|_| ()),
    ] {
        match result {
            Err(NestError::NoMatch(m)) => assert!(m.contains("id 99"), "{m}"),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(ray.request_kinds(), ["ListFiles", "ListFiles"]);
    match a.accept_file(1, Path::new("relative")).await {
        Err(NestError::Usage(_)) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(
        ray.request_kinds().len(),
        2,
        "a relative folder sends nothing"
    );
}

#[tokio::test]
async fn reject_drops_the_offer() {
    let ray = fake_with(roster());
    let id = ray.add_incoming_file(2, "a.txt", 1);
    let message = admin(&ray).reject_file(id).await.unwrap();
    assert_eq!(message, format!("declined a.txt from {}", short_hex(2)));
    assert!(ray.incoming_files().is_empty());
}

#[tokio::test]
async fn a_slow_accept_is_still_receiving_when_the_offer_left_the_list() {
    let ray = fake_with(roster());
    ray.set_accept_delay(Duration::from_secs(5));
    let id = ray.add_incoming_file(2, "movie.mkv", 50);
    let into = tempfile::tempdir().unwrap();
    let got = admin(&ray)
        .accept_file_waiting(id, into.path(), Duration::from_millis(500))
        .await
        .unwrap();
    assert_eq!(got, Accepted::Receiving);
    let list = admin(&ray).client().list_files(None).await.unwrap();
    assert!(list.waiting.is_empty());
    assert_eq!(list.transfers.len(), 1);
    assert!(!list.transfers[0].outgoing);
}

#[tokio::test]
async fn a_slow_accept_of_an_offer_still_waiting_is_a_timeout() {
    let ray = fake_with(roster());
    // Rayfish never answers and keeps the offer (scripted reply wins).
    ray.on(
        Kind::of(&IpcMessage::AcceptFile {
            id: 0,
            output: None,
        }),
        Reply::hang(),
    );
    let id = ray.add_incoming_file(2, "a.txt", 1);
    let into = tempfile::tempdir().unwrap();
    match admin(&ray)
        .accept_file_waiting(id, into.path(), Duration::from_millis(300))
        .await
    {
        Err(NestError::Timeout { .. }) => {}
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn send_targets_take_ray_names() {
    let ray = fake_with(roster());
    let client = RayClient::new(ray.socket()).overview().await.unwrap();
    assert_eq!(
        find_machine_for_send(&client, "desktop.home.ray")
            .unwrap()
            .endpoint_id,
        endpoint_hex(2)
    );
    assert_eq!(
        find_machine_for_send(&client, "laptop")
            .unwrap()
            .endpoint_id,
        endpoint_hex(3)
    );
}

/// Unix: a send checks the socket like every change (symlink refused).
#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_socket_gets_no_file() {
    let ray = fake_with(roster());
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("ray.sock");
    std::os::unix::fs::symlink(ray.socket(), &link).unwrap();
    let path = file(dir.path(), "a.txt", b"x");
    let a = RayAdmin::new(RayClient::new(&link)).with_socket_owner(SocketOwner::CurrentUser);
    match a.send_file(&endpoint_hex(2), &path).await {
        Err(NestError::RaySocketUntrusted { .. }) => {}
        other => panic!("{other:?}"),
    }
    assert!(ray.files_sent().is_empty());
}

/// F-2: Cancel sends `CancelTransfer` only for a send from here that a
/// fresh listing shows as offered or moving (Rayfish's own check would also
/// cancel a receive with that id).
#[tokio::test]
async fn cancel_stops_only_listed_sends_that_are_still_moving() {
    let ray = fake_with(roster());
    let moving = ray.add_outgoing_transfer(2, "big.iso", 100, 40, "transferring");
    let done = ray.add_outgoing_transfer(2, "old.txt", 5, 5, "done");
    let incoming = ray.add_incoming_file(2, "in.txt", 3);
    let a = admin(&ray);
    let message = a.cancel_transfer(moving).await.unwrap();
    assert_eq!(message, format!("canceled file transfer {moving}"));
    assert_eq!(ray.file_cancels(), [moving]);
    // Already ended, unknown, or an incoming offer's id: nothing is sent.
    for id in [moving, done, incoming, 9999] {
        assert!(
            matches!(a.cancel_transfer(id).await, Err(NestError::NoMatch(_))),
            "{id}"
        );
    }
    assert_eq!(ray.file_cancels(), [moving]);
}

/// F-2: a queued send is listed as an offered transfer too (as Rayfish
/// registers it when it queues), so Cancel reaches it, and it leaves the
/// queue.
#[tokio::test]
async fn cancel_reaches_a_queued_send() {
    let ray = fake_with(roster());
    let dir = tempfile::tempdir().unwrap();
    let path = file(dir.path(), "notes.txt", b"hi");
    let sent = admin(&ray)
        .send_file(&endpoint_hex(3), &path)
        .await
        .unwrap();
    assert!(sent.message.starts_with("queued "), "{}", sent.message);
    let list = admin(&ray).client().list_files(None).await.unwrap();
    assert_eq!(list.queued.len(), 1);
    let t = list
        .transfers
        .iter()
        .find(|t| t.outgoing && t.can_cancel())
        .expect("an offered transfer row");
    admin(&ray).cancel_transfer(t.id).await.unwrap();
    let list = admin(&ray).client().list_files(None).await.unwrap();
    assert!(list.queued.is_empty());
}

/// F-2: an accepted file saved in the folder asked for is marked as
/// downloaded from the network.
#[tokio::test]
async fn an_accepted_file_is_marked_as_downloaded() {
    let ray = fake_with(roster());
    ray.set_accept_writes(true);
    let id = ray.add_incoming_file(2, "report.pdf", 5);
    let into = tempfile::tempdir().unwrap();
    let got = admin(&ray).accept_file(id, into.path()).await.unwrap();
    let file = into.path().join("report.pdf");
    assert!(matches!(&got, Accepted::Saved { file: Some(f), .. } if *f == file));
    let want = cfg!(any(target_os = "macos", windows)).then_some(true);
    assert!(matches!(&got, Accepted::Saved { marked, .. } if *marked == want));
    let marked = nest_core::ray::receive::mark_downloaded(&file).unwrap();
    if cfg!(any(target_os = "macos", windows)) {
        assert_eq!(
            marked,
            nest_core::ray::receive::Marked::AlreadyMarked,
            "the accept marked it"
        );
    }
}
