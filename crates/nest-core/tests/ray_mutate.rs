//! `nest_core::ray::mutate` against the strict fake daemon: every request is
//! asserted field by field with `take_requests()`. Slice S2.

use std::fmt::Debug;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::ray::RayClient;
use nest_core::ray::client::{APP_MODE_FIX, OPERATOR_FIX};
use nest_core::ray::mutate::{
    FirewallRule, InviteCode, InviteOptions, JoinOptions, JoinOutcome, KickOutcome, PortProtocol,
    RayAdmin, RevokeOutcome, SocketOwner,
};
use nest_testkit::fake_ray::{
    Auth, FakeInvite, FakeRay, FakeStatus, Kind, Reply, endpoint_hex, endpoint_id, invite_code,
    ipv6, network, peer, short_hex,
};
use ray_proto::ipc::{IpcMessage, NetworkRole, PeerState};

/// Self = seed 1, coordinator of "home"; member of "work".
/// home: desktop (2), seed 3 (no name), boss (4, co-coordinator).
fn roster() -> FakeStatus {
    let mut boss = peer(4, Some("boss"), PeerState::Idle);
    boss.is_coordinator = true;
    let mut on_work = peer(2, Some("desktop"), PeerState::Idle);
    on_work.ipv6 = ipv6(2, 2);
    FakeStatus::new(1)
        .network(network(
            "home",
            NetworkRole::Coordinator,
            vec![
                peer(2, Some("desktop"), PeerState::Active),
                peer(3, None, PeerState::Idle),
                boss,
            ],
        ))
        .network(network("work", NetworkRole::Member, vec![on_work]))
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

/// Requests other than `Status`, in order.
fn changes(ray: &FakeRay) -> Vec<IpcMessage> {
    ray.take_requests()
        .into_iter()
        .filter(|m| !matches!(m, IpcMessage::Status))
        .collect()
}

fn running_as_root(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.uid() == 0)
}

// ---------------------------------------------------------------------------
// tracing capture (no tracing-subscriber dependency)

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<String>>);

struct Visit<'a>(&'a Mutex<String>);

impl tracing::field::Visit for Visit<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn Debug) {
        let mut s = self.0.lock().unwrap();
        s.push_str(&format!("{}={:?} ", field.name(), value));
    }
}

impl tracing::Subscriber for Capture {
    /// `sometimes`, not `always`: tracing caches a callsite's interest
    /// process-wide, and other test threads run with no subscriber. With
    /// `sometimes`, every event asks the current (thread-local) dispatcher.
    fn register_callsite(
        &self,
        _: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }
    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, attrs: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        attrs.record(&mut Visit(&self.0));
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut Visit(&self.0));
    }
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        self.0.lock().unwrap().push_str(event.metadata().name());
        event.record(&mut Visit(&self.0));
        self.0.lock().unwrap().push('\n');
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

// ---------------------------------------------------------------------------
// invite codes

#[tokio::test]
async fn invalid_truncated_or_too_long_invite_is_local_error_nothing_sent() {
    let ray = fake();
    let good = invite_code(200, 7, 9);
    assert!(good.len() <= 120, "{}", good.len());
    let truncated = &good[..good.len() - 3];
    let mut flipped = good.clone().into_bytes();
    let last = flipped.len() - 1;
    flipped[last] = if flipped[last] == b'2' { b'3' } else { b'2' };
    let flipped = String::from_utf8(flipped).unwrap();
    let too_long = "2".repeat(121);
    let bad_chars = format!("{}0OIl", &good[..20]); // 0 O I l are not base58

    for (code, want) in [
        (truncated, "copied in full"),
        (flipped.as_str(), "copied in full"),
        (too_long.as_str(), "too long"),
        (bad_chars.as_str(), "not a Rayfish invite"),
        ("", "empty"),
        ("   ", "empty"),
    ] {
        let err = InviteCode::parse(code).unwrap_err();
        assert!(matches!(err, NestError::InvalidInvite { .. }), "{err:?}");
        let text = err.to_string();
        assert!(text.contains(want), "{code:?}: {text}");
        if code.trim().len() > 4 {
            assert!(!text.contains(code.trim()), "code echoed: {text}");
            assert!(
                !text.contains(&code.trim()[..8]),
                "code part echoed: {text}"
            );
        }
    }
    // A bare network key (what `ray join` also accepts) is not an invite.
    assert!(InviteCode::parse(&endpoint_hex(9)).is_err());
    // 121 chars that would otherwise be valid base58 are cut before decode.
    let long_valid = format!("{good}{}", "2".repeat(121 - good.len()));
    assert!(matches!(
        InviteCode::parse(&long_valid),
        Err(NestError::InvalidInvite { reason }) if reason.starts_with("too long")
    ));
    assert_eq!(ray.connections(), 0, "nothing may reach the daemon");
    assert!(InviteCode::parse(&format!("  {good}\n")).is_ok());
}

#[tokio::test]
async fn invite_code_never_in_logs_or_errors() {
    let capture = Capture::default();
    // tracing-core caches each callsite's interest process-wide. With exactly
    // one registered dispatcher it computes that interest from the default
    // dispatcher of whichever thread hits the callsite first
    // (tracing-core 0.1.36 callsite.rs `Rebuilder::JustOne`), so a callsite
    // first hit by another test thread (no subscriber) was cached "never".
    // A second live dispatcher switches tracing to asking every registered
    // dispatcher; Capture answers `sometimes`, so each event then asks this
    // thread's dispatcher, whatever the test order.
    let _second = tracing::Dispatch::new(Capture::default());
    let _guard = tracing::subscriber::set_default(capture.clone());
    let ray = fake();
    let admin = admin(&ray);

    let created = admin
        .invite_create("home", InviteOptions::default())
        .await
        .unwrap();
    let code = created.code.clone();
    assert!(!format!("{created:?}").contains(&code));

    // Join with that code: daemon refuses, then a hang hits the timeout.
    let parsed = InviteCode::parse(&code).unwrap();
    assert!(!format!("{parsed:?}").contains(&code));
    ray.once(
        Kind::of(&join_sample()),
        Reply::error("join denied: invite rejected: invite expired"),
    );
    let e1 = admin
        .join(&parsed, JoinOptions::default())
        .await
        .unwrap_err();
    ray.once(Kind::of(&join_sample()), Reply::hang());
    let e2 = admin
        .clone()
        .with_join_timeout(Duration::from_millis(200))
        .join(&parsed, JoinOptions::default())
        .await
        .unwrap_err();
    let bad = InviteCode::parse(&code[..code.len() - 1]).unwrap_err();

    let logs = capture.0.lock().unwrap().clone();
    assert!(logs.contains("code_len"), "logging must run: {logs}");
    for text in [
        logs,
        e1.to_string(),
        format!("{e1:?}"),
        e2.to_string(),
        format!("{e2:?}"),
        bad.to_string(),
        format!("{bad:?}"),
    ] {
        assert!(!text.contains(&code), "invite code leaked: {text}");
        assert!(
            !text.contains(&code[..12]),
            "invite code part leaked: {text}"
        );
    }
}

fn join_sample() -> IpcMessage {
    IpcMessage::Join {
        network_key: String::new(),
        name: None,
        hostname: None,
        transport: None,
        invite: None,
        coordinator: None,
        auto_accept_firewall: false,
        auto_accept_files: false,
    }
}

// ---------------------------------------------------------------------------
// join

#[tokio::test]
async fn join_sends_decoded_invite_like_ray_join() {
    let ray = fake();
    ray.once(
        Kind::of(&join_sample()),
        Reply::joined("office", ipv6(9, 1)),
    );
    let code = InviteCode::parse(&invite_code(200, 7, 9)).unwrap();
    let out = admin(&ray)
        .join(
            &code,
            JoinOptions {
                name: Some("office".into()),
                hostname: Some("laptop-2".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        out,
        JoinOutcome::Joined {
            network: "office".into(),
            my_ipv6: ipv6(9, 1).to_string()
        }
    );
    let sent = changes(&ray);
    assert_eq!(sent.len(), 1, "{sent:?}");
    match &sent[0] {
        IpcMessage::Join {
            network_key,
            name,
            hostname,
            transport,
            invite,
            coordinator,
            auto_accept_firewall,
            auto_accept_files,
        } => {
            assert_eq!(network_key, &endpoint_hex(200));
            assert_eq!(name.as_deref(), Some("office"));
            assert_eq!(hostname.as_deref(), Some("laptop-2"));
            assert!(transport.is_none());
            assert_eq!(invite.as_deref(), Some(&[9u8; 16][..]));
            assert_eq!(coordinator.map(|c| c.to_string()), Some(endpoint_hex(7)));
            assert!(!auto_accept_firewall && !auto_accept_files);
        }
        other => panic!("{other:?}"),
    }

    // Closed network: queued for approval (`Ok`).
    ray.once(
        Kind::of(&join_sample()),
        Reply::ok("join requested; waiting for the coordinator to accept"),
    );
    let out = admin(&ray)
        .join(&code, JoinOptions::default())
        .await
        .unwrap();
    assert!(matches!(out, JoinOutcome::Queued { message } if message.contains("waiting")));
}

#[tokio::test]
async fn expired_or_used_invite_passes_daemon_error_through() {
    let ray = fake();
    let code = InviteCode::parse(&invite_code(200, 7, 9)).unwrap();
    // Rayfish's wording (rf:src/invite.rs:111-117).
    for reason in ["invite expired", "invite already used", "invite revoked"] {
        ray.once(
            Kind::of(&join_sample()),
            Reply::error(format!("join denied: invite rejected: {reason}")),
        );
        let err = admin(&ray)
            .join(&code, JoinOptions::default())
            .await
            .unwrap_err();
        match &err {
            NestError::Ray { message } => {
                assert_eq!(message, &format!("join denied: invite rejected: {reason}"))
            }
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn join_times_out_after_join_timeout() {
    let ray = fake();
    let code = InviteCode::parse(&invite_code(200, 7, 9)).unwrap();
    ray.once(Kind::of(&join_sample()), Reply::hang());
    let start = Instant::now();
    let err = admin(&ray)
        .with_join_timeout(Duration::from_millis(300))
        .join(&code, JoinOptions::default())
        .await
        .unwrap_err();
    let took = start.elapsed();
    assert!(
        matches!(&err, NestError::Timeout { op, after } if op == "Rayfish join" && *after == Duration::from_millis(300)),
        "{err:?}"
    );
    assert!(took >= Duration::from_millis(300), "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");

    // Join uses its own timeout, not the client's 5 s default: a client
    // timeout of 100 ms does not cut a join answered after 400 ms.
    ray.once(
        Kind::of(&join_sample()),
        Reply::joined("office", ipv6(9, 1)).delay(Duration::from_millis(400)),
    );
    let slow_ok =
        RayAdmin::new(RayClient::new(ray.socket()).with_timeout(Duration::from_millis(100)))
            .with_socket_owner(SocketOwner::CurrentUser)
            .with_join_timeout(Duration::from_secs(10))
            .join(&code, JoinOptions::default())
            .await;
    assert!(slow_ok.is_ok(), "{slow_ok:?}");
}

// ---------------------------------------------------------------------------
// socket checks

#[tokio::test]
async fn socket_owned_by_non_root_refuses_mutation_but_reads_work() {
    let ray = fake();
    if running_as_root(ray.socket()) {
        eprintln!("skipped: running as root, the fake socket is root-owned");
        return;
    }
    ray.set_pending("home", vec![(5, Some("newbox"))]);
    let strict = RayAdmin::new(RayClient::new(ray.socket())); // root required
    let err = strict
        .invite_create("home", InviteOptions::default())
        .await
        .unwrap_err();
    match &err {
        NestError::RaySocketUntrusted { reason, .. } => {
            assert!(reason.contains("not root"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
    let code = InviteCode::parse(&invite_code(200, 7, 9)).unwrap();
    assert!(matches!(
        strict.join(&code, JoinOptions::default()).await,
        Err(NestError::RaySocketUntrusted { .. })
    ));
    assert!(matches!(
        strict.ssh_grant("home", "desktop", vec![]).await,
        Err(NestError::RaySocketUntrusted { .. })
    ));
    assert!(changes(&ray).is_empty(), "no change may be sent");

    // Reads still work through the same admin.
    let reqs = strict.requests("home").await.unwrap();
    assert_eq!(reqs.len(), 1);
    assert!(strict.ssh_status().await.is_ok());
    assert!(strict.client().status().await.is_ok());
}

#[tokio::test]
async fn symlinked_socket_is_refused() {
    let ray = fake();
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("ray.sock");
    std::os::unix::fs::symlink(ray.socket(), &link).unwrap();
    let via_link = RayAdmin::new(RayClient::new(&link)).with_socket_owner(SocketOwner::CurrentUser);
    let err = via_link
        .invite_create("home", InviteOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, NestError::RaySocketUntrusted { reason, .. } if reason == "is a symbolic link"),
        "{err:?}"
    );
    assert!(changes(&ray).is_empty());
    // Reads through the link are fine.
    assert!(via_link.ssh_status().await.is_ok());

    // A regular file is not a socket.
    let file = dir.path().join("file.sock");
    std::fs::write(&file, b"").unwrap();
    let err = RayAdmin::new(RayClient::new(&file))
        .with_socket_owner(SocketOwner::CurrentUser)
        .invite_revoke("home", "a1")
        .await
        .unwrap_err();
    // The Status read fails first on a plain file; the socket check never
    // lets a change through either way.
    assert!(!matches!(err, NestError::Ray { .. }), "{err:?}");
    let err = nest_core::ray::mutate::check_socket(&file, 0).unwrap_err();
    assert!(
        matches!(&err, NestError::RaySocketUntrusted { reason, .. } if reason == "is not a socket"),
        "{err:?}"
    );
}

// ---------------------------------------------------------------------------
// permission

#[tokio::test]
async fn operator_not_set_gives_permission_hint() {
    let ray = fake();
    ray.set_auth(Auth::NotOperator);
    let err = admin(&ray)
        .invite_create("home", InviteOptions::default())
        .await
        .unwrap_err();
    match &err {
        NestError::RayPermission { hint } => assert_eq!(hint, OPERATOR_FIX),
        other => panic!("{other:?}"),
    }
    assert!(
        err.to_string().contains("sudo ray set-operator $USER"),
        "{err}"
    );
    // The fake refused like Rayfish: the request reached it and was denied.
    assert_eq!(ray.request_kinds(), ["Status", "InviteCreate"]);
    // Reads stay open for a non-operator.
    assert!(admin(&ray).requests("home").await.is_ok());
    assert!(admin(&ray).ssh_status().await.is_ok());

    // macOS app mode: the other fix.
    ray.set_auth(Auth::AppOtherUser);
    let err = admin(&ray)
        .ssh_grant("home", "desktop", vec![])
        .await
        .unwrap_err();
    match &err {
        NestError::RayPermission { hint } => assert_eq!(hint, APP_MODE_FIX),
        other => panic!("{other:?}"),
    }
    assert!(
        err.to_string()
            .contains("Connect the Rayfish app as this user")
    );
}

// ---------------------------------------------------------------------------
// invites

#[tokio::test]
async fn invite_create_sends_exact_request_and_returns_code_once() {
    let ray = fake();
    let created = admin(&ray)
        .invite_create(
            "home",
            InviteOptions {
                expires: Some(Duration::from_secs(3_600)),
                hostname: Some("printer".into()),
                reusable: false,
            },
        )
        .await
        .unwrap();
    assert!(InviteCode::parse(&created.code).is_ok());
    assert_eq!(created.expires_secs, 3_600);
    match changes(&ray).as_slice() {
        [
            IpcMessage::InviteCreate {
                network,
                expires_secs,
                hostname,
                reusable,
            },
        ] => {
            assert_eq!(network, "home");
            assert_eq!(*expires_secs, 3_600);
            assert_eq!(hostname.as_deref(), Some("printer"));
            assert!(!reusable);
        }
        other => panic!("{other:?}"),
    }
    // Defaults: 7 d single-use, 30 d reusable (Rayfish's own).
    admin(&ray)
        .invite_create("home", InviteOptions::default())
        .await
        .unwrap();
    admin(&ray)
        .invite_create(
            "home",
            InviteOptions {
                reusable: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let secs: Vec<(u64, bool)> = changes(&ray)
        .iter()
        .map(|m| match m {
            IpcMessage::InviteCreate {
                expires_secs,
                reusable,
                ..
            } => (*expires_secs, *reusable),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(secs, [(7 * 86_400, false), (30 * 86_400, true)]);

    // A daemon reply that is not a valid code is refused, not printed.
    ray.once(
        Kind::of(&IpcMessage::InviteCreate {
            network: String::new(),
            expires_secs: 0,
            hostname: None,
            reusable: false,
        }),
        Reply::with(|| IpcMessage::InviteCreated {
            code: "\x1b]0;pwned\x07".into(),
            id: "x".into(),
            expires_secs: 1,
        }),
    );
    let err = admin(&ray)
        .invite_create("home", InviteOptions::default())
        .await
        .unwrap_err();
    assert!(matches!(err, NestError::Protocol(_)), "{err:?}");
}

#[tokio::test]
async fn reusable_with_hostname_is_local_error() {
    let ray = fake();
    let err = admin(&ray)
        .invite_create(
            "home",
            InviteOptions {
                reusable: true,
                hostname: Some("printer".into()),
                expires: None,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, NestError::Usage(ref m) if m.contains("reusable")),
        "{err:?}"
    );
    assert_eq!(ray.connections(), 0);
}

#[tokio::test]
async fn unknown_network_is_clear_error() {
    let ray = fake();
    let err = admin(&ray)
        .invite_create("hmoe", InviteOptions::default())
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        r#"no network named "hmoe" on this machine; its networks: "home", "work""#
    );
    for e in [
        admin(&ray).invite_list("hmoe").await.unwrap_err(),
        admin(&ray).requests("hmoe").await.unwrap_err(),
        admin(&ray)
            .ssh_grant("hmoe", "desktop", vec![])
            .await
            .unwrap_err(),
        admin(&ray)
            .kick("hmoe", "desktop", false)
            .await
            .unwrap_err(),
    ] {
        assert!(matches!(e, NestError::UnknownNetwork { .. }), "{e:?}");
    }
    assert!(changes(&ray).is_empty());

    // And the fake refuses it like Rayfish if a request slips past Status.
    let stale = FakeStatus::new(1).network(network("gone", NetworkRole::Coordinator, vec![]));
    ray.on(Kind::status(), Reply::status(stale));
    ray.set_roster(roster());
    let err = admin(&ray)
        .invite_create("gone", InviteOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, NestError::Ray { message } if message == "network 'gone' not active"),
        "{err:?}"
    );
}

#[tokio::test]
async fn invite_list_maps_entries() {
    let ray = fake();
    ray.add_invite("home", FakeInvite::pending("a1b2c3d4"));
    ray.add_invite("home", FakeInvite::pending("ffee0011").reusable());
    let list = admin(&ray).invite_list("home").await.unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].id, "a1b2c3d4");
    assert_eq!(list[0].status, "pending");
    assert!(list[1].reusable && list[1].status == "active");
    assert!(matches!(
        changes(&ray).as_slice(),
        [IpcMessage::InviteList { network }] if network == "home"
    ));
    // Member network: Rayfish's refusal passes through.
    let err = admin(&ray).invite_list("work").await.unwrap_err();
    assert!(err.to_string().contains("only a coordinator"), "{err}");
}

#[tokio::test]
async fn repeated_invite_revoke_reports_already_revoked() {
    let ray = fake();
    ray.add_invite("home", FakeInvite::pending("a1b2c3d4"));
    ray.add_invite("home", FakeInvite::pending("b0b0b0b0").status("redeemed"));
    let a = admin(&ray);

    let first = a.invite_revoke("home", "a1b2").await.unwrap();
    assert!(
        matches!(&first, RevokeOutcome::Revoked { id, message } if id == "a1b2c3d4" && message == "revoked invite 'a1b2c3d4'"),
        "{first:?}"
    );
    // The full id was sent, not the prefix.
    let sent = changes(&ray);
    assert!(
        matches!(
            sent.last(),
            Some(IpcMessage::InviteRevoke { network, id }) if network == "home" && id == "a1b2c3d4"
        ),
        "{sent:?}"
    );
    assert_eq!(ray.invites("home")[0].status, "revoked");

    let second = a.invite_revoke("home", "a1b2c3d4").await.unwrap();
    assert_eq!(
        second,
        RevokeOutcome::AlreadyRevoked {
            id: "a1b2c3d4".into()
        }
    );
    // No second InviteRevoke: Rayfish would have answered Ok again.
    assert!(
        !changes(&ray)
            .iter()
            .any(|m| matches!(m, IpcMessage::InviteRevoke { .. }))
    );

    let unknown = a.invite_revoke("home", "deadbeef").await.unwrap_err();
    assert!(matches!(unknown, NestError::NoMatch(_)), "{unknown:?}");
    assert!(
        unknown
            .to_string()
            .contains("already removed, or never existed"),
        "{unknown}"
    );
    let used = a.invite_revoke("home", "b0b0").await.unwrap_err();
    assert!(
        matches!(&used, NestError::Ray { message } if message == "cannot revoke an already-used invite"),
        "{used:?}"
    );
    assert!(matches!(
        a.invite_revoke("home", "not hex!").await,
        Err(NestError::Usage(_))
    ));
}

// ---------------------------------------------------------------------------
// join requests

#[tokio::test]
async fn requests_list_accept_deny() {
    let ray = fake();
    ray.set_pending("home", vec![(5, Some("newbox")), (6, None)]);
    let a = admin(&ray);
    let list = a.requests("home").await.unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].short_id, short_hex(5));
    assert_eq!(list[0].hostname.as_deref(), Some("newbox"));

    // By claimed hostname: Rayfish still gets the short id.
    let d = a.accept_request("home", "newbox").await.unwrap();
    assert_eq!(d.request.short_id, short_hex(5));
    assert_eq!(d.request.hostname.as_deref(), Some("newbox"));
    assert_eq!(
        d.message,
        format!("accepted {} — they'll join shortly", short_hex(5))
    );
    // By id prefix.
    let d = a.deny_request("home", &short_hex(6)[..6]).await.unwrap();
    assert_eq!(d.message, format!("denied {}", short_hex(6)));
    assert_eq!(d.request.short_id, short_hex(6));
    let sent: Vec<IpcMessage> = changes(&ray)
        .into_iter()
        .filter(|m| !matches!(m, IpcMessage::Requests { .. }))
        .collect();
    match sent.as_slice() {
        [
            IpcMessage::AcceptRequest {
                network: n1,
                id: id1,
            },
            IpcMessage::DenyRequest {
                network: n2,
                id: id2,
            },
        ] => {
            assert_eq!((n1.as_str(), id1.as_str()), ("home", short_hex(5).as_str()));
            assert_eq!((n2.as_str(), id2.as_str()), ("home", short_hex(6).as_str()));
        }
        other => panic!("{other:?}"),
    }
    assert!(ray.pending("home").iter().all(|p| p.seed != 5));
    assert!(ray.pending("home").iter().any(|p| p.seed == 6 && p.denied));
    assert!(a.requests("home").await.unwrap().is_empty());

    let err = a.accept_request("home", "ghost").await.unwrap_err();
    assert!(
        matches!(&err, NestError::NoMatch(m) if m.contains("no pending join request")),
        "{err:?}"
    );
    // Member network: Rayfish's refusal.
    let err = a.requests("work").await.unwrap_err();
    assert!(
        matches!(&err, NestError::Ray { message } if message == "only the coordinator of 'work' has join requests"),
        "{err:?}"
    );
}

#[tokio::test]
async fn pending_hostname_spoofing_another_id_is_refused() {
    let ray = fake();
    // Seed 7 claims seed 5's short id as its hostname: Rayfish's exact-hostname
    // match would admit seed 7 for "accept <short id of 5>".
    ray.set_pending("home", vec![(5, None), (7, Some(&short_hex(5)))]);
    let err = admin(&ray)
        .accept_request("home", &short_hex(5))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("nothing was sent"), "{err}");
    assert!(
        !changes(&ray)
            .iter()
            .any(|m| matches!(m, IpcMessage::AcceptRequest { .. }))
    );
}

// ---------------------------------------------------------------------------
// mesh SSH

#[tokio::test]
async fn ssh_grant_and_remove_send_endpoint_ids() {
    let ray = fake();
    ray.set_ssh(true, 2222);
    let a = admin(&ray);
    let msg = a
        .ssh_grant("home", "desktop", vec!["alice".into(), "bob".into()])
        .await
        .unwrap();
    assert_eq!(
        msg,
        format!("ssh allow {} on home as alice,bob", endpoint_hex(2))
    );
    // By short id and by mesh IPv6: always the full id on the wire.
    a.ssh_grant("home", &short_hex(3), vec![]).await.unwrap();
    a.ssh_remove("home", &ipv6(1, 2).to_string()).await.unwrap();
    let sent = changes(&ray);
    let wire: Vec<(String, String, Vec<String>, bool)> = sent
        .iter()
        .map(|m| match m {
            IpcMessage::FirewallSshAllow {
                network,
                peer,
                users,
                allow,
            } => (network.clone(), peer.clone(), users.clone(), *allow),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        wire,
        [
            (
                "home".into(),
                endpoint_hex(2),
                vec!["alice".into(), "bob".into()],
                true
            ),
            ("home".into(), endpoint_hex(3), vec![], true),
            ("home".into(), endpoint_hex(2), vec![], false),
        ]
    );
    assert_eq!(
        ray.ssh_grants(),
        [("home".to_owned(), vec![(endpoint_hex(3), vec![])])]
    );
    let st = a.ssh_status().await.unwrap();
    assert!(st.enabled);
    assert_eq!(st.port, 2222);
    assert_eq!(st.networks.len(), 1);
    assert_eq!(st.networks[0].grants[0].peer, endpoint_hex(3));

    // A machine not on that network is refused locally.
    let err = a
        .ssh_grant("work", &short_hex(3), vec![])
        .await
        .unwrap_err();
    assert!(err.to_string().contains("is not on network"), "{err}");
    assert!(matches!(
        a.ssh_grant("home", "desktop", vec!["a b".into()]).await,
        Err(NestError::Usage(_))
    ));
}

/// SSH grants are stored per Rayfish user identity
/// (rf:src/daemon/mesh/firewall.rs:784-791).
#[tokio::test]
async fn ssh_grant_is_stored_under_the_user_identity() {
    let mut desktop = peer(2, Some("desktop"), PeerState::Active);
    desktop.user_identity = Some(endpoint_id(9));
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(FakeStatus::new(1).network(network(
            "home",
            NetworkRole::Coordinator,
            vec![desktop],
        ))),
    );
    let a = admin(&ray);
    a.ssh_grant("home", "desktop", vec![]).await.unwrap();
    // The device id goes on the wire; Rayfish keeps the user identity.
    assert!(matches!(
        changes(&ray).as_slice(),
        [IpcMessage::FirewallSshAllow { peer, allow: true, .. }] if *peer == endpoint_hex(2)
    ));
    assert_eq!(
        ray.ssh_grants(),
        [("home".to_owned(), vec![(endpoint_hex(9), vec![])])]
    );
    // Status matches by user identity too.
    let overview = a.client().overview().await.unwrap();
    let m = overview.find("desktop").unwrap();
    assert!(m.holds_identity(&endpoint_hex(9)));
    assert!(m.holds_identity(&endpoint_hex(2).to_uppercase()));
    assert!(!m.holds_identity(&endpoint_hex(3)));
}

#[tokio::test]
async fn ssh_remove_by_stored_full_id_no_machine_shows() {
    let ray = fake();
    ray.add_ssh_grant("home", &endpoint_hex(9), vec!["alice".into()]);
    let a = admin(&ray);
    // Changes only (the `FirewallSshShow` read is not one).
    let writes = |ray: &FakeRay| -> Vec<IpcMessage> {
        changes(ray)
            .into_iter()
            .filter(|m| !matches!(m, IpcMessage::FirewallSshShow))
            .collect()
    };
    a.ssh_remove("home", &endpoint_hex(9).to_uppercase())
        .await
        .unwrap();
    let sent = writes(&ray);
    assert!(
        matches!(
            sent.as_slice(),
            [IpcMessage::FirewallSshAllow { network, peer, users, allow: false }]
                if network == "home" && *peer == endpoint_hex(9) && users.is_empty()
        ),
        "{sent:?}"
    );
    assert!(ray.ssh_grants().is_empty());

    // A full id that is neither stored nor shown: refused, nothing sent.
    assert!(a.ssh_remove("home", &endpoint_hex(8)).await.is_err());
    assert!(writes(&ray).is_empty());
    // A stored grant on another network does not count.
    ray.add_ssh_grant("work", &endpoint_hex(8), vec![]);
    assert!(a.ssh_remove("home", &endpoint_hex(8)).await.is_err());
    assert!(writes(&ray).is_empty());
}

#[tokio::test]
async fn ssh_status_reports_server_off() {
    let ray = fake();
    let st = admin(&ray).ssh_status().await.unwrap();
    assert!(!st.enabled);
    assert_eq!(st.port, 22);
    assert!(st.networks.is_empty());
    // Granting with the server off works; Rayfish appends its nudge.
    let msg = admin(&ray)
        .ssh_grant("home", "desktop", vec![])
        .await
        .unwrap();
    assert!(msg.contains("mesh SSH is off"), "{msg}");
}

// ---------------------------------------------------------------------------
// firewall (core only)

/// Changes only: neither `Status` nor the `FirewallShow` re-read.
fn fw_changes(ray: &FakeRay) -> Vec<IpcMessage> {
    changes(ray)
        .into_iter()
        .filter(|m| !matches!(m, IpcMessage::FirewallShow))
        .collect()
}

fn rule(index: usize, protocol: &str, port: &str, peer: &str, network: &str) -> FirewallRule {
    FirewallRule {
        index,
        direction: "in".into(),
        action: "allow".into(),
        protocol: protocol.into(),
        port: port.into(),
        peer: peer.into(),
        network: network.into(),
        suggested_by: None,
    }
}

#[tokio::test]
async fn firewall_allow_port_sends_exact_add() {
    let ray = fake();
    let a = admin(&ray);
    let msg = a
        .firewall_allow_port("home", 8080, PortProtocol::Tcp, Some("desktop"))
        .await
        .unwrap();
    assert_eq!(msg, "1 rule added");
    a.firewall_allow_port("home", 53, PortProtocol::Udp, None)
        .await
        .unwrap();
    let sent = fw_changes(&ray);
    let [first, second] = sent.as_slice() else {
        panic!("{sent:?}")
    };
    let IpcMessage::FirewallAdd {
        direction,
        action,
        protocol,
        port,
        peer,
        network,
    } = first
    else {
        panic!("{first:?}")
    };
    assert_eq!(*direction, ray_proto::Direction::In);
    assert_eq!(*action, ray_proto::Action::Allow);
    assert_eq!(*protocol, ray_proto::Protocol::Tcp);
    assert_eq!(port.as_deref(), Some("8080"));
    assert_eq!(peer.as_deref(), Some(endpoint_hex(2).as_str()));
    assert_eq!(network.as_deref(), Some("home"));
    assert!(
        matches!(
            second,
            IpcMessage::FirewallAdd {
                direction: ray_proto::Direction::In,
                action: ray_proto::Action::Allow,
                protocol: ray_proto::Protocol::Udp,
                port: Some(p),
                peer: None,
                network: Some(n),
            } if p == "53" && n == "home"
        ),
        "{second:?}"
    );

    let list = a.firewall_list(None).await.unwrap();
    assert_eq!(list.default_inbound, "deny");
    assert_eq!(list.default_outbound, "allow");
    assert_eq!(
        list.rules,
        [
            rule(0, "udp", "53", "any", "home"),
            rule(1, "tcp", "8080", &short_hex(2), "home"),
            rule(2, "icmp", "*", "any", "any"),
        ]
    );
    // Filtered by network: indices stay those of the whole list.
    let work = a.firewall_list(Some("work")).await.unwrap();
    assert_eq!(work.rules, [rule(2, "icmp", "*", "any", "any")]);

    // Local refusals send nothing.
    assert!(matches!(
        a.firewall_allow_port("home", 0, PortProtocol::Tcp, None)
            .await,
        Err(NestError::Usage(_))
    ));
    assert!(matches!(
        a.firewall_allow_port("hmoe", 22, PortProtocol::Tcp, None)
            .await,
        Err(NestError::UnknownNetwork { .. })
    ));
    assert!(matches!(
        a.firewall_allow_port("work", 22, PortProtocol::Tcp, Some("boss"))
            .await,
        Err(NestError::NoMatch(_))
    ));
    assert!(fw_changes(&ray).is_empty());
}

#[tokio::test]
async fn firewall_peer_id_used_as_hostname_on_any_network_is_refused() {
    // On "work", seed 5 names itself after desktop's id (upper case: DNS
    // names match without case). FirewallAdd resolves names on any network.
    let mut r = roster();
    r.networks[1].peers.push(peer(
        5,
        Some(&endpoint_hex(2).to_uppercase()),
        PeerState::Idle,
    ));
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(r));
    let err = admin(&ray)
        .firewall_allow_port("home", 22, PortProtocol::Tcp, Some("desktop"))
        .await
        .unwrap_err();
    assert!(matches!(err, NestError::Protocol(_)), "{err:?}");
    assert!(fw_changes(&ray).is_empty());
}

#[tokio::test]
async fn firewall_remove_sends_index_after_recheck() {
    let ray = fake();
    let a = admin(&ray);
    a.firewall_allow_port("home", 8080, PortProtocol::Tcp, None)
        .await
        .unwrap();
    fw_changes(&ray);
    let icmp = a.firewall_list(None).await.unwrap().rules[1].clone();
    assert_eq!(icmp.protocol, "icmp");
    ray.take_requests();
    assert_eq!(a.firewall_remove(&icmp).await.unwrap(), "rule removed");
    let sent = ray.take_requests();
    let kinds: Vec<&IpcMessage> = sent
        .iter()
        .filter(|m| !matches!(m, IpcMessage::Status))
        .collect();
    // Re-read first, then the remove by index.
    assert!(
        matches!(
            kinds.as_slice(),
            [
                IpcMessage::FirewallShow,
                IpcMessage::FirewallRemove { index: 1 }
            ]
        ),
        "{kinds:?}"
    );
    assert_eq!(ray.firewall_rules().len(), 1);
    assert_eq!(ray.firewall_rules()[0].port, "8080");
}

#[tokio::test]
async fn firewall_remove_refuses_stale_index() {
    let ray = fake();
    let a = admin(&ray);
    let icmp = a.firewall_list(None).await.unwrap().rules[0].clone();
    // Someone adds a rule: it goes first, the ICMP rule moves to index 1.
    a.firewall_allow_port("home", 22, PortProtocol::Tcp, None)
        .await
        .unwrap();
    fw_changes(&ray);
    let err = a.firewall_remove(&icmp).await.unwrap_err();
    assert!(matches!(err, NestError::Changed(_)), "{err:?}");
    assert!(err.to_string().contains("nothing was changed"), "{err}");
    // An index past the end: refused too.
    let mut gone = icmp.clone();
    gone.index = 9;
    assert!(matches!(
        a.firewall_remove(&gone).await,
        Err(NestError::Changed(_))
    ));
    assert!(fw_changes(&ray).is_empty(), "no FirewallRemove sent");
    assert_eq!(ray.firewall_rules().len(), 2);
}

// ---------------------------------------------------------------------------
// kick (exposed in ray::mutate only; no CLI subcommand in S2)

#[tokio::test]
async fn kick_of_coordinator_gets_decision_a_message() {
    let ray = fake();
    let err = admin(&ray).kick("home", "boss", false).await.unwrap_err();
    assert!(matches!(err, NestError::CoordinatorKick { .. }), "{err:?}");
    let text = err.to_string();
    assert!(text.contains("re-create the network"), "{text}");
    assert!(text.contains("cannot take a key back"), "{text}");
    assert!(changes(&ray).is_empty(), "no Kick sent");

    // Status says member, but Rayfish knows it holds the key: same message.
    let mut stale = roster();
    stale.networks[0].peers[2].is_coordinator = false;
    ray.on(Kind::status(), Reply::status(stale));
    ray.set_roster(roster());
    let err = admin(&ray).kick("home", "boss", false).await.unwrap_err();
    assert!(matches!(err, NestError::CoordinatorKick { .. }), "{err:?}");
    assert_eq!(ray.request_kinds().last().map(String::as_str), Some("Kick"));
}

#[tokio::test]
async fn kick_sends_endpoint_id_and_handles_confirm() {
    let ray = fake();
    let a = admin(&ray);
    let out = a.kick("home", "desktop", false).await.unwrap();
    assert_eq!(
        out,
        KickOutcome::Kicked {
            message: "kicked 'desktop' from 'home'".into()
        }
    );
    let kick = Kind::of(&IpcMessage::Kick {
        network: String::new(),
        peer: String::new(),
        confirm: false,
    });
    ray.once(
        kick,
        Reply::kick_confirm("home", vec![(None, 3), (Some("phone"), 8)]),
    );
    let out = a.kick("home", &short_hex(3), false).await.unwrap();
    assert!(
        matches!(&out, KickOutcome::NeedsConfirm { rows } if rows.len() == 2 && rows[1].hostname.as_deref() == Some("phone")),
        "{out:?}"
    );
    a.kick("home", &short_hex(3), true).await.unwrap();
    let wire: Vec<(String, String, bool)> = changes(&ray)
        .iter()
        .map(|m| match m {
            IpcMessage::Kick {
                network,
                peer,
                confirm,
            } => (network.clone(), peer.clone(), *confirm),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        wire,
        [
            ("home".into(), endpoint_hex(2), false),
            ("home".into(), endpoint_hex(3), false),
            ("home".into(), endpoint_hex(3), true),
        ]
    );
}

#[tokio::test]
async fn every_peer_argument_goes_as_endpoint_id() {
    // The strict fake resolves like Rayfish's resolve_peer_in_network; the
    // forms Nestwork sends must resolve, and a hostname spoofing an id must
    // never be sent.
    let r = roster();
    assert_eq!(
        r.resolve_in_network("home", &endpoint_hex(2)),
        Some(endpoint_hex(2))
    );
    assert_eq!(
        r.resolve_in_network("home", "desktop"),
        Some(endpoint_hex(2))
    );
    assert_eq!(
        r.resolve_in_network("home", "Desktop"),
        None,
        "hostname match is exact"
    );
    assert_eq!(
        r.resolve_in_network("work", &endpoint_hex(3)),
        None,
        "other network"
    );

    let ray = fake();
    let a = admin(&ray);
    a.kick("home", "DESKTOP", false).await.unwrap(); // Nestwork's lookup is case-insensitive
    a.ssh_grant("home", "desktop.ray", vec![])
        .await
        .unwrap_err(); // not a Nestwork name form
    for m in changes(&ray) {
        match m {
            IpcMessage::Kick { peer, .. } | IpcMessage::FirewallSshAllow { peer, .. } => {
                assert_eq!(peer, endpoint_hex(2))
            }
            other => panic!("{other:?}"),
        }
    }

    // Seed 9 names itself after desktop's full id: Rayfish would pick seed 9.
    let mut spoof = peer(9, Some(&endpoint_hex(2)), PeerState::Idle);
    spoof.ipv6 = ipv6(1, 9);
    let mut evil = roster();
    evil.networks[0].peers.push(spoof);
    ray.on(Kind::status(), Reply::status(evil));
    let err = a.kick("home", &short_hex(2), false).await.unwrap_err();
    assert!(err.to_string().contains("nothing was sent"), "{err}");
    let err = a
        .ssh_grant("home", &short_hex(2), vec![])
        .await
        .unwrap_err();
    assert!(err.to_string().contains("nothing was sent"), "{err}");
    assert!(changes(&ray).is_empty());
}

#[tokio::test]
async fn no_peer_name_in_pasteable_hint() {
    // A hostile hostname and network name never land inside a `command`.
    let evil = "x$(touch${IFS}pwned)";
    let mut p = peer(2, Some(evil), PeerState::Active);
    p.is_coordinator = true;
    let st = FakeStatus::new(1).network(network(evil, NetworkRole::Coordinator, vec![p]));
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(st));
    ray.set_auth(Auth::NotOperator);
    let a = admin(&ray);
    let errors = [
        a.kick(evil, evil, false).await.unwrap_err(),
        a.invite_create(evil, InviteOptions::default())
            .await
            .unwrap_err(),
        a.invite_create("nope", InviteOptions::default())
            .await
            .unwrap_err(),
    ];
    for e in errors {
        let text = e.to_string();
        for (i, span) in text.split('`').enumerate() {
            if i % 2 == 1 {
                assert!(
                    !span.contains("touch"),
                    "peer text in a command hint: {text}"
                );
            }
        }
    }
}

#[tokio::test]
async fn created_code_is_returned_trimmed() {
    let ray = fake();
    let sample = IpcMessage::InviteCreate {
        network: String::new(),
        expires_secs: 0,
        hostname: None,
        reusable: false,
    };
    let code = invite_code(200, 1, 3);
    for wrapped in [
        format!("\r{code}\r\n"),
        format!("\u{2028}{code}\x0b"),
        format!("  {code}\u{85}"),
    ] {
        ray.once(
            Kind::of(&sample),
            Reply::with(move || IpcMessage::InviteCreated {
                code: wrapped.clone(),
                id: "a0".into(),
                expires_secs: 60,
            }),
        );
        let created = admin(&ray)
            .invite_create("home", InviteOptions::default())
            .await
            .unwrap();
        assert_eq!(created.code, code);
    }
}

#[tokio::test]
async fn kick_on_open_network_is_refused() {
    use nest_testkit::fake_ray::open;
    let ray = FakeRay::start();
    let mut st = roster();
    st.networks[0] = open(st.networks[0].clone());
    ray.on(Kind::status(), Reply::status(st));
    let err = admin(&ray)
        .kick("home", "desktop", false)
        .await
        .unwrap_err();
    assert!(matches!(err, NestError::OpenNetworkKick { .. }), "{err:?}");
    assert!(err.to_string().contains("open network"), "{err}");
    assert!(
        changes(&ray).is_empty(),
        "refused from Status, nothing sent"
    );

    // Status without the mode (stale), daemon knows it is open: same error,
    // from Rayfish's text.
    let mut stale = roster();
    stale.networks[0].mode = None;
    ray.on(Kind::status(), Reply::status(stale));
    let mut real = roster();
    real.networks[0] = open(real.networks[0].clone());
    ray.set_roster(real);
    let err = admin(&ray)
        .kick("home", "desktop", false)
        .await
        .unwrap_err();
    assert!(matches!(err, NestError::OpenNetworkKick { .. }), "{err:?}");
    assert_eq!(ray.request_kinds().last().map(String::as_str), Some("Kick"));
}
