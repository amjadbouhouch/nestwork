//! Approvals window (S-M8): golden rows (hostile names), argument checks,
//! and the calls against a fake Rayfish and real test engines.

use std::fmt::Write as _;
use std::time::Duration;

use nest_core::Paths;
use nest_core::approvals::{PENDING_CAP, PeerClaim};
use nest_core::control::client::ControlClient;
use nest_core::engine::{EngineEntry, EntryState};
use nest_core::identity::{Identity, PublicKey};
use nest_core::ray::RayClient;
use nest_core::ray::mutate::{JoinRequest, RayAdmin, SocketOwner};
use nest_testkit::fake_ray::{
    Auth, FakeRay, FakeStatus, Kind, RayMessage, RayRole, Reply, network, short_hex,
};
use nest_testkit::homes::TempHome;
use nest_testkit::two_engines::TestEngine;

use super::*;
use crate::view::Platform;

// -- golden text --------------------------------------------------------------

/// The page as plain lines, the way a reader sees it.
fn golden(page: &ApprovalsPage) -> String {
    let mut out = String::from("[Join requests]\n");
    let r = &page.rayfish;
    if let Some(m) = &r.message {
        writeln!(out, "  ! {m}").unwrap();
    }
    for n in &r.networks {
        writeln!(out, "  {}", n.title).unwrap();
        for t in [&n.error, &n.empty].into_iter().flatten() {
            writeln!(out, "    ! {t}").unwrap();
        }
        for row in &n.rows {
            writeln!(out, "    {} | {} | {}", row.id, row.claims, row.seen).unwrap();
        }
        if let Some(m) = &n.more {
            writeln!(out, "    + {m}").unwrap();
        }
    }
    if let Some(m) = &r.more {
        writeln!(out, "  + {m}").unwrap();
    }
    out.push_str("[Engines]\n");
    let e = &page.engine;
    if let Some(m) = &e.message {
        writeln!(out, "  ! {m}").unwrap();
    }
    for row in &e.rows {
        writeln!(
            out,
            "  {} | {} | {} | {} | {}",
            row.short, row.fingerprint, row.claims, row.endpoint, row.seen
        )
        .unwrap();
    }
    if let Some(m) = &e.more {
        writeln!(out, "  + {m}").unwrap();
    }
    out
}

fn req(id: &str, host: Option<&str>, waiting: u64) -> JoinRequest {
    JoinRequest {
        short_id: id.to_owned(),
        hostname: host.map(str::to_owned),
        waiting_secs: waiting,
    }
}

fn entry(fp: &str, name: &str, endpoint: &str, first_seen: u64) -> EngineEntry {
    EngineEntry {
        fingerprint: fp.to_owned(),
        state: EntryState::Pending,
        name: name.to_owned(),
        name_is_claimed: true,
        endpoint_id: endpoint.to_owned(),
        first_seen,
        last_seen: first_seen,
        approved_at: 0,
        denied_at: 0,
    }
}

const FP_A: &str = "nest:ABCD-EFGH-IJKL-MNOP-QRST";
const FP_B: &str = "nest:2345-67AB-CDEF-GHIJ-KLMN";

/// Names a peer can claim that must not reach the page raw: bidi override,
/// zero-width, 300 characters, newline, markup.
const HOSTILE: [&str; 5] = [
    "evil\u{202E}txt.exe",
    "zero\u{200B}width",
    "",
    "two\nlines",
    "<script>alert(1)</script>",
];

fn long_name() -> String {
    "x".repeat(300)
}

#[test]
fn golden_rows_with_hostile_names() {
    let long = long_name();
    let names: Vec<&str> = HOSTILE
        .iter()
        .map(|n| if n.is_empty() { long.as_str() } else { n })
        .collect();
    let requests = vec![
        req("a1b2c3d4e5", Some(names[0]), 30),
        req("b1b2c3d4e5", Some(names[1]), 90),
        req("c1b2c3d4e5", Some(names[2]), 7200),
        req("d1b2c3d4e5", Some(names[3]), 200_000),
        req("e1b2c3d4e5", Some(names[4]), 0),
        req("f1b2c3d4e5", None, 5),
    ];
    let page = ApprovalsPage {
        rayfish: ray_list(vec![("home".into(), Ok(requests))], 0, Platform::Mac),
        engine: engine_list(
            &[
                entry(FP_A, names[3], &"ab".repeat(32), 1_000),
                entry(FP_B, names[4], "", 0),
            ],
            1_000 + 3 * 60 + 5,
        ),
    };
    let x63 = "x".repeat(63);
    let want = format!(
        "\
[Join requests]
  Network “home”
    d1b2c3d4e5 | claims to be “two?lines” | waiting 2 d
    c1b2c3d4e5 | claims to be “{x63}…” | waiting 2 h
    b1b2c3d4e5 | claims to be “zero?width” | waiting 1 min
    a1b2c3d4e5 | claims to be “evil?txt.exe” | waiting 30 s
    f1b2c3d4e5 | gave no name | waiting 5 s
    e1b2c3d4e5 | claims to be “<script>alert(1)</script>” | waiting 0 s
[Engines]
  nest:ABCD-EFGH… | nest:ABCD-EFGH-IJKL-MNOP-QRST | claims to be “two?lines” | claims Rayfish id ababababab | first seen 3 min ago
  nest:2345-67AB… | nest:2345-67AB-CDEF-GHIJ-KLMN | claims to be “<script>alert(1)</script>” |  | first seen: unknown
"
    );
    // (The claimed endpoint id is cut to SHORT_ID_LEN characters.)
    assert_eq!(golden(&page), want);

    // Every text the page shows is one line without hidden characters.
    let json_texts = |p: &ApprovalsPage| {
        let mut all = Vec::new();
        for n in &p.rayfish.networks {
            all.push(n.title.clone());
            for r in &n.rows {
                all.extend(
                    [
                        &r.id,
                        &r.claims,
                        &r.seen,
                        &r.confirm_approve,
                        &r.confirm_deny,
                    ]
                    .map(Clone::clone),
                );
            }
        }
        for r in &p.engine.rows {
            all.extend(
                [
                    &r.fingerprint,
                    &r.short,
                    &r.claims,
                    &r.endpoint,
                    &r.seen,
                    &r.confirm_approve,
                    &r.confirm_deny,
                ]
                .map(Clone::clone),
            );
        }
        all
    };
    for t in json_texts(&page) {
        assert!(!t.chars().any(is_unsafe_char), "{t:?}");
        assert!(t.chars().count() < 400, "{t:?}");
    }
}

#[test]
fn confirm_texts_name_the_id_first_and_the_name_as_claimed() {
    let list = ray_list(
        vec![(
            "home".into(),
            Ok(vec![req("a1b2c3d4e5", Some("desktop"), 3)]),
        )],
        0,
        Platform::Mac,
    );
    let row = &list.networks[0].rows[0];
    assert_eq!(
        row.confirm_approve,
        "Approve join request a1b2c3d4e5 on “home”? It claims to be “desktop”; it joins the network."
    );
    assert_eq!(
        row.confirm_deny,
        "Deny join request a1b2c3d4e5 on “home”? It claims to be “desktop”."
    );
    let e = engine_list(&[entry(FP_A, "laptop", "", 5)], 10);
    assert_eq!(
        e.rows[0].confirm_approve,
        "Approve engine nest:ABCD-EFGH…? It claims to be “laptop”. Approved engines can use this \
         Mac's clipboard sync and services."
    );
    assert_eq!(
        e.rows[0].confirm_deny,
        "Deny engine nest:ABCD-EFGH…? It claims to be “laptop”. It stays refused until you approve it."
    );
}

#[test]
fn same_claimed_name_rows_differ_by_id() {
    let list = ray_list(
        vec![(
            "home".into(),
            Ok(vec![
                req("a1b2c3d4e5", Some("desktop"), 3),
                req("0f0f0f0f0f", Some("desktop"), 3),
            ]),
        )],
        0,
        Platform::Mac,
    );
    let rows = &list.networks[0].rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].claims, rows[1].claims);
    assert_ne!(rows[0].id, rows[1].id);
    assert_ne!(rows[0].confirm_approve, rows[1].confirm_approve);
}

#[test]
fn lists_cap_at_fifty_rows_and_count_the_rest() {
    let requests: Vec<JoinRequest> = (0..60u64)
        .map(|i| req(&format!("{i:010x}"), Some("same"), 1000 - i))
        .collect();
    let list = ray_list(vec![("home".into(), Ok(requests))], 0, Platform::Mac);
    let n = &list.networks[0];
    assert_eq!(n.rows.len(), MAX_ROWS);
    assert_eq!(MAX_ROWS, 50);
    assert_eq!(n.rows[0].id, "0000000000", "oldest first");
    assert_eq!(
        n.more.as_deref(),
        Some("10 more not shown here; see `nestwork requests` for this network.")
    );

    // The engine never keeps more than PENDING_CAP (50): all are shown.
    let entries: Vec<EngineEntry> = (0..PENDING_CAP)
        .map(|i| entry(&fp(i), "e", "", 1))
        .collect();
    let e = engine_list(&entries, 2);
    assert_eq!(e.rows.len(), 50);
    assert_eq!(e.more, None);
    assert_eq!(e.message, None);
}

/// A distinct, well-formed fingerprint for index `i`.
fn fp(i: usize) -> String {
    const B32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let c = |n: usize| B32[n % 32] as char;
    format!("nest:{}{}AA-AAAA-AAAA-AAAA-AAAA", c(i / 32), c(i))
}

#[test]
fn empty_and_error_states() {
    let none = ray_list(Vec::new(), 0, Platform::Mac);
    assert_eq!(
        none.message.as_deref(),
        Some("This Mac coordinates no network, so no join requests come here.")
    );
    let down = ray_list_error(&NestError::RayUnavailable {
        socket: "/var/run/rayfish.sock".into(),
    });
    assert_eq!(down.message.as_deref(), Some("Rayfish is not running."));

    let mixed = ray_list(
        vec![
            ("home".into(), Ok(Vec::new())),
            (
                "work".into(),
                Err(NestError::Ray {
                    message: "only the coordinator of 'work'\nhas join requests".into(),
                }),
            ),
        ],
        3,
        Platform::Mac,
    );
    assert_eq!(
        golden(&ApprovalsPage {
            rayfish: mixed,
            engine: engine_list(&[], 0),
        }),
        "\
[Join requests]
  Network “home”
    ! No join requests.
  Network “work”
    ! Rayfish: only the coordinator of 'work'?has join requests
  + 3 more coordinated networks not shown; use `nestwork requests <network>`.
[Engines]
  ! No engines waiting.
"
    );

    let engine_down = engine_list_error(&NestError::EngineUnavailable {
        socket: "/h/.nestwork/run/control.sock".into(),
    });
    assert_eq!(
        engine_down.message.as_deref(),
        Some("Nestwork engine is not running.")
    );
    assert!(engine_down.rows.is_empty());
}

#[test]
fn rows_need_the_exact_id_shape_they_are_acted_on_with() {
    // RayAdmin lets hex ids up to 64 characters through; a row with an id the
    // action would refuse is not offered.
    let list = ray_list(
        vec![(
            "home".into(),
            Ok(vec![
                req(&"a".repeat(64), Some("long"), 1),
                req("a1b2c3d4e5", None, 1),
            ]),
        )],
        0,
        Platform::Mac,
    );
    let n = &list.networks[0];
    assert_eq!(n.rows.len(), 1);
    assert_eq!(
        n.more.as_deref(),
        Some("1 more not shown here; see `nestwork requests` for this network.")
    );
    let e = engine_list(&[entry("nest:ABCD", "x", "", 1)], 2);
    assert!(e.rows.is_empty());
    assert_eq!(
        e.more.as_deref(),
        Some("1 more not shown here; see `nestwork pending`.")
    );
}

#[test]
fn durations() {
    assert_eq!(duration_text(0), "0 s");
    assert_eq!(duration_text(59), "59 s");
    assert_eq!(duration_text(60), "1 min");
    assert_eq!(duration_text(3599), "59 min");
    assert_eq!(duration_text(3600), "1 h");
    assert_eq!(duration_text(86_400), "1 d");
}

// -- argument checks ------------------------------------------------------------

#[test]
fn short_id_shape() {
    assert!(check_short_id("a1b2c3d4e5").is_ok());
    assert!(check_short_id("0123456789").is_ok());
    for bad in [
        "",
        "a1b2c3d4e",     // 9
        "a1b2c3d4e5f",   // 11
        "A1B2C3D4E5",    // upper case: not how Rayfish prints it
        "a1b2c3d4eg",    // not hex
        "a1b2c3d4e\n",   // control
        "a1b2c3d4é",     // non-ASCII (10 bytes)
        "desktop123",    // a name
        &"a".repeat(64), // full id: Rayfish never lists one
    ] {
        let e = check_short_id(bad).unwrap_err();
        assert!(!e.contains(bad) || bad.is_empty(), "input not echoed: {e}");
    }
}

#[test]
fn fingerprint_shape() {
    assert!(check_fingerprint(FP_A).is_ok());
    assert!(check_fingerprint(FP_B).is_ok());
    for bad in [
        "",
        "nest:ABCD-EFGH",                // prefix only (the CLI takes it; we do not)
        "ABCD-EFGH-IJKL-MNOP-QRST",      // no nest:
        "nest:abcd-efgh-ijkl-mnop-qrst", // lower case
        "nest:ABCD-EFGH-IJKL-MNOP-QRS1", // 1 is not base32
        "nest:ABCDE-FGH-IJKL-MNOP-QRST", // wrong grouping
        "nest:ABCDEFGHIJKLMNOPQRST----", // dashes moved
        "nest:ABCD-EFGH-IJKL-MNOP-QRST ", // trailing space
        "nest:ABCD-EFGH-IJKL-MNOP-QRST-ABCD",
        "nest:ABCD\u{200B}EFGH-IJKL-MNOP-QRS",
        "laptop",
    ] {
        assert!(check_fingerprint(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn network_arg_shape() {
    assert!(check_network("home").is_ok());
    assert!(check_network("my net").is_ok());
    for bad in [
        "".to_owned(),
        "*".to_owned(),
        " home".to_owned(),
        "home\n".to_owned(),
        "ho\u{202E}me".to_owned(),
        "ho\u{200B}me".to_owned(),
        "h".repeat(MAX_NETWORK_ARG_BYTES + 1),
    ] {
        assert!(check_network(&bad).is_err(), "{bad:?}");
    }
    assert!(check_network(&"h".repeat(MAX_NETWORK_ARG_BYTES)).is_ok());
}

// -- calls against fake Rayfish and test engines -----------------------------------

fn admin(ray: &FakeRay) -> RayAdmin {
    RayAdmin::new(RayClient::new(ray.socket()).with_timeout(Duration::from_secs(2)))
        .with_socket_owner(SocketOwner::CurrentUser)
}

/// A fake Rayfish coordinating `home` (and a member of `club`).
fn coordinator() -> FakeRay {
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(
            FakeStatus::new(1)
                .network(network("home", RayRole::Coordinator, vec![]))
                .network(network("club", RayRole::Member, vec![])),
        ),
    );
    ray
}

fn no_engine(home: &TempHome) -> ControlClient {
    ControlClient::new(home.paths())
}

fn no_rayfish(home: &TempHome) -> RayAdmin {
    RayAdmin::new(RayClient::new(home.root().join("no-rayfish.sock")))
        .with_socket_owner(SocketOwner::CurrentUser)
}

fn kinds_of(ray: &FakeRay, kind: &str) -> usize {
    ray.request_kinds().iter().filter(|k| *k == kind).count()
}

fn key() -> PublicKey {
    Identity::generate().unwrap().public_key()
}

/// Record `name` as a pending engine on `engine`; returns its fingerprint.
async fn add_pending(engine: &TestEngine, name: &str) -> String {
    let key = key();
    engine
        .engine()
        .approvals()
        .store()
        .admit(PeerClaim {
            key,
            name: name.to_owned(),
            endpoint_id: "ab".repeat(32),
        })
        .await
        .unwrap();
    key.fingerprint()
}

#[tokio::test]
async fn rayfish_list_reads_coordinated_networks_only() {
    let ray = coordinator();
    ray.set_pending("home", vec![(7, Some("desktop")), (8, None)]);
    let home = TempHome::new().unwrap();
    let page = Approvals::new(admin(&ray), no_engine(&home)).load().await;
    assert_eq!(page.rayfish.message, None);
    assert_eq!(
        page.rayfish.networks.len(),
        1,
        "member network `club` not asked"
    );
    let n = &page.rayfish.networks[0];
    assert_eq!(n.network, "home");
    let mut ids: Vec<&str> = n.rows.iter().map(|r| r.id.as_str()).collect();
    ids.sort_unstable();
    let mut want = [short_hex(7), short_hex(8)];
    want.sort();
    assert_eq!(ids, want);
    // Engine down: its own list says so; the Rayfish list above still works.
    assert_eq!(
        page.engine.message.as_deref(),
        Some("Nestwork engine is not running.")
    );
    assert!(
        ray.request_kinds()
            .iter()
            .all(|k| k == "Status" || k == "Requests"),
        "{:?}",
        ray.request_kinds()
    );
}

#[tokio::test]
async fn rayfish_down_engine_list_still_works() {
    let engine = TestEngine::start("b").await.unwrap();
    let fp = add_pending(&engine, "laptop").await;
    let home = TempHome::new().unwrap();
    let page = Approvals::new(no_rayfish(&home), ControlClient::new(engine.paths()))
        .load()
        .await;
    assert_eq!(
        page.rayfish.message.as_deref(),
        Some("Rayfish is not running.")
    );
    assert!(page.rayfish.networks.is_empty());
    assert_eq!(page.engine.message, None);
    assert_eq!(page.engine.rows.len(), 1);
    assert_eq!(page.engine.rows[0].fingerprint, fp);
    assert_eq!(page.engine.rows[0].claims, "claims to be “laptop”");
}

#[tokio::test]
async fn approve_and_deny_a_join_request_by_id() {
    let ray = coordinator();
    ray.set_pending("home", vec![(7, Some("desktop")), (8, Some("laptop"))]);
    let home = TempHome::new().unwrap();
    let a = Approvals::new(admin(&ray), no_engine(&home));

    let out = a.decide_request("home", &short_hex(7), true).await;
    assert_eq!(out.kind, OutcomeKind::Done, "{out:?}");
    assert!(
        out.message.starts_with(&format!(
            "Approved join request {} on “home”.",
            short_hex(7)
        )),
        "{}",
        out.message
    );

    let out = a.decide_request("home", &short_hex(8), false).await;
    assert_eq!(out.kind, OutcomeKind::Done, "{out:?}");
    let left = ray.pending("home");
    assert_eq!(left.len(), 1);
    assert!(left[0].denied);

    // Rayfish got the short id, never a name.
    let sent: Vec<String> = ray
        .take_requests()
        .into_iter()
        .filter_map(|m| match m {
            RayMessage::AcceptRequest { id, .. } | RayMessage::DenyRequest { id, .. } => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(sent, [short_hex(7), short_hex(8)]);
}

#[tokio::test]
async fn same_claimed_name_approving_one_leaves_the_other() {
    let ray = coordinator();
    ray.set_pending("home", vec![(7, Some("desktop")), (8, Some("desktop"))]);
    let home = TempHome::new().unwrap();
    let a = Approvals::new(admin(&ray), no_engine(&home));
    let page = a.load().await;
    let rows = &page.rayfish.networks[0].rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].claims, rows[1].claims);
    assert_ne!(rows[0].id, rows[1].id);

    let out = a.decide_request("home", &short_hex(8), true).await;
    assert_eq!(out.kind, OutcomeKind::Done, "{out:?}");
    let left = ray.pending("home");
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].seed, 7);
    assert!(!left[0].denied, "the other request is untouched");
}

#[tokio::test]
async fn request_gone_meanwhile_is_already_handled_and_nothing_is_sent() {
    let ray = coordinator();
    ray.set_pending("home", vec![(7, Some("desktop")), (8, None)]);
    let home = TempHome::new().unwrap();
    let a = Approvals::new(admin(&ray), no_engine(&home));
    let _ = a.load().await;
    // Another coordinator admitted 7 meanwhile.
    ray.set_pending("home", vec![(8, None)]);
    ray.take_requests();

    let out = a.decide_request("home", &short_hex(7), true).await;
    assert_eq!(out.kind, OutcomeKind::Handled, "{out:?}");
    assert_eq!(
        out.message,
        format!(
            "Join request {} on “home” was already handled; the list was refreshed.",
            short_hex(7)
        )
    );
    assert_eq!(kinds_of(&ray, "AcceptRequest"), 0);
    let out = a.decide_request("home", &short_hex(7), false).await;
    assert_eq!(out.kind, OutcomeKind::Handled);
    assert_eq!(kinds_of(&ray, "DenyRequest"), 0);

    // The reload shows the list without it.
    let page = a.load().await;
    let ids: Vec<&str> = page.rayfish.networks[0]
        .rows
        .iter()
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(ids, [short_hex(8)]);
}

/// The request was there at our check, but Rayfish no longer had it when the
/// accept arrived (another coordinator was faster): "already handled".
#[tokio::test]
async fn request_gone_between_check_and_accept_is_already_handled() {
    let ray = coordinator();
    ray.set_pending("home", vec![(7, None)]);
    let home = TempHome::new().unwrap();
    let a = Approvals::new(admin(&ray), no_engine(&home));
    // Rayfish's own reply for an id it no longer has
    // (rf:src/daemon/mesh/invite.rs:289-301), held 300 ms: meanwhile the
    // request leaves the fake's queue, as when another coordinator was faster.
    ray.once(
        Kind::of(&RayMessage::AcceptRequest {
            network: String::new(),
            id: String::new(),
        }),
        Reply::error(format!("no pending request matching '{}'", short_hex(7)))
            .delay(Duration::from_millis(300)),
    );
    let ray_ref = &ray;
    let id = short_hex(7);
    let (out, ()) = tokio::join!(a.decide_request("home", &id, true), async {
        // The fake records a request before its reply delay starts.
        for _ in 0..400 {
            if kinds_of(ray_ref, "AcceptRequest") == 1 {
                ray_ref.set_pending("home", vec![]);
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("AcceptRequest never arrived");
    });
    assert_eq!(out.kind, OutcomeKind::Handled, "{out:?}");
    assert_eq!(kinds_of(&ray, "AcceptRequest"), 1);
}

#[tokio::test]
async fn request_still_listed_after_an_error_is_a_failure_with_rayfish_text() {
    let ray = coordinator();
    ray.set_pending("home", vec![(7, None)]);
    ray.set_auth(Auth::NotOperator);
    let home = TempHome::new().unwrap();
    let a = Approvals::new(admin(&ray), no_engine(&home));
    let out = a.decide_request("home", &short_hex(7), true).await;
    assert_eq!(out.kind, OutcomeKind::Failed, "{out:?}");
    assert!(out.message.contains("operator"), "{}", out.message);
    assert!(!out.message.contains('\n'));
    assert_eq!(ray.pending("home").len(), 1);
}

#[tokio::test]
async fn impostor_claiming_the_id_as_its_name_blocks_the_action() {
    let ray = coordinator();
    let target = short_hex(7);
    ray.set_pending("home", vec![(7, None), (9, Some(target.as_str()))]);
    let home = TempHome::new().unwrap();
    let a = Approvals::new(admin(&ray), no_engine(&home));
    let out = a.decide_request("home", &target, true).await;
    assert_eq!(out.kind, OutcomeKind::Failed, "{out:?}");
    assert!(
        out.message.contains("Deny that request first"),
        "{}",
        out.message
    );
    assert_eq!(kinds_of(&ray, "AcceptRequest"), 0);
    assert_eq!(ray.pending("home").len(), 2);

    // Once the real request is gone, its id must not reach the impostor by name.
    ray.set_pending("home", vec![(9, Some(target.as_str()))]);
    let out = a.decide_request("home", &target, true).await;
    assert_eq!(out.kind, OutcomeKind::Handled, "{out:?}");
    assert_eq!(kinds_of(&ray, "AcceptRequest"), 0);
    assert_eq!(ray.pending("home").len(), 1, "impostor not admitted");
}

#[tokio::test]
async fn double_click_sends_one_accept() {
    let ray = coordinator();
    ray.set_pending("home", vec![(7, None)]);
    ray.once(
        Kind::of(&RayMessage::AcceptRequest {
            network: String::new(),
            id: String::new(),
        }),
        Reply::ok("accepted").delay(Duration::from_millis(400)),
    );
    let home = TempHome::new().unwrap();
    let a = Approvals::new(admin(&ray), no_engine(&home));
    let id = short_hex(7);
    let (first, second) = tokio::join!(a.decide_request("home", &id, true), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        a.decide_request("home", &id, true).await
    });
    assert_eq!(first.kind, OutcomeKind::Done, "{first:?}");
    assert_eq!(second.kind, OutcomeKind::Busy, "{second:?}");
    assert_eq!(kinds_of(&ray, "AcceptRequest"), 1);
    // A deny on another row during the call is refused too (one at a time).
    assert_eq!(kinds_of(&ray, "DenyRequest"), 0);
}

#[tokio::test]
async fn bad_arguments_send_nothing() {
    let ray = coordinator();
    ray.set_pending("home", vec![(7, Some("desktop"))]);
    let home = TempHome::new().unwrap();
    let a = Approvals::new(admin(&ray), no_engine(&home));
    for (net, id) in [
        ("home", "desktop"),
        ("home", &short_hex(7)[..8]),
        ("home", &short_hex(7).to_uppercase()),
        ("home\n", &short_hex(7)),
        ("", &short_hex(7)),
    ] {
        let out = a.decide_request(net, id, true).await;
        assert_eq!(out.kind, OutcomeKind::Failed, "{net:?} {id:?}");
    }
    for fp in ["laptop", "nest:ABCD-EFGH", ""] {
        let out = a.decide_engine(fp, true).await;
        assert_eq!(out.kind, OutcomeKind::Failed, "{fp:?}");
    }
    assert!(ray.request_kinds().is_empty(), "{:?}", ray.request_kinds());
    // A network this Mac does not coordinate: Rayfish's refusal, passed on.
    let out = a.decide_request("club", &short_hex(7), true).await;
    assert_eq!(out.kind, OutcomeKind::Failed);
    assert!(out.message.contains("coordinator"), "{}", out.message);
    assert_eq!(kinds_of(&ray, "AcceptRequest"), 0);
}

#[tokio::test]
async fn approve_and_deny_an_engine_by_full_fingerprint() {
    let engine = TestEngine::start("b").await.unwrap();
    let laptop = add_pending(&engine, "laptop").await;
    let tablet = add_pending(&engine, "laptop").await;
    let home = TempHome::new().unwrap();
    let a = Approvals::new(no_rayfish(&home), ControlClient::new(engine.paths()));

    let page = a.load().await;
    assert_eq!(page.engine.rows.len(), 2);
    assert_eq!(page.engine.rows[0].claims, page.engine.rows[1].claims);

    let out = a.decide_engine(&laptop, true).await;
    assert_eq!(out.kind, OutcomeKind::Done, "{out:?}");
    assert_eq!(
        engine.engine().lookup(&laptop).await.unwrap().state,
        EntryState::Approved
    );
    assert_eq!(
        engine.engine().lookup(&tablet).await.unwrap().state,
        EntryState::Pending,
        "same claimed name, other key: untouched"
    );

    let out = a.decide_engine(&tablet, false).await;
    assert_eq!(out.kind, OutcomeKind::Done, "{out:?}");
    assert_eq!(
        engine.engine().lookup(&tablet).await.unwrap().state,
        EntryState::Denied
    );
    assert_eq!(
        a.load().await.engine.message.as_deref(),
        Some("No engines waiting.")
    );
}

#[tokio::test]
async fn engine_handled_elsewhere_is_already_handled() {
    let engine = TestEngine::start("b").await.unwrap();
    let fp = add_pending(&engine, "laptop").await;
    let home = TempHome::new().unwrap();
    let a = Approvals::new(no_rayfish(&home), ControlClient::new(engine.paths()));
    let _ = a.load().await;
    // Denied with the CLI meanwhile: Approve must not turn that around.
    engine.engine().deny(&fp).await.unwrap();

    let out = a.decide_engine(&fp, true).await;
    assert_eq!(out.kind, OutcomeKind::Handled, "{out:?}");
    assert!(
        out.message.contains("(it is denied now)"),
        "{}",
        out.message
    );
    assert_eq!(
        engine.engine().lookup(&fp).await.unwrap().state,
        EntryState::Denied
    );

    // A fingerprint the engine never saw: also gone.
    let out = a.decide_engine(FP_A, false).await;
    assert_eq!(out.kind, OutcomeKind::Handled, "{out:?}");
}

#[tokio::test]
async fn engine_down_fails_the_engine_action_only() {
    let home = TempHome::new().unwrap();
    let ray = coordinator();
    ray.set_pending("home", vec![(7, None)]);
    let a = Approvals::new(admin(&ray), no_engine(&home));
    let out = a.decide_engine(FP_A, true).await;
    assert_eq!(out.kind, OutcomeKind::Failed);
    assert_eq!(out.message, "Nestwork engine is not running.");
    let out = a.decide_request("home", &short_hex(7), true).await;
    assert_eq!(out.kind, OutcomeKind::Done, "{out:?}");
}

/// Double click on an engine row: the engine sees one connection. The
/// "engine" here accepts, counts and never answers, so the first call stays
/// in flight until its reply timeout.
#[tokio::test]
async fn engine_double_click_makes_one_call() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let home = TempHome::new().unwrap();
    let paths: &Paths = home.paths();
    std::fs::create_dir_all(paths.run_dir()).unwrap();
    for dir in [paths.home(), paths.run_dir().as_path()] {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let listener = tokio::net::UnixListener::bind(paths.control_socket()).unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = accepted.clone();
    let server = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((s, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            held.push(s);
        }
    });

    let control = ControlClient::new(paths).with_reply_timeout(Duration::from_millis(600));
    let a = Approvals::new(no_rayfish(&home), control);
    let (first, second) = tokio::join!(a.decide_engine(FP_A, true), async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        a.decide_engine(FP_A, true).await
    });
    assert_eq!(second.kind, OutcomeKind::Busy, "{second:?}");
    assert_eq!(first.kind, OutcomeKind::Failed, "{first:?}");
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
    server.abort();
}
