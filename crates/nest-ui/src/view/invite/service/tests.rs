//! Invite commands of the main window's Add a device page against the fake
//! Rayfish daemon (S-M7, M-R4).

use std::time::Duration;

use nest_core::clip::MemoryClipboard;
use nest_core::ray::RayClient;
use nest_core::ray::mutate::SocketOwner;
use nest_testkit::fake_ray::{
    Auth, FakeInvite, FakeRay, FakeStatus, Kind, RayMessage, RayPeerState, RayRole, Reply,
    invite_code, network, peer, short_hex,
};

use super::*;

const LABEL: &str = WINDOW_LABEL;

fn invite_create_kind() -> Kind {
    Kind::of(&RayMessage::InviteCreate {
        network: String::new(),
        expires_secs: 0,
        hostname: None,
        reusable: false,
    })
}

/// This Mac (seed 1) coordinates "home"; on "work" it is a member and peer
/// 7 (hostile hostname) is the coordinator.
fn fake() -> FakeRay {
    let ray = FakeRay::start();
    let mut boss = peer(7, Some("evil\u{202E}name"), RayPeerState::Active);
    boss.is_coordinator = true;
    ray.on(
        Kind::status(),
        Reply::status(
            FakeStatus::new(1)
                .network(network(
                    "home",
                    RayRole::Coordinator,
                    vec![peer(2, Some("desktop"), RayPeerState::Active)],
                ))
                .network(network("work", RayRole::Member, vec![boss])),
        ),
    );
    ray
}

fn service(ray: &FakeRay) -> (Arc<InviteService>, MemoryClipboard) {
    let admin =
        RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser);
    let clip = MemoryClipboard::new();
    let svc = Arc::new(InviteService::new(admin, Arc::new(clip.clone())));
    svc.page_opened();
    (svc, clip)
}

/// Requests other than the open `Status` read.
fn changes(ray: &FakeRay) -> Vec<String> {
    ray.request_kinds()
        .into_iter()
        .filter(|k| k != "Status")
        .collect()
}

#[tokio::test]
async fn other_windows_are_refused_and_nothing_is_sent() {
    let ray = fake();
    let (svc, clip) = service(&ray);
    let created = svc.create(LABEL, "home", None).await.unwrap();
    ray.take_requests();

    for label in ["setup", "join", "approvals", "invite", "", "main ", "Main"] {
        assert_eq!(svc.networks(label).await.unwrap_err(), WRONG_WINDOW);
        assert_eq!(svc.list(label, "home").await.unwrap_err(), WRONG_WINDOW);
        let err = svc.create(label, "home", None).await.unwrap_err();
        assert_eq!(err, WRONG_WINDOW);
        assert_eq!(svc.qr(label).unwrap_err(), WRONG_WINDOW);
        assert_eq!(svc.copy(label).unwrap_err(), WRONG_WINDOW);
        let err = svc.revoke(label, "home", &created.id).await.unwrap_err();
        assert_eq!(err, WRONG_WINDOW);
    }
    assert!(ray.request_kinds().is_empty(), "{:?}", ray.request_kinds());
    assert!(clip.writes().is_empty());
}

#[tokio::test]
async fn create_show_copy_revoke() {
    let ray = fake();
    let (svc, clip) = service(&ray);

    let nets = svc.networks(LABEL).await.unwrap();
    assert_eq!(
        nets.iter()
            .map(|n| (n.name.as_str(), n.coordinator))
            .collect::<Vec<_>>(),
        [("home", true), ("work", false)]
    );

    let created = svc.create(LABEL, "home", Some(" laptop-2 ")).await.unwrap();
    assert_eq!(created.code, invite_code(200, 1, 1));
    assert_eq!(created.expires, "24 hours");
    assert_eq!(created.hostname.as_deref(), Some("laptop-2"));
    // Exactly what Rayfish got: single use, 24 h, the hostname.
    let sent: Vec<(String, u64, Option<String>, bool)> = ray
        .take_requests()
        .into_iter()
        .filter_map(|m| match m {
            RayMessage::InviteCreate {
                network,
                expires_secs,
                hostname,
                reusable,
            } => Some((network, expires_secs, hostname, reusable)),
            _ => None,
        })
        .collect();
    assert_eq!(
        sent,
        [(
            "home".to_owned(),
            86_400,
            Some("laptop-2".to_owned()),
            false
        )]
    );

    // Show QR, copy.
    let svg = svc.qr(LABEL).unwrap();
    assert_eq!(svg, crate::qr::svg(&created.code).unwrap());
    svc.copy(LABEL).unwrap();
    assert_eq!(clip.writes(), std::slice::from_ref(&created.code));

    // Listed as this window's invite, revocable.
    let rows = svc.list(LABEL, "home").await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, created.id);
    assert!(rows[0].current && rows[0].revocable);
    assert_eq!(rows[0].status, "Not used yet");

    // Revoke: Rayfish marks it, the window forgets the code.
    let view = svc.revoke(LABEL, "home", &created.id).await.unwrap();
    assert_eq!(view.id, created.id);
    assert_eq!(ray.invites("home")[0].status, "revoked");
    assert!(svc.qr(LABEL).is_err());
    assert!(svc.copy(LABEL).is_err());
    let rows = svc.list(LABEL, "home").await.unwrap();
    assert_eq!(rows[0].status, "Revoked");
    assert!(!rows[0].revocable && !rows[0].current);

    // Revoking again: reported, nothing sent.
    ray.take_requests();
    let again = svc.revoke(LABEL, "home", &created.id).await.unwrap();
    assert!(again.message.contains("already"), "{}", again.message);
    assert!(!changes(&ray).contains(&"InviteRevoke".to_owned()));
}

#[tokio::test]
async fn not_coordinator_no_create_and_no_list() {
    let ray = fake();
    let (svc, _) = service(&ray);
    let err = svc.create(LABEL, "work", None).await.unwrap_err();
    let ask = format!("ask a coordinator ({})", short_hex(7));
    assert!(err.contains(&ask), "short id only: {err}");
    assert!(!err.contains("evil"));
    assert!(svc.list(LABEL, "work").await.unwrap().is_empty());
    let err = svc.revoke(LABEL, "work", "a0000001").await.unwrap_err();
    assert!(err.contains("not a coordinator"), "{err}");
    assert!(changes(&ray).is_empty(), "{:?}", changes(&ray));

    // Unknown network: refused locally too.
    assert!(svc.create(LABEL, "nope", None).await.is_err());
    assert!(changes(&ray).is_empty());
}

#[tokio::test]
async fn bad_hostname_is_refused_before_anything_is_sent() {
    let ray = fake();
    let (svc, _) = service(&ray);
    for bad in ["Laptop", "has space", "x\u{202E}y", &"a".repeat(200)] {
        assert!(
            svc.create(LABEL, "home", Some(bad)).await.is_err(),
            "{bad:?}"
        );
    }
    assert!(ray.request_kinds().is_empty());
}

#[tokio::test]
async fn rayfish_errors_pass_through_cleaned_and_without_the_code() {
    let ray = fake();
    let (svc, _) = service(&ray);
    let first = svc.create(LABEL, "home", None).await.unwrap();

    // A daemon error that (absurdly) quotes the shown code, with a newline.
    ray.once(
        invite_create_kind(),
        Reply::error(format!("quota hit\nfor {}", first.code)),
    );
    let err = svc.create(LABEL, "home", None).await.unwrap_err();
    assert_eq!(err, "Rayfish: quota hit?for [invite code]");
    assert_eq!(svc.qr(LABEL).unwrap(), crate::qr::svg(&first.code).unwrap());

    // Not operator: Rayfish's refusal, one line.
    ray.set_auth(Auth::NotOperator);
    let err = svc.create(LABEL, "home", None).await.unwrap_err();
    assert!(err.contains("not a Rayfish operator"), "{err}");
    assert!(!err.contains('\n'));
    assert!(svc.list(LABEL, "home").await.is_err());

    // Rayfish not running.
    let gone = RayAdmin::new(RayClient::new("/nonexistent/rayfish.sock"))
        .with_socket_owner(SocketOwner::CurrentUser);
    let svc = InviteService::new(gone, Arc::new(MemoryClipboard::new()));
    svc.page_opened();
    assert!(!svc.networks(LABEL).await.unwrap_err().is_empty());
}

#[tokio::test]
async fn double_click_create_mints_one_invite() {
    let ray = fake();
    ray.once(
        invite_create_kind(),
        Reply::with(|| RayMessage::InviteCreated {
            code: invite_code(200, 1, 9),
            id: "a0000009".into(),
            expires_secs: 86_400,
        })
        .delay(Duration::from_millis(400)),
    );
    let (svc, _) = service(&ray);
    let first = tokio::spawn({
        let svc = svc.clone();
        async move { svc.create(LABEL, "home", None).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second = svc.create(LABEL, "home", None).await;
    assert_eq!(second.unwrap_err(), "An invite is already being created.");
    let first = first.await.unwrap().unwrap();
    assert_eq!(first.id, "a0000009");
    let creates = changes(&ray)
        .into_iter()
        .filter(|k| k == "InviteCreate")
        .count();
    assert_eq!(creates, 1);

    // Free again afterwards.
    assert!(svc.create(LABEL, "home", None).await.is_ok());
}

#[tokio::test]
async fn reopen_forgets_the_code_and_lists_the_old_invite_with_revoke() {
    let ray = fake();
    let (svc, clip) = service(&ray);
    let created = svc.create(LABEL, "home", None).await.unwrap();

    svc.page_closed();
    assert!(svc.qr(LABEL).is_err());
    svc.page_opened();
    assert!(svc.qr(LABEL).is_err(), "old code not shown again");
    assert!(svc.copy(LABEL).is_err());
    assert!(clip.writes().is_empty());

    let rows = svc.list(LABEL, "home").await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, created.id);
    assert!(rows[0].revocable, "old invite can be revoked");
    assert!(!rows[0].current, "but its code is gone");
    svc.revoke(LABEL, "home", &rows[0].id).await.unwrap();
    assert_eq!(ray.invites("home")[0].status, "revoked");
}

/// The menu asking for the page already shown keeps its code; leaving the
/// page drops it (M-R4).
#[tokio::test]
async fn showing_the_shown_page_again_keeps_the_code_leaving_drops_it() {
    let ray = fake();
    let (svc, clip) = service(&ray);
    svc.create(LABEL, "home", None).await.unwrap();
    svc.page_opened();
    svc.copy(LABEL).unwrap();
    assert!(svc.qr(LABEL).is_ok());
    assert_eq!(clip.writes().len(), 1);
    svc.page_closed();
    assert!(svc.copy(LABEL).is_err());
    assert!(svc.qr(LABEL).is_err());
    assert_eq!(clip.writes().len(), 1);
}

#[tokio::test]
async fn page_left_while_creating_keeps_nothing() {
    let ray = fake();
    ray.once(
        invite_create_kind(),
        Reply::with(|| RayMessage::InviteCreated {
            code: invite_code(200, 1, 5),
            id: "a0000005".into(),
            expires_secs: 86_400,
        })
        .delay(Duration::from_millis(300)),
    );
    let (svc, _) = service(&ray);
    let running = tokio::spawn({
        let svc = svc.clone();
        async move { svc.create(LABEL, "home", None).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    svc.page_closed();
    let err = running.await.unwrap().unwrap_err();
    assert!(err.contains("closed"), "{err}");
    assert!(!err.contains(&invite_code(200, 1, 5)));
    svc.page_opened();
    assert!(svc.qr(LABEL).is_err());

    // With the page not shown, Create is refused before anything is sent.
    svc.page_closed();
    ray.take_requests();
    assert!(svc.create(LABEL, "home", None).await.is_err());
    assert!(ray.request_kinds().is_empty());
}

#[tokio::test]
async fn used_or_expired_invites_are_shown_as_such() {
    let ray = fake();
    let mut used = FakeInvite::pending("b0000001").status("redeemed");
    used.redeemer = Some("0202020202".into());
    ray.add_invite("home", used);
    ray.add_invite("home", FakeInvite::pending("b0000002").status("expired"));
    ray.add_invite("home", FakeInvite::pending("b0000003").reusable());
    let (svc, _) = service(&ray);

    let rows = svc.list(LABEL, "home").await.unwrap();
    let got: Vec<(&str, &str, &str, bool)> = rows
        .iter()
        .map(|r| {
            (
                r.id.as_str(),
                r.status.as_str(),
                r.detail.as_str(),
                r.revocable,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("b0000001", "Used", "by 0202020202", false),
            ("b0000002", "Expired", "", false),
        ],
        "reusable keys are not listed"
    );

    // Used meanwhile (another window, the CLI): Rayfish's refusal is shown.
    let err = svc.revoke(LABEL, "home", "b0000001").await.unwrap_err();
    assert_eq!(err, "Rayfish: cannot revoke an already-used invite");
    // Unknown id.
    let err = svc.revoke(LABEL, "home", "c0000000").await.unwrap_err();
    assert!(err.contains("no invite"), "{err}");
    // Not hex: refused locally.
    ray.take_requests();
    assert!(svc.revoke(LABEL, "home", "../x").await.is_err());
    assert!(ray.request_kinds().is_empty());
}

#[tokio::test]
async fn clipboard_failure_is_a_fixed_message() {
    let ray = fake();
    let (svc, clip) = service(&ray);
    let created = svc.create(LABEL, "home", None).await.unwrap();
    clip.fail_writes(true);
    let err = svc.copy(LABEL).unwrap_err();
    assert_eq!(err, "The clipboard could not be written.");
    assert!(!err.contains(&created.code));
}
