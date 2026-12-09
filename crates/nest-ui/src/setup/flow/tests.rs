//! The setup flow (S-M6): screens for every detection, the admin-prompt
//! rules, the network and engine steps, and the invite code input.

use std::time::Duration;

use nest_core::ray::RayClient;
use nest_core::ray::mutate::SocketOwner;

use crate::setup::ProbePaths;
use nest_testkit::fake_ray::{
    Auth, Direction, FakeRay, FakeRule, FakeStatus, FwAction, Kind, NOT_OPERATOR_MESSAGE, Protocol,
    RayMessage, RayRole, Reply, invite_code, kind_name, network,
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
        (SetupState::NotInstalled, false, Entry::AddDevice, "install"),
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
            Entry::AddDevice,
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
            Entry::AddDevice,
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
        (ready(true), false, Entry::AddDevice, "network:join"),
        (ready(true), true, Entry::AddDevice, "network:join"),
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
    let mut f = flow(Entry::AddDevice, ready(true), false);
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
        opened: OPENED,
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

/// Opened from closed: nothing let the machines in before.
const OPENED: OpenStep = OpenStep::Opened {
    was_open: false,
    replaced_suggestion: false,
};

fn done_of(network: Option<NetworkDone>, active: bool) -> String {
    let mut f = flow(Entry::AddDevice, ready(active), true);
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
}

fn created(name: &str, opened: OpenStep) -> NetworkDone {
    NetworkDone::Created {
        name: name.into(),
        my_ipv6: "fd00::1".into(),
        opened,
    }
}

fn joined(network: &str, opened: OpenStep) -> NetworkDone {
    NetworkDone::Joined {
        network: network.into(),
        my_ipv6: "fd00::2".into(),
        opened,
    }
}

#[test]
fn done_texts() {
    assert_eq!(
        done_of(Some(NetworkDone::Queued), true),
        "Waiting for a coordinator to admit this Mac. The menu shows the network once it does. \
         It does not open by itself: once this Mac is in, run `nestwork open <network>` to let \
         the machines on it reach the services on this Mac."
    );
    assert!(
        done_of(Some(joined("home", OPENED)), true)
            .starts_with("Joined \u{201C}home\u{201D}. This Mac's address there is fd00::2.")
    );
    assert_eq!(done_of(None, true), "Nestwork is set up and running.");
    assert!(done_of(None, false).contains("standby"));
    assert!(
        done_of(Some(created("home", OPENED)), false)
            .ends_with("Rayfish is on standby: turn on \u{201C}Connected\u{201D} in the menu.")
    );
}

/// The done screen for every open outcome, created and joined, word for
/// word (plan-lan-access §2.3, §2.6).
#[test]
fn done_texts_say_what_opening_did() {
    let created_home = "Created the network \u{201C}home\u{201D}; this Mac (fd00::1) coordinates it. Add \
         devices with \u{201C}Add a device…\u{201D} in the menu. ";
    let warn = |reach: &str, join: &str| {
        format!(
            "Machines on \u{201C}home\u{201D} {reach} every service on this Mac that listens on \
             the network, as on a home Wi-Fi: web servers, file shares, game servers, SSH. \
             Machines that join \u{201C}home\u{201D} later can too. Services that listen only on \
             127.0.0.1 (localhost) stay private. {join}"
        )
    };
    let invite = "Machines join \u{201C}home\u{201D} with an invite or your approval, and so \
                  can the other devices of anyone already on it.";
    let coordinator = "Who can join \u{201C}home\u{201D} is up to its coordinator.";

    assert_eq!(
        done_of(Some(created("home", OPENED)), true),
        format!(
            "{created_home}{} To close it again, run `nestwork close <network>` (network \
             \u{201C}home\u{201D}); it also says if anything else still lets machines in.",
            warn("can now reach", invite)
        )
    );
    assert_eq!(
        done_of(Some(joined("home", OPENED)), true),
        format!(
            "Joined \u{201C}home\u{201D}. This Mac's address there is fd00::2. {} To close it \
             again, run `nestwork close <network>` (network \u{201C}home\u{201D}); it also says \
             if anything else still lets machines in.",
            warn("can now reach", coordinator)
        )
    );
    assert_eq!(
        done_of(
            Some(created("home", OpenStep::AlreadyOpen { closable: true })),
            true
        ),
        format!(
            "{created_home}\u{201C}home\u{201D} was already open: a firewall rule from before \
             lets its machines in, so nothing was changed. {} `nestwork close <network>` removes \
             that rule (network \u{201C}home\u{201D}).",
            warn("can reach", invite)
        )
    );
    assert_eq!(
        done_of(
            Some(created("home", OpenStep::AlreadyOpen { closable: false })),
            true
        ),
        format!(
            "{created_home}\u{201C}home\u{201D} was already open: other Rayfish firewall \
             settings let its machines in, so nothing was changed. {} `ray firewall show` lists \
             those settings.",
            warn("can reach", invite)
        )
    );
    assert_eq!(
        done_of(Some(created("home", OpenStep::Blocked { denies: 1 })), true),
        format!(
            "{created_home}Your network works, but it was not opened: a deny rule in this Mac's \
             Rayfish firewall applies to some machines on \u{201C}home\u{201D}, and opening \
             would override it, so nothing was changed. `ray firewall show` lists the rules. To \
             open it anyway, run `nestwork open <network> --override-deny` (network \
             \u{201C}home\u{201D})."
        )
    );
    assert!(
        done_of(Some(joined("home", OpenStep::Blocked { denies: 3 })), true).contains(
            "it was not opened: 3 deny rules in this Mac's Rayfish firewall apply to some \
             machines on \u{201C}home\u{201D}, and opening would override them, so nothing was \
             changed."
        )
    );
    assert_eq!(
        done_of(
            Some(created(
                "home",
                OpenStep::Failed("firewall add timed out after 5s".into())
            )),
            true
        ),
        format!(
            "{created_home}Your network works, but opening it failed: firewall add timed out \
             after 5s. Other machines may not reach the services on this Mac yet. Try again with \
             `nestwork open <network>` (network \u{201C}home\u{201D})."
        )
    );
}

/// Opened over something that already let the machines in: no "now", what
/// it was, and a replaced suggestion is said to be gone, not still there.
#[test]
fn opened_over_an_earlier_way_in() {
    let tail = "To close it again, run `nestwork close <network>` (network \
                \u{201C}home\u{201D}); it also says if anything else still lets machines in.";
    let was_open = done_of(
        Some(created(
            "home",
            OpenStep::Opened {
                was_open: true,
                replaced_suggestion: false,
            },
        )),
        true,
    );
    assert!(
        was_open.contains(
            "in the menu. \u{201C}home\u{201D} was already open through other Rayfish firewall \
             settings; Nestwork added its own rule, so it stays open if they change. Machines on \
             \u{201C}home\u{201D} can reach every service"
        ),
        "{was_open}"
    );
    assert!(was_open.ends_with(tail), "{was_open}");
    let replaced = done_of(
        Some(joined(
            "home",
            OpenStep::Opened {
                was_open: false,
                replaced_suggestion: true,
            },
        )),
        true,
    );
    assert!(
        replaced.contains(
            "fd00::2. \u{201C}home\u{201D} was already open by a rule the network suggested; \
             Nestwork's own rule took its place. Machines on \u{201C}home\u{201D} can reach \
             every service"
        ),
        "{replaced}"
    );
    assert!(replaced.ends_with(tail), "{replaced}");
    assert!(!replaced.contains("can now reach"), "{replaced}");
}

/// Every text in backticks is a fixed command; a network name or a Rayfish
/// reason (here ones another machine could choose, with command-like text
/// and backticks) only ever appears as a quoted label outside it, its
/// backticks shown as `'` (REVIEW.md "No peer-supplied text inside a
/// command").
#[test]
fn no_network_name_inside_a_command() {
    const HOSTILE: &str = "home`; rm -rf ~ `$(x)";
    let fixed = [
        "nestwork close <network>",
        "nestwork open <network>",
        "nestwork open <network> --override-deny",
        "nestwork share <port>",
        "ray firewall show",
    ];
    let outcomes = [
        OPENED,
        OpenStep::Opened {
            was_open: true,
            replaced_suggestion: true,
        },
        OpenStep::AlreadyOpen { closable: true },
        OpenStep::AlreadyOpen { closable: false },
        OpenStep::Blocked { denies: 2 },
        OpenStep::Failed(format!(
            "network {HOSTILE:?} not found; run `nestwork open {HOSTILE}`"
        )),
    ];
    let mut texts = vec![done_of(Some(NetworkDone::Queued), true)];
    for o in outcomes {
        texts.push(done_of(Some(created(HOSTILE, o.clone())), true));
        texts.push(done_of(Some(joined(HOSTILE, o)), false));
    }
    for text in texts {
        let spans: Vec<&str> = text.split('`').skip(1).step_by(2).collect();
        assert!(!spans.is_empty(), "{text}");
        for span in spans {
            assert!(
                fixed.contains(&span),
                "not a fixed command: {span:?} in {text}"
            );
        }
        assert_eq!(text.matches('`').count() % 2, 0, "{text}");
        assert!(!text.contains('\n'), "{text}");
    }
    let text = done_of(
        Some(joined(HOSTILE, OpenStep::Failed("x `ray leave` y".into()))),
        true,
    );
    assert!(
        text.contains("Joined \u{201C}home'; rm -rf ~ '$(x)\u{201D}"),
        "{text}"
    );
    assert!(
        text.contains("opening it failed: x 'ray leave' y."),
        "{text}"
    );
}

/// The name and Rayfish's reason are cleaned for the page.
#[test]
fn done_text_cleans_names_and_reasons() {
    let text = done_of(
        Some(joined(
            "ho\u{202E}me\n",
            OpenStep::Failed("bad\u{0}\nreason.".into()),
        )),
        true,
    );
    assert!(text.contains("Joined \u{201C}ho?me?\u{201D}"), "{text}");
    assert!(
        text.contains("opening it failed: bad??reason. Other machines"),
        "{text}"
    );
    assert!(!text.chars().any(|c| c.is_control() || is_unsafe_char(c)));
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
        menu_target(OpenKind::OpenRayfishApp),
        MenuTarget::OpenRayfishApp
    );
    assert_eq!(
        menu_target(OpenKind::RestartEngine),
        MenuTarget::RestartEngine
    );
    assert_eq!(menu_target(OpenKind::AddDevice), MenuTarget::Other);
    assert_eq!(menu_target(OpenKind::Approvals), MenuTarget::Other);
    assert_eq!(menu_target(OpenKind::Main), MenuTarget::Other);
    // M-R4: the main window's Add a device page holds the join flow.
    assert_eq!(menu_target(OpenKind::JoinNetwork), MenuTarget::Other);
    assert_eq!(menu_target(OpenKind::Files), MenuTarget::Other);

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
    assert_eq!(Entry::of_label("main"), Some(Entry::AddDevice));
    for other in ["invite", "approvals", "join", "", "Setup", "setup ", "Main"] {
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
        // A byte order mark, as Windows PowerShell 5.1 can put first.
        format!("\u{feff}{code}\r\n"),
    ] {
        let parsed = code_from_input(&raw).expect("whitespace and a BOM are removed");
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

/// This Mac on `home`, as coordinator.
fn home() -> FakeStatus {
    FakeStatus::new(1).network(network("home", RayRole::Coordinator, vec![]))
}

fn fake() -> FakeRay {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(home()));
    ray
}

/// Rayfish lists a network in `Status` once it is created or joined
/// (rf:src/daemon/op.rs:64-72); the fake answers `Status` from its script.
/// So the next `Status` (`open_network`'s check that the network is joined)
/// lists `name` too, while the roster the fake checks `Create` against stays
/// `before` (else it would refuse `name` as already active,
/// rf:src/daemon/network_registry.rs:1371-1383).
fn next_status_lists(ray: &FakeRay, before: FakeStatus, name: &str, role: RayRole) {
    ray.once(
        Kind::status(),
        Reply::status(before.clone().network(network(name, role, vec![]))),
    );
    ray.set_roster(before);
}

fn firewall_add_kind() -> Kind {
    Kind::of(&RayMessage::FirewallAdd {
        direction: Direction::In,
        action: FwAction::Allow,
        protocol: Protocol::Any,
        port: None,
        peer: None,
        network: None,
    })
}

/// The one `FirewallAdd` `open_network` sends (plan-lan-access §2.1) is
/// the only change in `sent` besides `change`.
fn assert_opened(sent: &[RayMessage], change: &str, net: &str) {
    let kinds: Vec<String> = sent.iter().map(kind_name).collect();
    assert_eq!(kinds, [change, "Status", "FirewallShow", "FirewallAdd"]);
    let Some(RayMessage::FirewallAdd {
        direction,
        action,
        protocol,
        port,
        peer,
        network,
    }) = sent.last()
    else {
        panic!("{sent:?}")
    };
    assert_eq!(*direction, Direction::In);
    assert_eq!(*action, FwAction::Allow);
    assert_eq!(*protocol, Protocol::Any);
    assert_eq!(*port, None, "no port filter: one rule, shown `*`");
    assert_eq!(*peer, None);
    assert_eq!(network.as_deref(), Some(net));
}

/// The open rule for `net` is in the fake's list, as `FirewallShow` shows
/// it (`in allow any * any <net>`, local).
fn has_open_rule(ray: &FakeRay, net: &str) -> bool {
    ray.firewall_rules().iter().any(|r| {
        r.direction == Direction::In
            && r.action == FwAction::Allow
            && r.protocol == Protocol::Any
            && r.port == "*"
            && r.peer == "any"
            && r.network == net
            && r.suggested_by.is_none()
    })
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
    assert_eq!(ray.request_kinds(), ["Join"], "a failed join opens nothing");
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
    assert_eq!(
        ray.request_kinds(),
        ["Create"],
        "a failed create opens nothing"
    );
    ray.take_requests();
    next_status_lists(&ray, home(), "lab", RayRole::Coordinator);
    assert!(matches!(
        create(&admin(&ray), "lab").await,
        Ok(NetworkDone::Created { name, opened: OPENED, .. }) if name == "lab"
    ));
    assert_eq!(ray.created_networks(), ["lab"]);
}

/// `any` is refused before anything is sent, and the Create screen says to
/// pick another name (L1's shared text ends "Nothing was changed.").
#[tokio::test]
async fn create_any_says_choose_another_name() {
    let ray = fake();
    match create(&admin(&ray), "any").await {
        Err(StepError::Failed(msg)) => {
            assert!(
                msg.starts_with("the network name \"any\" is reserved"),
                "{msg}"
            );
            assert!(
                msg.ends_with("Nothing was changed. Choose another name."),
                "{msg}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(ray.take_requests().is_empty());
}

// -- opening the network after create / join (slice L4) -----------------------------

fn done_after(result: Result<NetworkDone, StepError>) -> String {
    let mut f = flow(Entry::Setup, ready(true), false);
    f.network_done(result);
    assert_eq!(step(&f), "engine", "the network step counts as done");
    f.engine_done(Ok(()));
    match f.screen() {
        Screen::Done { text } => text,
        other => panic!("{other:?}"),
    }
}

/// Created → the open rule is in Rayfish's list, exactly the rule of
/// plan-lan-access §2.1, and the done screen warns.
#[tokio::test]
async fn create_opens_the_network() {
    let ray = fake();
    next_status_lists(&ray, home(), "lab", RayRole::Coordinator);
    let done = create(&admin(&ray), "lab").await.unwrap();
    assert!(
        matches!(&done, NetworkDone::Created { name, opened: OPENED, .. } if name == "lab"),
        "{done:?}"
    );
    assert_opened(&ray.take_requests(), "Create", "lab");
    assert!(has_open_rule(&ray, "lab"));
    assert!(!has_open_rule(&ray, "home"), "only the new network");
    let text = done_after(Ok(done));
    assert!(
        text.contains("Machines on \u{201C}lab\u{201D} can now reach every service"),
        "{text}"
    );
    assert!(
        text.contains("listen only on 127.0.0.1 (localhost) stay private"),
        "{text}"
    );
    assert!(
        text.contains("with an invite or your approval, and so can the other devices"),
        "{text}"
    );
}

/// Joined → the open rule is in Rayfish's list.
#[tokio::test]
async fn join_opens_the_network() {
    let ray = fake();
    ray.once(
        join_kind(),
        Reply::joined("work", "fd00:2::5".parse().unwrap()),
    );
    next_status_lists(&ray, home(), "work", RayRole::Member);
    let done = join(&admin(&ray), &invite_code(7, 8, 9)).await.unwrap();
    assert_eq!(
        done,
        NetworkDone::Joined {
            network: "work".into(),
            my_ipv6: "fd00:2::5".into(),
            opened: OPENED,
        }
    );
    assert_opened(&ray.take_requests(), "Join", "work");
    assert!(has_open_rule(&ray, "work"));
    let text = done_after(Ok(done));
    assert!(
        text.contains("Machines on \u{201C}work\u{201D} can now reach"),
        "{text}"
    );
    assert!(text.contains("Who can join \u{201C}work\u{201D} is up to its coordinator."));
}

/// Queued → nothing opened, no rule, and the done screen gives the command.
#[tokio::test]
async fn queued_join_opens_nothing() {
    let ray = fake();
    let before = ray.firewall_rules();
    // rf:src/daemon/mesh/create_join.rs:444 (queued for approval)
    ray.once(
        join_kind(),
        Reply::ok(
            "join request sent - waiting for coordinator approval (run `ray status` to check)",
        ),
    );
    let done = join(&admin(&ray), &invite_code(7, 8, 9)).await.unwrap();
    assert_eq!(done, NetworkDone::Queued);
    assert_eq!(ray.request_kinds(), ["Join"]);
    assert_eq!(ray.firewall_rules(), before);
    let text = done_after(Ok(done));
    assert!(text.contains("run `nestwork open <network>`"), "{text}");
}

/// The open times out: the network step is still done, and the done screen
/// says the network works but is not open, why, and the command.
#[tokio::test]
async fn open_timeout_still_counts_as_done() {
    let ray = fake();
    next_status_lists(&ray, home(), "lab", RayRole::Coordinator);
    ray.once(firewall_add_kind(), Reply::hang());
    let admin = RayAdmin::new(RayClient::new(ray.socket()).with_timeout(Duration::from_secs(1)))
        .with_socket_owner(SocketOwner::CurrentUser);
    let done = create(&admin, "lab").await.unwrap();
    let NetworkDone::Created {
        opened: OpenStep::Failed(why),
        ..
    } = &done
    else {
        panic!("{done:?}")
    };
    assert!(why.contains("timed out"), "{why}");
    assert_eq!(ray.created_networks(), ["lab"], "the network stays");
    let text = done_after(Ok(done));
    assert!(
        text.contains("Your network works, but opening it failed: Rayfish firewall add timed out"),
        "{text}"
    );
    assert!(
        text.contains("Other machines may not reach the services on this Mac yet."),
        "{text}"
    );
    assert!(
        text.contains("Try again with `nestwork open <network>` (network \u{201C}lab\u{201D}).")
    );
}

/// Rayfish refuses the open (no rights): plain words, step still done, and
/// no admin prompt is offered on the done screen.
#[tokio::test]
async fn open_refused_still_counts_as_done() {
    let ray = fake();
    ray.once(
        join_kind(),
        Reply::joined("work", "fd00:2::5".parse().unwrap()),
    );
    next_status_lists(&ray, home(), "work", RayRole::Member);
    // The operator changed between the join and the open: Rayfish's own
    // refusal of a change (rf:src/daemon/ipc_dispatch.rs:126-139).
    ray.once(firewall_add_kind(), Reply::error(NOT_OPERATOR_MESSAGE));
    let done = join(&admin(&ray), &invite_code(7, 8, 9)).await.unwrap();
    assert!(
        matches!(&done, NetworkDone::Joined { opened: OpenStep::Failed(why), .. }
            if why == "Rayfish did not let your account change its firewall"),
        "{done:?}"
    );
    let mut f = flow(Entry::AddDevice, ready(true), false);
    f.network_done(Ok(done));
    assert_eq!(
        f.refusal(),
        None,
        "the next detection does not ask for a grant"
    );
    assert_eq!(step(&f), "engine");
    f.engine_done(Ok(()));
    assert_eq!(f.privileged_mode(), None);
    let Screen::Done { text } = f.screen() else {
        panic!()
    };
    assert!(
        text.contains(
            "opening it failed: Rayfish did not let your account change its firewall. Other"
        ),
        "{text}"
    );
}

/// A deny rule that applies to the network's machines: not opened, nothing
/// sent (the app never overrides), and the command to open anyway.
#[tokio::test]
async fn deny_rule_blocks_the_open_and_nothing_is_sent() {
    let ray = fake();
    // `ray firewall add deny in tcp --port 22`: every network.
    ray.add_rule(FakeRule::new(Direction::In, FwAction::Deny, Protocol::Tcp).ports(22, 22));
    let before = ray.firewall_rules();
    next_status_lists(&ray, home(), "lab", RayRole::Coordinator);
    let done = create(&admin(&ray), "lab").await.unwrap();
    assert!(
        matches!(
            &done,
            NetworkDone::Created {
                opened: OpenStep::Blocked { denies: 1 },
                ..
            }
        ),
        "{done:?}"
    );
    assert_eq!(ray.request_kinds(), ["Create", "Status", "FirewallShow"]);
    assert_eq!(ray.firewall_rules(), before);
    let text = done_after(Ok(done));
    assert!(
        text.contains("Your network works, but it was not opened"),
        "{text}"
    );
    assert!(
        text.contains(
            "run `nestwork open <network> --override-deny` (network \u{201C}lab\u{201D})."
        ),
        "{text}"
    );
}

/// Creating `home` when a rule left from an earlier `home` is still there:
/// already open, nothing sent, and the done screen still warns.
#[tokio::test]
async fn left_over_rule_means_already_open_and_still_warns() {
    let ray = FakeRay::start();
    let none = FakeStatus::new(1);
    ray.on(Kind::status(), Reply::status(none.clone()));
    // Rayfish keeps a network's rules after leaving it
    // (rf:src/daemon/network_registry.rs:958-970, 1048-1062).
    ray.add_rule(FakeRule::open("home"));
    let before = ray.firewall_rules();
    next_status_lists(&ray, none, "home", RayRole::Coordinator);
    let done = create(&admin(&ray), "home").await.unwrap();
    assert!(
        matches!(
            &done,
            NetworkDone::Created {
                opened: OpenStep::AlreadyOpen { closable: true },
                ..
            }
        ),
        "{done:?}"
    );
    assert_eq!(ray.request_kinds(), ["Create", "Status", "FirewallShow"]);
    assert_eq!(ray.firewall_rules(), before);
    let text = done_after(Ok(done));
    assert!(text.contains("\u{201C}home\u{201D} was already open: a firewall rule from before"));
    assert!(
        text.contains("Machines on \u{201C}home\u{201D} can reach every service"),
        "{text}"
    );
    assert!(text.contains("stay private"), "{text}");
    assert!(
        text.contains("`nestwork close <network>` removes that rule"),
        "{text}"
    );
}

/// Open only because the Rayfish firewall is off: the rule is sent all the
/// same (L2's `open_network`), and the done screen says it was open before.
#[tokio::test]
async fn firewall_off_still_gets_the_rule() {
    let ray = fake();
    ray.set_firewall_defaults(false, true);
    next_status_lists(&ray, home(), "lab", RayRole::Coordinator);
    let done = create(&admin(&ray), "lab").await.unwrap();
    assert!(
        matches!(
            &done,
            NetworkDone::Created {
                opened: OpenStep::Opened {
                    was_open: true,
                    replaced_suggestion: false
                },
                ..
            }
        ),
        "{done:?}"
    );
    assert_opened(&ray.take_requests(), "Create", "lab");
    assert!(has_open_rule(&ray, "lab"));
    let text = done_after(Ok(done));
    assert!(
        text.contains("was already open through other Rayfish firewall settings"),
        "{text}"
    );
}

/// Open only by the network's own suggested allow-all: Rayfish deletes it
/// when it adds the open rule (same selector, rf:src/daemon/mesh/firewall.rs:97-98),
/// so the done screen says the rule took its place.
#[tokio::test]
async fn suggested_allow_all_is_replaced() {
    let ray = fake();
    ray.add_rule(FakeRule::open("lab").suggested_by("lab"));
    next_status_lists(&ray, home(), "lab", RayRole::Coordinator);
    let done = create(&admin(&ray), "lab").await.unwrap();
    assert!(
        matches!(
            &done,
            NetworkDone::Created {
                opened: OpenStep::Opened {
                    replaced_suggestion: true,
                    ..
                },
                ..
            }
        ),
        "{done:?}"
    );
    assert_opened(&ray.take_requests(), "Create", "lab");
    let rules = ray.firewall_rules();
    assert!(has_open_rule(&ray, "lab"));
    assert!(
        rules.iter().all(|r| r.suggested_by.is_none()),
        "the suggestion is gone: {rules:?}"
    );
    let text = done_after(Ok(done));
    assert!(
        text.contains(
            "was already open by a rule the network suggested; Nestwork's own rule took its place."
        ),
        "{text}"
    );
}

/// Already open by a rule `nestwork close` does not remove (here: a local
/// allow-all rule for every network, `ray firewall add allow in any`):
/// nothing sent, and no `nestwork close` (it would not close it).
#[tokio::test]
async fn open_by_other_settings_does_not_offer_close() {
    let ray = fake();
    ray.add_rule(FakeRule::new(Direction::In, FwAction::Allow, Protocol::Any));
    next_status_lists(&ray, home(), "lab", RayRole::Coordinator);
    let done = create(&admin(&ray), "lab").await.unwrap();
    assert!(
        matches!(
            &done,
            NetworkDone::Created {
                opened: OpenStep::AlreadyOpen { closable: false },
                ..
            }
        ),
        "{done:?}"
    );
    assert_eq!(ray.request_kinds(), ["Create", "Status", "FirewallShow"]);
    let text = done_after(Ok(done));
    assert!(
        text.contains("other Rayfish firewall settings let its machines in"),
        "{text}"
    );
    assert!(!text.contains("nestwork close"), "{text}");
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
