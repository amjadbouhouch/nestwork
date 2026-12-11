use super::*;
use nest_core::engine::EngineView;
use nest_core::ray::receive::{OfferNote, ReceivedFile};
use nest_core::ray::transfer::{FilePeer, IncomingFile, QueuedSend, Transfer};

const KEY: &str = "abababababababababababababababababababababababababababababababab";

fn peer(name: &str) -> FilePeer {
    FilePeer {
        id: "0123456789".into(),
        key: None,
        name: Some(name.into()),
    }
}

fn keyed(name: &str) -> FilePeer {
    FilePeer {
        key: Some(KEY.into()),
        ..peer(name)
    }
}

fn transfer(id: u64, outgoing: bool, p: FilePeer, name: &str, size: u64) -> Transfer {
    Transfer {
        id,
        outgoing,
        peer: p,
        name: name.into(),
        size,
        transferred: 0,
        state: TransferState::Offered,
        error: None,
        saved_to: None,
        destination: None,
    }
}

fn queues() -> FileQueues {
    FileQueues {
        waiting: vec![IncomingFile {
            id: 7,
            from: peer("desktop"),
            name: "photo.jpg".into(),
            size: 2048,
            own_device: false,
            needs_ok: false,
        }],
        queued: vec![QueuedSend {
            id: 9,
            to: peer("laptop"),
            name: "notes.txt".into(),
            size: 12,
        }],
        transfers: vec![Transfer {
            transferred: 1024,
            state: TransferState::Transferring,
            ..transfer(3, false, peer("desktop"), "a.bin", 4096)
        }],
        truncated: false,
    }
}

fn engine(receive: Option<ReceiveView>) -> EngineState {
    EngineState::Reachable(EngineView {
        receive: receive.map(Box::new),
        ..EngineView::default()
    })
}

fn receiving() -> ReceiveView {
    ReceiveView {
        folder: "/home/u/Downloads".into(),
        ..ReceiveView::default()
    }
}

fn sent(name: &str, size: u64, message: &str) -> SentFile {
    SentFile {
        name: name.into(),
        size,
        message: message.into(),
    }
}

fn sent_canceled(moving: bool) -> Canceled {
    Canceled::Send {
        message: "canceled file transfer 3".into(),
        moving,
    }
}

fn page(a: &FileActions, r: &FilesReading) -> FilesView {
    a.page(
        r,
        Some("/home/u/Downloads"),
        &engine(Some(receiving())),
        Instant::now(),
    )
}

#[test]
fn a_drop_keeps_its_paths_in_rust_and_shows_clean_names() {
    let mut a = FileActions::new();
    assert_eq!(a.stage(Vec::new()), None);
    let paths: Vec<PathBuf> = (0..MAX_DROP_FILES + 3)
        .map(|i| PathBuf::from(format!("/tmp/f{i}\u{1b}.txt")))
        .collect();
    let id = a.stage(paths.clone()).unwrap();
    let v = a.drop_view().unwrap();
    assert_eq!(v.id, id);
    assert_eq!(v.title, format!("{MAX_DROP_FILES} files ready to send"));
    assert_eq!(v.names[0], "f0?.txt");
    assert_eq!(v.names.len(), MAX_DROP_NAMES + 1);
    assert_eq!(
        v.names.last().unwrap(),
        &format!("and {} more", MAX_DROP_FILES - MAX_DROP_NAMES)
    );
    assert!(v.left_out.unwrap().starts_with("3 more files"));
    // Another number is refused; the right one gives the paths once.
    assert!(a.take_staged(id + 1).is_err());
    assert_eq!(a.take_staged(id).unwrap(), paths[..MAX_DROP_FILES]);
    assert!(a.take_staged(id).is_err());
    assert_eq!(a.drop_view(), None);
}

#[test]
fn a_new_drop_replaces_the_old_and_clear_needs_its_number() {
    let mut a = FileActions::new();
    let first = a.stage(vec![PathBuf::from("/a")]).unwrap();
    let second = a.stage(vec![PathBuf::from("/b")]).unwrap();
    assert!(a.take_staged(first).is_err());
    a.clear_staged(first);
    assert_eq!(a.drop_view().unwrap().id, second);
    a.clear_staged(second);
    assert_eq!(a.drop_view(), None);
}

#[test]
fn closing_the_window_forgets_the_drop_but_not_the_sends() {
    let mut a = FileActions::new();
    let t = a.send_started("k", "desktop", Path::new("/a.txt"), 0);
    let drop = a.stage(vec![PathBuf::from("/b.txt")]).unwrap();
    a.window_closed();
    assert_eq!(a.drop_view(), None);
    assert!(a.take_staged(drop).is_err());
    a.send_finished(t, Err("Rayfish: unknown peer".into()));
    assert_eq!(a.send_lines().len(), 1);
}

#[test]
fn show_folder_ignores_a_quick_second_click() {
    let mut a = FileActions::new();
    let t0 = Instant::now();
    assert!(a.show_folder(t0));
    assert!(!a.show_folder(t0 + Duration::from_millis(500)));
    assert!(!a.show_folder(t0 + SHOW_FOLDER_REPEAT - Duration::from_millis(1)));
    assert!(a.show_folder(t0 + SHOW_FOLDER_REPEAT));
    assert!(!a.show_folder(t0 + SHOW_FOLDER_REPEAT + Duration::from_millis(1)));
}

#[test]
fn send_lines_say_what_rayfish_did_in_one_short_line() {
    let mut a = FileActions::new();
    let t1 = a.send_started(KEY, "desktop", Path::new("/x/a.txt"), 0);
    let t2 = a.send_started(KEY, "desktop", Path::new("/x/b.txt"), 0);
    let t3 = a.send_started(KEY, "desktop", Path::new("/x/c.txt"), 0);
    let l = &a.send_lines()[2];
    assert_eq!(
        (l.state, l.status.as_str(), l.name.as_str()),
        ("sending", "Sending…", "a.txt")
    );
    a.send_finished(t1, Ok(sent("a.txt", 5, "sending a.txt (5 B) to abab")));
    a.send_finished(t2, Ok(sent("b.txt", 5, "queued b.txt (5 B) for abab; …")));
    a.send_finished(t3, Err("Rayfish: unknown peer\u{7}".into()));
    let lines = a.send_lines();
    assert_eq!(lines[2].state, "waiting");
    assert_eq!(lines[2].status, "Waiting for desktop to accept");
    assert_eq!(lines[1].state, "queued");
    assert_eq!(lines[1].status, "Queued: desktop is offline");
    assert_eq!(lines[0].state, "failed");
    assert_eq!(lines[0].status, "Not sent: Rayfish: unknown peer?");
    assert!(lines.iter().all(|l| l.device == KEY));
    // No transfer seen yet: nothing to cancel.
    assert!(lines.iter().all(|l| l.cancel.is_none()));
}

#[test]
fn a_send_follows_its_own_transfer_to_sent() {
    let mut a = FileActions::new();
    // An older send of the same name (id 4) is at or below the floor.
    let t = a.send_started(KEY, "desktop", Path::new("/x/a.txt"), 4);
    a.send_finished(t, Ok(sent("a.txt", 100, "sending a.txt (100 B) to abab")));
    let mut q = FileQueues {
        transfers: vec![
            transfer(4, true, keyed("desktop"), "a.txt", 100),
            transfer(5, false, keyed("desktop"), "a.txt", 100),
            transfer(6, true, keyed("desktop"), "a.txt", 99),
            transfer(8, true, keyed("desktop"), "a.txt", 100),
        ],
        ..FileQueues::default()
    };
    a.observe(&q);
    let l = &a.send_lines()[0];
    assert_eq!((l.state, l.cancel), ("waiting", Some(8)));
    q.transfers[3].state = TransferState::Transferring;
    q.transfers[3].transferred = 25;
    a.observe(&q);
    let l = &a.send_lines()[0];
    assert_eq!(l.state, "moving");
    assert_eq!(l.percent, Some(25));
    assert_eq!(l.status, "Sending 25 B of 100 B");
    assert_eq!(l.cancel, Some(8));
    q.transfers[3].state = TransferState::Done;
    a.observe(&q);
    let l = &a.send_lines()[0];
    assert_eq!(
        (l.state, l.status.as_str(), l.cancel),
        ("sent", "Sent", None)
    );
    // Gone from the lists: it stays Sent.
    a.observe(&FileQueues::default());
    assert_eq!(a.send_lines()[0].state, "sent");
}

#[test]
fn two_sends_of_the_same_file_take_one_transfer_each() {
    let mut a = FileActions::new();
    let t1 = a.send_started(KEY, "desktop", Path::new("/x/a.txt"), 0);
    let t2 = a.send_started(KEY, "desktop", Path::new("/y/a.txt"), 0);
    a.send_finished(t1, Ok(sent("a.txt", 1, "sending")));
    a.send_finished(t2, Ok(sent("a.txt", 1, "sending")));
    let q = FileQueues {
        transfers: vec![
            transfer(2, true, keyed("desktop"), "a.txt", 1),
            transfer(1, true, keyed("desktop"), "a.txt", 1),
        ],
        ..FileQueues::default()
    };
    a.observe(&q);
    let lines = a.send_lines();
    // Newest first: the older send took the lower id.
    assert_eq!((lines[0].cancel, lines[1].cancel), (Some(2), Some(1)));
}

#[test]
fn a_queued_send_stays_queued_until_rayfish_offers_it() {
    let mut a = FileActions::new();
    let t = a.send_started(KEY, "desktop", Path::new("/x/b.txt"), 0);
    a.send_finished(t, Ok(sent("b.txt", 5, "queued b.txt (5 B) for abab")));
    let queued = QueuedSend {
        id: 1,
        to: keyed("desktop"),
        name: "b.txt".into(),
        size: 5,
    };
    // Rayfish lists a queued send as an offered transfer too
    // (rf:src/daemon/file_service.rs:1311-1313).
    let mut q = FileQueues {
        queued: vec![queued],
        transfers: vec![transfer(1, true, keyed("desktop"), "b.txt", 5)],
        ..FileQueues::default()
    };
    a.observe(&q);
    let l = &a.send_lines()[0];
    assert_eq!((l.state, l.cancel), ("queued", Some(1)));
    q.queued.clear();
    a.observe(&q);
    assert_eq!(a.send_lines()[0].state, "waiting");
}

#[test]
fn cancel_needs_a_listed_send_and_runs_once() {
    let mut a = FileActions::new();
    let t = a.send_started(KEY, "desktop", Path::new("/x/a.txt"), 0);
    a.send_finished(t, Ok(sent("a.txt", 9, "sending")));
    let mut q = FileQueues {
        transfers: vec![
            transfer(3, true, keyed("desktop"), "a.txt", 9),
            transfer(4, false, keyed("desktop"), "in.txt", 9),
        ],
        ..FileQueues::default()
    };
    a.observe(&q);
    let r = FilesReading::Read(q.clone());
    assert_eq!(cancel_target(&r, 3).unwrap(), "a.txt");
    assert_eq!(
        cancel_target(&r, 4).unwrap(),
        "in.txt",
        "F-3: a receive is canceled too"
    );
    let mut done = q.clone();
    done.transfers[1].state = TransferState::Done;
    assert!(
        cancel_target(&FilesReading::Read(done), 4).is_err(),
        "not once it is saved"
    );
    assert!(cancel_target(&r, 5).is_err());
    assert!(cancel_target(&FilesReading::NotRead, 3).is_err());
    a.cancel_started(3).unwrap();
    assert!(a.cancel_started(3).is_err());
    assert!(a.send_lines()[0].canceling);
    assert!(page(&a, &r).transfers[0].canceling);
    a.cancel_finished(3, "a.txt", Ok(sent_canceled(false)));
    assert_eq!(a.send_lines()[0].state, "canceled");
    q.transfers[0].state = TransferState::Failed;
    a.observe(&q);
    let l = &a.send_lines()[0];
    assert_eq!(
        (l.state, l.status.as_str(), l.cancel),
        ("canceled", "Canceled", None)
    );
    // A failed cancel says so and allows another try.
    a.cancel_started(9).unwrap();
    a.cancel_finished(9, "x", Err("no send with id 9".into()));
    assert!(page(&a, &r).results[0].starts_with("Could not cancel: "));
    a.cancel_started(9).unwrap();
}

/// Rayfish cannot stop a fetch the device already runs: the line says so.
#[test]
fn a_cancel_while_moving_says_the_device_may_still_get_it() {
    let mut a = FileActions::new();
    let t = a.send_started(KEY, "desktop", Path::new("/x/a.txt"), 0);
    a.send_finished(t, Ok(sent("a.txt", 9, "sending")));
    let mut q = FileQueues {
        transfers: vec![transfer(3, true, keyed("desktop"), "a.txt", 9)],
        ..FileQueues::default()
    };
    q.transfers[0].state = TransferState::Transferring;
    a.observe(&q);
    assert_eq!(a.send_lines()[0].state, "moving");
    a.cancel_started(3).unwrap();
    a.cancel_finished(3, "a.txt", Ok(sent_canceled(false)));
    q.transfers[0].state = TransferState::Failed;
    a.observe(&q);
    let l = &a.send_lines()[0];
    assert_eq!(l.state, "canceled");
    assert!(
        l.status.starts_with("Canceled. ") && l.status.ends_with(" may still get it"),
        "{}",
        l.status
    );
}

#[test]
fn a_failed_transfer_shows_rayfishs_reason() {
    let mut a = FileActions::new();
    let t = a.send_started(KEY, "desktop", Path::new("/x/a.txt"), 0);
    a.send_finished(t, Ok(sent("a.txt", 9, "sending")));
    let q = FileQueues {
        transfers: vec![Transfer {
            state: TransferState::Failed,
            error: Some("rejected".into()),
            ..transfer(3, true, keyed("desktop"), "a.txt", 9)
        }],
        ..FileQueues::default()
    };
    a.observe(&q);
    let l = &a.send_lines()[0];
    assert_eq!(
        (l.state, l.status.as_str()),
        ("failed", "Not sent: rejected")
    );
}

#[test]
fn transfer_floor_is_the_largest_listed_id() {
    assert_eq!(transfer_floor(&FilesReading::NotRead), 0);
    assert_eq!(
        transfer_floor(&FilesReading::Read(FileQueues::default())),
        0
    );
    let q = FileQueues {
        transfers: vec![
            transfer(3, true, peer("a"), "a", 1),
            transfer(11, false, peer("a"), "a", 1),
        ],
        ..FileQueues::default()
    };
    assert_eq!(transfer_floor(&FilesReading::Read(q)), 11);
}

#[test]
fn send_lines_are_capped() {
    let mut a = FileActions::new();
    for _ in 0..MAX_SEND_LINES + 5 {
        a.send_started("k", "d", Path::new("/f"), 0);
    }
    assert_eq!(a.send_lines().len(), MAX_SEND_LINES);
}

#[test]
fn decisions_are_one_per_file_and_limited() {
    let mut a = FileActions::new();
    a.decision_started(1, Decision::Accept).unwrap();
    assert!(a.decision_started(1, Decision::Reject).is_err());
    for id in 2..=MAX_RUNNING_DECISIONS as u64 {
        a.decision_started(id, Decision::Reject).unwrap();
    }
    assert!(a.decision_started(99, Decision::Accept).is_err());
    a.accept_finished(
        1,
        "photo.jpg",
        "/home/u/Downloads",
        Ok(Accepted::Saved {
            path: Some("/home/u/Downloads/photo.jpg".into()),
            message: "saved to /home/u/Downloads/photo.jpg".into(),
            file: None,
            marked: None,
        }),
        None,
    );
    a.decision_started(99, Decision::Accept).unwrap();
    a.accept_finished(
        99,
        "big.iso",
        "/home/u/Downloads",
        Ok(Accepted::Receiving),
        Some(true),
    );
    a.reject_finished(2, "spam.txt", Ok("declined".into()));
    a.reject_finished(3, "x", Err("Rayfish: no pending file with id 3".into()));
    let page = page(&a, &FilesReading::Read(queues()));
    assert_eq!(
        page.results,
        [
            "Could not reject x: Rayfish: no pending file with id 3",
            "Rejected spam.txt; it was not fetched.",
            "Rayfish took big.iso and is still receiving it into /home/u/Downloads; see Transfers.",
            "Saved photo.jpg to /home/u/Downloads/photo.jpg",
        ]
    );
}

#[test]
fn the_page_lists_what_rayfish_listed() {
    let mut a = FileActions::new();
    a.decision_started(7, Decision::Accept).unwrap();
    let page = page(&a, &FilesReading::Read(queues()));
    assert_eq!(page.notice, None);
    assert!(page.can_accept);
    assert!(page.folder.contains("/home/u/Downloads"));
    let w = &page.waiting[0];
    assert_eq!(
        (w.id, w.name.as_str(), w.from.as_str()),
        (7, "photo.jpg", "desktop")
    );
    assert_eq!(w.size, "2.0 KiB (as the sender says)");
    assert_eq!(w.busy, Some("Accepting…"));
    assert_eq!(w.note, None);
    assert_eq!(page.queued[0].to, "laptop");
    let t = &page.transfers[0];
    assert_eq!(t.line, "From desktop · 1.0 KiB of 4.0 KiB · transferring");
    assert_eq!(t.percent, Some(25));
    assert_eq!(t.cancel, Some(3), "F-3: a moving receive has Cancel");
    assert_eq!(t.state, "transferring");
    assert_eq!(page.empty, None);
}

#[test]
fn the_page_says_when_it_cannot_list() {
    let a = FileActions::new();
    let now = Instant::now();
    let page = a.page(&FilesReading::NotRead, None, &EngineState::Unknown, now);
    assert_eq!(page.notice.as_deref(), Some(NOT_READ));
    assert!(!page.can_accept);
    let page = a.page(
        &FilesReading::Failed("Rayfish is not running\n".into()),
        None,
        &EngineState::Unknown,
        now,
    );
    assert_eq!(
        page.notice.as_deref(),
        Some("Nestwork cannot read Rayfish's file lists: Rayfish is not running?")
    );
    let page = a.page(
        &FilesReading::Read(FileQueues::default()),
        Some("/d"),
        &EngineState::Unknown,
        now,
    );
    assert!(page.empty.is_some());
}

#[test]
fn only_listed_offers_may_be_decided() {
    let r = FilesReading::Read(queues());
    assert_eq!(waiting_target(&r, 7).unwrap(), "photo.jpg");
    assert!(
        waiting_target(&r, 9).is_err(),
        "a queued send is not an offer"
    );
    assert!(waiting_target(&FilesReading::NotRead, 7).is_err());
}

#[test]
fn percent_is_bounded() {
    assert_eq!(percent(0, 0), None);
    assert_eq!(percent(5, 4), Some(100));
    assert_eq!(percent(u64::MAX, u64::MAX), Some(100));
}

// ---------------------------------------------------------------------------
// F-2: receiving

#[test]
fn the_page_shows_why_an_offer_still_waits_and_what_arrived() {
    let a = FileActions::new();
    let r = ReceiveView {
        notes: vec![OfferNote {
            id: 7,
            reason: "Not enough free space".into(),
        }],
        recent: vec![
            ReceivedFile {
                seq: 2,
                name: "b.pdf".into(),
                from: "desktop".into(),
                shown_path: "/home/u/Downloads/b.pdf".into(),
                path: "/home/u/Downloads/b.pdf".into(),
                at: 1,
                fresh: true,
                unmarked: false,
            },
            ReceivedFile {
                seq: 1,
                name: "a.pdf".into(),
                from: "laptop".into(),
                unmarked: true,
                ..ReceivedFile::default()
            },
        ],
        ..receiving()
    };
    let page = a.page(
        &FilesReading::Read(queues()),
        Some("/home/u/Downloads"),
        &engine(Some(r)),
        Instant::now(),
    );
    assert_eq!(
        page.waiting[0].note.as_deref(),
        Some("Not enough free space")
    );
    assert_eq!(page.received.len(), 2);
    assert_eq!(page.received[0].seq, 2);
    assert_eq!(page.received[0].line, "From desktop");
    assert!(page.received[0].can_show);
    assert_eq!(page.received[0].note, None);
    assert!(
        !page.received[1].can_show,
        "no exact path, no Show in folder"
    );
    // Review F-2 r1 #8: a failed mark shows on the row.
    assert_eq!(page.received[1].note.as_deref(), Some(NOT_MARKED));
    assert_eq!(NOT_MARKED, "Not marked as downloaded");
    // Received files alone make the page not empty.
    let page = a.page(
        &FilesReading::Read(FileQueues::default()),
        Some("/d"),
        &engine(Some(ReceiveView {
            recent: vec![ReceivedFile::default()],
            ..receiving()
        })),
        Instant::now(),
    );
    assert_eq!(page.empty, None);
}

#[test]
fn the_approval_switch_is_off_by_default_and_follows_the_engine() {
    let a = FileActions::new();
    let now = Instant::now();
    let r = FilesReading::NotRead;
    let off = a.page(&r, Some("/d"), &EngineState::Unknown, now).approval;
    assert!(!off.on);
    assert_eq!(
        off.note,
        "Files from devices on your networks are saved as they arrive."
    );
    let on = a
        .page(
            &r,
            Some("/d"),
            &engine(Some(ReceiveView {
                require_approval: true,
                settings_error: Some("files.toml is not private".into()),
                ..receiving()
            })),
            now,
        )
        .approval;
    assert!(on.on);
    assert_eq!(on.note, "Files wait until you accept them.");
    assert_eq!(on.error.as_deref(), Some("files.toml is not private"));
}

#[test]
fn a_click_shows_at_once_until_the_engine_agrees_or_time_runs_out() {
    let mut a = FileActions::new();
    let t0 = Instant::now();
    let r = FilesReading::NotRead;
    let off = engine(Some(receiving()));
    let on = engine(Some(ReceiveView {
        require_approval: true,
        ..receiving()
    }));
    a.approval_started(true, t0);
    assert!(a.page(&r, Some("/d"), &off, t0).approval.on);
    a.approval_finished(true, Ok(true));
    assert!(a.page(&r, Some("/d"), &on, t0).approval.on);
    // The engine still says off after the wait: the engine wins.
    assert!(
        !a.page(&r, Some("/d"), &off, t0 + APPROVAL_PENDING_FOR)
            .approval
            .on
    );
    // An error drops the click and is shown.
    a.approval_started(false, t0);
    a.approval_finished(false, Err("the settings file is a link\n".into()));
    let v = a.page(&r, Some("/d"), &on, t0).approval;
    assert!(v.on);
    assert_eq!(v.error.as_deref(), Some("the settings file is a link?"));
    // Saved without an engine: shown while no engine answers.
    a.approval_started(true, t0);
    a.approval_finished(true, Ok(false));
    let none = EngineState::Unreachable {
        fallback: Err("x".into()),
    };
    assert!(
        a.page(&r, Some("/d"), &none, t0 + APPROVAL_PENDING_FOR)
            .approval
            .on
    );
}

#[test]
fn the_page_says_when_files_do_not_arrive_on_their_own() {
    let a = FileActions::new();
    let now = Instant::now();
    let r = FilesReading::NotRead;
    let line = |e: &EngineState| a.page(&r, Some("/d"), e, now).receiving;
    assert_eq!(line(&engine(Some(receiving()))), None);
    assert_eq!(
        line(&engine(Some(ReceiveView {
            paused: Some("Rayfish is on standby".into()),
            ..receiving()
        })))
        .as_deref(),
        Some("Not saving files on their own now: Rayfish is on standby.")
    );
    assert_eq!(
        line(&engine(Some(ReceiveView {
            require_approval: true,
            paused: Some("Rayfish is on standby".into()),
            ..receiving()
        }))),
        None,
        "with approval on, nothing is saved on its own anyway"
    );
    assert!(line(&engine(None)).unwrap().contains("restart it"));
    assert!(
        line(&EngineState::Unreachable {
            fallback: Err("x".into())
        })
        .unwrap()
        .contains("does not answer")
    );
}

#[test]
fn reveal_needs_a_listed_regular_file_directly_in_downloads() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Downloads");
    std::fs::create_dir(&folder).unwrap();
    let file = folder.join("a.pdf");
    std::fs::write(&file, b"x").unwrap();
    std::fs::create_dir(folder.join("sub")).unwrap();
    std::fs::write(folder.join("sub").join("b.pdf"), b"x").unwrap();
    let entry = |seq: u64, path: &Path| ReceivedFile {
        seq,
        path: path.to_string_lossy().into_owned(),
        ..ReceivedFile::default()
    };
    let r = ReceiveView {
        recent: vec![
            entry(1, &file),
            entry(2, &folder.join("sub").join("b.pdf")),
            entry(3, &folder.join("gone.pdf")),
            entry(4, &folder.join("sub")),
            entry(5, Path::new("")),
            entry(6, Path::new("a.pdf")),
        ],
        ..ReceiveView::default()
    };
    assert_eq!(reveal_target(Some(&r), 1, &folder).unwrap(), file);
    for seq in 2..=7 {
        assert!(reveal_target(Some(&r), seq, &folder).is_err(), "seq {seq}");
    }
    assert!(reveal_target(None, 1, &folder).is_err());
    assert!(reveal_target(Some(&r), 1, dir.path()).is_err());
}

#[cfg(unix)]
#[test]
fn reveal_refuses_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("secret");
    std::fs::write(&outside, b"x").unwrap();
    let link = dir.path().join("a.pdf");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let r = ReceiveView {
        recent: vec![ReceivedFile {
            seq: 1,
            path: link.to_string_lossy().into_owned(),
            ..ReceivedFile::default()
        }],
        ..ReceiveView::default()
    };
    assert!(reveal_target(Some(&r), 1, dir.path()).is_err());
}

#[cfg(windows)]
#[test]
fn reveal_refuses_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("secret");
    std::fs::write(&outside, b"x").unwrap();
    let link = dir.path().join("a.pdf");
    // A file symlink needs Developer Mode or the privilege; skip without.
    if std::os::windows::fs::symlink_file(&outside, &link).is_err() {
        return;
    }
    let r = ReceiveView {
        recent: vec![ReceivedFile {
            seq: 1,
            path: link.to_string_lossy().into_owned(),
            ..ReceivedFile::default()
        }],
        ..ReceiveView::default()
    };
    assert!(reveal_target(Some(&r), 1, dir.path()).is_err());
}

#[test]
fn drop_points_are_css_pixels() {
    assert_eq!(drop_point(Platform::Mac, 100.7, 40.2, 2.0), (100, 40));
    assert_eq!(drop_point(Platform::Windows, 300.0, 150.0, 1.5), (200, 100));
    assert_eq!(drop_point(Platform::Windows, 300.0, 150.0, 0.0), (300, 150));
    assert_eq!(
        drop_point(Platform::Windows, 300.0, 150.0, f64::NAN),
        (300, 150)
    );
    assert_eq!(
        drop_point(Platform::Mac, f64::INFINITY, -5.0, 1.0),
        (-1, -5)
    );
}

/// A manual accept: a failed mark, and a receive no engine follows, say so.
#[test]
fn an_accept_says_when_the_file_is_not_marked() {
    let mut a = FileActions::new();
    a.decision_started(1, Decision::Accept).unwrap();
    a.accept_finished(
        1,
        "a.pdf",
        "/d",
        Ok(Accepted::Saved {
            path: Some("/d/a.pdf".into()),
            message: "saved to /d/a.pdf".into(),
            file: Some("/d/a.pdf".into()),
            marked: Some(false),
        }),
        None,
    );
    a.decision_started(2, Decision::Accept).unwrap();
    a.accept_finished(2, "b.iso", "/d", Ok(Accepted::Receiving), Some(false));
    let page = page(&a, &FilesReading::Read(queues()));
    assert_eq!(
        page.results,
        [
            "Rayfish took b.iso and is still receiving it into /d; see Transfers. It is not \
             marked as downloaded when it arrives: the Nestwork engine does not answer.",
            "Saved a.pdf to /d/a.pdf. Not marked as downloaded.",
        ]
    );
}

// ---------------------------------------------------------------------------
// F-3: queued offers; Cancel on a receive

fn offer(id: u64, name: &str) -> IncomingFile {
    IncomingFile {
        id,
        from: peer("phone"),
        name: name.into(),
        size: 2048,
        own_device: false,
        needs_ok: false,
    }
}

/// Owner report 2026-12-11: approval off, three files, two moving.
fn three_from_the_phone() -> FileQueues {
    FileQueues {
        waiting: vec![offer(12, "c.jpg")],
        transfers: vec![
            Transfer {
                state: TransferState::Transferring,
                ..transfer(30, false, peer("phone"), "a.jpg", 4096)
            },
            Transfer {
                state: TransferState::Transferring,
                ..transfer(31, false, peer("phone"), "b.jpg", 4096)
            },
        ],
        ..FileQueues::default()
    }
}

fn queuing(ids: &[u64]) -> ReceiveView {
    ReceiveView {
        queued: ids.to_vec(),
        ..receiving()
    }
}

#[test]
fn a_queued_offer_is_a_transfer_with_cancel_not_a_question() {
    let mut a = FileActions::new();
    let r = FilesReading::Read(three_from_the_phone());
    let e = engine(Some(queuing(&[12])));
    let p = a.page(&r, Some("/home/u/Downloads"), &e, Instant::now());
    assert!(p.waiting.is_empty(), "not under Waiting for you");
    assert_eq!(p.transfers.len(), 3);
    let q = &p.transfers[2];
    assert_eq!(q.name, "c.jpg");
    assert_eq!(q.line, "From phone · 2.0 KiB · Queued");
    assert_eq!(q.state, "queued");
    assert_eq!(
        (q.cancel, q.reject),
        (None, Some(12)),
        "Cancel rejects the offer"
    );
    assert!(!q.canceling);
    assert_eq!(waiting_count(&r, &e), 0, "no badge");
    assert!(is_queued(&e, 12));
    // Cancel on it: a reject the window calls Cancel.
    a.decision_started(12, Decision::Cancel).unwrap();
    let p = a.page(&r, Some("/home/u/Downloads"), &e, Instant::now());
    assert!(p.transfers[2].canceling);
    a.reject_finished(12, "c.jpg", Ok("declined c.jpg".into()));
    let p = a.page(&r, Some("/home/u/Downloads"), &e, Instant::now());
    assert_eq!(p.results[0], "Canceled c.jpg; it was not fetched.");
    // The next reading no longer lists it: the row is gone.
    let mut gone = three_from_the_phone();
    gone.waiting.clear();
    let p = a.page(
        &FilesReading::Read(gone),
        Some("/home/u/Downloads"),
        &e,
        Instant::now(),
    );
    assert_eq!(p.transfers.len(), 2);
}

/// Review F-3 r1 #5: the click rule (Reject on a queued offer is its
/// Cancel) lives here, on the view the app keeps.
#[test]
fn reject_on_a_queued_offer_is_its_cancel() {
    let queued = queuing(&[12]);
    assert_eq!(
        decision_for(Decision::Reject, Some(&queued), 12),
        Decision::Cancel
    );
    assert_eq!(
        decision_for(Decision::Reject, Some(&queued), 13),
        Decision::Reject,
        "not queued"
    );
    assert_eq!(
        decision_for(Decision::Accept, Some(&queued), 12),
        Decision::Accept
    );
    assert_eq!(decision_for(Decision::Reject, None, 12), Decision::Reject);
    let approval_on = ReceiveView {
        require_approval: true,
        ..queuing(&[12])
    };
    assert_eq!(
        decision_for(Decision::Reject, Some(&approval_on), 12),
        Decision::Reject,
        "approval on: unchanged"
    );
    // The same rule as the page's.
    assert!(queued_in(Some(&queued), 12));
    assert!(is_queued(&engine(Some(queued)), 12));
    assert!(!is_queued(&engine(Some(approval_on)), 12));
}

/// Review F-3 r1 #4: the Cancel of a queued offer goes through the engine
/// (which marks it first); its outcomes read like the reject's.
#[test]
fn a_queued_offers_cancel_says_what_happened() {
    let mut a = FileActions::new();
    a.decision_started(12, Decision::Cancel).unwrap();
    a.offer_cancel_finished(12, "c.jpg", Ok(ReceiveCanceled::Rejected { offer: 12 }));
    a.decision_started(13, Decision::Cancel).unwrap();
    a.offer_cancel_finished(
        13,
        "d.jpg",
        Ok(ReceiveCanceled::RejectFailed {
            offer: 13,
            why: "busy".into(),
        }),
    );
    a.decision_started(14, Decision::Cancel).unwrap();
    a.offer_cancel_finished(14, "e.jpg", Err("file 14 started arriving".into()));
    let r = FilesReading::Read(three_from_the_phone());
    let p = a.page(&r, None, &engine(None), Instant::now());
    assert_eq!(
        p.results,
        [
            "Could not cancel e.jpg: file 14 started arriving",
            "Could not cancel d.jpg: busy",
            "Canceled c.jpg; it was not fetched.",
        ]
    );
}

#[test]
fn with_approval_on_or_no_engine_a_listed_queued_id_is_still_a_question() {
    let a = FileActions::new();
    let r = FilesReading::Read(three_from_the_phone());
    let on = ReceiveView {
        require_approval: true,
        ..queuing(&[12])
    };
    for e in [
        engine(Some(on)),
        engine(None),
        EngineState::Unknown,
        engine(Some(receiving())),
    ] {
        let p = a.page(&r, Some("/home/u/Downloads"), &e, Instant::now());
        assert_eq!(p.waiting.len(), 1, "{e:?}");
        assert_eq!(p.transfers.len(), 2);
        assert_eq!(waiting_count(&r, &e), 1);
    }
}

#[test]
fn offers_waiting_for_another_reason_stay_under_waiting_with_it() {
    let a = FileActions::new();
    let mut q = three_from_the_phone();
    q.waiting.push(offer(13, "d.lnk"));
    let r = FilesReading::Read(q);
    let e = engine(Some(ReceiveView {
        notes: vec![OfferNote {
            id: 13,
            reason: nest_core::ray::receive::NEEDS_OK.into(),
        }],
        ..queuing(&[12])
    }));
    let p = a.page(&r, Some("/home/u/Downloads"), &e, Instant::now());
    assert_eq!(p.waiting.len(), 1);
    assert_eq!(p.waiting[0].id, 13);
    assert_eq!(p.waiting[0].note.as_deref(), Some("Needs your OK"));
    assert_eq!(waiting_count(&r, &e), 1);
}

#[test]
fn canceling_a_receive_reads_canceled_and_says_what_happened() {
    let mut a = FileActions::new();
    let mut q = three_from_the_phone();
    let r = FilesReading::Read(q.clone());
    assert_eq!(cancel_target(&r, 30).unwrap(), "a.jpg");
    a.cancel_started(30).unwrap();
    assert!(page(&a, &r).transfers[0].canceling);
    a.cancel_finished(
        30,
        "a.jpg",
        Ok(Canceled::Receive(ReceiveCanceled::Rejected { offer: 10 })),
    );
    // Rayfish lists the receive failed ("receive canceled").
    q.transfers[0].state = TransferState::Failed;
    q.transfers[0].error = Some("receive canceled".into());
    let p = page(&a, &FilesReading::Read(q.clone()));
    let t = &p.transfers[0];
    assert_eq!(t.state, "canceled");
    assert!(t.line.ends_with("· Canceled"), "{}", t.line);
    assert_eq!(t.error, None);
    assert_eq!((t.cancel, t.canceling), (None, false));
    assert_eq!(p.results[0], "Canceled a.jpg; it was not saved.");

    // The reject failed: the offer waits (its reason comes from the engine).
    a.cancel_started(31).unwrap();
    a.cancel_finished(
        31,
        "b.jpg",
        Ok(Canceled::Receive(ReceiveCanceled::RejectFailed {
            offer: 11,
            why: "busy\n".into(),
        })),
    );
    assert_eq!(
        page(&a, &r).results[0],
        "Canceled b.jpg, but Nestwork could not reject it: busy?. It waits under Waiting for you."
    );

    // It finished first: a short message, not canceled.
    let mut b = FileActions::new();
    b.cancel_started(31).unwrap();
    b.cancel_finished(
        31,
        "b.jpg",
        Ok(Canceled::Receive(ReceiveCanceled::FinishedFirst)),
    );
    q.transfers[1].state = TransferState::Done;
    let p = page(&b, &FilesReading::Read(q.clone()));
    assert_eq!(
        p.results[0],
        "b.jpg: It finished before Cancel reached it; it is saved."
    );
    assert_eq!(p.transfers[1].state, "done");
    b.cancel_finished(
        30,
        "a.jpg",
        Ok(Canceled::Receive(ReceiveCanceled::NotListed)),
    );
    assert!(page(&b, &r).results[0].contains("was not rejected"));
}

/// A send canceled while moving keeps its line (Rayfish drops only its
/// own copy); its Transfers row says the same.
#[test]
fn a_send_canceled_while_moving_from_the_files_page_says_the_device_may_get_it() {
    let mut a = FileActions::new();
    let mut q = FileQueues {
        transfers: vec![Transfer {
            state: TransferState::Transferring,
            ..transfer(3, true, keyed("desktop"), "a.txt", 9)
        }],
        ..FileQueues::default()
    };
    a.cancel_started(3).unwrap();
    a.cancel_finished(3, "a.txt", Ok(sent_canceled(true)));
    q.transfers[0].state = TransferState::Failed;
    let p = page(&a, &FilesReading::Read(q));
    assert_eq!(p.transfers[0].state, "canceled");
    assert_eq!(
        p.transfers[0].error.as_deref(),
        Some("desktop may still get it")
    );
}
