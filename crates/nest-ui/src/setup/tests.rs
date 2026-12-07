//! Detection table (plan-menubar §1.1 "Already installed"), version order,
//! and the read-only gatherers against temp files and a fake Rayfish.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use nest_testkit::fake_ray::{FakeRay, FakeStatus, Kind, Reply};

use super::*;

fn running(version: &str, active: bool, auto_update: bool) -> RayProbe {
    RayProbe::Running {
        version: version.into(),
        active,
        auto_update,
    }
}

fn safe_service() -> Option<ServiceFacts> {
    Some(ServiceFacts {
        program: Some("/usr/local/bin/ray".into()),
        safe: true,
    })
}

/// Facts of a Mac with the standalone service installed and its socket there.
fn standalone(probe: RayProbe) -> SetupFacts {
    SetupFacts {
        app_installed: false,
        service: safe_service(),
        socket: SocketFact::Root,
        probe,
        refusal: None,
        arch: Arch::Aarch64,
    }
}

#[test]
fn every_already_installed_row_has_its_state_and_action() {
    let nothing = SetupFacts {
        app_installed: false,
        service: None,
        socket: SocketFact::Missing,
        probe: RayProbe::NotRunning,
        refusal: None,
        arch: Arch::Aarch64,
    };
    let rows: Vec<(&str, SetupFacts, SetupState, Action)> = vec![
        (
            "standalone 0.5.21 running",
            standalone(running("0.5.21", true, false)),
            SetupState::Ready {
                active: true,
                auto_update: false,
                needs_operator: false,
            },
            Action::None,
        ),
        (
            "0.5.21 running, a change said not authorized",
            SetupFacts {
                refusal: Some(Refusal::NotOperator),
                ..standalone(running("0.5.21", true, false))
            },
            SetupState::Ready {
                active: true,
                auto_update: false,
                needs_operator: true,
            },
            Action::GrantAccess,
        ),
        (
            "older version",
            standalone(running("0.5.20", true, false)),
            SetupState::Outdated {
                version: "0.5.20".into(),
                auto_update: false,
            },
            Action::Update,
        ),
        (
            "daemon older than the version field",
            standalone(running("", true, false)),
            SetupState::Outdated {
                version: String::new(),
                auto_update: false,
            },
            Action::Update,
        ),
        (
            "newer version: warn, never downgrade",
            standalone(running("0.6.0", true, false)),
            SetupState::TooNew {
                version: "0.6.0".into(),
                auto_update: false,
            },
            Action::None,
        ),
        (
            "auto_update on",
            standalone(running("0.5.21", true, true)),
            SetupState::Ready {
                active: true,
                auto_update: true,
                needs_operator: false,
            },
            Action::None,
        ),
        (
            "installed, not running",
            SetupFacts {
                socket: SocketFact::Missing,
                ..standalone(RayProbe::NotRunning)
            },
            SetupState::Stopped { safe: true },
            Action::Start,
        ),
        (
            "installed, not running, program not root-safe",
            SetupFacts {
                service: Some(ServiceFacts {
                    program: Some("/usr/local/bin/ray".into()),
                    safe: false,
                }),
                ..standalone(RayProbe::NotRunning)
            },
            SetupState::Stopped { safe: false },
            Action::Update,
        ),
        (
            "standby (active == false)",
            standalone(running("0.5.21", false, false)),
            SetupState::Ready {
                active: false,
                auto_update: false,
                needs_operator: false,
            },
            Action::Connect,
        ),
        (
            "Rayfish.app present and running",
            SetupFacts {
                app_installed: true,
                service: None,
                ..standalone(running("0.5.21", true, false))
            },
            SetupState::AppMode { running: true },
            Action::None,
        ),
        (
            "Rayfish.app present, socket missing",
            SetupFacts {
                app_installed: true,
                ..nothing.clone()
            },
            SetupState::AppMode { running: false },
            Action::OpenRayfishApp,
        ),
        (
            "Rayfish.app present next to an old standalone service",
            SetupFacts {
                app_installed: true,
                ..standalone(running("0.5.10", true, false))
            },
            SetupState::AppMode { running: true },
            Action::None,
        ),
        (
            "app tunnel refused Up although no app in /Applications",
            SetupFacts {
                refusal: Some(Refusal::ManagedByApp),
                service: None,
                ..standalone(running("0.5.21", true, false))
            },
            SetupState::AppMode { running: true },
            Action::None,
        ),
        (
            "nothing installed",
            nothing.clone(),
            SetupState::NotInstalled,
            Action::Install,
        ),
        (
            "nothing installed, unsupported processor",
            SetupFacts {
                arch: Arch::Other,
                ..nothing.clone()
            },
            SetupState::Unsupported,
            Action::None,
        ),
        (
            "socket not root-owned",
            SetupFacts {
                socket: SocketFact::Untrusted,
                ..standalone(running("0.5.21", true, false))
            },
            SetupState::UntrustedSocket,
            Action::None,
        ),
        (
            "daemon there but Status failed",
            standalone(RayProbe::Failed("Rayfish status timed out".into())),
            SetupState::Unreachable("Rayfish status timed out".into()),
            Action::None,
        ),
        (
            "version text is not a version",
            standalone(running("banana", true, false)),
            SetupState::UnknownVersion {
                version: "banana".into(),
                auto_update: false,
            },
            Action::None,
        ),
    ];
    for (name, facts, state, action) in rows {
        let got = detect(&facts);
        assert_eq!(got, state, "{name}");
        assert_eq!(got.action(), action, "{name}");
    }
}

#[test]
fn rayfish_app_never_gets_an_install_or_update_offer() {
    for probe in [
        RayProbe::NotRunning,
        running("0.5.20", true, false),
        running("", true, false),
        RayProbe::Failed("x".into()),
    ] {
        for service in [None, safe_service()] {
            let facts = SetupFacts {
                app_installed: true,
                service,
                ..standalone(probe.clone())
            };
            let action = detect(&facts).action();
            assert!(
                !matches!(action, Action::Install | Action::Update | Action::Start),
                "{facts:?} -> {action:?}"
            );
        }
    }
}

#[test]
fn auto_update_warning_shows_on_every_running_state() {
    for v in ["0.5.21", "0.5.20", "0.6.0", "x"] {
        let s = detect(&standalone(running(v, true, true)));
        assert!(s.auto_update(), "{v}: {s:?}");
        let s = detect(&standalone(running(v, true, false)));
        assert!(!s.auto_update(), "{v}");
    }
}

#[test]
fn actions_map_to_privileged_modes() {
    use crate::install::Mode;
    assert_eq!(Action::Install.mode(), Some(Mode::Install));
    assert_eq!(Action::Update.mode(), Some(Mode::Update));
    assert_eq!(Action::Start.mode(), Some(Mode::Start));
    assert_eq!(Action::GrantAccess.mode(), Some(Mode::Grant));
    for a in [Action::None, Action::Connect, Action::OpenRayfishApp] {
        assert_eq!(a.mode(), None);
    }
}

#[test]
fn versions_order_like_semver() {
    use std::cmp::Ordering::*;
    for (a, want) in [
        ("0.5.21", Some(Equal)),
        ("0.5.21+build.7", Some(Equal)),
        ("0.5.20", Some(Less)),
        ("0.5.3", Some(Less)),
        ("0.4.99", Some(Less)),
        ("0.5.21-rc.1", Some(Less)),
        ("", Some(Less)),
        ("0.5.22", Some(Greater)),
        ("0.5.100", Some(Greater)),
        ("0.6.0", Some(Greater)),
        ("1.0.0", Some(Greater)),
        ("0.5", None),
        ("0.5.21.1", None),
        ("v0.5.21", None),
        ("0.5.x", None),
        ("0.5.21-", None),
        ("0..21", None),
        ("99999999999.0.0", None),
    ] {
        assert_eq!(compare_version(a, "0.5.21"), want, "{a:?}");
    }
}

// ---------------------------------------------------------------------------
// Gatherers

fn my_uid() -> u32 {
    tempfile::tempfile().unwrap().metadata().unwrap().uid()
}

fn chmod(p: &Path, mode: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Trusted uids for tests: root and this user (the test makes the files).
fn trusted_for(_dir: &Path) -> Vec<u32> {
    vec![0, my_uid()]
}

/// A temp dir whose chain passes the check (temp dir on macOS, else $HOME:
/// Linux /tmp is world-writable).
fn safe_tempdir() -> tempfile::TempDir {
    let me = my_uid();
    for c in [
        Some(std::env::temp_dir()),
        std::env::var_os("HOME").map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    {
        if let Ok(c) = c.canonicalize()
            && path_is_root_safe(&c, &[0, me])
        {
            let d = tempfile::Builder::new()
                .prefix("nw-setup-")
                .tempdir_in(c)
                .unwrap();
            chmod(d.path(), 0o755);
            return d;
        }
    }
    panic!("no temp parent with a safe directory chain");
}

/// Paths in a temp dir; plutil is a fake that prints $1-independent text.
fn paths(dir: &Path, plutil_prints: &str) -> ProbePaths {
    let plutil = dir.join("plutil");
    std::fs::write(
        &plutil,
        format!("#!/bin/sh\nprintf '%s\\n' '{plutil_prints}'\n"),
    )
    .unwrap();
    chmod(&plutil, 0o755);
    ProbePaths {
        plist: dir.join("com.rayfish.vpn.plist"),
        app: dir.join("Rayfish.app"),
        socket: dir.join("rayfish.sock"),
        plutil,
        trusted_uids: trusted_for(dir),
    }
}

#[test]
fn nothing_there_gathers_as_not_installed() {
    let d = safe_tempdir();
    let p = paths(d.path(), "unused");
    let facts = gather(&p, RayProbe::NotRunning, None);
    assert!(!facts.app_installed);
    assert_eq!(facts.service, None);
    assert_eq!(facts.socket, SocketFact::Missing);
    assert_eq!(detect(&facts), SetupState::NotInstalled);
    // Gathering wrote nothing.
    let names: Vec<_> = std::fs::read_dir(d.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["plutil"]);
}

#[test]
fn installed_service_with_a_safe_program_gathers_as_stopped_safe() {
    let d = safe_tempdir();
    let bin = d.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    chmod(&bin, 0o755);
    let ray = bin.join("ray");
    std::fs::write(&ray, "x").unwrap();
    chmod(&ray, 0o755);
    let p = paths(d.path(), &ray.to_string_lossy());
    std::fs::write(&p.plist, "<plist/>").unwrap();
    chmod(&p.plist, 0o644);

    let facts = gather(&p, RayProbe::NotRunning, None);
    assert_eq!(
        facts.service,
        Some(ServiceFacts {
            program: Some(ray.clone()),
            safe: true
        })
    );
    assert_eq!(detect(&facts).action(), Action::Start);
    // Owned by someone not trusted: not safe.
    let foreign = ProbePaths {
        trusted_uids: vec![4242],
        ..p.clone()
    };
    assert!(!service_facts(&foreign).unwrap().safe);

    // Group-writable program, its dir, or the plist: not safe → reinstall.
    for (path, mode, back) in [
        (&ray, 0o775, 0o755),
        (&bin, 0o775, 0o755),
        (&p.plist, 0o664, 0o644),
    ] {
        chmod(path, mode);
        let facts = gather(&p, RayProbe::NotRunning, None);
        assert!(!facts.service.as_ref().unwrap().safe, "{path:?}");
        assert_eq!(detect(&facts).action(), Action::Update, "{path:?}");
        chmod(path, back);
    }
}

#[test]
fn symlinked_or_relative_or_unreadable_program_is_not_safe() {
    let d = safe_tempdir();
    let ray = d.path().join("ray");
    std::fs::write(&ray, "x").unwrap();
    chmod(&ray, 0o755);
    let link = d.path().join("ray-link");
    std::os::unix::fs::symlink(&ray, &link).unwrap();
    let dotdot = format!(
        "{}/../{}/ray",
        d.path().display(),
        d.path().file_name().unwrap().to_string_lossy()
    );
    for prog in [link.to_string_lossy().into_owned(), "ray".into(), dotdot] {
        let p = paths(d.path(), &prog);
        std::fs::write(&p.plist, "<plist/>").unwrap();
        chmod(&p.plist, 0o644);
        assert!(!service_facts(&p).unwrap().safe, "{prog}");
    }
    // plutil failing: program unknown, not safe.
    let mut p = paths(d.path(), "");
    p.plutil = PathBuf::from("/nonexistent/plutil");
    std::fs::write(&p.plist, "<plist/>").unwrap();
    assert_eq!(
        service_facts(&p),
        Some(ServiceFacts {
            program: None,
            safe: false
        })
    );
}

#[test]
fn app_and_socket_facts() {
    let d = safe_tempdir();
    let p = paths(d.path(), "x");
    std::fs::create_dir(&p.app).unwrap();
    let _l = std::os::unix::net::UnixListener::bind(&p.socket).unwrap();
    let facts = gather(&p, running("0.5.21", true, false), None);
    assert!(facts.app_installed);
    assert_eq!(facts.socket, SocketFact::Root); // owned by a trusted uid (test)
    assert_eq!(socket_fact(&p.socket, &[4242]), SocketFact::Untrusted);
    // A regular file or a symlink at the socket path is untrusted.
    let f = d.path().join("file.sock");
    std::fs::write(&f, "").unwrap();
    assert_eq!(socket_fact(&f, &p.trusted_uids), SocketFact::Untrusted);
    let l = d.path().join("link.sock");
    std::os::unix::fs::symlink(&p.socket, &l).unwrap();
    assert_eq!(socket_fact(&l, &p.trusted_uids), SocketFact::Untrusted);
}

#[test]
fn system_paths_are_the_real_ones() {
    let p = ProbePaths::system();
    assert_eq!(
        p.plist,
        Path::new("/Library/LaunchDaemons/com.rayfish.vpn.plist")
    );
    assert_eq!(p.app, Path::new("/Applications/Rayfish.app"));
    assert_eq!(p.plutil, Path::new("/usr/bin/plutil"));
    assert_eq!(p.trusted_uids, [0]);
}

#[test]
fn refusals_come_from_typed_errors() {
    assert_eq!(
        Refusal::of(&NestError::RayPermission { hint: "x".into() }),
        Some(Refusal::NotOperator)
    );
    assert_eq!(
        Refusal::of(&NestError::RayManagedByApp),
        Some(Refusal::ManagedByApp)
    );
    assert_eq!(
        Refusal::of(&NestError::Ray {
            message: "x".into()
        }),
        None
    );
}

// ---------------------------------------------------------------------------
// Status probe against the fake daemon

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn probe_reads_version_and_standby_from_status() {
    let ray = FakeRay::start();
    let mut status = FakeStatus::new(1);
    status.daemon_version = "0.5.20".into();
    status.active = false;
    ray.on(Kind::status(), Reply::status(status));
    let client = RayClient::new(ray.socket());
    assert_eq!(
        rt().block_on(probe(&client)),
        running("0.5.20", false, false)
    );
}

#[test]
fn probe_no_daemon_is_not_running_and_errors_are_failed() {
    let d = safe_tempdir();
    let client = RayClient::new(d.path().join("none.sock"));
    assert_eq!(rt().block_on(probe(&client)), RayProbe::NotRunning);

    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::hang());
    let client = RayClient::new(ray.socket()).with_timeout(std::time::Duration::from_millis(200));
    assert!(matches!(rt().block_on(probe(&client)), RayProbe::Failed(_)));
}
