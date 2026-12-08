//! `RayAdmin::create_network`, `up`, `down` against the strict fake daemon:
//! every request is asserted field by field with `take_requests()`.
//! Slice S-M1 (apm NW-20). Windows (X-W2): the same tests over the fake's
//! named pipe; the Unix socket-owner check stays Unix-only.

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::path::Path;
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::ray::RayClient;
use nest_core::ray::client::{APP_MODE_FIX, OPERATOR_FIX};
use nest_core::ray::mutate::{RayAdmin, SocketOwner};
use nest_testkit::fake_ray::{Auth, FakeRay, FakeStatus, Kind, Reply, ipv6, network, stale_socket};
use ray_proto::GroupMode;
use ray_proto::ipc::{IpcMessage, NetworkRole};

/// Self = seed 1, coordinator of "home"; "old" is saved but not active.
fn roster() -> FakeStatus {
    let mut r = FakeStatus::new(1).network(network("home", NetworkRole::Coordinator, vec![]));
    r.inactive_networks = vec![("old".into(), Some("restore failed".into()))];
    r
}

fn fake() -> FakeRay {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(roster()));
    ray
}

/// Admin that trusts the fake's socket (owned by the test user).
fn admin(ray: &FakeRay) -> RayAdmin {
    RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser)
}

fn create_sample() -> IpcMessage {
    IpcMessage::Create {
        mode: GroupMode::Restricted,
        name: None,
        hostname: None,
        transport: None,
    }
}

#[cfg(unix)]
fn running_as_root(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.uid() == 0)
}

/// The one request the fake decoded, asserted to be `Create` with these fields.
fn assert_create(req: &IpcMessage, want_name: &str, want_hostname: Option<&str>) {
    match req {
        IpcMessage::Create {
            mode,
            name,
            hostname,
            transport,
        } => {
            assert_eq!(*mode, GroupMode::Restricted, "closed network");
            assert_eq!(name.as_deref(), Some(want_name));
            assert_eq!(hostname.as_deref(), want_hostname);
            assert!(transport.is_none(), "{transport:?}");
        }
        other => panic!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// create

#[tokio::test]
async fn create_network_sends_closed_create_and_returns_name_and_ipv6() {
    let ray = fake();
    let created = admin(&ray)
        .create_network("lab", Some("mbp"))
        .await
        .unwrap();
    assert_eq!(created.name, "lab");
    assert_eq!(created.my_ipv6, ipv6(1, 1).to_string());
    let reqs = ray.take_requests();
    assert_eq!(reqs.len(), 1, "one request, no Status: {reqs:?}");
    assert_create(&reqs[0], "lab", Some("mbp"));

    // No hostname: Rayfish picks its default.
    admin(&ray).create_network("lab2", None).await.unwrap();
    let reqs = ray.take_requests();
    assert_eq!(reqs.len(), 1);
    assert_create(&reqs[0], "lab2", None);
    assert_eq!(ray.created_networks(), ["lab", "lab2"]);
}

#[tokio::test]
async fn create_network_bad_name_or_hostname_is_local_error_nothing_sent() {
    let ray = fake();
    let long = "x".repeat(64);
    for (name, want) in [
        ("", "give a network name"),
        (long.as_str(), "too long"),
        ("lab\x1b[2J", "control or invisible"),
        ("lab\n", "control or invisible"),
        ("la\u{202E}b", "control or invisible"),
        ("la\u{200D}b", "control or invisible"),
        ("Lab", "lowercase letters"),
        ("my lab", "lowercase letters"),
        ("lab.home", "lowercase letters"),
        ("-lab", "lowercase letters"),
        ("lab-", "lowercase letters"),
        ("läb", "lowercase letters"),
    ] {
        let err = admin(&ray).create_network(name, None).await.unwrap_err();
        assert!(matches!(err, NestError::Usage(_)), "{name:?}: {err:?}");
        let text = err.to_string();
        assert!(text.contains(want), "{name:?}: {text}");
        assert!(
            !text.contains('\x1b') && !text.contains('\u{202E}') && !text.contains('\n'),
            "{text:?}"
        );
    }
    for hostname in ["", "MBP", "mbp.local", &"h".repeat(64), "m\u{202E}bp"] {
        let err = admin(&ray)
            .create_network("lab", Some(hostname))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, NestError::Usage(m) if m.contains("hostname")),
            "{hostname:?}: {err:?}"
        );
    }
    assert_eq!(ray.connections(), 0, "nothing may reach the daemon");
}

#[tokio::test]
async fn create_network_name_in_use_passes_rayfish_text() {
    let ray = fake();
    let err = admin(&ray).create_network("home", None).await.unwrap_err();
    match &err {
        // rf:src/daemon/network_registry.rs:1375-1378
        NestError::Ray { message } => assert_eq!(message, "network 'home' already active"),
        other => panic!("{other:?}"),
    }
    let err = admin(&ray).create_network("old", None).await.unwrap_err();
    match &err {
        // rf:src/daemon/network_registry.rs:1379-1383
        NestError::Ray { message } => assert_eq!(
            message,
            "network name 'old' belongs to a saved network that is not active \
             (see `ray status`); choose another name"
        ),
        other => panic!("{other:?}"),
    }
    // Two creates of one name: the second is refused by Rayfish.
    admin(&ray).create_network("lab", None).await.unwrap();
    assert!(matches!(
        admin(&ray).create_network("lab", None).await,
        Err(NestError::Ray { message }) if message == "network 'lab' already active"
    ));
    let reqs = ray.take_requests();
    assert_eq!(reqs.len(), 4);
    assert_create(&reqs[0], "home", None);

    // Daemon text is cleaned: no escape or newline reaches a label.
    ray.once(
        Kind::of(&create_sample()),
        Reply::error("network 'lab' already active\x1b[31m\nrun \u{202E}this"),
    );
    match admin(&ray).create_network("lab3", None).await.unwrap_err() {
        NestError::Ray { message } => {
            assert_eq!(message, "network 'lab' already active?[31m?run ?this")
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn create_network_reply_is_cleaned_and_checked() {
    let ray = fake();
    ray.once(
        Kind::of(&create_sample()),
        Reply::with(|| IpcMessage::Created {
            name: "la\u{202E}b\x1b".into(),
            network_key: nest_testkit::fake_ray::endpoint_id(9),
            my_ipv6: ipv6(1, 1),
        }),
    );
    let created = admin(&ray).create_network("lab", None).await.unwrap();
    assert_eq!(created.name, "la?b?");
    // A reply of the wrong kind is a protocol error, not success.
    ray.once(Kind::of(&create_sample()), Reply::ok("sure"));
    assert!(matches!(
        admin(&ray).create_network("lab", None).await,
        Err(NestError::Protocol(m)) if m.contains("create network")
    ));
}

#[tokio::test]
async fn create_network_named_any_is_refused_locally() {
    let ray = fake();
    let err = admin(&ray).create_network("any", None).await.unwrap_err();
    match &err {
        NestError::Usage(m) => {
            assert!(m.contains("reserved"), "{m}");
            assert!(m.contains("every network"), "{m}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(ray.connections(), 0, "nothing may reach the daemon");

    // Only the exact name is reserved; a hostname `any` is fine.
    admin(&ray)
        .create_network("any2", Some("any"))
        .await
        .unwrap();
    let reqs = ray.take_requests();
    assert_eq!(reqs.len(), 1);
    assert_create(&reqs[0], "any2", Some("any"));
}

// ---------------------------------------------------------------------------
// up / down

#[tokio::test]
async fn up_and_down_send_exact_requests_and_pass_rayfish_replies() {
    let ray = fake(); // data plane up
    let a = admin(&ray);

    // Already active: Rayfish's own no-op text, as success.
    assert_eq!(a.up().await.unwrap(), "already up");
    assert_eq!(
        a.down().await.unwrap(),
        "VPN on standby (still connected to peers)"
    );
    assert!(!ray.is_active());
    // Already on standby: no-op, as success.
    assert_eq!(a.down().await.unwrap(), "already on standby");
    assert_eq!(a.up().await.unwrap(), "VPN up");
    assert!(ray.is_active());

    let reqs = ray.take_requests();
    assert_eq!(reqs.len(), 4, "{reqs:?}");
    for (i, req) in reqs.iter().enumerate() {
        match (i, req) {
            // `Up` never changes the default hostname.
            (0 | 3, IpcMessage::Up { hostname }) => assert!(hostname.is_none()),
            (1 | 2, IpcMessage::Down) => {}
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn up_message_with_warnings_stays_one_line() {
    let ray = fake();
    ray.once(
        Kind::of(&IpcMessage::Up { hostname: None }),
        // rf:src/daemon/mesh/runtime.rs:1502-1506
        Reply::ok("VPN up. Some things need attention:\n  - failed to load the pf anchor"),
    );
    let msg = admin(&ray).up().await.unwrap();
    assert!(
        msg.starts_with("VPN up. Some things need attention:"),
        "{msg}"
    );
    assert!(!msg.contains('\n'), "{msg:?}");
}

#[tokio::test]
async fn app_mode_refuses_up_and_down_with_typed_error() {
    let ray = fake();
    ray.set_app_mode(true);
    for result in [admin(&ray).up().await, admin(&ray).down().await] {
        let err = result.unwrap_err();
        assert!(matches!(err, NestError::RayManagedByApp), "{err:?}");
        assert!(
            err.to_string()
                .contains("Use the Rayfish app to connect or disconnect"),
            "{err}"
        );
    }
    assert!(ray.is_active(), "nothing changed");
    // The requests did reach the daemon: Rayfish refused them.
    assert_eq!(ray.request_kinds(), ["Up", "Down"]);

    // Another macOS user than the app's: the permission fix comes first, as
    // in Rayfish (rf:src/daemon/mesh/bootstrap.rs:1579).
    ray.set_auth(Auth::AppOtherUser);
    match admin(&ray).down().await.unwrap_err() {
        NestError::RayPermission { hint } => assert_eq!(hint, APP_MODE_FIX),
        other => panic!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// permission, socket, daemon

#[tokio::test]
async fn not_operator_gets_permission_hint_for_create_up_down() {
    let ray = fake();
    ray.set_auth(Auth::NotOperator);
    let a = admin(&ray);
    for result in [
        a.create_network("lab", None).await.map(|_| String::new()),
        a.up().await,
        a.down().await,
    ] {
        match result.unwrap_err() {
            NestError::RayPermission { hint } => assert_eq!(hint, OPERATOR_FIX),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(ray.request_kinds(), ["Create", "Up", "Down"]);
    assert!(ray.is_active());
    assert!(ray.created_networks().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn socket_not_root_owned_refuses_before_sending() {
    let ray = fake();
    if running_as_root(ray.socket()) {
        eprintln!("skipped: running as root, the fake socket is root-owned");
        return;
    }
    let strict = RayAdmin::new(RayClient::new(ray.socket())); // root required
    let results = [
        strict
            .create_network("lab", None)
            .await
            .map(|_| String::new()),
        strict.up().await,
        strict.down().await,
    ];
    for r in results {
        match r.unwrap_err() {
            NestError::RaySocketUntrusted { reason, .. } => {
                assert!(reason.contains("not root"), "{reason}")
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(ray.connections(), 0, "no connection may be opened");

    // A symlink to a trusted socket is refused too.
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("ray.sock");
    std::os::unix::fs::symlink(ray.socket(), &link).unwrap();
    let via_link = RayAdmin::new(RayClient::new(&link)).with_socket_owner(SocketOwner::CurrentUser);
    assert!(matches!(
        via_link.down().await,
        Err(NestError::RaySocketUntrusted { reason, .. }) if reason == "is a symbolic link"
    ));
    assert_eq!(ray.connections(), 0);
}

#[tokio::test]
async fn daemon_never_answering_times_out() {
    let ray = fake();
    let timeout = Duration::from_millis(300);
    ray.once(Kind::of(&IpcMessage::Up { hostname: None }), Reply::hang());
    ray.once(Kind::of(&IpcMessage::Down), Reply::hang());
    ray.once(Kind::of(&create_sample()), Reply::hang());
    let a = admin(&ray)
        .with_up_down_timeout(timeout)
        .with_create_timeout(timeout);
    assert_times_out("Rayfish up", timeout, a.up()).await;
    assert_times_out("Rayfish down", timeout, a.down()).await;
    assert_times_out("Rayfish create network", timeout, async {
        a.create_network("lab", None).await.map(|c| c.name)
    })
    .await;
}

async fn assert_times_out(
    op: &str,
    timeout: Duration,
    fut: impl Future<Output = nest_core::Result<String>>,
) {
    let start = Instant::now();
    let err = fut.await.unwrap_err();
    let took = start.elapsed();
    assert!(
        matches!(&err, NestError::Timeout { op: o, after } if o == op && *after == timeout),
        "{err:?}"
    );
    assert!(took >= timeout, "{op}: {took:?}");
    // Margin for a loaded machine; the default timeouts are 15 s / 30 s.
    assert!(took < Duration::from_secs(5), "{op}: {took:?}");
}

#[tokio::test]
async fn daemon_not_running_is_ray_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    for socket in [dir.path().join("missing.sock"), stale_socket(dir.path())] {
        let a = RayAdmin::new(RayClient::new(&socket)).with_socket_owner(SocketOwner::CurrentUser);
        let results = [
            a.create_network("lab", None).await.map(|_| String::new()),
            a.up().await,
            a.down().await,
        ];
        for r in results {
            assert!(
                matches!(r, Err(NestError::RayUnavailable { .. })),
                "{}: {r:?}",
                socket.display()
            );
        }
    }
}
