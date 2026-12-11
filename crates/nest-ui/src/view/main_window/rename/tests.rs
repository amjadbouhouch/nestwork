//! Rename (R-1): the line under the field, the result line, and a run
//! against the strict fake Rayfish daemon. The view override is tested with
//! the window's fixtures in `main_window/tests.rs`.

use nest_core::ray::RayClient;
use nest_core::ray::client::OPERATOR_FIX;
use nest_core::ray::mutate::{RayAdmin, RenameLine, RenameResult, SocketOwner};
use nest_testkit::fake_ray::{
    Auth, FakeRay, FakeStatus, Kind, RayMessage, RayPeerState, RayRole, Reply, network, peer,
    stale_socket,
};

use super::*;

#[test]
fn preview_says_what_is_saved_only_when_it_differs() {
    let cases: &[(&str, Option<&str>, bool)] = &[
        ("Laptop-Pro", Some("Saved as laptop-pro"), true),
        ("my laptop", Some("Saved as my-laptop"), true),
        ("--a__b..c--", Some("Saved as a-b-c"), true),
        ("ÉCOLE", Some("Saved as cole"), true),
        ("laptop", None, true),
        ("laptop-2", None, true),
        ("!!!", Some(NO_NAME), false),
        ("ÉÀ", Some(NO_NAME), false),
        ("", None, false),
        ("   ", None, false),
        ("\u{200B}", None, false),
    ];
    for (typed, note, can_save) in cases {
        assert_eq!(
            preview(typed),
            RenamePreview {
                note: note.map(str::to_owned),
                can_save: *can_save,
            },
            "{typed:?}"
        );
    }
    let long = format!("{}!", "a".repeat(80));
    assert_eq!(
        preview(&long).note.as_deref(),
        Some(format!("Saved as {}", "a".repeat(63)).as_str())
    );
    let too_long = "a".repeat(MAX_TYPED_LEN + 1);
    assert_eq!(
        preview(&too_long),
        RenamePreview {
            note: Some("That name is too long.".into()),
            can_save: false
        }
    );
}

fn line(network: &str, result: RenameResult) -> RenameLine {
    RenameLine {
        network: network.into(),
        old: Some("laptop".into()),
        result,
    }
}

fn renamed(name: &str) -> RenameResult {
    RenameResult::Renamed {
        name: name.into(),
        message: String::new(),
    }
}

fn failed(reason: &str) -> RenameResult {
    RenameResult::Failed {
        reason: reason.into(),
    }
}

#[test]
fn result_line_is_short_and_names_what_kept_the_old_name() {
    let view = |lines: &[RenameLine]| rename_view(Platform::Mac, "tower", lines);
    assert_eq!(
        view(&[
            line("home", renamed("tower")),
            line("work", renamed("tower"))
        ]),
        RenameView {
            message: "Renamed to tower.".into(),
            failed: false
        }
    );
    assert_eq!(
        view(&[
            line("home", RenameResult::Unchanged),
            line("work", RenameResult::Unchanged)
        ]),
        RenameView {
            message: "This Mac is already named tower.".into(),
            failed: false
        }
    );
    assert_eq!(
        rename_view(
            Platform::Windows,
            "tower",
            &[line("home", RenameResult::Unchanged)]
        )
        .message,
        "This PC is already named tower."
    );
    assert_eq!(
        view(&[
            line("home", renamed("tower-1")),
            line("work", renamed("tower"))
        ]),
        RenameView {
            message: "Renamed to tower. On “home” it is tower-1: another device there is named \
                      tower."
                .into(),
            failed: false
        }
    );
    assert_eq!(
        view(&[
            line("home", renamed("tower")),
            line("work", failed("Rayfish: could not save hostname"))
        ]),
        RenameView {
            message: "Renamed to tower on “home”. “work” kept laptop: Rayfish: could not save \
                      hostname"
                .into(),
            failed: true
        }
    );
    assert_eq!(
        view(&[line("home", failed("Rayfish: network 'home' not found"))]),
        RenameView {
            message: "“home” kept laptop: Rayfish: network 'home' not found".into(),
            failed: true
        }
    );
}

fn fake() -> FakeRay {
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(
            FakeStatus::new(1)
                .network(network(
                    "home",
                    RayRole::Coordinator,
                    vec![peer(2, Some("desktop"), RayPeerState::Active)],
                ))
                .network(network("work", RayRole::Member, vec![])),
        ),
    );
    ray
}

fn admin(socket: &std::path::Path) -> RayAdmin {
    RayAdmin::new(RayClient::new(socket)).with_socket_owner(SocketOwner::CurrentUser)
}

fn renames(ray: &FakeRay) -> Vec<(String, String)> {
    ray.take_requests()
        .into_iter()
        .filter_map(|m| match m {
            RayMessage::SetHostname { network, hostname } => Some((network, hostname)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn run_folds_then_renames_on_every_network() {
    let ray = fake();
    let (view, lines) = run(&admin(ray.socket()), Platform::Mac, "Tower PC")
        .await
        .unwrap();
    assert_eq!(view.message, "Renamed to tower-pc.");
    assert_eq!(lines.len(), 2);
    assert_eq!(
        renames(&ray),
        vec![
            ("home".to_owned(), "tower-pc".to_owned()),
            ("work".to_owned(), "tower-pc".to_owned())
        ]
    );
}

#[tokio::test]
async fn run_sends_nothing_for_nothing_usable_or_the_same_name() {
    let ray = fake();
    for bad in ["!!!", "", &"a".repeat(MAX_TYPED_LEN + 1)] {
        assert!(run(&admin(ray.socket()), Platform::Mac, bad).await.is_err());
    }
    assert!(ray.take_requests().is_empty(), "nothing at all was sent");
    let (view, _) = run(&admin(ray.socket()), Platform::Mac, "Laptop")
        .await
        .unwrap();
    assert_eq!(view.message, "This Mac is already named laptop.");
    assert!(renames(&ray).is_empty());
}

#[tokio::test]
async fn run_partial_failure_says_which_network_kept_its_name() {
    let ray = fake();
    ray.fail_hostname_save("work");
    let (view, _) = run(&admin(ray.socket()), Platform::Mac, "tower")
        .await
        .unwrap();
    assert!(view.failed);
    assert_eq!(
        view.message,
        "Renamed to tower on “home”. “work” kept laptop: Rayfish: could not save hostname: fake \
         ray: disk full"
    );
}

#[tokio::test]
async fn run_errors_are_one_clear_line() {
    let ray = fake();
    ray.set_auth(Auth::NotOperator);
    let err = run(&admin(ray.socket()), Platform::Mac, "tower")
        .await
        .unwrap_err();
    assert!(err.starts_with("The name was not changed: "), "{err}");
    assert!(err.contains(OPERATOR_FIX), "{err}");

    let dir = tempfile::tempdir().unwrap();
    let err = run(&admin(&stale_socket(dir.path())), Platform::Mac, "tower")
        .await
        .unwrap_err();
    assert!(
        err.starts_with("The name was not changed: Rayfish is not running"),
        "{err}"
    );
}
