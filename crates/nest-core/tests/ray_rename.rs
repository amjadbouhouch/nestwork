//! `RayAdmin::rename_self` against the strict fake daemon (slice R-1): one
//! `SetHostname` per network, asserted field by field with
//! `take_requests()`. Windows: the same tests over the fake's named pipe.

use nest_core::NestError;
use nest_core::ray::RayClient;
use nest_core::ray::client::OPERATOR_FIX;
use nest_core::ray::mutate::{
    RayAdmin, RenameLine, RenameResult, STILL_STARTING, SocketOwner, fold_hostname,
};
use nest_testkit::fake_ray::{
    Auth, FakeRay, FakeStatus, Kind, NOT_OPERATOR_MESSAGE, Reply, network, peer, stale_socket,
};
use ray_proto::ipc::{IpcMessage, NetworkRole, PeerState};
use std::time::Duration;

/// Self = seed 1, named `laptop` everywhere (the fake's default): coordinator
/// of "home" (with `desktop`), member of "work" (with `server`).
fn roster() -> FakeStatus {
    FakeStatus::new(1)
        .network(network(
            "home",
            NetworkRole::Coordinator,
            vec![peer(2, Some("desktop"), PeerState::Active)],
        ))
        .network(network(
            "work",
            NetworkRole::Member,
            vec![peer(3, Some("server"), PeerState::Idle)],
        ))
}

fn fake(status: FakeStatus) -> FakeRay {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(status));
    ray
}

fn admin(ray: &FakeRay) -> RayAdmin {
    RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser)
}

fn set_hostname(network: &str, hostname: &str) -> IpcMessage {
    IpcMessage::SetHostname {
        network: network.into(),
        hostname: hostname.into(),
    }
}

/// Requests other than `Status`, in order, each a `SetHostname` as
/// (network, hostname); any other request fails the test.
fn changes(ray: &FakeRay) -> Vec<(String, String)> {
    ray.take_requests()
        .into_iter()
        .filter(|m| !matches!(m, IpcMessage::Status))
        .map(|m| match m {
            IpcMessage::SetHostname { network, hostname } => (network, hostname),
            other => panic!("unexpected request {other:?}"),
        })
        .collect()
}

fn sent(network: &str, hostname: &str) -> (String, String) {
    (network.to_owned(), hostname.to_owned())
}

fn line(network: &str, old: &str, result: RenameResult) -> RenameLine {
    RenameLine {
        network: network.into(),
        old: Some(old.into()),
        result,
    }
}

fn renamed(name: &str) -> RenameResult {
    RenameResult::Renamed { name: name.into() }
}

fn kept(reason: &str) -> RenameResult {
    RenameResult::Failed {
        reason: reason.into(),
    }
}

/// [`roster`] plus "school", saved but not started by Rayfish yet
/// (`Status.inactive_networks`, its saved name `laptop`), with `reason`.
fn with_school_starting(reason: Option<&str>) -> FakeStatus {
    let mut status = roster();
    status.inactive_networks = vec![("school".into(), reason.map(str::to_owned))];
    status
}

#[tokio::test]
async fn renames_on_every_network_one_request_each() {
    let ray = fake(roster());
    let lines = admin(&ray).rename_self("tower", None).await.unwrap();
    assert_eq!(
        lines,
        vec![
            line("home", "laptop", renamed("tower")),
            line("work", "laptop", renamed("tower")),
        ]
    );
    assert_eq!(
        changes(&ray),
        vec![sent("home", "tower"), sent("work", "tower")]
    );
    assert_eq!(
        ray.hostnames_set(),
        vec![
            ("home".to_owned(), "tower".to_owned()),
            ("work".to_owned(), "tower".to_owned())
        ]
    );
}

/// A coordinator suffixes a taken name at once (rf:src/daemon/mod.rs:1206-1212):
/// the line shows the name Rayfish applied. A member takes it as asked.
#[tokio::test]
async fn a_clash_on_a_coordinated_network_shows_the_applied_name() {
    let ray = fake(roster());
    let lines = admin(&ray).rename_self("desktop", None).await.unwrap();
    assert_eq!(
        lines,
        vec![
            line("home", "laptop", renamed("desktop-1")),
            line("work", "laptop", renamed("desktop")),
        ]
    );
    assert_eq!(
        changes(&ray),
        vec![sent("home", "desktop"), sent("work", "desktop")]
    );
}

#[tokio::test]
async fn one_network_refusing_is_a_partial_rename() {
    let ray = fake(roster());
    ray.fail_hostname_save("home");
    let lines = admin(&ray).rename_self("tower", None).await.unwrap();
    assert_eq!(
        lines,
        vec![
            line(
                "home",
                "laptop",
                RenameResult::Failed {
                    reason: "Rayfish: could not save hostname: fake ray: disk full".into()
                }
            ),
            line("work", "laptop", renamed("tower")),
        ]
    );
    // Both were tried.
    assert_eq!(
        changes(&ray),
        vec![sent("home", "tower"), sent("work", "tower")]
    );
    assert_eq!(
        ray.hostnames_set(),
        vec![("work".to_owned(), "tower".to_owned())]
    );
}

#[tokio::test]
async fn the_same_name_sends_nothing() {
    let ray = fake(roster());
    let lines = admin(&ray).rename_self("laptop", None).await.unwrap();
    assert_eq!(
        lines,
        vec![
            line("home", "laptop", RenameResult::Unchanged),
            line("work", "laptop", RenameResult::Unchanged),
        ]
    );
    assert_eq!(changes(&ray), Vec::<(String, String)>::new());
}

#[tokio::test]
async fn only_networks_with_another_name_get_a_request() {
    let mut status = roster();
    status.networks[1].my_hostname = Some("tower".into());
    let ray = fake(status);
    let lines = admin(&ray).rename_self("tower", None).await.unwrap();
    assert_eq!(
        lines,
        vec![
            line("home", "laptop", renamed("tower")),
            line("work", "tower", RenameResult::Unchanged),
        ]
    );
    assert_eq!(changes(&ray), vec![sent("home", "tower")]);
}

#[tokio::test]
async fn one_network_by_name() {
    let ray = fake(roster());
    let lines = admin(&ray)
        .rename_self("tower", Some("work"))
        .await
        .unwrap();
    assert_eq!(lines, vec![line("work", "laptop", renamed("tower"))]);
    assert_eq!(changes(&ray), vec![sent("work", "tower")]);
}

#[tokio::test]
async fn an_unknown_network_is_refused_before_sending() {
    let ray = fake(roster());
    let err = admin(&ray)
        .rename_self("tower", Some("school"))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, NestError::UnknownNetwork { name, known }
            if name == "school" && known == &["home", "work"]),
        "{err:?}"
    );
    assert_eq!(changes(&ray), Vec::<(String, String)>::new());
}

#[tokio::test]
async fn an_unknown_network_lists_saved_ones_too() {
    let ray = fake(with_school_starting(None));
    let err = admin(&ray)
        .rename_self("tower", Some("club"))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, NestError::UnknownNetwork { name, known }
            if name == "club" && known == &["home", "work", "school"]),
        "{err:?}"
    );
    assert_eq!(changes(&ray), Vec::<(String, String)>::new());
}

#[tokio::test]
async fn no_network_is_a_clear_error() {
    let ray = fake(FakeStatus::new(1));
    let err = admin(&ray).rename_self("tower", None).await.unwrap_err();
    assert!(matches!(err, NestError::NoMatch(_)), "{err:?}");
    assert!(err.to_string().contains("not on a network yet"), "{err}");
    assert_eq!(changes(&ray), Vec::<(String, String)>::new());
}

/// The fold is the caller's; the core takes only a valid label and sends
/// nothing (not even `Status`) otherwise.
#[tokio::test]
async fn an_unfolded_name_is_refused_before_anything_is_sent() {
    let ray = fake(roster());
    for bad in ["My Laptop", "", "-a", "a_b", &"x".repeat(64)] {
        let err = admin(&ray).rename_self(bad, None).await.unwrap_err();
        assert!(matches!(err, NestError::Usage(_)), "{bad:?}: {err:?}");
    }
    assert!(ray.take_requests().is_empty());
    // What the window and the CLI do first.
    let ok = fold_hostname("My Laptop");
    assert!(admin(&ray).rename_self(&ok, None).await.is_ok());
}

#[tokio::test]
async fn no_operator_rights_give_the_rights_message() {
    let ray = fake(roster());
    ray.set_auth(Auth::NotOperator);
    let err = admin(&ray).rename_self("tower", None).await.unwrap_err();
    match &err {
        NestError::RayPermission { hint } => assert_eq!(hint, OPERATOR_FIX),
        other => panic!("{other:?}"),
    }
    // The first refusal ends it: the second network gets nothing.
    assert_eq!(changes(&ray), vec![sent("home", "tower")]);
    assert!(ray.hostnames_set().is_empty());
}

/// A refusal every network would meet, after one network was renamed: that
/// network and every later one keep their name and get nothing more.
#[tokio::test]
async fn a_refusal_for_all_after_a_rename_marks_the_rest() {
    let status = roster().network(network("school", NetworkRole::Member, vec![]));
    let ray = fake(status);
    let kind = Kind::of(&set_hostname("x", "y"));
    ray.once(
        kind.clone(),
        Reply::ok("hostname set to tower (tower.home.ray)"),
    );
    ray.once(kind, Reply::error(NOT_OPERATOR_MESSAGE));
    let lines = admin(&ray).rename_self("tower", None).await.unwrap();
    assert_eq!(lines[0], line("home", "laptop", renamed("tower")));
    for l in &lines[1..] {
        match &l.result {
            RenameResult::Failed { reason } => {
                assert!(reason.contains("permission denied"), "{reason}");
                assert!(reason.contains(OPERATOR_FIX), "{reason}");
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(lines[1].network, "work");
    assert_eq!(lines[2].network, "school");
    assert_eq!(
        changes(&ray),
        vec![sent("home", "tower"), sent("work", "tower")]
    );
}

/// A saved network Rayfish has not started yet gets no `SetHostname`
/// (Rayfish would answer `network '…' not found`, rf:src/daemon/mod.rs:1196):
/// it is reported as keeping its saved name, after the running ones.
#[tokio::test]
async fn a_network_rayfish_is_still_starting_keeps_its_name() {
    let ray = fake(with_school_starting(None));
    let lines = admin(&ray).rename_self("tower", None).await.unwrap();
    assert_eq!(
        lines,
        vec![
            line("home", "laptop", renamed("tower")),
            line("work", "laptop", renamed("tower")),
            line("school", "laptop", kept(STILL_STARTING)),
        ]
    );
    assert_eq!(
        STILL_STARTING,
        "Rayfish is still starting it; rename again in a minute"
    );
    assert_eq!(
        changes(&ray),
        vec![sent("home", "tower"), sent("work", "tower")]
    );
}

/// Rayfish's restore error for the network is the reason given.
#[tokio::test]
async fn a_network_rayfish_could_not_start_gives_its_reason() {
    let ray = fake(with_school_starting(Some(
        "join approval timed out; retry the join",
    )));
    let lines = admin(&ray)
        .rename_self("tower", Some("school"))
        .await
        .unwrap();
    assert_eq!(
        lines,
        vec![line(
            "school",
            "laptop",
            kept(
                "Rayfish has not started it (join approval timed out; retry the join); \
                 rename again once it runs"
            )
        )]
    );
    assert_eq!(changes(&ray), Vec::<(String, String)>::new());
}

/// Every network saved but none running yet: not "not on a network".
#[tokio::test]
async fn only_networks_still_starting_is_not_no_network() {
    let mut status = FakeStatus::new(1);
    status.inactive_networks = vec![("home".into(), None), ("work".into(), None)];
    let ray = fake(status);
    let lines = admin(&ray).rename_self("tower", None).await.unwrap();
    assert_eq!(
        lines,
        vec![
            line("home", "laptop", kept(STILL_STARTING)),
            line("work", "laptop", kept(STILL_STARTING)),
        ]
    );
    // Its saved name already is the name: nothing to do there.
    let lines = admin(&ray).rename_self("laptop", None).await.unwrap();
    assert!(
        lines.iter().all(|l| l.result == RenameResult::Unchanged),
        "{lines:?}"
    );
    assert_eq!(changes(&ray), Vec::<(String, String)>::new());
}

/// Rayfish's placeholder names (rf:src/hostname.rs:11) are refused before
/// anything is sent (orchestrator decision R-1).
#[tokio::test]
async fn a_placeholder_name_is_refused_before_anything_is_sent() {
    let ray = fake(roster());
    for name in ["localhost", "unknown", "android"] {
        assert_eq!(fold_hostname(name), name);
        let err = admin(&ray).rename_self(name, None).await.unwrap_err();
        assert!(matches!(err, NestError::Usage(_)), "{name}: {err:?}");
        assert_eq!(
            err.to_string(),
            format!("{name:?} cannot be a name: Rayfish keeps it for devices that have none")
        );
    }
    assert!(ray.take_requests().is_empty());
}

/// No answer in time: Rayfish may have saved the name (it saves before it
/// answers), so that network is "not confirmed", and nothing more is sent:
/// the others are "not tried".
#[tokio::test]
async fn a_timeout_stops_the_rename() {
    let mut status = with_school_starting(None);
    status = status.network(network("club", NetworkRole::Member, vec![]));
    let ray = fake(status);
    ray.once(Kind::of(&set_hostname("x", "y")), Reply::hang());
    let lines = admin(&ray)
        .with_rename_timeout(Duration::from_millis(300))
        .rename_self("tower", None)
        .await
        .unwrap();
    assert_eq!(
        lines,
        vec![
            line("home", "laptop", RenameResult::NotConfirmed),
            line("work", "laptop", RenameResult::NotTried),
            line("club", "laptop", RenameResult::NotTried),
            line("school", "laptop", kept(STILL_STARTING)),
        ]
    );
    assert_eq!(changes(&ray), vec![sent("home", "tower")]);
    assert!(!RenameResult::NotConfirmed.kept_old());
    assert!(RenameResult::NotTried.kept_old());
}

#[tokio::test]
async fn rayfish_not_running_is_a_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let admin = RayAdmin::new(RayClient::new(stale_socket(dir.path())))
        .with_socket_owner(SocketOwner::CurrentUser);
    let err = admin.rename_self("tower", None).await.unwrap_err();
    assert!(matches!(err, NestError::RayUnavailable { .. }), "{err:?}");
    assert!(err.to_string().contains("Rayfish is not running"), "{err}");
}

/// The fake answers a name Rayfish refuses with Rayfish's text
/// (rf:src/daemon/mod.rs:1184-1199), checked before the network.
#[tokio::test]
async fn fake_checks_set_hostname_like_rayfish() {
    let ray = fake(roster());
    let client = RayClient::new(ray.socket());
    let err = client
        .request("set hostname", set_hostname("nowhere", "Bad Name"))
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "Rayfish: invalid hostname (lowercase ASCII, 1-63 chars)"
    );
    let err = client
        .request("set hostname", set_hostname("nowhere", "tower"))
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "Rayfish: network 'nowhere' not found");
    ray.set_auth(Auth::NotOperator);
    let err = client
        .request("set hostname", set_hostname("home", "tower"))
        .await
        .unwrap_err();
    assert!(matches!(err, NestError::RayPermission { .. }), "{err:?}");
    assert!(ray.hostnames_set().is_empty());
}
