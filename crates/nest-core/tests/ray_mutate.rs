//! `nest_core::ray::mutate` against the strict fake daemon: every request is
//! asserted field by field with `take_requests()`. Slice S2. Windows
//! (X-W2): the same tests over the fake's named pipe; the Unix socket-owner
//! checks stay Unix-only (on Windows `ray_proto::ipc::connect()` checks the
//! pipe owner; its error mapping is unit-tested in `ray::client`).

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::path::Path;
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::ray::RayClient;
use nest_core::ray::client::{APP_MODE_FIX, OPERATOR_FIX};
use nest_core::ray::mutate::{
    AfterClose, FirewallRule, InviteCode, InviteOptions, JoinOptions, JoinOutcome, KickOutcome,
    OpenOutcome, PortProtocol, RayAdmin, RevokeOutcome, SocketOwner,
};
use nest_core::services::{self, Access};
use nest_testkit::fake_ray::{
    Auth, FakeInvite, FakeRay, FakeRule, FakeStatus, Kind, Reply, endpoint_hex, endpoint_id,
    invite_code, ipv6, network, peer, short_hex, stale_socket,
};
use ray_proto::ipc::{FirewallRuleView, IpcMessage, NetworkRole, PeerState};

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

#[cfg(unix)]
fn running_as_root(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.uid() == 0)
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
    // Windows PowerShell 5.1 can pipe a UTF-8 byte order mark first.
    assert!(InviteCode::parse(&format!("\u{feff}{good}\r\n")).is_ok());
    assert!(InviteCode::parse(&format!(" \u{feff} {good}\u{feff}")).is_ok());
    assert!(matches!(
        InviteCode::parse("\u{feff}\r\n"),
        Err(NestError::InvalidInvite { reason: "empty" })
    ));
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

#[cfg(unix)]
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

#[cfg(unix)]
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

/// Windows twin of the socket checks: a change aimed at a path that is not
/// a pipe sends nothing and says Rayfish is not running. (A shipped build
/// ignores the path and opens only Rayfish's pipe; see `ray::client`.)
#[cfg(windows)]
#[tokio::test]
async fn change_to_a_path_that_is_not_a_pipe_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("ray.sock");
    std::fs::write(&file, b"").unwrap();
    let a = RayAdmin::new(RayClient::new(&file));
    let code = InviteCode::parse(&invite_code(200, 7, 9)).unwrap();
    let err = a.join(&code, JoinOptions::default()).await.unwrap_err();
    assert!(matches!(err, NestError::RayUnavailable { .. }), "{err:?}");
    assert_eq!(std::fs::read(&file).unwrap(), b"", "bytes reached the file");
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
    #[cfg(unix)]
    assert!(
        err.to_string().contains("sudo ray set-operator $USER"),
        "{err}"
    );
    // Windows: Rayfish's own refusal names an Administrator terminal
    // (rf:src/daemon/ipc_dispatch.rs:140-145); so does the hint, never sudo.
    #[cfg(windows)]
    {
        let text = err.to_string();
        assert!(
            text.contains("In a terminal opened as Administrator, run `ray set-operator <your Windows user name>`"),
            "{text}"
        );
        assert!(!text.contains("sudo"), "{text}");
    }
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

/// Rayfish takes only lowercase labels (rf:src/hostname.rs:116-125): at
/// admission for an invite's hostname (rf:src/hostname.rs:144-146, via
/// rf:src/daemon/mesh/accept.rs:1283), so an invite for "Laptop" would mint
/// but never admit anyone; at join (rf:src/daemon/mesh/create_join.rs:686-691).
#[tokio::test]
async fn invalid_hostname_is_refused_before_rayfish() {
    let ray = fake();
    for bad in ["Laptop", "-a", "a.b", "a b", ""] {
        let err = admin(&ray)
            .invite_create(
                "home",
                InviteOptions {
                    hostname: Some(bad.into()),
                    ..InviteOptions::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, NestError::Usage(_)), "{bad:?}: {err:?}");
        let code = InviteCode::parse(&invite_code(200, 7, 9)).unwrap();
        let err = admin(&ray)
            .join(
                &code,
                JoinOptions {
                    name: None,
                    hostname: Some(bad.into()),
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, NestError::Usage(_)), "{bad:?}: {err:?}");
    }
    let msg = admin(&ray)
        .invite_create(
            "home",
            InviteOptions {
                hostname: Some("Laptop".into()),
                ..InviteOptions::default()
            },
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(msg.contains("lowercase"), "{msg}");
    assert_eq!(ray.connections(), 0, "nothing may reach the daemon");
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

// ---------------------------------------------------------------------------
// open / close a network (slice L1)
//
// `roster()`: desktop (seed 2) is on both `home` and `work`.

/// The one `FirewallAdd` `open_network` sends (plan-lan-access §2.1).
fn assert_open_rule_sent(sent: &[IpcMessage], net: &str) {
    let [
        IpcMessage::FirewallAdd {
            direction,
            action,
            protocol,
            port,
            peer,
            network,
        },
    ] = sent
    else {
        panic!("{sent:?}")
    };
    assert_eq!(*direction, ray_proto::Direction::In);
    assert_eq!(*action, ray_proto::Action::Allow);
    assert_eq!(*protocol, ray_proto::Protocol::Any);
    assert_eq!(*port, None, "no port filter: one rule, shown `*`");
    assert_eq!(*peer, None);
    assert_eq!(network.as_deref(), Some(net));
}

/// `in allow any * any <net>`, local: the open rule as `FirewallShow` lists it.
fn open_rule(index: usize, net: &str) -> FirewallRule {
    rule(index, "any", "*", "any", net)
}

fn fw_state(rules: Vec<FirewallRuleView>) -> Reply {
    Reply::with(move || IpcMessage::FirewallState {
        default_inbound: ray_proto::Action::Deny,
        default_outbound: ray_proto::Action::Allow,
        reject: false,
        disabled: false,
        rules: rules.clone(),
    })
}

fn opened(replaced: Vec<FirewallRule>, overridden: Vec<FirewallRule>) -> OpenOutcome {
    OpenOutcome::Opened {
        message: "1 rule added".into(),
        replaced,
        overridden,
        was_open: None,
    }
}

#[tokio::test]
async fn open_network_sends_exactly_the_open_rule() {
    let ray = fake();
    let a = admin(&ray);
    let out = a.open_network("home", false).await.unwrap();
    assert_eq!(out, opened(vec![], vec![]));
    assert_eq!(
        ray.request_kinds(),
        ["Status", "FirewallShow", "FirewallAdd"],
        "one read of each, then the add"
    );
    assert_open_rule_sent(&fw_changes(&ray), "home");
    let list = a.firewall_list(None).await.unwrap();
    assert_eq!(
        list.rules,
        [open_rule(0, "home"), rule(1, "icmp", "*", "any", "any")]
    );
    assert!(services::is_open_rule(&list.rules[0], "home"));

    // Again: already open, nothing sent.
    ray.take_requests();
    assert_eq!(
        a.open_network("home", false).await.unwrap(),
        OpenOutcome::AlreadyOpen(Access::Open {
            rule: open_rule(0, "home")
        })
    );
    assert!(fw_changes(&ray).is_empty());
    assert_eq!(ray.firewall_rules().len(), 2);
}

#[tokio::test]
async fn open_network_sends_nothing_when_open_by_a_local_rule() {
    use ray_proto::{Action::Allow, Direction::In, Protocol::Any};
    type Seed = fn(&FakeRay);
    type Want = fn(&Access) -> bool;
    let cases: [(&str, Seed, Want); 3] = [
        (
            "open rule, port *",
            |r| {
                r.add_rule(FakeRule::open("home"));
            },
            |a| matches!(a, Access::Open { rule } if rule.port == "*"),
        ),
        (
            "open rule, port 0-65535",
            |r| {
                r.add_rule(FakeRule::open("home").ports(0, u16::MAX));
            },
            |a| matches!(a, Access::Open { rule } if rule.port == "0-65535"),
        ),
        (
            "local allow-all on every network",
            |r| {
                r.add_rule(FakeRule::new(In, Allow, Any));
            },
            |a| matches!(a, Access::AllNetworksRule { rule } if rule.network == "any"),
        ),
    ];
    for (what, seed, want) in cases {
        let ray = fake();
        seed(&ray);
        let before = ray.firewall_rules();
        let out = admin(&ray).open_network("home", false).await.unwrap();
        match &out {
            OpenOutcome::AlreadyOpen(access) => assert!(want(access), "{what}: {access:?}"),
            other => panic!("{what}: {other:?}"),
        }
        assert!(fw_changes(&ray).is_empty(), "{what}: something was sent");
        assert_eq!(ray.firewall_rules(), before, "{what}");
    }
}

/// Open only by the network's suggestion, an inbound default of allow or a
/// disabled firewall: those can change without the user (a suggestion is
/// replaced from the network, rf:src/firewall.rs:330-334), so the open rule
/// is still sent, with the same deny check as for a closed network, and
/// `was_open` says what let the machines in before. The network's suggested
/// allow-all has the open rule's selector, so Rayfish deletes it
/// (rf:src/daemon/mesh/firewall.rs:97-98): it is reported in `replaced`.
#[tokio::test]
async fn open_network_sends_the_rule_when_open_only_in_a_way_that_may_not_last() {
    use ray_proto::{Action::Deny, Direction::In, Protocol::Tcp};
    type Seed = fn(&FakeRay);
    type Want = fn(&Access) -> bool;
    // (what, seed, was_open, the open rule replaces the suggestion)
    let cases: [(&str, Seed, Want, bool); 3] = [
        (
            "suggested by the network",
            |r| {
                r.add_rule(FakeRule::open("home").suggested_by("home"));
            },
            |a| matches!(a, Access::OpenBySuggestion { rule } if rule.suggested_by.as_deref() == Some("home")),
            true,
        ),
        (
            "default allow",
            |r| {
                r.set_firewall_defaults(true, false);
            },
            |a| *a == Access::DefaultAllow,
            false,
        ),
        (
            "firewall off",
            |r| {
                r.set_firewall_defaults(false, true);
            },
            |a| *a == Access::FirewallOff,
            false,
        ),
    ];
    for (what, seed, want, replaces) in cases {
        // No deny rule: sent at once.
        let ray = fake();
        seed(&ray);
        let a = admin(&ray);
        let check_replaced = |replaced: &[FirewallRule], before: &Access| {
            if replaces {
                let Access::OpenBySuggestion { rule } = before else {
                    panic!("{what}: {before:?}")
                };
                assert_eq!(replaced, std::slice::from_ref(rule), "{what}");
                assert_eq!(replaced[0].action, "allow", "{what}");
            } else {
                assert!(replaced.is_empty(), "{what}: {replaced:?}");
            }
        };
        match a.open_network("home", false).await.unwrap() {
            OpenOutcome::Opened {
                replaced,
                overridden,
                was_open: Some(before),
                ..
            } => {
                assert!(want(&before), "{what}: {before:?}");
                check_replaced(&replaced, &before);
                assert!(overridden.is_empty(), "{what}");
            }
            other => panic!("{what}: {other:?}"),
        }
        assert_open_rule_sent(&fw_changes(&ray), "home");
        // Rayfish (and the fake) deleted the suggestion: same selector.
        let left = a.firewall_list(None).await.unwrap();
        assert!(
            !left.rules.iter().any(|r| r.suggested_by.is_some()),
            "{what}: {left:?}"
        );
        // Now open by the local rule: nothing more is sent.
        assert!(matches!(
            a.open_network("home", false).await.unwrap(),
            OpenOutcome::AlreadyOpen(Access::Open { .. })
        ));
        assert!(fw_changes(&ray).is_empty(), "{what}");

        // With a deny rule on the network: refused unless asked.
        let ray = fake();
        seed(&ray);
        ray.add_rule(FakeRule::new(In, Deny, Tcp).ports(22, 22).network("home"));
        let before = ray.firewall_rules();
        let a = admin(&ray);
        let denies = match a.open_network("home", false).await.unwrap() {
            OpenOutcome::BlockedByDeny(d) => d,
            other => panic!("{what}: {other:?}"),
        };
        assert_eq!(denies.len(), 1, "{what}: {denies:?}");
        assert_eq!(denies[0].port, "22", "{what}");
        assert!(fw_changes(&ray).is_empty(), "{what}: something was sent");
        assert_eq!(ray.firewall_rules(), before, "{what}");
        match a.open_network("home", true).await.unwrap() {
            OpenOutcome::Opened {
                replaced,
                overridden,
                was_open: Some(before),
                ..
            } => {
                assert!(want(&before), "{what}: {before:?}");
                check_replaced(&replaced, &before);
                assert_eq!(overridden, denies, "{what}");
            }
            other => panic!("{what}: {other:?}"),
        }
        assert_open_rule_sent(&fw_changes(&ray), "home");
    }
}

#[tokio::test]
async fn open_network_refuses_to_override_deny_rules_unless_asked() {
    use ray_proto::{Action::Deny, Direction::In, Protocol};
    let cases = [
        (
            "deny tcp 22 on home",
            FakeRule::new(In, Deny, Protocol::Tcp)
                .ports(22, 22)
                .network("home"),
        ),
        (
            "deny tcp 22 on every network",
            FakeRule::new(In, Deny, Protocol::Tcp).ports(22, 22),
        ),
        (
            "deny one peer on home",
            FakeRule::new(In, Deny, Protocol::Udp)
                .peer(&endpoint_hex(2))
                .network("home"),
        ),
        (
            "deny-all on home (the open rule's own selector)",
            FakeRule::new(In, Deny, Protocol::Any).network("home"),
        ),
    ];
    for (what, deny) in cases {
        let ray = fake();
        ray.add_rule(deny);
        let before = ray.firewall_rules();
        let a = admin(&ray);
        let denies = match a.open_network("home", false).await.unwrap() {
            OpenOutcome::BlockedByDeny(d) => d,
            other => panic!("{what}: {other:?}"),
        };
        assert_eq!(denies.len(), 1, "{what}");
        assert_eq!((denies[0].index, denies[0].action.as_str()), (0, "deny"));
        assert!(fw_changes(&ray).is_empty(), "{what}: something was sent");
        assert_eq!(ray.firewall_rules(), before, "{what}");

        // Asked to override: sent. Rayfish deletes a rule with the same
        // selector, whatever its action (rf:src/daemon/mesh/firewall.rs:97-98):
        // that one is `replaced`; any other deny stays, after the open rule.
        let same_selector = what.starts_with("deny-all on home");
        let want = if same_selector {
            opened(denies.clone(), vec![])
        } else {
            opened(vec![], denies.clone())
        };
        assert_eq!(a.open_network("home", true).await.unwrap(), want, "{what}");
        assert_open_rule_sent(&fw_changes(&ray), "home");
        let now = a.firewall_list(None).await.unwrap().rules;
        assert_eq!(
            now[0],
            open_rule(0, "home"),
            "{what}: the open rule goes first"
        );
        assert_eq!(now.len(), if same_selector { 2 } else { 3 }, "{what}");
        assert_eq!(
            now.iter().any(|r| r.action == "deny"),
            !same_selector,
            "{what}"
        );
    }
}

/// I1: desktop is on `home` and `work`. Rayfish matches a rule's network
/// against every network the peer shares (rf:src/firewall.rs:577-583), so a
/// deny on `work` stops desktop, and opening `home` would override it.
#[tokio::test]
async fn deny_on_a_network_a_member_shares_blocks_open() {
    use ray_proto::{Action::Deny, Direction::In, Protocol::Tcp};
    let ray = fake();
    ray.add_rule(FakeRule::new(In, Deny, Tcp).ports(22, 22).network("work"));
    let deny_work = rule(0, "tcp", "22", "any", "work");
    let deny_work = FirewallRule {
        action: "deny".into(),
        ..deny_work
    };
    let a = admin(&ray);
    assert_eq!(
        a.open_network("home", false).await.unwrap(),
        OpenOutcome::BlockedByDeny(vec![deny_work.clone()])
    );
    assert!(fw_changes(&ray).is_empty(), "nothing sent");
    assert_eq!(
        a.open_network("home", true).await.unwrap(),
        opened(vec![], vec![deny_work])
    );
    assert_open_rule_sent(&fw_changes(&ray), "home");
    let now = a.firewall_list(None).await.unwrap().rules;
    assert_eq!(now[0], open_rule(0, "home"));
    assert_eq!(
        (now[1].action.as_str(), now[1].network.as_str()),
        ("deny", "work"),
        "the deny stays, after the open rule"
    );
}

/// A deny on a network no member of `home` is on (`lab`: only seed 9), and
/// an outbound deny, do not block.
#[tokio::test]
async fn open_network_ignores_deny_rules_no_member_meets_and_outbound() {
    use ray_proto::{Action::Deny, Direction, Protocol};
    let r = roster().network(network(
        "lab",
        NetworkRole::Member,
        vec![peer(9, Some("printer"), PeerState::Idle)],
    ));
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(r));
    ray.add_rule(
        FakeRule::new(Direction::In, Deny, Protocol::Tcp)
            .ports(22, 22)
            .network("lab"),
    )
    .add_rule(FakeRule::new(Direction::Out, Deny, Protocol::Any).network("home"));
    let out = admin(&ray).open_network("home", false).await.unwrap();
    assert_eq!(out, opened(vec![], vec![]));
    assert_open_rule_sent(&fw_changes(&ray), "home");
}

/// I2: an old open rule behind a deny-all on `home`, opened with
/// `override_deny`. The new rule has the same selector as both: Rayfish
/// deletes both and puts the new rule first; the deny-all is `replaced`
/// (the old open rule is not: the new one is the same).
/// Closing does not bring it back: with default allow, `home` ends wider
/// than before.
#[tokio::test]
async fn override_replaces_a_deny_all_with_the_open_rule_selector() {
    use ray_proto::{Action, Direction::In, Protocol};
    let ray = fake();
    ray.set_firewall_defaults(true, false);
    ray.load_rules(vec![
        FakeRule::new(In, Action::Deny, Protocol::Any).network("home"),
        FakeRule::open("home"),
        FakeRule::new(In, Action::Allow, Protocol::Icmp),
    ]);
    let deny_all = FirewallRule {
        action: "deny".into(),
        ..open_rule(0, "home")
    };
    let a = admin(&ray);
    assert_eq!(
        a.open_network("home", false).await.unwrap(),
        OpenOutcome::BlockedByDeny(vec![deny_all.clone()]),
        "the deny-all comes first: home is closed"
    );
    assert_eq!(
        a.open_network("home", true).await.unwrap(),
        opened(vec![deny_all], vec![])
    );
    let now = a.firewall_list(None).await.unwrap().rules;
    assert_eq!(
        now,
        [open_rule(0, "home"), rule(1, "icmp", "*", "any", "any")],
        "deny-all and old open rule gone; the new one first"
    );

    let out = a.close_network("home").await.unwrap();
    assert_eq!(out.removed, [open_rule(0, "home")]);
    assert_eq!(
        out.after.unwrap().access,
        Access::DefaultAllow,
        "the deleted deny-all is not restored"
    );
}

/// A network named `any` here: a rule shown on `any` may be that network's
/// only (rf:src/firewall.rs:1214), so it does not prove `home` open.
#[tokio::test]
async fn allow_all_on_any_is_not_trusted_when_a_network_is_named_any() {
    use ray_proto::{Action::Allow, Direction::In, Protocol::Any};
    let mut r = roster();
    r.networks.push(network("any", NetworkRole::Member, vec![]));
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(r));
    ray.add_rule(FakeRule::new(In, Allow, Any).network("any"));
    let out = admin(&ray).open_network("home", false).await.unwrap();
    assert!(matches!(out, OpenOutcome::Opened { .. }), "{out:?}");
    assert_open_rule_sent(&fw_changes(&ray), "home");
}

#[tokio::test]
async fn network_named_any_or_a_bad_name_is_refused_before_any_request() {
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(FakeStatus::new(1).network(network("any", NetworkRole::Member, vec![]))),
    );
    let a = admin(&ray);
    for err in [
        a.open_network("any", false).await.unwrap_err(),
        a.open_network("any", true).await.unwrap_err(),
        a.close_network("any").await.unwrap_err(),
        a.create_network("any", None).await.unwrap_err(),
    ] {
        assert!(matches!(err, NestError::Usage(_)), "{err:?}");
        let text = err.to_string();
        assert!(
            text.starts_with("the network name \"any\" is reserved"),
            "{text}"
        );
        assert!(text.contains("Nothing was changed"), "{text}");
    }
    for bad in ["", "Home", "ho me", "home\u{1b}[2J", "-home"] {
        assert!(matches!(
            a.open_network(bad, false).await,
            Err(NestError::Usage(_))
        ));
        assert!(matches!(
            a.close_network(bad).await,
            Err(NestError::Usage(_))
        ));
    }
    assert_eq!(ray.connections(), 0, "nothing may reach the daemon");
}

#[tokio::test]
async fn open_needs_a_joined_network_close_does_not() {
    let mut r = roster();
    r.pending_networks = vec!["asked".into()];
    r.inactive_networks = vec![("saved".into(), None)];
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(r));
    // Left `gone`: Rayfish keeps its rules
    // (rf:src/daemon/network_registry.rs:958-970, 1048-1062).
    ray.add_rule(FakeRule::open("gone"));
    let a = admin(&ray);
    for net in ["gone", "asked", "saved"] {
        let err = a.open_network(net, false).await.unwrap_err();
        assert!(
            matches!(err, NestError::UnknownNetwork { .. }),
            "{net}: {err:?}"
        );
    }
    assert!(
        ray.request_kinds().iter().all(|k| k == "Status"),
        "{:?}",
        ray.request_kinds()
    );
    // The left-over rule shows as stale.
    let overview = a.client().overview().await.unwrap();
    let list = a.firewall_list(None).await.unwrap();
    assert_eq!(
        services::stale_open_rules(&list, &overview),
        [open_rule(0, "gone")]
    );
    ray.take_requests();

    let out = a.close_network("gone").await.unwrap();
    assert_eq!(out.removed, [open_rule(0, "gone")]);
    assert!(out.interrupted.is_none());
    assert_eq!(
        out.after.unwrap(),
        AfterClose {
            access: Access::Closed {
                blocking_denies: vec![]
            },
            allowed: vec![],
        }
    );
    assert!(
        matches!(
            changes(&ray).as_slice(),
            [
                IpcMessage::FirewallShow,
                IpcMessage::FirewallShow,
                IpcMessage::FirewallRemove { index: 0 },
                IpcMessage::FirewallShow,
            ]
        ),
        "plan read, re-read, remove, final read"
    );
    assert_eq!(ray.firewall_rules().len(), 1, "only the ICMP rule is left");

    // Nothing left to remove: nothing sent, no second read.
    let again = a.close_network("gone").await.unwrap();
    assert!(again.removed.is_empty());
    assert!(again.after.is_ok());
    assert!(matches!(
        changes(&ray).as_slice(),
        [IpcMessage::FirewallShow]
    ));
}

#[tokio::test]
async fn open_and_close_without_operator_rights_give_the_permission_hint() {
    let ray = fake();
    ray.set_auth(Auth::NotOperator);
    let a = admin(&ray);
    let check = |err: NestError| {
        match &err {
            NestError::RayPermission { hint } => assert_eq!(hint, OPERATOR_FIX),
            other => panic!("{other:?}"),
        }
        let text = err.to_string();
        #[cfg(unix)]
        assert!(text.contains("sudo ray set-operator $USER"), "{text}");
        // Windows: Rayfish's refusal names an Administrator terminal
        // (rf:src/daemon/ipc_dispatch.rs:140-145); so does the hint, never sudo.
        #[cfg(windows)]
        {
            assert!(
                text.contains("In a terminal opened as Administrator, run `ray set-operator <your Windows user name>`"),
                "{text}"
            );
            assert!(!text.contains("sudo"), "{text}");
        }
    };
    check(a.open_network("home", false).await.unwrap_err());
    // The reads are open; the add reached Rayfish and was refused.
    assert_eq!(
        ray.request_kinds(),
        ["Status", "FirewallShow", "FirewallAdd"]
    );
    ray.take_requests();
    ray.add_rule(FakeRule::open("home"));
    check(a.close_network("home").await.unwrap_err());
    assert!(matches!(
        changes(&ray).last(),
        Some(IpcMessage::FirewallRemove { index: 0 })
    ));
    assert_eq!(ray.firewall_rules().len(), 2, "nothing removed");
}

#[tokio::test]
async fn open_and_close_need_rayfish_running() {
    let dir = tempfile::tempdir().unwrap();
    let a = RayAdmin::new(RayClient::new(stale_socket(dir.path())))
        .with_socket_owner(SocketOwner::CurrentUser);
    let err = a.open_network("home", false).await.unwrap_err();
    assert!(matches!(err, NestError::RayUnavailable { .. }), "{err:?}");
    let err = a.close_network("home").await.unwrap_err();
    assert!(matches!(err, NestError::RayUnavailable { .. }), "{err:?}");
}

#[tokio::test]
async fn close_network_removes_only_local_open_rules_highest_first() {
    use ray_proto::{Action, Direction::In, Protocol};
    let ray = fake();
    // As a hand-edited firewall.toml may hold it: two open rules for home.
    ray.load_rules(vec![
        FakeRule::open("home"), // 0: ours
        FakeRule::new(In, Action::Allow, Protocol::Tcp)
            .ports(3000, 3000)
            .network("home"), // 1: a port share
        FakeRule::open("home").ports(0, u16::MAX), // 2: not the sent shape
        FakeRule::new(In, Action::Allow, Protocol::Icmp), // 3
        FakeRule::open("work"), // 4: another network
        FakeRule::new(In, Action::Allow, Protocol::Any), // 5: every network
        FakeRule::new(In, Action::Deny, Protocol::Any).network("home"), // 6
        FakeRule::open("home"), // 7: ours again
        FakeRule::open("home").peer(&endpoint_hex(2)), // 8: one peer only
        FakeRule::open("home").suggested_by("home"), // 9: suggested
    ]);
    let a = admin(&ray);
    let out = a.close_network("home").await.unwrap();
    assert_eq!(out.removed, [open_rule(7, "home"), open_rule(0, "home")]);
    assert!(out.interrupted.is_none());
    let removes: Vec<usize> = changes(&ray)
        .iter()
        .filter_map(|m| match m {
            IpcMessage::FirewallRemove { index } => Some(*index),
            _ => None,
        })
        .collect();
    assert_eq!(removes, [7, 0], "highest index first");
    // After: [share, 0-65535, icmp, open work, any, deny-all home, peer,
    // suggested]. Desktop is on home and work, so work's rule still lets it
    // in; ICMP is left out; the deny-all on home ends the search.
    let after = out.after.unwrap();
    assert_eq!(
        after.access,
        Access::Open {
            rule: rule(1, "any", "0-65535", "any", "home")
        }
    );
    let allowed: Vec<(usize, String, String)> = after
        .allowed
        .iter()
        .map(|r| (r.index, r.port.clone(), r.network.clone()))
        .collect();
    assert_eq!(
        allowed,
        [
            (0, "3000".to_owned(), "home".to_owned()),
            (1, "0-65535".to_owned(), "home".to_owned()),
            (3, "*".to_owned(), "work".to_owned()),
            (4, "*".to_owned(), "any".to_owned()),
        ]
    );
    assert_eq!(ray.firewall_rules().len(), 8);
}

#[tokio::test]
async fn close_network_refuses_when_the_list_changed() {
    let ray = fake();
    ray.add_rule(FakeRule::open("home"));
    let a = admin(&ray);
    // The read close plans from is older: the open rule was at index 1.
    let mut older = ray.firewall_rules();
    older.reverse();
    ray.once(Kind::of(&IpcMessage::FirewallShow), fw_state(older));
    let err = a.close_network("home").await.unwrap_err();
    assert!(matches!(err, NestError::Changed(_)), "{err:?}");
    assert!(err.to_string().contains("nothing was changed"), "{err}");
    assert!(fw_changes(&ray).is_empty(), "no FirewallRemove sent");
    assert_eq!(ray.firewall_rules().len(), 2);
}

/// Two open rules; the list changes between the first and the second
/// remove: the first stays removed and the outcome carries the typed error.
#[tokio::test]
async fn close_network_reports_a_remove_interrupted_after_another() {
    let ray = fake();
    ray.load_rules(vec![
        FakeRule::open("home"),
        FakeRule::open("home"),
        FakeRule::new(
            ray_proto::Direction::In,
            ray_proto::Action::Allow,
            ray_proto::Protocol::Icmp,
        ),
    ]);
    let before = ray.firewall_rules();
    let mut moved = before.clone();
    moved.swap(0, 2);
    // plan read, re-read before remove #1 (as now), re-read before #2
    // (changed), then the real state.
    let show = Kind::of(&IpcMessage::FirewallShow);
    ray.once(show.clone(), fw_state(before.clone()))
        .once(show.clone(), fw_state(before))
        .once(show, fw_state(moved));
    let out = admin(&ray).close_network("home").await.unwrap();
    assert_eq!(out.removed, [open_rule(1, "home")]);
    assert!(
        matches!(out.interrupted, Some(NestError::Changed(_))),
        "{:?}",
        out.interrupted
    );
    assert_eq!(
        out.after.unwrap().access,
        Access::Open {
            rule: open_rule(0, "home")
        },
        "read after: one open rule left"
    );
    assert_eq!(ray.firewall_rules().len(), 2);
}

/// S1: the rule is removed, then the read after fails: still `Ok`, with the
/// removed rule and the read's error.
#[tokio::test]
async fn close_network_keeps_removed_when_the_read_after_fails() {
    let ray = fake();
    ray.add_rule(FakeRule::open("home"));
    let now = ray.firewall_rules();
    let show = Kind::of(&IpcMessage::FirewallShow);
    ray.once(show.clone(), fw_state(now.clone()))
        .once(show.clone(), fw_state(now))
        .once(show, Reply::error("daemon stopping"));
    let out = admin(&ray).close_network("home").await.unwrap();
    assert_eq!(out.removed, [open_rule(0, "home")]);
    assert!(out.interrupted.is_none());
    assert!(
        matches!(&out.after, Err(NestError::Ray { message }) if message == "daemon stopping"),
        "{:?}",
        out.after
    );
    assert_eq!(ray.firewall_rules().len(), 1, "the rule is gone");
}

/// Each network has its own rule: open B after A gives two rules; closing A
/// leaves B open.
#[tokio::test]
async fn a_second_network_keeps_its_own_rule() {
    let ray = fake();
    let a = admin(&ray);
    for net in ["home", "work"] {
        assert!(matches!(
            a.open_network(net, false).await.unwrap(),
            OpenOutcome::Opened { .. }
        ));
    }
    let list = a.firewall_list(None).await.unwrap();
    assert_eq!(
        list.rules,
        [
            open_rule(0, "work"),
            open_rule(1, "home"),
            rule(2, "icmp", "*", "any", "any")
        ]
    );
    let out = a.close_network("home").await.unwrap();
    assert_eq!(out.removed, [open_rule(1, "home")]);
    let after = out.after.unwrap();
    assert_eq!(
        after.access,
        Access::Closed {
            blocking_denies: vec![]
        }
    );
    // Desktop is on home and work: work's open rule still lets it in.
    assert_eq!(after.allowed, [open_rule(0, "work")]);
    let overview = a.client().overview().await.unwrap();
    assert_eq!(
        services::network_access(&a.firewall_list(None).await.unwrap(), "work", &overview),
        Access::Open {
            rule: open_rule(0, "work")
        }
    );
}
