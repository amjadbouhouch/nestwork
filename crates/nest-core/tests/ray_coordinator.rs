//! `RayAdmin::grant_coordinator`, `cancel_grant` and `coordinators` against
//! the strict fake daemon (slice C-1), asserted field by field with
//! `take_requests()`. Windows: the same tests over the fake's named pipe.

use std::time::Duration;

use nest_core::NestError;
use nest_core::ray::RayClient;
use nest_core::ray::client::OPERATOR_FIX;
use nest_core::ray::mutate::{CoordinatorEntry, Grant, GrantOutcome, RayAdmin, SocketOwner};
use nest_testkit::fake_ray::{
    Auth, FakeAdmins, FakeRay, FakeStatus, Kind, Reply, endpoint_hex, endpoint_id, ipv6, network,
    peer, short_hex, stale_socket,
};
use ray_proto::ipc::{IpcMessage, NetworkRole, PeerState};

/// Self = seed 1 (`laptop`): coordinator of "home" with `desktop` (2,
/// online), `phone` (4, offline) and `tablet` (5, a coordinator already);
/// member of "work" with `server` (3).
fn roster() -> FakeStatus {
    let mut tablet = peer(5, Some("tablet"), PeerState::Idle);
    tablet.is_coordinator = true;
    FakeStatus::new(1)
        .network(network(
            "home",
            NetworkRole::Coordinator,
            vec![
                peer(2, Some("desktop"), PeerState::Active),
                peer(4, Some("phone"), PeerState::Idle),
                tablet,
            ],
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

/// Requests other than `Status`, in order.
fn changes(ray: &FakeRay) -> Vec<IpcMessage> {
    ray.take_requests()
        .into_iter()
        .filter(|m| !matches!(m, IpcMessage::Status))
        .collect()
}

fn add(network: &str, seed: u8) -> String {
    format!("add {network} {}", ipv6(1, seed))
}

fn cancel(network: &str, seed: u8) -> String {
    format!("cancel {network} {}", ipv6(1, seed))
}

/// How the reply names device `seed`.
fn device(name: &str, seed: u8) -> String {
    format!("{name:?} ({})", short_hex(seed))
}

fn outcome(g: Grant) -> GrantOutcome {
    g.outcome
}

/// The admin requests as short strings ("add home fd00::1:2").
fn sent(ray: &FakeRay) -> Vec<String> {
    changes(ray)
        .into_iter()
        .map(|m| match m {
            IpcMessage::AdminAdd { network, identity } => format!("add {network} {identity}"),
            IpcMessage::AdminCancel { network, identity } => {
                format!("cancel {network} {identity}")
            }
            IpcMessage::AdminList { network } => format!("list {network}"),
            other => panic!("unexpected request {other:?}"),
        })
        .collect()
}

#[tokio::test]
async fn grant_to_an_online_member_delivers_the_key() {
    let ray = fake(roster());
    let out = admin(&ray)
        .grant_coordinator("home", "desktop")
        .await
        .unwrap();
    assert_eq!(
        out,
        Grant {
            device: device("desktop", 2),
            outcome: GrantOutcome::Granted
        }
    );
    // The device goes as its mesh address, never as a name.
    assert_eq!(sent(&ray), vec![add("home", 2)]);
    assert_eq!(
        ray.admins("home"),
        FakeAdmins {
            granted: vec![endpoint_hex(2)],
            pending: vec![],
        }
    );
}

#[tokio::test]
async fn grant_to_an_offline_member_waits_and_cancel_drops_it() {
    let ray = fake(roster());
    let a = admin(&ray);
    assert_eq!(
        outcome(a.grant_coordinator("home", "phone").await.unwrap()),
        GrantOutcome::Queued
    );
    assert_eq!(ray.admins("home").pending, vec![endpoint_hex(4)]);
    // Asked again: still waiting, not queued twice.
    assert_eq!(
        outcome(a.grant_coordinator("home", &short_hex(4)).await.unwrap()),
        GrantOutcome::Queued
    );
    assert_eq!(ray.admins("home").pending, vec![endpoint_hex(4)]);
    let canceled = a.cancel_grant("home", "phone").await.unwrap();
    assert_eq!(canceled, device("phone", 4));
    assert_eq!(ray.admins("home"), FakeAdmins::default());
    assert_eq!(
        sent(&ray),
        vec![add("home", 4), add("home", 4), cancel("home", 4)]
    );
    // Nothing waits any more.
    let err = a.cancel_grant("home", "phone").await.unwrap_err();
    assert!(
        matches!(&err, NestError::NoMatch(m) if m.contains("no grant to") && m.contains("is waiting on \"home\"")),
        "{err:?}"
    );
}

#[tokio::test]
async fn not_a_coordinator_sends_nothing() {
    let ray = fake(roster());
    let a = admin(&ray);
    for err in [
        a.grant_coordinator("work", "server").await.unwrap_err(),
        a.cancel_grant("work", "server").await.unwrap_err(),
    ] {
        assert!(
            matches!(&err, NestError::NotCoordinator { network } if network == "work"),
            "{err:?}"
        );
        assert!(
            err.to_string().contains("does not coordinate \"work\""),
            "{err}"
        );
    }
    assert_eq!(sent(&ray), Vec::<String>::new());
}

#[tokio::test]
async fn unknown_device_other_network_and_this_machine_are_refused_unsent() {
    let ray = fake(roster());
    let a = admin(&ray);
    let err = a.grant_coordinator("home", "nobody").await.unwrap_err();
    assert!(matches!(err, NestError::UnknownPeer { .. }), "{err:?}");
    // `server` is on "work" only.
    let err = a.grant_coordinator("home", "server").await.unwrap_err();
    assert!(
        matches!(&err, NestError::NoMatch(m) if m.contains("is not on network \"home\"")),
        "{err:?}"
    );
    for me in ["laptop", "LAPTOP", "self", &endpoint_hex(1), &short_hex(1)] {
        let err = a.grant_coordinator("home", me).await.unwrap_err();
        assert!(
            matches!(&err, NestError::Usage(m) if m.contains("is this machine")),
            "{me}: {err:?}"
        );
    }
    let err = a.grant_coordinator("school", "desktop").await.unwrap_err();
    assert!(matches!(err, NestError::UnknownNetwork { .. }), "{err:?}");
    let err = a.grant_coordinator("", "desktop").await.unwrap_err();
    assert!(matches!(err, NestError::Usage(_)), "{err:?}");
    assert_eq!(sent(&ray), Vec::<String>::new());
}

#[tokio::test]
async fn a_coordinator_already_gets_nothing_and_cannot_be_canceled() {
    let ray = fake(roster());
    let a = admin(&ray);
    assert_eq!(
        outcome(a.grant_coordinator("home", "tablet").await.unwrap()),
        GrantOutcome::Already
    );
    let err = a.cancel_grant("home", "tablet").await.unwrap_err();
    assert!(
        matches!(&err, NestError::NoMatch(m) if m.contains("cannot be undone")),
        "{err:?}"
    );
    assert_eq!(sent(&ray), Vec::<String>::new());
}

#[tokio::test]
async fn cancel_after_delivery_says_it_cannot_be_undone() {
    // Delivered between Status and the cancel: the roster does not show it
    // yet, Rayfish does (rf:src/daemon/mesh/admin.rs:389-392).
    let ray = fake(roster());
    ray.add_admin_grant("home", 4, false);
    let err = admin(&ray).cancel_grant("home", "phone").await.unwrap_err();
    assert!(
        matches!(&err, NestError::NoMatch(m) if m.contains("has the key of \"home\" already")),
        "{err:?}"
    );
    assert_eq!(sent(&ray), vec![cancel("home", 4)]);
}

#[tokio::test]
async fn a_paired_primary_is_named_by_address_not_by_its_ambiguous_id() {
    // `mac` (2) is the user identity `ipad` (6) is paired to: Rayfish's id
    // lookup matches both (rf:src/membership.rs:167-169).
    let mut ipad = peer(6, Some("ipad"), PeerState::Idle);
    ipad.user_identity = Some(endpoint_id(2));
    let status = FakeStatus::new(1).network(network(
        "home",
        NetworkRole::Coordinator,
        vec![peer(2, Some("mac"), PeerState::Active), ipad],
    ));
    let ray = fake(status);
    assert_eq!(
        outcome(admin(&ray).grant_coordinator("home", "mac").await.unwrap()),
        GrantOutcome::Granted
    );
    assert_eq!(sent(&ray), vec![add("home", 2)]);
    let by_id = nest_testkit::fake_ray::RayMessage::AdminAdd {
        network: "home".into(),
        identity: endpoint_hex(2),
    };
    // The id itself would be refused, as Rayfish refuses it.
    let err = RayClient::new(ray.socket())
        .request("admin add", by_id)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("matches multiple devices"),
        "{err}"
    );
}

#[tokio::test]
async fn a_member_named_after_the_address_is_refused() {
    let address = ipv6(1, 2).to_string();
    let status = FakeStatus::new(1).network(network(
        "home",
        NetworkRole::Coordinator,
        vec![
            peer(2, Some("desktop"), PeerState::Active),
            peer(7, Some(&address), PeerState::Idle),
        ],
    ));
    let ray = fake(status);
    let err = admin(&ray)
        .grant_coordinator("home", "desktop")
        .await
        .unwrap_err();
    assert!(
        matches!(&err, NestError::Protocol(m) if m.starts_with("a device on \"home\" uses that device's address as its name")),
        "{err:?}"
    );
    assert_eq!(sent(&ray), Vec::<String>::new());
}

#[tokio::test]
async fn the_device_is_named_as_that_network_names_it() {
    // `desktop` on "work" (listed first), `desktop-1` on "home" after a clash
    // (rf:src/hostname.rs:127-158): the reply names the one on "home".
    let status = FakeStatus::new(1)
        .network(network(
            "work",
            NetworkRole::Member,
            vec![peer(2, Some("desktop"), PeerState::Active)],
        ))
        .network(network(
            "home",
            NetworkRole::Coordinator,
            vec![peer(2, Some("desktop-1"), PeerState::Active)],
        ));
    let ray = fake(status);
    let g = admin(&ray)
        .grant_coordinator("home", "desktop")
        .await
        .unwrap();
    assert_eq!(g.device, device("desktop-1", 2));
    assert_eq!(sent(&ray), vec![add("home", 2)]);
}

#[tokio::test]
async fn no_operator_rights_gets_the_rights_message() {
    let ray = fake(roster());
    ray.set_auth(Auth::NotOperator);
    let a = admin(&ray);
    for err in [
        a.grant_coordinator("home", "desktop").await.unwrap_err(),
        a.cancel_grant("home", "phone").await.unwrap_err(),
    ] {
        match err {
            NestError::RayPermission { hint } => assert_eq!(hint, OPERATOR_FIX),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(ray.admins("home"), FakeAdmins::default());
    // The list still shows the roster's key holders and says why the
    // waiting grants are missing.
    let list = a.coordinators("home").await.unwrap();
    assert_eq!(
        list.entries,
        vec![
            holder("laptop", 1, true, false),
            holder("tablet", 5, false, false)
        ]
    );
    let why = list.waiting_unknown.unwrap();
    assert!(why.contains("not a Rayfish operator"), "{why}");
}

#[tokio::test]
async fn rayfish_not_running_is_clear() {
    let dir = tempfile::tempdir().unwrap();
    let a = RayAdmin::new(RayClient::new(stale_socket(dir.path())))
        .with_socket_owner(SocketOwner::CurrentUser);
    let err = a.grant_coordinator("home", "desktop").await.unwrap_err();
    assert!(matches!(err, NestError::RayUnavailable { .. }), "{err:?}");
    let err = a.coordinators("home").await.unwrap_err();
    assert!(matches!(err, NestError::RayUnavailable { .. }), "{err:?}");
}

#[tokio::test]
async fn no_answer_in_time_is_not_confirmed() {
    let ray = fake(roster());
    ray.on(
        Kind::of(&IpcMessage::AdminAdd {
            network: String::new(),
            identity: String::new(),
        }),
        Reply::hang(),
    );
    let out = admin(&ray)
        .with_grant_timeout(Duration::from_millis(300))
        .grant_coordinator("home", "desktop")
        .await
        .unwrap();
    assert_eq!(out.outcome, GrantOutcome::NotConfirmed);
    assert_eq!(out.device, device("desktop", 2));
}

#[tokio::test]
async fn rayfish_replies_after_the_key_left_are_read_right() {
    let kind = Kind::of(&IpcMessage::AdminAdd {
        network: String::new(),
        identity: String::new(),
    });
    let ray = fake(roster());
    // rf:src/daemon/mesh/admin.rs:472-476
    ray.once(
        kind.clone(),
        Reply::error(
            "peer saved the network key, but confirming publication of the grant failed: \
             timed out waiting for the signed network record",
        ),
    );
    match outcome(
        admin(&ray)
            .grant_coordinator("home", "desktop")
            .await
            .unwrap(),
    ) {
        GrantOutcome::Unpublished { reason } => {
            assert!(reason.starts_with("peer saved the network key"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
    // The grant recorded, its roster snapshot not saved
    // (`unsaved_snapshot_error`, rf:src/daemon/mesh/admin.rs:443,
    // rf:src/daemon/mesh/publish.rs:811-814): the device holds the key.
    ray.once(
        kind.clone(),
        Reply::error(
            "could not save the updated roster for 'home'; it is not published yet and will be \
             retried",
        ),
    );
    match outcome(
        admin(&ray)
            .grant_coordinator("home", "desktop")
            .await
            .unwrap(),
    ) {
        GrantOutcome::Unpublished { reason } => {
            assert!(
                reason.starts_with("could not save the updated roster"),
                "{reason}"
            )
        }
        other => panic!("{other:?}"),
    }
    // Status said coordinator, Rayfish says not (rf:src/daemon/mesh/admin.rs:215-218).
    ray.once(
        kind,
        Reply::error("only a coordinator (network key holder) can grant admin"),
    );
    let err = admin(&ray)
        .grant_coordinator("home", "desktop")
        .await
        .unwrap_err();
    assert!(matches!(err, NestError::NotCoordinator { .. }), "{err:?}");
}

fn holder(name: &str, seed: u8, this_device: bool, waiting: bool) -> CoordinatorEntry {
    CoordinatorEntry {
        name: name.into(),
        short_id: short_hex(seed),
        endpoint_id: Some(endpoint_hex(seed)),
        this_device,
        waiting,
    }
}

#[tokio::test]
async fn list_shows_every_key_holder_and_the_waiting_grants() {
    let ray = fake(roster());
    ray.add_admin_grant("home", 2, false);
    ray.add_admin_grant("home", 4, true);
    // Granted once, then it left: Rayfish still lists it; Nestwork does not.
    ray.add_admin_grant("home", 9, false);
    let list = admin(&ray).coordinators("home").await.unwrap();
    assert!(list.this_coordinates);
    assert_eq!(list.waiting_unknown, None);
    assert_eq!(
        list.entries,
        vec![
            holder("laptop", 1, true, false),
            // The roster's coordinator (made by another device).
            holder("tablet", 5, false, false),
            // Granted from here; the roster does not mark it yet.
            holder("desktop", 2, false, false),
            holder("phone", 4, false, true),
        ]
    );
    assert_eq!(sent(&ray), vec!["list home".to_owned()]);
}

#[tokio::test]
async fn a_member_lists_the_roster_coordinators_without_operator_rights() {
    let mut boss = peer(3, Some("server"), PeerState::Idle);
    boss.is_coordinator = true;
    let status = FakeStatus::new(1).network(network("work", NetworkRole::Member, vec![boss]));
    let ray = fake(status);
    ray.set_auth(Auth::NotOperator);
    let list = admin(&ray).coordinators("work").await.unwrap();
    assert!(!list.this_coordinates);
    assert_eq!(list.entries, vec![holder("server", 3, false, false)]);
    assert_eq!(sent(&ray), Vec::<String>::new());
}
