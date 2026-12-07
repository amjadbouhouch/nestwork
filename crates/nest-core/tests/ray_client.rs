//! `nest_core::ray` against the fake daemon: transport faults, error mapping,
//! dedupe, online state, name lookup, ping. Slice S1.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// fake Rayfish, test SSH server, engines or Unix sockets.
#![cfg(unix)]

use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::ray::{Conn, Online, RayClient};
use nest_testkit::fake_ray::{
    FakeRay, FakeStatus, Kind, Reply, connection, endpoint_hex, incompatible, ipv6, network, peer,
    short_hex, stale_socket,
};
use ray_proto::ipc::{ConnType, IpcMessage, NetworkRole, PeerState};

fn client(ray: &FakeRay) -> RayClient {
    RayClient::new(ray.socket())
}

/// Same machine (seed 2) on two networks, with different addresses and states.
fn two_network_status() -> FakeStatus {
    let mut on_work = peer(2, Some("desktop"), PeerState::Idle);
    on_work.ipv6 = ipv6(2, 2);
    on_work.is_coordinator = true;
    let mut work = network("work", NetworkRole::Member, vec![on_work]);
    work.my_ipv6 = ipv6(2, 1);
    FakeStatus::new(1)
        .network(network(
            "home",
            NetworkRole::Coordinator,
            vec![
                peer(2, Some("desktop"), PeerState::Active),
                peer(3, None, PeerState::Idle),
            ],
        ))
        .network(work)
}

#[tokio::test]
async fn socket_missing_is_rayfish_not_running() {
    let dir = tempfile::tempdir().unwrap();
    let err = RayClient::new(dir.path().join("nope.sock"))
        .status()
        .await
        .unwrap_err();
    assert!(matches!(err, NestError::RayUnavailable { .. }), "{err:?}");
    assert!(err.to_string().starts_with("Rayfish is not running"));
}

#[tokio::test]
async fn socket_exists_but_connection_refused() {
    let dir = tempfile::tempdir().unwrap();
    let err = RayClient::new(stale_socket(dir.path()))
        .status()
        .await
        .unwrap_err();
    assert!(matches!(err, NestError::RayUnavailable { .. }), "{err:?}");
}

/// Upper bound 7 s, not 5.5: a parallel workspace run can delay wake-ups.
#[tokio::test]
async fn slow_daemon_times_out_within_5s() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::hang());
    let started = Instant::now();
    let err = client(&ray).status().await.unwrap_err();
    let took = started.elapsed();
    assert!(
        matches!(&err, NestError::Timeout { after, .. } if *after == Duration::from_secs(5)),
        "{err:?}"
    );
    assert!(
        took >= Duration::from_millis(4500) && took <= Duration::from_millis(7000),
        "took {took:?}"
    );
    assert_eq!(err.to_string(), "Rayfish status timed out after 5s");
}

#[tokio::test]
async fn delayed_reply_inside_timeout_succeeds() {
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(FakeStatus::new(1)).delay(Duration::from_millis(300)),
    );
    client(&ray).status().await.unwrap();
}

#[tokio::test]
async fn wrong_reply_variant_is_protocol_error() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::ok("hello"));
    let err = client(&ray).status().await.unwrap_err();
    assert!(
        matches!(&err, NestError::Protocol(m) if m.contains("unexpected reply to status")),
        "{err:?}"
    );
}

#[tokio::test]
async fn oversize_frame_is_error_not_panic() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::oversize());
    let err = client(&ray).status().await.unwrap_err();
    assert!(
        matches!(&err, NestError::Protocol(m) if m.contains("larger than")),
        "{err:?}"
    );
}

#[tokio::test]
async fn garbage_frame_is_error_not_panic() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::garbage());
    let err = client(&ray).status().await.unwrap_err();
    assert!(
        matches!(&err, NestError::Protocol(m) if m.contains("cannot decode")),
        "{err:?}"
    );
}

#[tokio::test]
async fn close_without_reply_is_protocol_error() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::close());
    let err = client(&ray).status().await.unwrap_err();
    assert!(
        matches!(&err, NestError::Protocol(m) if m.contains("without replying")),
        "{err:?}"
    );
}

#[tokio::test]
async fn daemon_permission_error_maps_to_ray_permission() {
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::error("permission denied: this user is not authorized to control rayfish."),
    );
    let err = client(&ray).status().await.unwrap_err();
    assert!(
        matches!(&err, NestError::RayPermission { hint } if hint.contains("sudo ray set-operator $USER")),
        "{err:?}"
    );
}

#[tokio::test]
async fn other_daemon_error_passes_through_cleaned() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::error("boom\x1b[2J"));
    let err = client(&ray).status().await.unwrap_err();
    assert_eq!(err.to_string(), "Rayfish: boom?[2J");
}

#[tokio::test]
async fn zero_networks_is_not_an_error() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(FakeStatus::new(1)));
    let o = client(&ray).overview().await.unwrap();
    assert!(o.networks.is_empty());
    assert!(o.machines.is_empty());
    assert_eq!(o.endpoint_id, endpoint_hex(1));
    assert_eq!(o.short_id, short_hex(1));
}

#[tokio::test]
async fn same_peer_in_two_networks_is_one_machine() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(two_network_status()));
    let o = client(&ray).overview().await.unwrap();
    assert_eq!(o.machines.len(), 2, "{:#?}", o.machines);
    let desktop = o.find("desktop").unwrap();
    assert_eq!(desktop.endpoint_id, endpoint_hex(2));
    assert_eq!(desktop.network_names(), ["home", "work"]);
    assert_eq!(desktop.networks[1].ipv6, ipv6(2, 2));
    assert_eq!(desktop.ipv6(), Some(ipv6(1, 2)));
    // Best state wins; the live link's details are kept.
    assert_eq!(desktop.state, Online::Online);
    assert_eq!(desktop.conn, Some(Conn::Direct));
    assert_eq!(desktop.rtt_ms, Some(12.5));
    assert!(desktop.is_coordinator);
    assert!(!desktop.networks[0].is_coordinator && desktop.networks[1].is_coordinator);
    assert_eq!(o.networks[0].peers, 2);
    assert_eq!(o.networks[0].online, 1);
}

#[tokio::test]
async fn peer_without_hostname_shows_short_id() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(two_network_status()));
    let o = client(&ray).overview().await.unwrap();
    let anon = o.machines.iter().find(|m| m.hostname.is_none()).unwrap();
    assert_eq!(anon.name(), short_hex(3));
    assert_eq!(o.find(&short_hex(3)).unwrap().endpoint_id, endpoint_hex(3));
}

#[tokio::test]
async fn idle_peer_is_unknown_not_offline() {
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(FakeStatus::new(1).network(network(
            "home",
            NetworkRole::Member,
            vec![
                peer(2, Some("idle"), PeerState::Idle),
                peer(3, Some("gone"), PeerState::Offline),
            ],
        ))),
    );
    let o = client(&ray).overview().await.unwrap();
    assert_eq!(o.find("idle").unwrap().state, Online::Unknown);
    assert_eq!(o.find("gone").unwrap().state, Online::Offline);
}

#[tokio::test]
async fn incompatible_peer_and_network_are_flagged() {
    let mut old = peer(2, Some("old"), PeerState::Offline);
    old.incompatible = true;
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(FakeStatus::new(1).network(incompatible(
            network("home", NetworkRole::Member, vec![old]),
            4,
            3,
        ))),
    );
    let o = client(&ray).overview().await.unwrap();
    assert!(o.find("old").unwrap().incompatible);
    let mismatch = o.networks[0].incompatible.unwrap();
    assert_eq!((mismatch.network, mismatch.ours), (4, 3));
}

#[tokio::test]
async fn twenty_concurrent_status_calls_one_connection_each() {
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(two_network_status()).delay(Duration::from_millis(50)),
    );
    let c = client(&ray);
    let calls: Vec<_> = (0..20)
        .map(|_| {
            let c = c.clone();
            tokio::spawn(async move { c.status().await })
        })
        .collect();
    for call in calls {
        call.await.unwrap().unwrap();
    }
    assert_eq!(ray.connections(), 20);
    assert_eq!(ray.request_kinds(), vec!["Status"; 20]);
}

#[tokio::test]
async fn ambiguous_peer_name_lists_both() {
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(
            FakeStatus::new(1)
                .network(network(
                    "home",
                    NetworkRole::Member,
                    vec![peer(2, Some("pi"), PeerState::Active)],
                ))
                .network(network(
                    "work",
                    NetworkRole::Member,
                    vec![peer(3, Some("PI"), PeerState::Idle)],
                )),
        ),
    );
    let o = client(&ray).overview().await.unwrap();
    let err = o.find("pi").unwrap_err();
    match &err {
        NestError::AmbiguousPeer { matches, .. } => assert_eq!(matches.len(), 2),
        other => panic!("{other:?}"),
    }
    let msg = err.to_string();
    assert!(
        msg.contains(&short_hex(2)) && msg.contains(&short_hex(3)),
        "{msg}"
    );
    assert!(msg.contains("on home") && msg.contains("on work"), "{msg}");
    // A short id still picks one.
    assert_eq!(o.find(&short_hex(3)).unwrap().endpoint_id, endpoint_hex(3));
}

#[tokio::test]
async fn unknown_peer_name_is_unknown_peer() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(two_network_status()));
    let o = client(&ray).overview().await.unwrap();
    assert!(matches!(
        o.find("nas"),
        Err(NestError::UnknownPeer { name }) if name == "nas"
    ));
    assert!(matches!(o.find("  "), Err(NestError::UnknownPeer { .. })));
    // Lookup by full id and by any network address.
    assert_eq!(o.find(&endpoint_hex(2)).unwrap().name(), "desktop");
    assert_eq!(o.find(&ipv6(2, 2).to_string()).unwrap().name(), "desktop");
}

#[tokio::test]
async fn ping_machine_sends_full_endpoint_id_and_reports_loss() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(two_network_status()));
    ray.on(
        Kind::ping(),
        Reply::ping("desktop", "home", vec![Some(10.0), None, Some(20.0), None]),
    );
    let c = client(&ray);
    let o = c.overview().await.unwrap();
    let r = c
        .ping_machine(o.find("desktop").unwrap(), 4, Duration::from_millis(100))
        .await
        .unwrap();
    assert_eq!((r.sent(), r.received(), r.loss_percent()), (4, 2, 50));
    assert_eq!(r.network, "home");
    let pings: Vec<_> = ray
        .take_requests()
        .into_iter()
        .filter_map(|m| match m {
            IpcMessage::Ping {
                peer,
                count,
                interval_ms,
            } => Some((peer, count, interval_ms)),
            _ => None,
        })
        .collect();
    assert_eq!(pings, [(endpoint_hex(2), 4, 100)]);
}

/// Rayfish's `resolve_peer_name` does not parse IPv6; neither does the fake.
#[tokio::test]
async fn ping_by_mesh_ipv6_is_rejected_like_rayfish() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(two_network_status()));
    ray.on(
        Kind::ping(),
        Reply::ping("desktop", "home", vec![Some(1.0)]),
    );
    let err = client(&ray)
        .ping(&ipv6(1, 2).to_string(), 1, Duration::ZERO)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, NestError::Ray { message } if message == "unknown peer 'fd00::1:2'"),
        "{err:?}"
    );
}

#[tokio::test]
async fn ping_caps_hostile_probe_list_and_count() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(two_network_status()));
    ray.on(
        Kind::ping(),
        Reply::ping("d", "home", vec![Some(f64::NAN); 10_000]),
    );
    let r = client(&ray)
        .ping(&endpoint_hex(2), 1_000, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(r.sent(), 20);
    assert_eq!(r.received(), 0, "NaN RTTs count as lost");
}

#[tokio::test]
async fn ping_unknown_peer_error_from_daemon() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(two_network_status()));
    ray.on(Kind::ping(), Reply::ping("x", "home", vec![Some(1.0)]));
    let err = client(&ray)
        .ping("nas", 1, Duration::ZERO)
        .await
        .unwrap_err();
    assert!(matches!(&err, NestError::Ray { message } if message == "unknown peer 'nas'"));
}

#[tokio::test]
async fn relay_link_type_is_reported() {
    let mut p = peer(2, Some("far"), PeerState::Active);
    p.connection = Some(connection(ConnType::Relay, None));
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(FakeStatus::new(1).network(network("home", NetworkRole::Member, vec![p]))),
    );
    let o = client(&ray).overview().await.unwrap();
    let far = o.find("far").unwrap();
    assert_eq!((far.conn, far.rtt_ms), (Some(Conn::Relay), None));
}
