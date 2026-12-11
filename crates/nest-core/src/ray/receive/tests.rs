//! Unit tests of `ray::receive` (F-2): the decisions, the settings file,
//! the marks.

use super::*;
use crate::ray::transfer::{FilePeer, IncomingFile, Transfer};

const GIB: u64 = 1024 * 1024 * 1024;

/// Unix seconds the plans run at.
const NOW: u64 = 1_000_000;

fn folder() -> PathBuf {
    std::env::temp_dir().join("nest-f2-downloads")
}

fn peer() -> FilePeer {
    peer_named("0123456789", "desktop")
}

fn peer_named(id: &str, name: &str) -> FilePeer {
    FilePeer {
        id: id.into(),
        key: None,
        name: Some(name.into()),
    }
}

fn offer(id: u64, size: u64) -> IncomingFile {
    IncomingFile {
        id,
        from: peer(),
        name: format!("f{id}.bin"),
        size,
        own_device: false,
        needs_ok: false,
    }
}

fn incoming(id: u64, state: TransferState, destination: Option<PathBuf>) -> Transfer {
    Transfer {
        id,
        outgoing: false,
        peer: peer(),
        name: "x.bin".into(),
        size: 10,
        transferred: 0,
        state,
        error: None,
        saved_to: destination
            .as_ref()
            .map(|d| d.to_string_lossy().into_owned()),
        destination,
    }
}

/// The receive Rayfish lists for `offer(n, size)` under transfer `id`.
fn receive_of(id: u64, n: u64, size: u64, state: TransferState) -> Transfer {
    Transfer {
        name: format!("f{n}.bin"),
        size,
        destination: (state == TransferState::Done).then(|| folder().join(format!("f{n}.bin"))),
        ..incoming(id, state, None)
    }
}

fn queues(waiting: Vec<IncomingFile>, transfers: Vec<Transfer>) -> FileQueues {
    FileQueues {
        waiting,
        queued: Vec::new(),
        transfers,
        truncated: false,
    }
}

/// Settings read: approval off.
fn state() -> ReceiveState {
    let mut s = ReceiveState::new(Some(folder()));
    s.set_settings(SettingsReading::Read(FilesSettings::default()));
    s
}

fn plenty() -> Option<std::result::Result<u64, String>> {
    Some(Ok(100 * GIB))
}

/// A check with plenty of space, Rayfish active, two slots.
fn plan(s: &mut ReceiveState, q: &FileQueues) -> Plan {
    s.plan(q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2, NOW)
}

/// A check that accepts nothing (Rayfish not asked).
fn idle(s: &mut ReceiveState, q: &FileQueues) -> Plan {
    s.plan(q, Rayfish::NotAsked, None, 0, 2, NOW)
}

fn ids(plan: &Plan) -> Vec<u64> {
    plan.accept.iter().map(|j| j.id).collect()
}

fn saved(file: PathBuf, marked: Option<bool>) -> std::result::Result<Accepted, String> {
    Ok(Accepted::Saved {
        path: Some(file.to_string_lossy().into_owned()),
        message: "saved".into(),
        file: Some(file),
        marked,
    })
}

fn job(id: u64) -> AcceptJob {
    AcceptJob {
        id,
        name: format!("f{id}.bin"),
        from: "desktop".into(),
    }
}

#[test]
fn approval_off_accepts_an_offer_into_downloads() {
    let mut s = state();
    let q = queues(vec![offer(1, 10)], Vec::new());
    assert!(s.wants_to_accept(&q));
    let plan = plan(&mut s, &q);
    assert_eq!(ids(&plan), [1]);
    assert_eq!(plan.accept[0].from, "desktop");
    assert_eq!(s.view(0).notes, []);
}

#[test]
fn two_offers_at_once_and_a_third_waits_for_a_slot() {
    let mut s = state();
    let q = queues(vec![offer(3, 1), offer(1, 1), offer(2, 1)], Vec::new());
    assert_eq!(ids(&plan(&mut s, &q)), [1, 2], "oldest first, two at once");
    // Both still running: nothing new.
    assert!(plan(&mut s, &q).accept.is_empty());
    // One ends: the third gets the slot.
    s.accept_finished(&job(1), saved(folder().join("f1.bin"), Some(true)), 5);
    let q = queues(vec![offer(3, 1), offer(2, 1)], Vec::new());
    assert_eq!(ids(&plan(&mut s, &q)), [3]);
}

#[test]
fn receives_moving_in_rayfish_take_slots_too() {
    let mut s = state();
    // A receive Rayfish runs (a manual accept, or one of ours past its
    // wait) holds a slot.
    let moving = incoming(50, TransferState::Transferring, None);
    let q = queues(vec![offer(1, 1), offer(2, 1)], vec![moving]);
    assert_eq!(ids(&plan(&mut s, &q)), [1]);
}

#[test]
fn free_space_below_the_margin_waits_with_a_reason_and_is_checked_again() {
    let mut s = state();
    let q = queues(vec![offer(1, 3 * GIB), offer(2, GIB / 2)], Vec::new());
    // 4 GiB free: the 3 GiB file needs twice its size (Rayfish's store,
    // then the copy) plus the 2 GiB margin; the small one needs 3 GiB.
    let plan1 = s.plan(
        &q,
        Rayfish::Active,
        Some(Ok(4 * GIB)),
        FREE_SPACE_MARGIN,
        2,
        NOW,
    );
    assert_eq!(ids(&plan1), [2]);
    assert_eq!(s.view(0).note(1), Some(NOT_ENOUGH_SPACE));
    // Not counted as tried: with space it goes.
    let plan2 = s.plan(
        &q,
        Rayfish::Active,
        Some(Ok(20 * GIB)),
        FREE_SPACE_MARGIN,
        2,
        NOW,
    );
    assert_eq!(ids(&plan2), [1]);
    assert_eq!(s.view(0).note(1), None);
}

#[test]
fn sizes_add_up_within_one_check() {
    let mut s = state();
    let q = queues(vec![offer(1, GIB), offer(2, GIB)], Vec::new());
    // 5.5 GiB free: the first takes 2 (leaving 3.5), the second would leave
    // 1.5 GiB.
    let free = Some(Ok(5 * GIB + GIB / 2));
    let plan = s.plan(&q, Rayfish::Active, free, FREE_SPACE_MARGIN, 2, NOW);
    assert_eq!(ids(&plan), [1]);
    assert_eq!(s.view(0).note(2), Some(NOT_ENOUGH_SPACE));
}

/// The review's case: two 17 GiB offers and 40 GiB free. Counting each
/// once would accept both and leave 6 GiB; Rayfish's store and copy need
/// 68 GiB.
#[test]
fn two_large_offers_do_not_beat_the_margin() {
    let mut s = state();
    let q = queues(vec![offer(1, 17 * GIB), offer(2, 17 * GIB)], Vec::new());
    let plan = s.plan(
        &q,
        Rayfish::Active,
        Some(Ok(40 * GIB)),
        FREE_SPACE_MARGIN,
        2,
        NOW,
    );
    assert_eq!(ids(&plan), [1]);
    assert_eq!(s.view(0).note(2), Some(NOT_ENOUGH_SPACE));
}

/// What receives already running may still write is not free.
#[test]
fn receives_in_flight_count_against_the_free_space() {
    // A 10 GiB receive Rayfish moves (2 GiB in): up to 18 GiB more.
    let mut s = state();
    let moving = Transfer {
        size: 10 * GIB,
        transferred: 2 * GIB,
        ..incoming(50, TransferState::Transferring, None)
    };
    let q = queues(vec![offer(1, GIB)], vec![moving]);
    let plan = s.plan(
        &q,
        Rayfish::Active,
        Some(Ok(21 * GIB)),
        FREE_SPACE_MARGIN,
        2,
        NOW,
    );
    assert!(plan.accept.is_empty(), "21 - 18 = 3 GiB < 2 + 2");
    assert_eq!(s.view(0).note(1), Some(NOT_ENOUGH_SPACE));
    let plan = s.plan(
        &q,
        Rayfish::Active,
        Some(Ok(22 * GIB)),
        FREE_SPACE_MARGIN,
        2,
        NOW,
    );
    assert_eq!(ids(&plan), [1]);

    // An accept of ours still running and not listed yet counts too.
    let mut s = state();
    let q = queues(vec![offer(1, 5 * GIB), offer(2, 5 * GIB)], Vec::new());
    let plan = s.plan(
        &q,
        Rayfish::Active,
        Some(Ok(14 * GIB)),
        FREE_SPACE_MARGIN,
        1,
        NOW,
    );
    assert_eq!(ids(&plan), [1]);
    s.accept_finished(&job(1), Ok(Accepted::Receiving), NOW);
    let q = queues(vec![offer(2, 5 * GIB)], Vec::new());
    let plan = s.plan(
        &q,
        Rayfish::Active,
        Some(Ok(14 * GIB)),
        FREE_SPACE_MARGIN,
        1,
        NOW,
    );
    assert!(plan.accept.is_empty(), "14 - 10 = 4 GiB < 10 + 2");
    assert_eq!(s.view(0).note(2), Some(NOT_ENOUGH_SPACE));
}

#[test]
fn unreadable_free_space_accepts_nothing_and_says_why() {
    let mut s = state();
    let q = queues(vec![offer(1, 1)], Vec::new());
    let free = Some(Err("denied".into()));
    let plan = s.plan(&q, Rayfish::Active, free, FREE_SPACE_MARGIN, 2, NOW);
    assert!(plan.accept.is_empty());
    assert!(s.view(0).note(1).unwrap().contains("free space"));
}

#[test]
fn a_failed_accept_is_left_waiting_and_not_retried() {
    let mut s = state();
    let q = queues(vec![offer(1, 1)], Vec::new());
    let p = plan(&mut s, &q);
    s.accept_finished(&p.accept[0], Err("Rayfish: boom\u{1b}".into()), 1);
    let note = s.view(0).note(1).unwrap().to_owned();
    assert_eq!(note, "Nestwork could not accept it: Rayfish: boom?");
    for _ in 0..5 {
        assert!(plan(&mut s, &q).accept.is_empty(), "tried once per run");
    }
    assert!(!s.wants_to_accept(&q));
    // The reason stays while the offer waits, goes with it.
    assert_eq!(s.view(0).note(1), Some(note.as_str()));
    idle(&mut s, &queues(Vec::new(), Vec::new()));
    assert_eq!(s.view(0).notes, []);
}

#[test]
fn a_new_run_tries_waiting_offers_once_again() {
    let q = queues(vec![offer(1, 1)], Vec::new());
    let mut first = state();
    let p = plan(&mut first, &q);
    first.accept_finished(&p.accept[0], Err("x".into()), 1);
    // The engine restarts: a fresh state.
    let mut second = state();
    assert_eq!(ids(&plan(&mut second, &q)), [1]);
    assert!(plan(&mut second, &q).accept.is_empty());
}

#[test]
fn approval_on_accepts_nothing_and_off_accepts_the_waiting_ones() {
    let mut s = ReceiveState::new(Some(folder()));
    s.set_settings(SettingsReading::Read(FilesSettings {
        require_approval: true,
    }));
    let q = queues(vec![offer(1, 1), offer(2, 1)], Vec::new());
    assert!(!s.wants_to_accept(&q));
    assert!(plan(&mut s, &q).accept.is_empty());
    assert!(s.view(0).require_approval);
    s.set_settings(SettingsReading::Read(FilesSettings::default()));
    assert_eq!(ids(&plan(&mut s, &q)), [1, 2]);
}

#[test]
fn before_the_settings_are_read_nothing_is_accepted() {
    let mut s = ReceiveState::new(Some(folder()));
    let q = queues(vec![offer(1, 1)], Vec::new());
    assert!(!s.wants_to_accept(&q));
    assert!(plan(&mut s, &q).accept.is_empty());
}

#[test]
fn standby_or_unknown_status_accepts_nothing() {
    let q = queues(vec![offer(1, 1)], Vec::new());
    for (rayfish, why) in [
        (Rayfish::Standby, "Rayfish is on standby"),
        (Rayfish::Unknown, "Nestwork cannot read Rayfish's status"),
    ] {
        let mut s = state();
        let p = s.plan(&q, rayfish, None, FREE_SPACE_MARGIN, 2, NOW);
        assert!(p.accept.is_empty());
        assert_eq!(s.view(0).paused.as_deref(), Some(why));
        // Not counted as tried: once connected it goes.
        assert_eq!(ids(&plan(&mut s, &q)), [1]);
        assert_eq!(s.view(0).paused, None);
    }
}

#[test]
fn rayfish_down_is_logged_once_per_outage() {
    let mut s = state();
    assert!(s.rayfish_down());
    assert!(!s.rayfish_down());
    assert!(!s.rayfish_down());
    assert_eq!(s.view(0).paused.as_deref(), Some("Rayfish does not answer"));
    idle(&mut s, &queues(Vec::new(), Vec::new()));
    assert_eq!(s.view(0).paused, None);
    assert!(s.rayfish_down(), "a new outage logs again");
}

#[test]
fn no_home_folder_accepts_nothing() {
    let mut s = ReceiveState::new(None);
    s.set_settings(SettingsReading::Read(FilesSettings::default()));
    let q = queues(vec![offer(1, 1)], Vec::new());
    assert!(!s.wants_to_accept(&q));
    assert!(plan(&mut s, &q).accept.is_empty());
    assert!(s.view(0).paused.unwrap().contains("home folder"));
}

// -- names that need a click (orchestrator decision F-2) ----------------------

#[test]
fn risky_names_need_an_ok() {
    for name in [
        "a.lnk",
        "A.LNK",
        "x.Url",
        "x.scf",
        "Docs.library-ms",
        "x.searchConnector-ms",
        "x.desktop",
        "x.website",
        "x.appref-ms",
        "a.lnk.",
        "a.lnk . .",
        "a.lnk   ",
        "photo\u{202e}gpj.exe",
        "a\u{2066}b.txt",
        "a\u{2069}.txt",
        "a\u{200e}.txt",
        "a\u{200f}.txt",
        "a\u{061c}.txt",
        "a\u{202a}.txt",
    ] {
        assert!(needs_ok(name), "{name:?}");
    }
    for name in [
        "a.txt",
        "lnk",
        "a.lnk.txt",
        "a.urls",
        "desktop.ini",
        "report.pdf",
        "",
        "a.ln k",
    ] {
        assert!(!needs_ok(name), "{name:?}");
    }
}

#[test]
fn a_risky_offer_waits_for_a_click_with_the_reason() {
    let mut s = state();
    let risky = IncomingFile {
        name: "setup.lnk".into(),
        needs_ok: true,
        ..offer(1, 1)
    };
    let q = queues(vec![risky.clone()], Vec::new());
    assert!(!s.wants_to_accept(&q), "nothing to accept");
    assert!(plan(&mut s, &q).accept.is_empty());
    assert_eq!(s.view(0).note(1), Some(NEEDS_OK));
    // Never tried: still waiting with the reason next time, and the others
    // go.
    let q = queues(vec![risky, offer(2, 1)], Vec::new());
    assert_eq!(ids(&plan(&mut s, &q)), [2]);
    assert_eq!(s.view(0).note(1), Some(NEEDS_OK));
}

// -- flooding ------------------------------------------------------------------

#[test]
fn at_most_a_hundred_files_per_sender_per_hour() {
    let mut s = state();
    let other = |id: u64| IncomingFile {
        from: peer_named("9876543210", "laptop"),
        ..offer(id, 0)
    };
    // Zero-byte files count.
    let mut waiting: Vec<_> = (1..=MAX_PER_SENDER_HOUR as u64 + 1)
        .map(|i| offer(i, 0))
        .collect();
    waiting.push(other(500));
    let q = queues(waiting, Vec::new());
    let p = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 1000, NOW);
    assert_eq!(p.accept.len(), MAX_PER_SENDER_HOUR + 1, "100 + laptop's");
    assert!(ids(&p).contains(&500));
    let last = MAX_PER_SENDER_HOUR as u64 + 1;
    assert!(!ids(&p).contains(&last));
    assert_eq!(
        s.view(0).note(last),
        Some("Too many files from desktop this hour")
    );
    for j in p.accept.clone() {
        s.accept_finished(&j, Err("x".into()), NOW);
    }
    // Within the hour: still waiting.
    let q = queues(vec![offer(last, 0)], Vec::new());
    let p = s.plan(
        &q,
        Rayfish::Active,
        plenty(),
        FREE_SPACE_MARGIN,
        1000,
        NOW + 3599,
    );
    assert!(p.accept.is_empty());
    // An hour after: it goes.
    let p = s.plan(
        &q,
        Rayfish::Active,
        plenty(),
        FREE_SPACE_MARGIN,
        1000,
        NOW + 3600,
    );
    assert_eq!(ids(&p), [last]);
}

// -- remembering ---------------------------------------------------------------

#[test]
fn remembered_ids_forget_the_oldest_first() {
    let mut r = Remembered::default();
    // Inserted from the largest down: the first in is the largest.
    for id in (0..=MAX_REMEMBERED as u64).rev() {
        r.insert(id);
    }
    assert!(!r.contains(&(MAX_REMEMBERED as u64)), "the oldest went");
    assert!(r.contains(&0), "the smallest (newest) stays");
    assert!(r.contains(&1));
    // A repeat does not count twice.
    r.insert(0);
    assert!(r.contains(&1));
}

// -- following receives to their end (marking) ---------------------------------

#[test]
fn a_slow_receive_is_marked_when_rayfish_lists_it_done() {
    let mut s = state();
    // An older receive of the same name is listed before the accept.
    let old = receive_of(5, 1, 10, TransferState::Done);
    let q = queues(vec![offer(1, 10)], vec![old]);
    let p = plan(&mut s, &q);
    assert_eq!(ids(&p), [1]);
    assert!(p.mark.is_empty(), "transfer 5 is not ours");
    s.accept_finished(&job(1), Ok(Accepted::Receiving), NOW);
    let old = receive_of(5, 1, 10, TransferState::Done);
    let moving = receive_of(6, 1, 10, TransferState::Transferring);
    let p = idle(&mut s, &queues(Vec::new(), vec![old, moving]));
    assert!(p.mark.is_empty());
    let done = receive_of(6, 1, 10, TransferState::Done);
    let p = idle(&mut s, &queues(Vec::new(), vec![done.clone()]));
    assert_eq!(
        p.mark,
        [MarkJob {
            listed: folder().join("f1.bin"),
            folder: folder(),
            name: "f1.bin".into(),
            from: "desktop".into(),
        }]
    );
    let p = idle(&mut s, &queues(Vec::new(), vec![done]));
    assert!(p.mark.is_empty(), "once");
    assert_eq!(p.lost, 0);
}

#[test]
fn a_saved_accept_is_listed_once_and_not_marked_again() {
    let mut s = state();
    let q = queues(vec![offer(1, 10)], Vec::new());
    plan(&mut s, &q);
    s.accept_finished(&job(1), saved(folder().join("f1.bin"), Some(true)), 100);
    let done = receive_of(1, 1, 10, TransferState::Done);
    let p = idle(&mut s, &queues(Vec::new(), vec![done]));
    assert!(p.mark.is_empty());
    let v = s.view(100 + 10);
    assert_eq!(v.recent.len(), 1);
    assert_eq!(v.recent[0].name, "f1.bin");
    assert_eq!(v.recent[0].path, folder().join("f1.bin").to_string_lossy());
    assert!(v.recent[0].fresh);
    assert!(!v.recent[0].unmarked);
    assert!(!s.view(100 + FRESH_FOR.as_secs()).recent[0].fresh);
}

#[test]
fn a_failed_mark_is_shown_on_the_row() {
    let mut s = state();
    plan(&mut s, &queues(vec![offer(1, 10)], Vec::new()));
    s.accept_finished(&job(1), saved(folder().join("f1.bin"), Some(false)), 1);
    assert!(s.view(1).recent[0].unmarked);
}

#[test]
fn receives_the_app_or_the_cli_left_running_are_followed_too() {
    let mut s = state();
    let elsewhere = std::env::temp_dir().join("picked");
    s.watch(
        AcceptWatch {
            name: "f7.bin".into(),
            size: 10,
            peer: peer().id,
            floor: 3,
            folder: elsewhere.clone(),
        },
        NOW,
    );
    let done = receive_of(4, 7, 10, TransferState::Done);
    let p = idle(&mut s, &queues(Vec::new(), vec![done]));
    assert_eq!(p.mark.len(), 1);
    assert_eq!(p.mark[0].folder, elsewhere, "the folder the accept named");
}

#[test]
fn each_receive_is_taken_by_one_watch() {
    let mut s = state();
    let w = AcceptWatch {
        name: "f1.bin".into(),
        size: 10,
        peer: peer().id,
        floor: 0,
        folder: folder(),
    };
    s.watch(w.clone(), NOW);
    s.watch(w, NOW);
    let q = queues(
        Vec::new(),
        vec![
            receive_of(8, 1, 10, TransferState::Transferring),
            receive_of(9, 1, 10, TransferState::Transferring),
        ],
    );
    idle(&mut s, &q);
    let q = queues(
        Vec::new(),
        vec![
            receive_of(8, 1, 10, TransferState::Done),
            receive_of(9, 1, 10, TransferState::Done),
        ],
    );
    assert_eq!(idle(&mut s, &q).mark.len(), 2);
    // Another sender, size or name does not match.
    let mut s = state();
    s.watch(
        AcceptWatch {
            name: "f1.bin".into(),
            size: 10,
            peer: "aaaaaaaaaa".into(),
            floor: 0,
            folder: folder(),
        },
        NOW,
    );
    let q = queues(
        Vec::new(),
        vec![
            receive_of(8, 1, 10, TransferState::Done),
            receive_of(9, 1, 11, TransferState::Done),
        ],
    );
    assert!(idle(&mut s, &q).mark.is_empty());
}

#[test]
fn a_receive_lost_from_sight_is_counted_once() {
    // Seen moving, then gone from the list without a Done.
    let mut s = state();
    s.watch(
        AcceptWatch {
            name: "f1.bin".into(),
            size: 10,
            peer: peer().id,
            floor: 0,
            folder: folder(),
        },
        NOW,
    );
    let moving = receive_of(8, 1, 10, TransferState::Transferring);
    assert_eq!(idle(&mut s, &queues(Vec::new(), vec![moving])).lost, 0);
    let empty = queues(Vec::new(), Vec::new());
    assert_eq!(idle(&mut s, &empty).lost, 1);
    assert_eq!(idle(&mut s, &empty).lost, 0, "once");

    // Never listed: given up after a while.
    let mut s = state();
    s.watch(
        AcceptWatch {
            name: "f1.bin".into(),
            size: 10,
            peer: peer().id,
            floor: 0,
            folder: folder(),
        },
        NOW,
    );
    assert_eq!(idle(&mut s, &empty).lost, 0);
    let later = NOW + WATCH_FOR.as_secs();
    assert_eq!(s.plan(&empty, Rayfish::NotAsked, None, 0, 2, later).lost, 1);

    // A failed receive is nothing to mark, and not lost.
    let mut s = state();
    plan(&mut s, &queues(vec![offer(1, 10)], Vec::new()));
    s.accept_finished(&job(1), Ok(Accepted::Receiving), NOW);
    let failed = receive_of(3, 1, 10, TransferState::Failed);
    let p = idle(&mut s, &queues(Vec::new(), vec![failed]));
    assert_eq!((p.mark.len(), p.lost), (0, 0));
    assert_eq!(idle(&mut s, &empty).lost, 0);
}

#[test]
fn the_received_list_is_capped_newest_first_with_clean_names() {
    let mut s = state();
    for i in 0..MAX_RECENT + 5 {
        s.received(
            &folder().join(format!("f{i}")),
            &format!("f{i}\u{7}"),
            "d",
            1,
            false,
        );
    }
    let v = s.view(1);
    assert_eq!(v.recent.len(), MAX_RECENT);
    assert_eq!(v.recent[0].name, format!("f{}?", MAX_RECENT + 4));
    assert!(v.recent[0].seq > v.recent[1].seq);
    // A very long path is listed without the exact path.
    let long = folder().join("y".repeat(MAX_KEPT_PATH_BYTES));
    s.received(&long, "y", "d", 1, false);
    assert_eq!(s.view(1).recent[0].path, "");
}

#[test]
fn the_view_crossing_the_socket_is_cleaned_again() {
    let v = ReceiveView {
        require_approval: false,
        settings_error: Some("bad\nfile".into()),
        paused: None,
        folder: "/d\u{1b}".into(),
        notes: vec![OfferNote {
            id: 1,
            reason: "x\u{202e}".into(),
        }],
        recent: vec![ReceivedFile {
            seq: 1,
            name: "a\u{7}".into(),
            from: "b\n".into(),
            shown_path: "/d/a\u{7}".into(),
            path: "p".repeat(MAX_KEPT_PATH_BYTES + 1),
            at: 0,
            fresh: false,
            unmarked: true,
        }],
        queued: (0..MAX_REMEMBERED as u64 + 5).collect(),
    }
    .cleaned();
    assert_eq!(v.queued.len(), MAX_REMEMBERED, "capped");
    assert_eq!(v.settings_error.as_deref(), Some("bad?file"));
    assert_eq!(v.folder, "/d?");
    assert_eq!(v.notes[0].reason, "x?");
    assert_eq!(v.recent[0].name, "a?");
    assert_eq!(v.recent[0].path, "");
    assert!(v.recent[0].unmarked);
}

// -- where Rayfish says it saved a file -----------------------------------------

#[test]
fn a_listed_file_is_matched_to_its_folder_through_canonical_paths() {
    let dir = tempfile::tempdir().unwrap();
    let downloads = dir.path().join("Downloads");
    std::fs::create_dir(&downloads).unwrap();
    let file = downloads.join("a.bin");
    std::fs::write(&file, b"x").unwrap();
    // Rayfish lists the canonical path (`\\?\C:\…` on Windows).
    let listed = std::fs::canonicalize(&file).unwrap();
    #[cfg(windows)]
    assert!(listed.to_string_lossy().starts_with(r"\\?\"), "{listed:?}");
    assert_eq!(
        in_folder(&listed, &downloads),
        Some(downloads.join("a.bin"))
    );
    assert_eq!(in_folder(&file, &downloads), Some(downloads.join("a.bin")));
    // Elsewhere, or a sub-folder: not ours.
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("a.bin"), b"x").unwrap();
    assert_eq!(in_folder(&other.join("a.bin"), &downloads), None);
    std::fs::create_dir(downloads.join("sub")).unwrap();
    std::fs::write(downloads.join("sub").join("b.bin"), b"x").unwrap();
    assert_eq!(
        in_folder(&downloads.join("sub").join("b.bin"), &downloads),
        None
    );
    assert_eq!(
        in_folder(&downloads.join("gone.bin"), &dir.path().join("nope")),
        None
    );
}

/// Downloads is a link to the real folder: Rayfish lists the real path,
/// the file is marked and shown under the link.
#[cfg(unix)]
#[test]
fn a_linked_downloads_folder_still_matches() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::write(real.join("a.bin"), b"x").unwrap();
    let link = dir.path().join("Downloads");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let listed = std::fs::canonicalize(real.join("a.bin")).unwrap();
    assert_eq!(in_folder(&listed, &link), Some(link.join("a.bin")));
}

/// Windows twin: Downloads is a junction to the real folder.
#[cfg(windows)]
#[test]
fn a_linked_downloads_folder_still_matches() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::write(real.join("a.bin"), b"x").unwrap();
    let link = dir.path().join("Downloads");
    // A junction needs no privilege; `mklink` is a cmd.exe built-in.
    let made = std::process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(&link)
        .arg(&real)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(made.success(), "mklink /J");
    let listed = std::fs::canonicalize(real.join("a.bin")).unwrap();
    assert_eq!(in_folder(&listed, &link), Some(link.join("a.bin")));
}

// -- settings --------------------------------------------------------------

fn home() -> (tempfile::TempDir, Paths) {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::at(tmp.path().join("home")).unwrap();
    (tmp, paths)
}

#[test]
fn settings_missing_means_approval_off() {
    let (_tmp, paths) = home();
    assert_eq!(
        FilesSettings::read(&paths),
        SettingsReading::Read(FilesSettings::default())
    );
    assert!(!FilesSettings::read(&paths).require_approval());
    assert!(!FilesSettings::default().require_approval);
}

#[test]
fn settings_round_trip_in_a_private_file() {
    let (_tmp, paths) = home();
    FilesSettings {
        require_approval: true,
    }
    .save(&paths)
    .unwrap();
    assert!(FilesSettings::load(&paths).unwrap().require_approval);
    assert!(FilesSettings::read(&paths).require_approval());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(paths.files_settings())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    FilesSettings::default().save(&paths).unwrap();
    assert!(!FilesSettings::load(&paths).unwrap().require_approval);
}

/// Corrupt (written by the owner, privately, but not valid): approval off,
/// with the reason, never a panic.
#[test]
fn corrupt_settings_mean_approval_off_with_a_reason() {
    let (_tmp, paths) = home();
    FilesSettings::default().save(&paths).unwrap();
    for bad in [&b"require_approval = \"yes\""[..], b"[[[", b"\xff\xfe"] {
        // Rewrite through the private writer so only the content is bad.
        private_fs::write_private_file_atomic(&paths.files_settings(), bad).unwrap();
        let r = FilesSettings::read(&paths);
        assert!(matches!(r, SettingsReading::Corrupt(_)), "{r:?}");
        assert!(!r.require_approval());
        assert!(r.problem().unwrap().contains("approval off"));
        assert!(FilesSettings::load(&paths).is_err());
    }
}

/// Not owner-only: refused like other Nestwork state; nothing is accepted
/// on its own (counts as approval on), and saving writes a private file.
#[cfg(unix)]
#[test]
fn settings_not_owner_only_are_refused() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, paths) = home();
    FilesSettings::default().save(&paths).unwrap();
    std::fs::set_permissions(
        paths.files_settings(),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let r = FilesSettings::read(&paths);
    assert!(matches!(r, SettingsReading::Refused(_)), "{r:?}");
    assert!(r.require_approval());
    assert!(r.problem().unwrap().contains("accepts no file on its own"));
    FilesSettings::default().save(&paths).unwrap();
    assert_eq!(
        FilesSettings::read(&paths),
        SettingsReading::Read(FilesSettings::default())
    );
}

/// Windows twin: a file with an inherited (not private) DACL is refused.
#[cfg(windows)]
#[test]
fn settings_not_owner_only_are_refused() {
    let (_tmp, paths) = home();
    FilesSettings::default().save(&paths).unwrap();
    // Replaced by a plain file: it inherits the home's DACL entries, not
    // the explicit protected one Nestwork sets.
    std::fs::remove_file(paths.files_settings()).unwrap();
    std::fs::write(paths.files_settings(), "require_approval = false\n").unwrap();
    let r = FilesSettings::read(&paths);
    assert!(matches!(r, SettingsReading::Refused(_)), "{r:?}");
    assert!(r.require_approval());
    FilesSettings::default().save(&paths).unwrap();
    assert_eq!(
        FilesSettings::read(&paths),
        SettingsReading::Read(FilesSettings::default())
    );
}

/// A file symlink at `link`. Windows: `false` when the OS refuses for lack
/// of the privilege (not an administrator, no developer mode); the caller
/// then skips its link checks. `NW_REQUIRE_SYMLINKS=1` (the CI windows
/// job) makes that a failure.
fn symlink_file(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).unwrap();
        true
    }
    #[cfg(windows)]
    {
        /// `ERROR_PRIVILEGE_NOT_HELD`.
        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => {
                assert!(
                    std::env::var_os("NW_REQUIRE_SYMLINKS").is_none(),
                    "NW_REQUIRE_SYMLINKS is set but this account may not make symlinks: {e}"
                );
                eprintln!("skipped the symlink part: {e}");
                false
            }
            Err(e) => panic!("symlink: {e}"),
        }
    }
}

/// A link in place of the settings file is refused (Unix: a symlink;
/// Windows: a symlink, a reparse point).
#[test]
fn a_symlinked_settings_file_is_refused() {
    let (tmp, paths) = home();
    FilesSettings::default().save(&paths).unwrap();
    let target = tmp.path().join("elsewhere.toml");
    std::fs::write(&target, "require_approval = false\n").unwrap();
    std::fs::remove_file(paths.files_settings()).unwrap();
    if !symlink_file(&target, &paths.files_settings()) {
        return;
    }
    let r = FilesSettings::read(&paths);
    assert!(matches!(r, SettingsReading::Refused(_)), "{r:?}");
    assert!(r.require_approval());
}

// -- marks -----------------------------------------------------------------

#[test]
fn the_quarantine_value_reads_like_safaris() {
    let v = quarantine_value(0x6577_8f00, [0xab; 16]);
    assert_eq!(
        v,
        "0083;65778f00;Nestwork;ABABABAB-ABAB-4BAB-ABAB-ABABABABABAB"
    );
    let parts: Vec<&str> = v.split(';').collect();
    assert_eq!(parts.len(), 4);
    assert_eq!(parts[1].len(), 8, "8 hex digits of seconds");
    // Version 4, RFC 4122 variant whatever the random bytes.
    let v = quarantine_value(1, [0; 16]);
    assert!(v.ends_with("00000000-0000-4000-8000-000000000000"), "{v}");
    assert!(quarantine_value(1, [0; 16]).starts_with("0083;00000001;"));
}

#[test]
fn the_zone_identifier_names_the_internet_zone() {
    assert_eq!(ZONE_IDENTIFIER, "[ZoneTransfer]\r\nZoneId=3\r\n");
    assert_eq!(ZONE_IDENTIFIER_STREAM, "Zone.Identifier");
}

#[test]
fn marking_refuses_what_is_not_a_regular_file() {
    let dir = tempfile::tempdir().unwrap();
    assert!(mark_downloaded(Path::new("relative.txt")).is_err());
    assert!(mark_downloaded(dir.path()).is_err(), "a folder");
    assert!(mark_downloaded(&dir.path().join("missing")).is_err());
}

/// A link is never marked (nor its target): Unix a symlink, Windows a
/// symlink (a reparse point).
#[test]
fn marking_refuses_a_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("t");
    std::fs::write(&target, b"x").unwrap();
    let link = dir.path().join("l");
    if !symlink_file(&target, &link) {
        return;
    }
    assert!(mark_downloaded(&link).is_err());
    // The target got no mark either.
    #[cfg(windows)]
    {
        let mut stream = target.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        assert!(!PathBuf::from(stream).exists());
    }
}

/// The mark is written where the OS has one, and an existing one is kept.
#[test]
fn a_received_file_is_marked_on_this_os() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("got.bin");
    std::fs::write(&file, b"data").unwrap();
    let first = mark_downloaded(&file).unwrap();
    let second = mark_downloaded(&file).unwrap();
    if cfg!(any(target_os = "macos", windows)) {
        assert_eq!(first, Marked::Written);
        assert_eq!(second, Marked::AlreadyMarked);
    } else {
        assert_eq!(first, Marked::NotOnThisOs);
        assert_eq!(second, Marked::NotOnThisOs);
    }
    #[cfg(windows)]
    {
        let mut stream = file.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let got = std::fs::read_to_string(PathBuf::from(stream)).unwrap();
        assert_eq!(got, ZONE_IDENTIFIER);
    }
    #[cfg(target_os = "macos")]
    {
        let f = std::fs::File::open(&file).unwrap();
        let mut buf = [0u8; 256];
        let n = rustix::fs::fgetxattr(&f, QUARANTINE_XATTR, &mut buf[..]).unwrap();
        let v = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(v.starts_with("0083;"), "{v}");
        assert!(v.contains(";Nestwork;"), "{v}");
    }
    // The content is untouched.
    assert_eq!(std::fs::read(&file).unwrap(), b"data");
}

#[test]
fn free_space_is_read_for_a_missing_folder_from_its_parent() {
    let dir = tempfile::tempdir().unwrap();
    let n = free_bytes(&dir.path().join("Downloads").join("deeper")).unwrap();
    assert!(n > 0);
}

// ---------------------------------------------------------------------------
// F-3: queued offers, holds of canceled receives

#[test]
fn an_offer_waiting_only_for_a_slot_is_queued_not_a_question() {
    let mut s = state();
    let q = queues(vec![offer(1, 1), offer(2, 1), offer(3, 1)], Vec::new());
    assert_eq!(ids(&plan(&mut s, &q)), [1, 2]);
    let v = s.view(0);
    assert_eq!(v.queued, [3]);
    assert!(v.is_queued(3) && !v.is_queued(1));
    assert_eq!(v.note(3), None, "no reason: it is not waiting for the user");
    // A slot frees: it is saved with no click, and no longer queued.
    s.accept_finished(&job(1), saved(folder().join("f1.bin"), Some(true)), 5);
    let q = queues(vec![offer(2, 1), offer(3, 1)], Vec::new());
    assert_eq!(ids(&plan(&mut s, &q)), [3]);
    assert!(s.view(0).queued.is_empty());
}

#[test]
fn receives_moving_in_rayfish_queue_the_rest() {
    let mut s = state();
    let moving = [
        incoming(50, TransferState::Transferring, None),
        incoming(51, TransferState::Transferring, None),
    ];
    let q = queues(vec![offer(1, 1)], moving.to_vec());
    assert!(plan(&mut s, &q).accept.is_empty());
    assert_eq!(s.view(0).queued, [1]);
}

#[test]
fn offers_waiting_for_another_reason_are_not_queued() {
    let full = || {
        vec![
            incoming(50, TransferState::Transferring, None),
            incoming(51, TransferState::Transferring, None),
        ]
    };
    // Approval on: a question, as before.
    let mut s = state();
    s.set_settings(SettingsReading::Read(FilesSettings {
        require_approval: true,
    }));
    plan(&mut s, &queues(vec![offer(1, 1)], full()));
    assert!(s.view(0).queued.is_empty());
    // Needs your OK.
    let mut s = state();
    let mut risky = offer(1, 1);
    risky.needs_ok = true;
    plan(&mut s, &queues(vec![risky], full()));
    assert!(s.view(0).queued.is_empty());
    assert_eq!(s.view(0).note(1), Some(NEEDS_OK));
    // Not enough space, even with no slot free.
    let mut s = state();
    let q = queues(vec![offer(1, 3 * GIB)], full());
    s.plan(
        &q,
        Rayfish::Active,
        Some(Ok(4 * GIB)),
        FREE_SPACE_MARGIN,
        2,
        NOW,
    );
    assert!(s.view(0).queued.is_empty());
    assert_eq!(s.view(0).note(1), Some(NOT_ENOUGH_SPACE));
    // Standby (and an unreadable status).
    for rayfish in [Rayfish::Standby, Rayfish::Unknown] {
        let mut s = state();
        s.plan(&queues(vec![offer(1, 1)], full()), rayfish, None, 0, 2, NOW);
        assert!(s.view(0).queued.is_empty());
    }
    // Too many from a sender this hour.
    let mut s = state();
    for n in 0..MAX_PER_SENDER_HOUR as u64 {
        let p = plan(&mut s, &queues(vec![offer(1000 + n, 1)], Vec::new()));
        s.accept_finished(&p.accept[0], saved(folder().join("x"), None), NOW);
    }
    plan(&mut s, &queues(vec![offer(1, 1)], full()));
    assert!(s.view(0).queued.is_empty());
    assert!(s.view(0).note(1).is_some_and(|n| n.starts_with("Too many")));
}

#[test]
fn a_queued_offer_already_queued_does_not_count_its_space_twice() {
    let mut s = state();
    // 2 slots busy; two queued offers that each fit but not together: both
    // are queued (space is counted when one is accepted).
    let full = vec![
        incoming(50, TransferState::Transferring, None),
        incoming(51, TransferState::Transferring, None),
    ];
    let q = queues(vec![offer(1, GIB), offer(2, GIB)], full);
    s.plan(
        &q,
        Rayfish::Active,
        Some(Ok(5 * GIB)),
        FREE_SPACE_MARGIN,
        2,
        NOW,
    );
    assert_eq!(s.view(0).queued.len(), 2);
}

/// The offer Rayfish puts back for the receive `receive_of(_, n, size, _)`.
fn returned(id: u64, n: u64, size: u64) -> IncomingFile {
    IncomingFile {
        name: format!("f{n}.bin"),
        ..offer(id, size)
    }
}

#[test]
fn a_held_receive_is_never_accepted_again_on_its_own() {
    let mut s = state();
    let moving = receive_of(70, 7, 5, TransferState::Transferring);
    let other = offer(2, 1);
    let ticket = s.hold(&moving, [2].into_iter().collect());
    // Its offer back in the queue (id 7) while the cancel still runs: not
    // accepted, also across further checks; an offer waiting before is.
    let q = queues(vec![other.clone(), returned(7, 7, 5)], Vec::new());
    assert_eq!(ids(&plan(&mut s, &q)), [2]);
    assert!(plan(&mut s, &q).accept.is_empty());
    assert!(!s.view(0).is_queued(7));
    // The cancel found it: still never accepted (the reject failed, say).
    s.release(ticket, Some(7), NOW);
    s.note_offer(7, "Canceled; Nestwork could not reject it: busy".into());
    assert!(plan(&mut s, &q).accept.is_empty());
    assert_eq!(
        s.view(0).note(7),
        Some("Canceled; Nestwork could not reject it: busy")
    );
    assert!(!s.wants_to_accept(&queues(vec![returned(7, 7, 5)], Vec::new())));
}

#[test]
fn a_held_receive_is_not_accepted_with_approval_on_and_then_off() {
    let mut s = state();
    s.set_settings(SettingsReading::Read(FilesSettings {
        require_approval: true,
    }));
    let ticket = s.hold(
        &receive_of(70, 7, 5, TransferState::Transferring),
        BTreeSet::new(),
    );
    let q = queues(vec![returned(7, 7, 5)], Vec::new());
    plan(&mut s, &q);
    s.unhold(ticket);
    s.set_settings(SettingsReading::Read(FilesSettings::default()));
    assert!(plan(&mut s, &q).accept.is_empty(), "seen while held: tried");
}

#[test]
fn a_hold_whose_offer_was_not_found_lasts_a_while() {
    let mut s = state();
    let ticket = s.hold(
        &receive_of(70, 7, 5, TransferState::Transferring),
        BTreeSet::new(),
    );
    s.release(ticket, None, NOW);
    // It comes back late: not accepted on its own.
    let q = queues(vec![returned(7, 7, 5)], Vec::new());
    assert!(plan(&mut s, &q).accept.is_empty());
    // A different file from the same sender is.
    let q = queues(vec![offer(8, 1)], Vec::new());
    assert_eq!(ids(&plan(&mut s, &q)), [8]);
    // After HOLD_FOR the hold is gone.
    let mut s = state();
    let ticket = s.hold(
        &receive_of(70, 7, 5, TransferState::Transferring),
        BTreeSet::new(),
    );
    s.release(ticket, None, NOW);
    let q = queues(vec![returned(9, 7, 5)], Vec::new());
    let later = NOW + HOLD_FOR.as_secs();
    let p = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2, later);
    assert_eq!(ids(&p), [9]);
}

#[test]
fn a_canceled_receives_accept_error_is_not_shown_as_its_note() {
    let mut s = state();
    let q = queues(vec![returned(7, 7, 5)], Vec::new());
    let p = plan(&mut s, &q);
    assert_eq!(ids(&p), [7]);
    let ticket = s.hold(
        &receive_of(70, 7, 5, TransferState::Transferring),
        BTreeSet::new(),
    );
    s.release(ticket, Some(7), NOW);
    s.accept_finished(
        &p.accept[0],
        Err("receive canceled; retry with `ray files accept 7`".into()),
        NOW,
    );
    assert_eq!(s.view(0).note(7), None);
}

#[test]
fn cancel_outcomes_cross_the_socket_and_unknown_ones_stay_unknown() {
    for c in [
        ReceiveCanceled::Rejected { offer: 3 },
        ReceiveCanceled::RejectFailed {
            offer: 3,
            why: "no".into(),
        },
        ReceiveCanceled::NotListed,
        ReceiveCanceled::FinishedFirst,
    ] {
        let bytes = rmp_serde::to_vec_named(&c).unwrap();
        assert_eq!(rmp_serde::from_slice::<ReceiveCanceled>(&bytes).unwrap(), c);
    }
    #[derive(Serialize)]
    struct Later {
        outcome: &'static str,
    }
    let bytes = rmp_serde::to_vec_named(&Later { outcome: "paused" }).unwrap();
    assert_eq!(
        rmp_serde::from_slice::<ReceiveCanceled>(&bytes).unwrap(),
        ReceiveCanceled::Unknown
    );
    let dirty = ReceiveCanceled::RejectFailed {
        offer: 1,
        why: "a\u{1b}b".into(),
    };
    assert_eq!(
        dirty.cleaned(),
        ReceiveCanceled::RejectFailed {
            offer: 1,
            why: "a?b".into()
        }
    );
}

/// Review F-3 r1 #3: an offer held because it looks like a canceled
/// receive waits under Waiting for you with a reason, not a blank row.
#[test]
fn an_offer_held_like_a_canceled_one_says_why() {
    let mut s = state();
    let _ticket = s.hold(
        &receive_of(70, 7, 5, TransferState::Transferring),
        BTreeSet::new(),
    );
    let q = queues(vec![returned(9, 7, 5)], Vec::new());
    assert!(plan(&mut s, &q).accept.is_empty());
    assert_eq!(s.view(0).note(9), Some(LIKE_CANCELED));
    assert!(!s.view(0).is_queued(9));
    // The cancel saw it too: the reason stays; a reason it had is kept.
    s.note_offer(9, "Not enough free space".into());
    s.like_canceled(&[9]);
    assert_eq!(s.view(0).note(9), Some("Not enough free space"));
}

/// Review F-3 r1 #1: the hold lasts HOLD_FOR after the offer was found, so
/// an offer like it that shows later (the real one, if a look-alike was
/// taken) is not saved on its own either.
#[test]
fn the_hold_lasts_after_the_offer_was_found() {
    let mut s = state();
    let ticket = s.hold(
        &receive_of(70, 7, 5, TransferState::Transferring),
        BTreeSet::new(),
    );
    s.release(ticket, Some(7), NOW);
    let q = queues(vec![returned(8, 7, 5)], Vec::new());
    assert!(plan(&mut s, &q).accept.is_empty());
    assert_eq!(s.view(0).note(8), Some(LIKE_CANCELED));
    // A new run of the same check after HOLD_FOR: a fresh look-alike is.
    let q = queues(vec![returned(11, 7, 5)], Vec::new());
    let later = NOW + HOLD_FOR.as_secs();
    let p = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2, later);
    assert_eq!(ids(&p), [11]);
}

/// Review F-3 r1 #4: Cancel on a queued offer marks it before the reject;
/// a slot that frees then does not start it. One the engine already
/// started accepting is refused (it is a receive by then).
#[test]
fn a_canceled_queued_offer_is_not_started_by_a_freed_slot() {
    let mut s = state();
    let busy = vec![
        receive_of(70, 7, 5, TransferState::Transferring),
        receive_of(71, 8, 5, TransferState::Transferring),
    ];
    let q = queues(vec![offer(3, 1)], busy);
    assert!(plan(&mut s, &q).accept.is_empty());
    assert!(s.view(0).is_queued(3));
    assert!(s.cancel_offer(3));
    assert!(!s.view(0).is_queued(3));
    // The receives ended: the slots are free.
    let q = queues(vec![offer(3, 1)], Vec::new());
    assert!(plan(&mut s, &q).accept.is_empty());
    // An offer whose accept runs cannot be canceled as an offer.
    let q = queues(vec![offer(4, 1)], Vec::new());
    assert_eq!(ids(&plan(&mut s, &q)), [4]);
    assert!(!s.cancel_offer(4));
}

fn canceled_entry(id: Option<u64>, n: u64, size: u64, at: u64) -> CanceledOffer {
    CanceledOffer {
        id,
        peer: peer().id,
        name: format!("f{n}.bin"),
        size,
        at,
    }
}

/// Review F-3 r1 #2: offers on the list of canceled offers (from an
/// earlier run) are never accepted on their own: the offer itself (same id,
/// sender, name, size) waits with a reason; an entry whose offer was not
/// seen again holds offers like it for HOLD_FOR; an id that now names
/// another file holds nothing.
#[test]
fn listed_canceled_offers_are_never_accepted_on_their_own() {
    let mut s = state();
    s.set_canceled(
        vec![
            canceled_entry(Some(7), 7, 5, NOW),
            canceled_entry(None, 9, 3, NOW),
            canceled_entry(Some(4), 99, 1, NOW),
        ],
        NOW,
    );
    let q = queues(
        vec![
            returned(7, 7, 5),
            returned(12, 9, 3),
            offer(4, 1),
            returned(13, 7, 6),
        ],
        Vec::new(),
    );
    let p = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 4, NOW);
    assert_eq!(
        ids(&p),
        [4, 13],
        "another file under a listed id is not held"
    );
    let v = s.view(0);
    assert_eq!(v.note(7), Some(NOT_REJECTED_YET));
    assert_eq!(v.note(12), Some(LIKE_CANCELED));
    // An entry without an id ends after HOLD_FOR.
    let mut s = state();
    let later = NOW + HOLD_FOR.as_secs();
    s.set_canceled(vec![canceled_entry(None, 9, 3, NOW)], later);
    let q = queues(vec![returned(12, 9, 3)], Vec::new());
    let p = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2, later);
    assert_eq!(ids(&p), [12]);
}

/// Review F-3 r1 #2: `files-canceled.toml` is a private file in the home,
/// keeps the newest MAX_CANCELED_KEPT entries, and is removed when empty.
#[test]
fn the_list_of_canceled_offers_is_private_bounded_and_removed_when_empty() {
    let (_tmp, paths) = home();
    assert!(read_canceled(&paths).unwrap().is_empty(), "missing: empty");
    change_canceled(&paths, |list| {
        for n in 0..(MAX_CANCELED_KEPT as u64 + 10) {
            list.push(canceled_entry(Some(n), n, 1, NOW));
        }
    })
    .unwrap();
    let list = read_canceled(&paths).unwrap();
    assert_eq!(list.len(), MAX_CANCELED_KEPT);
    assert_eq!(list[0].id, Some(10), "the oldest went");
    // Private like the other Nestwork state.
    private_fs::read_private_file(&paths.files_canceled(), 1 << 20).unwrap();
    change_canceled(&paths, Vec::clear).unwrap();
    assert!(!paths.files_canceled().exists());
    // Not valid: refused, and a change starts it again.
    std::fs::write(paths.files_canceled(), "offers = 3").unwrap();
    assert!(read_canceled(&paths).is_err());
    std::fs::remove_file(paths.files_canceled()).unwrap();
    change_canceled(&paths, |l| l.push(canceled_entry(Some(1), 1, 1, NOW))).unwrap();
    assert_eq!(read_canceled(&paths).unwrap().len(), 1);
}

/// A link in place of the list is refused.
#[test]
fn a_symlinked_list_of_canceled_offers_is_refused() {
    let (tmp, paths) = home();
    change_canceled(&paths, |l| l.push(canceled_entry(Some(1), 1, 1, NOW))).unwrap();
    let target = tmp.path().join("elsewhere.toml");
    std::fs::copy(paths.files_canceled(), &target).unwrap();
    std::fs::remove_file(paths.files_canceled()).unwrap();
    if !symlink_file(&target, &paths.files_canceled()) {
        return;
    }
    assert!(read_canceled(&paths).is_err());
}
