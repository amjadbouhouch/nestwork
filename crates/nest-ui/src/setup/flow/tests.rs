//! The setup flow (S-M6): screens for every detection, the admin-prompt
//! rules, the network and engine steps, and the invite code input.

use std::time::Duration;

use nest_core::ray::RayClient;
use nest_core::ray::mutate::SocketOwner;

use crate::setup::ProbePaths;
use nest_testkit::fake_ray::{
    Auth, FakeRay, FakeStatus, Kind, RayMessage, RayRole, Reply, invite_code, network,
};

use super::*;

fn ready(active: bool) -> SetupState {
    SetupState::Ready {
        active,
        auto_update: false,
        needs_operator: false,
    }
}

fn flow(entry: Entry, state: SetupState, on_network: bool) -> Flow {
    let mut f = Flow::new(entry);
    f.detected(state, on_network);
    f
}

fn step(f: &Flow) -> &'static str {
    match f.screen() {
        Screen::Checking => "checking",
        Screen::Rayfish { mode, .. } => mode,
        Screen::RayfishApp { .. } => "app",
        Screen::Blocked { .. } => "blocked",
        Screen::Network {
            pick: Pick::Create, ..
        } => "network:create",
        Screen::Network {
            pick: Pick::Join, ..
        } => "network:join",
        Screen::Engine { failed: false } => "engine",
        Screen::Engine { failed: true } => "engine:failed",
        Screen::Done { .. } => "done",
    }
}

// -- detect → first screen ----------------------------------------------------

/// Every detection state, both windows, on a network or not.
#[test]
fn first_screen_table() {
    let s = |v: &str| v.to_owned();
    let table: Vec<(SetupState, bool, Entry, &str)> = vec![
        (SetupState::NotInstalled, false, Entry::Setup, "install"),
        (SetupState::NotInstalled, false, Entry::Join, "install"),
        (
            SetupState::Outdated {
                version: s("0.5.3"),
                auto_update: false,
            },
            true,
            Entry::Setup,
            "update",
        ),
        (
            SetupState::Stopped { safe: true },
            false,
            Entry::Setup,
            "start",
        ),
        // An unsafe service is reinstalled, never started.
        (
            SetupState::Stopped { safe: false },
            false,
            Entry::Setup,
            "update",
        ),
        (
            SetupState::Ready {
                active: true,
                auto_update: false,
                needs_operator: true,
            },
            false,
            Entry::Join,
            "grant",
        ),
        (
            SetupState::AppMode { running: true },
            false,
            Entry::Setup,
            "app",
        ),
        (
            SetupState::AppMode { running: false },
            true,
            Entry::Join,
            "app",
        ),
        (
            SetupState::TooNew {
                version: s("0.6.0"),
                auto_update: false,
            },
            false,
            Entry::Setup,
            "blocked",
        ),
        (
            SetupState::UnknownVersion {
                version: s("x"),
                auto_update: false,
            },
            false,
            Entry::Setup,
            "blocked",
        ),
        (SetupState::UntrustedSocket, false, Entry::Setup, "blocked"),
        (
            SetupState::Unreachable(s("timed out")),
            false,
            Entry::Setup,
            "blocked",
        ),
        (SetupState::Unsupported, false, Entry::Setup, "blocked"),
        // Ready: the network step unless Setup finds this Mac on a network.
        (ready(true), false, Entry::Setup, "network:create"),
        (ready(true), true, Entry::Setup, "engine"),
        (ready(true), false, Entry::Join, "network:join"),
        (ready(true), true, Entry::Join, "network:join"),
        // Standby does not stop setup.
        (ready(false), false, Entry::Setup, "network:create"),
    ];
    for (state, on_network, entry, want) in table {
        let f = flow(entry, state.clone(), on_network);
        assert_eq!(
            step(&f),
            want,
            "{state:?} on_network={on_network} {entry:?}"
        );
    }
    assert_eq!(step(&Flow::new(Entry::Setup)), "checking");
}

#[test]
fn app_mode_offers_open_rayfish_only() {
    let f = flow(Entry::Setup, SetupState::AppMode { running: true }, false);
    assert_eq!(f.privileged_mode(), None, "never installs next to the app");
    assert_eq!(f.next_task(), None);
    let v = f.view();
    assert!(matches!(v.screen, Screen::RayfishApp { running: true, .. }));
    assert_eq!(v.warning, None);
}

#[test]
fn blocked_texts_are_clean_lines() {
    let f = flow(
        Entry::Setup,
        SetupState::TooNew {
            version: "9.9.9\u{202E}\n".into(),
            auto_update: true,
        },
        false,
    );
    let Screen::Blocked { text } = f.screen() else {
        panic!()
    };
    assert!(text.starts_with("Rayfish 9.9.9?? is newer"), "{text}");
    assert!(!text.contains('\n'));
    assert_eq!(f.privileged_mode(), None);
    assert!(f.view().warning.unwrap().contains("updates itself"));
}

#[test]
fn rayfish_step_texts() {
    let f = flow(
        Entry::Setup,
        SetupState::Outdated {
            version: "0.5.3".into(),
            auto_update: false,
        },
        false,
    );
    match f.screen() {
        Screen::Rayfish {
            mode,
            title,
            text,
            button,
        } => {
            assert_eq!(
                (mode, title, button),
                ("update", "Update Rayfish", Some("Update Rayfish…"))
            );
            assert!(text.starts_with("Rayfish 0.5.3 is installed; this Nestwork needs 0.5.21."));
        }
        other => panic!("{other:?}"),
    }
    let f = flow(Entry::Setup, SetupState::Stopped { safe: false }, false);
    assert!(matches!(
        f.screen(),
        Screen::Rayfish {
            title: "Reinstall Rayfish",
            ..
        }
    ));
}

// -- the admin prompt -----------------------------------------------------------

#[test]
fn privileged_mode_only_on_a_rayfish_step_and_never_while_busy() {
    let mut f = flow(Entry::Setup, SetupState::NotInstalled, false);
    assert_eq!(f.privileged_mode(), Some(Mode::Install));
    assert!(f.begin(Busy::Rayfish(Mode::Install)));
    assert_eq!(f.privileged_mode(), None, "one prompt at a time");
    assert!(
        !f.begin(Busy::Rayfish(Mode::Install)),
        "second click ignored"
    );
    f.end();
    assert_eq!(f.privileged_mode(), Some(Mode::Install));

    for state in [ready(true), SetupState::UntrustedSocket] {
        assert_eq!(flow(Entry::Setup, state, false).privileged_mode(), None);
    }
    assert_eq!(
        flow(Entry::Setup, SetupState::Stopped { safe: true }, false).privileged_mode(),
        Some(Mode::Start)
    );
}

#[test]
fn cancelled_prompt_says_nothing_changed_and_allows_retry() {
    let mut f = flow(Entry::Setup, SetupState::NotInstalled, false);
    f.privileged_done(Mode::Install, &Err(InstallError::Cancelled));
    let v = f.view();
    assert_eq!(
        v.message,
        Some(Line {
            error: true,
            text: "Nothing was changed.".into()
        })
    );
    assert!(matches!(
        v.screen,
        Screen::Rayfish {
            button: Some("Install Rayfish…"),
            ..
        }
    ));
    assert_eq!(f.privileged_mode(), Some(Mode::Install));
}

/// After a timeout the script may still run: the page offers only "Check
/// again", which detects; the prompt is offered again only after that.
#[test]
fn timeout_offers_check_again_not_a_second_prompt() {
    let mut f = flow(Entry::Setup, SetupState::NotInstalled, false);
    f.privileged_done(
        Mode::Install,
        &Err(InstallError::Timeout {
            after: Duration::from_secs(360),
        }),
    );
    let v = f.view();
    assert!(matches!(v.screen, Screen::Rayfish { button: None, .. }));
    let msg = v.message.unwrap();
    assert!(
        msg.error && msg.text.contains("may still be running"),
        "{msg:?}"
    );
    assert_eq!(f.privileged_mode(), None);

    // Check again: still not installed → the button is back.
    f.detected(SetupState::NotInstalled, false);
    assert_eq!(f.privileged_mode(), Some(Mode::Install));
    // Or it finished meanwhile → next step.
    f.privileged_done(
        Mode::Install,
        &Err(InstallError::Timeout {
            after: Duration::from_secs(360),
        }),
    );
    f.detected(ready(true), false);
    assert_eq!(step(&f), "network:create");
}

#[test]
fn failed_prompt_shows_its_reason() {
    let mut f = flow(Entry::Setup, SetupState::NotInstalled, false);
    f.privileged_done(Mode::Install, &Err(InstallError::HashMismatch));
    let msg = f.view().message.unwrap();
    assert!(msg.error);
    assert!(msg.text.contains("did not match"), "{msg:?}");
}

#[test]
fn successful_prompt_then_detection_moves_on() {
    let mut f = flow(Entry::Setup, SetupState::NotInstalled, false);
    f.privileged_done(Mode::Install, &Ok(String::new()));
    f.detected(ready(true), false);
    assert_eq!(step(&f), "network:create");
    assert_eq!(f.view().message.unwrap().text, "Rayfish is installed.");
}

// -- network step -----------------------------------------------------------------

/// Not operator → the Grant step, not a generic error; after the grant the
/// next detection (with the refusal cleared) is back on the network step.
#[test]
fn not_operator_refusal_leads_to_grant() {
    let mut f = flow(Entry::Join, ready(true), false);
    f.network_done(Err(StepError::Refused(Refusal::NotOperator)));
    assert_eq!(step(&f), "grant");
    assert_eq!(f.privileged_mode(), Some(Mode::Grant));
    assert_eq!(f.refusal(), Some(Refusal::NotOperator));
    assert!(!f.view().message.unwrap().error);

    f.privileged_done(Mode::Grant, &Ok(String::new()));
    assert_eq!(f.refusal(), None);
    f.detected(ready(true), false);
    assert_eq!(step(&f), "network:join");
}

#[test]
fn app_refusal_switches_to_app_screen() {
    let mut f = flow(Entry::Setup, ready(true), false);
    f.network_done(Err(StepError::Refused(Refusal::ManagedByApp)));
    assert_eq!(step(&f), "app");
}

#[test]
fn failed_network_step_stays_with_one_error_line() {
    let mut f = flow(Entry::Setup, ready(true), false);
    f.network_done(Err(StepError::Failed(
        "Rayfish: already\nin network".into(),
    )));
    assert_eq!(step(&f), "network:create");
    assert_eq!(
        f.view().message,
        Some(Line {
            error: true,
            text: "Rayfish: already?in network".into()
        })
    );
}

/// Network done → engine step (a task, no click) → done; a failed engine
/// step offers "Try again".
#[test]
fn engine_step_after_network_then_done() {
    let mut f = flow(Entry::Setup, ready(true), false);
    assert_eq!(f.next_task(), None, "nothing runs before the network step");
    f.network_done(Ok(NetworkDone::Created {
        name: "home".into(),
        my_ipv6: "fd00::1".into(),
    }));
    assert_eq!(step(&f), "engine");
    assert_eq!(f.next_task(), Some(Task::InstallEngine));
    assert!(f.begin(Busy::Engine));
    assert_eq!(f.next_task(), None, "not twice");
    f.engine_done(Err("launchctl bootstrap failed (exit 5)".into()));
    f.end();
    assert_eq!(step(&f), "engine:failed");
    assert_eq!(f.next_task(), None, "a failure waits for a click");
    assert!(
        f.view()
            .message
            .unwrap()
            .text
            .contains("could not be started: launchctl")
    );

    assert!(f.retry_engine());
    assert_eq!(f.next_task(), Some(Task::InstallEngine));
    f.engine_done(Ok(()));
    let Screen::Done { text } = f.screen() else {
        panic!("{:?}", f.screen())
    };
    assert!(
        text.starts_with("Created the network \u{201C}home\u{201D}"),
        "{text}"
    );
    assert!(!f.retry_engine(), "nothing to retry");
}

#[test]
fn done_texts() {
    let done = |network: Option<NetworkDone>, active: bool| {
        let mut f = flow(Entry::Join, ready(active), true);
        if let Some(n) = network {
            f.network_done(Ok(n));
        } else {
            f.entry = Entry::Setup;
        }
        f.engine_done(Ok(()));
        match f.screen() {
            Screen::Done { text } => text,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(
        done(Some(NetworkDone::Queued), true),
        "Waiting for a coordinator to admit this Mac. The menu shows the network once it does."
    );
    assert!(
        done(
            Some(NetworkDone::Joined {
                network: "home".into(),
                my_ipv6: "fd00::2".into()
            }),
            true
        )
        .starts_with("Joined \u{201C}home\u{201D}. This Mac's address there is fd00::2.")
    );
    assert_eq!(done(None, true), "Nestwork is set up and running.");
    assert!(done(None, false).contains("standby"));
}

// -- menu rows ----------------------------------------------------------------------

#[test]
fn menu_rows_open_the_right_step() {
    assert_eq!(
        menu_target(OpenKind::SetupRayfish),
        MenuTarget::Window(Entry::Setup)
    );
    assert_eq!(
        menu_target(OpenKind::StartRayfish),
        MenuTarget::Window(Entry::Setup)
    );
    assert_eq!(
        menu_target(OpenKind::UpdateRayfish),
        MenuTarget::Window(Entry::Setup)
    );
    assert_eq!(
        menu_target(OpenKind::JoinNetwork),
        MenuTarget::Window(Entry::Join)
    );
    assert_eq!(
        menu_target(OpenKind::OpenRayfishApp),
        MenuTarget::OpenRayfishApp
    );
    assert_eq!(
        menu_target(OpenKind::RestartEngine),
        MenuTarget::RestartEngine
    );
    assert_eq!(menu_target(OpenKind::AddDevice), MenuTarget::Other);
    assert_eq!(menu_target(OpenKind::Approvals), MenuTarget::Other);

    // Each window's step once detection says Rayfish needs it.
    let start = flow(Entry::Setup, SetupState::Stopped { safe: true }, false);
    assert_eq!(step(&start), "start");
    let update = flow(
        Entry::Setup,
        SetupState::Outdated {
            version: String::new(),
            auto_update: false,
        },
        true,
    );
    assert_eq!(step(&update), "update");
}

#[test]
fn probe_paths_trust_what_the_admin_trusts() {
    let p = probe_paths(std::path::Path::new("/tmp/x.sock"), SocketOwner::Root, 501);
    assert_eq!(p.socket, std::path::Path::new("/tmp/x.sock"));
    assert_eq!(p.trusted_uids, [0]);
    let p = probe_paths(
        std::path::Path::new("/tmp/x.sock"),
        SocketOwner::CurrentUser,
        501,
    );
    assert_eq!(p.trusted_uids, [0, 501]);
    assert_eq!(p.plist, ProbePaths::system().plist);
}

#[test]
fn window_labels() {
    assert_eq!(Entry::of_label("setup"), Some(Entry::Setup));
    assert_eq!(Entry::of_label("join"), Some(Entry::Join));
    for other in ["invite", "approvals", "main", "", "Setup", "setup "] {
        assert_eq!(Entry::of_label(other), None, "{other:?}");
    }
}

// -- inputs ---------------------------------------------------------------------------

#[test]
fn text_args_are_capped_and_have_no_control_characters() {
    assert_eq!(
        check_text_arg("network name", "home", MAX_NAME_INPUT),
        Ok(())
    );
    let long = "a".repeat(MAX_NAME_INPUT + 1);
    let e = check_text_arg("network name", &long, MAX_NAME_INPUT).unwrap_err();
    assert_eq!(e, "The network name is too long.");
    for bad in ["ho\nme", "ho\u{0}me", "ho\u{202E}me", "ho\u{200B}me"] {
        let e = check_text_arg("network name", bad, MAX_NAME_INPUT).unwrap_err();
        assert_eq!(e, "The network name contains control characters.");
    }
}

#[test]
fn code_with_spaces_and_newlines_is_accepted() {
    let code = invite_code(7, 8, 9);
    let (a, b) = code.split_at(20);
    for raw in [
        format!("  {code}\n"),
        format!("{code}\r\n"),
        format!("\t{a} {b}"),
        format!("{a}\n{b}\n"),
    ] {
        let parsed = code_from_input(&raw).expect("whitespace is removed");
        assert_eq!(parsed.len(), code.len());
    }
}

#[test]
fn bad_codes_fail_locally_without_quoting_the_code() {
    let code = invite_code(7, 8, 9);
    // Change one character to another base58 one: checksum fails.
    let mut wrong: Vec<char> = code.chars().collect();
    let i = wrong.len() / 2;
    wrong[i] = if wrong[i] == '2' { '3' } else { '2' };
    let wrong: String = wrong.into_iter().collect();
    let cases = [
        (wrong.clone(), "checksum"),
        (format!("{code}{code}"), "too long"),
        ("x".repeat(MAX_CODE_INPUT + 1), "too long"),
        (format!("{code}\u{0}"), "unexpected characters"),
        ("0OIl".repeat(10), ""),
        (String::new(), "empty"),
    ];
    for (raw, want) in cases {
        let e = code_from_input(&raw).unwrap_err();
        let text = e.to_string();
        assert!(text.contains(want), "{raw:?}: {text}");
        if raw.len() >= 12 {
            assert!(!text.contains(&raw[..12]), "code quoted: {text}");
        }
        assert!(!text.contains(&code[..12]), "code quoted: {text}");
    }
}

// -- create / join against a fake Rayfish ---------------------------------------------

fn admin(ray: &FakeRay) -> RayAdmin {
    RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser)
}

fn fake() -> FakeRay {
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(FakeStatus::new(1).network(network("home", RayRole::Coordinator, vec![]))),
    );
    ray
}

fn join_kind() -> Kind {
    Kind::of(&RayMessage::Join {
        network_key: String::new(),
        name: None,
        hostname: None,
        transport: None,
        invite: None,
        coordinator: None,
        auto_accept_firewall: false,
        auto_accept_files: false,
    })
}

#[tokio::test]
async fn join_bad_code_sends_nothing() {
    let ray = fake();
    let code = invite_code(7, 8, 9);
    for raw in [format!("{code}x"), "y".repeat(MAX_CODE_INPUT + 1)] {
        match join(&admin(&ray), &raw).await {
            Err(StepError::Failed(msg)) => {
                assert!(msg.starts_with("invalid invite code"), "{msg}");
                assert!(!msg.contains(&code[..12]));
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(ray.take_requests().is_empty(), "nothing reached Rayfish");
}

#[tokio::test]
async fn join_outcomes() {
    let ray = fake();
    let code = format!(" {}\n", invite_code(7, 8, 9));
    // rf:src/daemon/mesh/create_join.rs:444 (queued for approval)
    ray.once(
        join_kind(),
        Reply::ok(
            "join request sent - waiting for coordinator approval (run `ray status` to check)",
        ),
    );
    assert_eq!(join(&admin(&ray), &code).await, Ok(NetworkDone::Queued));
    ray.once(
        join_kind(),
        Reply::joined("work", "fd00:2::5".parse().unwrap()),
    );
    assert_eq!(
        join(&admin(&ray), &code).await,
        Ok(NetworkDone::Joined {
            network: "work".into(),
            my_ipv6: "fd00:2::5".into()
        })
    );
    // Already a member: Rayfish's text, passed through cleaned
    // (rf:src/daemon/mesh/create_join.rs:596-599).
    ray.once(
        join_kind(),
        Reply::error("already in this network as 'home'"),
    );
    assert_eq!(
        join(&admin(&ray), &code).await,
        Err(StepError::Failed(
            "Rayfish: already in this network as 'home'".into()
        ))
    );
    assert_eq!(ray.request_kinds(), ["Join", "Join", "Join"]);
}

#[tokio::test]
async fn join_not_operator_is_a_refusal() {
    let ray = fake();
    ray.set_auth(Auth::NotOperator);
    assert_eq!(
        join(&admin(&ray), &invite_code(7, 8, 9)).await,
        Err(StepError::Refused(Refusal::NotOperator))
    );
}

#[tokio::test]
async fn join_timeout_is_an_error_line() {
    let ray = fake();
    ray.once(join_kind(), Reply::hang());
    let admin = admin(&ray).with_join_timeout(Duration::from_millis(200));
    match join(&admin, &invite_code(7, 8, 9)).await {
        Err(StepError::Failed(msg)) => assert!(msg.contains("timed out"), "{msg}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn create_checks_and_rayfish_errors() {
    let ray = fake();
    for bad in ["", "Home", "any", "-x", &"a".repeat(64)] {
        assert!(
            matches!(create(&admin(&ray), bad).await, Err(StepError::Failed(_))),
            "{bad:?}"
        );
    }
    assert!(ray.take_requests().is_empty(), "local checks sent nothing");
    // Name in use: Rayfish's own error (rf:src/daemon/network_registry.rs:1371-1383).
    assert_eq!(
        create(&admin(&ray), "home").await,
        Err(StepError::Failed(
            "Rayfish: network 'home' already active".into()
        ))
    );
    assert!(matches!(
        create(&admin(&ray), "lab").await,
        Ok(NetworkDone::Created { name, .. }) if name == "lab"
    ));
    assert_eq!(ray.created_networks(), ["lab"]);
}

#[tokio::test]
async fn read_reports_version_and_networks() {
    let ray = fake();
    let r = read(&RayClient::new(ray.socket())).await;
    assert!(r.on_network);
    assert!(matches!(r.probe, RayProbe::Running { .. }));
    let gone = read(&RayClient::new("/nonexistent/ray.sock")).await;
    assert_eq!(gone.probe, RayProbe::NotRunning);
    assert!(!gone.on_network);
}
