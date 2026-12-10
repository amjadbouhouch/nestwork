//! Unit tests of `ray::receive` (F-2): the decisions, the settings file,
//! the marks.

use super::*;
use crate::ray::transfer::{FilePeer, IncomingFile, Transfer};

const GIB: u64 = 1024 * 1024 * 1024;

fn folder() -> PathBuf {
    std::env::temp_dir().join("nest-f2-downloads")
}

fn peer() -> FilePeer {
    FilePeer {
        id: "0123456789".into(),
        key: None,
        name: Some("desktop".into()),
    }
}

fn offer(id: u64, size: u64) -> IncomingFile {
    IncomingFile {
        id,
        from: peer(),
        name: format!("f{id}.bin"),
        size,
        own_device: false,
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

fn ids(plan: &Plan) -> Vec<u64> {
    plan.accept.iter().map(|j| j.id).collect()
}

fn saved(file: PathBuf) -> std::result::Result<Accepted, String> {
    Ok(Accepted::Saved {
        path: Some(file.to_string_lossy().into_owned()),
        message: "saved".into(),
        file: Some(file),
    })
}

#[test]
fn approval_off_accepts_an_offer_into_downloads() {
    let mut s = state();
    let q = queues(vec![offer(1, 10)], Vec::new());
    assert!(s.wants_to_accept(&q));
    let plan = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
    assert_eq!(ids(&plan), [1]);
    assert_eq!(plan.accept[0].from, "desktop");
    assert_eq!(s.view(0).notes, []);
}

#[test]
fn two_offers_at_once_and_a_third_waits_for_a_slot() {
    let mut s = state();
    let q = queues(vec![offer(3, 1), offer(1, 1), offer(2, 1)], Vec::new());
    let plan = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
    assert_eq!(ids(&plan), [1, 2], "oldest first, two at once");
    // Both still running: nothing new.
    let plan = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
    assert!(plan.accept.is_empty());
    // One ends: the third gets the slot.
    let job = AcceptJob {
        id: 1,
        name: "f1.bin".into(),
        from: "desktop".into(),
    };
    s.accept_finished(&job, saved(folder().join("f1.bin")), 5);
    let q = queues(vec![offer(3, 1), offer(2, 1)], Vec::new());
    let plan = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
    assert_eq!(ids(&plan), [3]);
}

#[test]
fn receives_moving_in_rayfish_take_slots_too() {
    let mut s = state();
    // A receive Rayfish runs (a manual accept, or one of ours past its
    // wait) holds a slot.
    let moving = incoming(50, TransferState::Transferring, None);
    let q = queues(vec![offer(1, 1), offer(2, 1)], vec![moving]);
    let plan = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
    assert_eq!(ids(&plan), [1]);
}

#[test]
fn free_space_below_the_margin_waits_with_a_reason_and_is_checked_again() {
    let mut s = state();
    let q = queues(vec![offer(1, 3 * GIB), offer(2, GIB / 2)], Vec::new());
    // 4 GiB free: the 3 GiB file would leave 1 GiB (< 2 GiB); the small one
    // leaves 3.5 GiB.
    let plan = s.plan(&q, Rayfish::Active, Some(Ok(4 * GIB)), FREE_SPACE_MARGIN, 2);
    assert_eq!(ids(&plan), [2]);
    assert_eq!(s.view(0).note(1), Some(NOT_ENOUGH_SPACE));
    // Not counted as tried: with space it goes.
    let plan = s.plan(
        &q,
        Rayfish::Active,
        Some(Ok(10 * GIB)),
        FREE_SPACE_MARGIN,
        2,
    );
    assert_eq!(ids(&plan), [1]);
    assert_eq!(s.view(0).note(1), None);
}

#[test]
fn sizes_add_up_within_one_check() {
    let mut s = state();
    let q = queues(vec![offer(1, GIB), offer(2, GIB)], Vec::new());
    // 3.5 GiB free: the first leaves 2.5, the second would leave 1.5.
    let plan = s.plan(
        &q,
        Rayfish::Active,
        Some(Ok(3 * GIB + GIB / 2)),
        FREE_SPACE_MARGIN,
        2,
    );
    assert_eq!(ids(&plan), [1]);
    assert_eq!(s.view(0).note(2), Some(NOT_ENOUGH_SPACE));
}

#[test]
fn unreadable_free_space_accepts_nothing_and_says_why() {
    let mut s = state();
    let q = queues(vec![offer(1, 1)], Vec::new());
    let plan = s.plan(
        &q,
        Rayfish::Active,
        Some(Err("denied".into())),
        FREE_SPACE_MARGIN,
        2,
    );
    assert!(plan.accept.is_empty());
    assert!(s.view(0).note(1).unwrap().contains("free space"));
}

#[test]
fn a_failed_accept_is_left_waiting_and_not_retried() {
    let mut s = state();
    let q = queues(vec![offer(1, 1)], Vec::new());
    let plan = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
    s.accept_finished(&plan.accept[0], Err("Rayfish: boom\u{1b}".into()), 1);
    let note = s.view(0).note(1).unwrap().to_owned();
    assert_eq!(note, "Nestwork could not accept it: Rayfish: boom?");
    for _ in 0..5 {
        let plan = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
        assert!(plan.accept.is_empty(), "tried once per run");
    }
    assert!(!s.wants_to_accept(&q));
    // The reason stays while the offer waits, goes with it.
    assert_eq!(s.view(0).note(1), Some(note.as_str()));
    s.plan(
        &queues(Vec::new(), Vec::new()),
        Rayfish::NotAsked,
        None,
        0,
        2,
    );
    assert_eq!(s.view(0).notes, []);
}

#[test]
fn a_new_run_tries_waiting_offers_once_again() {
    let q = queues(vec![offer(1, 1)], Vec::new());
    let mut first = state();
    let plan = first.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
    first.accept_finished(&plan.accept[0], Err("x".into()), 1);
    // The engine restarts: a fresh state.
    let mut second = state();
    let plan = second.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
    assert_eq!(ids(&plan), [1]);
    let plan = second.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
    assert!(plan.accept.is_empty());
}

#[test]
fn approval_on_accepts_nothing_and_off_accepts_the_waiting_ones() {
    let mut s = ReceiveState::new(Some(folder()));
    s.set_settings(SettingsReading::Read(FilesSettings {
        require_approval: true,
    }));
    let q = queues(vec![offer(1, 1), offer(2, 1)], Vec::new());
    assert!(!s.wants_to_accept(&q));
    let plan = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
    assert!(plan.accept.is_empty());
    assert!(s.view(0).require_approval);
    s.set_settings(SettingsReading::Read(FilesSettings::default()));
    let plan = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
    assert_eq!(ids(&plan), [1, 2]);
}

#[test]
fn before_the_settings_are_read_nothing_is_accepted() {
    let mut s = ReceiveState::new(Some(folder()));
    let q = queues(vec![offer(1, 1)], Vec::new());
    assert!(!s.wants_to_accept(&q));
    assert!(
        s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2)
            .accept
            .is_empty()
    );
}

#[test]
fn standby_or_unknown_status_accepts_nothing() {
    let q = queues(vec![offer(1, 1)], Vec::new());
    for (rayfish, why) in [
        (Rayfish::Standby, "Rayfish is on standby"),
        (Rayfish::Unknown, "Nestwork cannot read Rayfish's status"),
    ] {
        let mut s = state();
        let plan = s.plan(&q, rayfish, None, FREE_SPACE_MARGIN, 2);
        assert!(plan.accept.is_empty());
        assert_eq!(s.view(0).paused.as_deref(), Some(why));
        // Not counted as tried: once connected it goes.
        let plan = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
        assert_eq!(ids(&plan), [1]);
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
    s.plan(
        &queues(Vec::new(), Vec::new()),
        Rayfish::NotAsked,
        None,
        0,
        2,
    );
    assert_eq!(s.view(0).paused, None);
    assert!(s.rayfish_down(), "a new outage logs again");
}

#[test]
fn no_home_folder_accepts_nothing() {
    let mut s = ReceiveState::new(None);
    s.set_settings(SettingsReading::Read(FilesSettings::default()));
    let q = queues(vec![offer(1, 1)], Vec::new());
    assert!(!s.wants_to_accept(&q));
    let plan = s.plan(&q, Rayfish::Active, plenty(), FREE_SPACE_MARGIN, 2);
    assert!(plan.accept.is_empty());
    assert!(s.view(0).paused.unwrap().contains("home folder"));
}

#[test]
fn saved_files_in_downloads_are_marked_and_listed_once() {
    let mut s = state();
    let inside = folder().join("x.bin");
    let elsewhere = std::env::temp_dir().join("other").join("y.bin");
    let mut out = incoming(9, TransferState::Done, Some(folder().join("z.bin")));
    out.outgoing = true;
    let q = queues(
        Vec::new(),
        vec![
            incoming(7, TransferState::Done, Some(inside.clone())),
            incoming(8, TransferState::Done, Some(elsewhere)),
            incoming(10, TransferState::Transferring, None),
            out,
        ],
    );
    let plan = s.plan(&q, Rayfish::NotAsked, None, 0, 2);
    assert_eq!(
        plan.mark.iter().map(|m| &m.file).collect::<Vec<_>>(),
        [&inside],
        "only received, done, inside the folder Nestwork names"
    );
    let plan = s.plan(&q, Rayfish::NotAsked, None, 0, 2);
    assert!(plan.mark.is_empty(), "once");
    // An auto-accept's saved file is not marked twice either.
    let mut s = state();
    let job = AcceptJob {
        id: 1,
        name: "x.bin".into(),
        from: "desktop".into(),
    };
    s.accept_finished(&job, saved(inside.clone()), 100);
    assert!(s.plan(&q, Rayfish::NotAsked, None, 0, 2).mark.is_empty());
    let v = s.view(100 + 10);
    assert_eq!(v.recent.len(), 1);
    assert_eq!(v.recent[0].name, "x.bin");
    assert_eq!(v.recent[0].path, inside.to_string_lossy());
    assert!(v.recent[0].fresh);
    assert!(!s.view(100 + FRESH_FOR.as_secs()).recent[0].fresh);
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
        );
    }
    let v = s.view(1);
    assert_eq!(v.recent.len(), MAX_RECENT);
    assert_eq!(v.recent[0].name, format!("f{}?", MAX_RECENT + 4));
    assert!(v.recent[0].seq > v.recent[1].seq);
    // A very long path is listed without the exact path.
    let long = folder().join("y".repeat(MAX_KEPT_PATH_BYTES));
    s.received(&long, "y", "d", 1);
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
        }],
    }
    .cleaned();
    assert_eq!(v.settings_error.as_deref(), Some("bad?file"));
    assert_eq!(v.folder, "/d?");
    assert_eq!(v.notes[0].reason, "x?");
    assert_eq!(v.recent[0].name, "a?");
    assert_eq!(v.recent[0].path, "");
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

#[cfg(unix)]
#[test]
fn a_symlinked_settings_file_is_refused() {
    let (tmp, paths) = home();
    FilesSettings::default().save(&paths).unwrap();
    let target = tmp.path().join("elsewhere.toml");
    std::fs::write(&target, "require_approval = false\n").unwrap();
    std::fs::remove_file(paths.files_settings()).unwrap();
    std::os::unix::fs::symlink(&target, paths.files_settings()).unwrap();
    assert!(matches!(
        FilesSettings::read(&paths),
        SettingsReading::Refused(_)
    ));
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

#[cfg(unix)]
#[test]
fn marking_refuses_a_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("t");
    std::fs::write(&target, b"x").unwrap();
    let link = dir.path().join("l");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(mark_downloaded(&link).is_err());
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
