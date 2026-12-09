//! Invite logic of the main window's Add a device page (S-M7, M-R4).

use std::net::Ipv6Addr;

use nest_core::ray::model::{Machine, MachineNetwork, NetworkInfo, Online, Overview};
use qrcode::{EcLevel, QrCode};

use super::*;
use crate::view::Platform;

fn id(seed: u8) -> String {
    format!("{seed:02x}").repeat(32)
}

fn net(name: &str, role: &str) -> NetworkInfo {
    NetworkInfo {
        name: name.into(),
        role: role.into(),
        my_ipv6: Ipv6Addr::LOCALHOST,
        my_hostname: Some("mbp".into()),
        peers: 1,
        online: 1,
        incompatible: None,
        pending_requests: 0,
    }
}

/// Peer `seed` with hostname `host`, coordinator of the networks marked true.
fn machine(seed: u8, host: &str, nets: &[(&str, bool)]) -> Machine {
    Machine {
        endpoint_id: id(seed),
        short_id: id(seed)[..10].to_string(),
        hostname: Some(host.into()),
        networks: nets
            .iter()
            .map(|(name, coord)| MachineNetwork {
                name: (*name).into(),
                ipv6: Ipv6Addr::LOCALHOST,
                is_coordinator: *coord,
                hostname: None,
            })
            .collect(),
        state: Online::Online,
        conn: None,
        rtt_ms: None,
        is_coordinator: nets.iter().any(|(_, c)| *c),
        own_device: false,
        user_identity: None,
        incompatible: false,
    }
}

fn overview(networks: Vec<NetworkInfo>, machines: Vec<Machine>) -> Overview {
    Overview {
        endpoint_id: id(1),
        short_id: id(1)[..10].to_string(),
        active: true,
        daemon_version: "0.5.21".into(),
        networks,
        pending_networks: Vec::new(),
        inactive_networks: Vec::new(),
        machines,
    }
}

fn entry(id: &str, status: &str, created: u64, expires: u64) -> InviteEntry {
    InviteEntry {
        id: id.into(),
        status: status.into(),
        created,
        expires,
        redeemer: None,
        hostname: None,
        reusable: false,
    }
}

// -- networks ---------------------------------------------------------------

#[test]
fn coordinator_networks_first_others_name_coordinators_by_short_id() {
    let o = overview(
        vec![
            net("work", "member"),
            net("home", "coordinator"),
            net("lab", "member"),
        ],
        vec![
            // A hostile hostname must never appear: only short ids.
            machine(
                7,
                "evil\u{202E}; rm -rf ~",
                &[("work", true), ("home", false)],
            ),
            machine(3, "desk", &[("work", true)]),
            machine(9, "pi", &[("work", false)]),
        ],
    );
    let choices = network_choices(&o, Platform::Mac);
    assert_eq!(
        choices,
        vec![
            NetworkChoice {
                name: "home".into(),
                coordinator: true,
                coordinators: vec![],
                note: None,
            },
            NetworkChoice {
                name: "lab".into(),
                coordinator: false,
                coordinators: vec![],
                note: Some(
                    "This Mac is not a coordinator of “lab”; ask a coordinator for an invite."
                        .into()
                ),
            },
            NetworkChoice {
                name: "work".into(),
                coordinator: false,
                coordinators: vec![id(3)[..10].to_string(), id(7)[..10].to_string()],
                note: Some(
                    "This Mac is not a coordinator of “work”; ask a coordinator \
                     (0303030303, 0707070707) for an invite."
                        .into()
                ),
            },
        ]
    );
    let msg = not_coordinator_message(&choices[2], Platform::Mac);
    assert_eq!(
        msg,
        "This Mac is not a coordinator of “work”; ask a coordinator \
         (0303030303, 0707070707) for an invite."
    );
    assert!(!msg.contains("evil") && !msg.contains("desk"));
    assert_eq!(
        not_coordinator_message(&choices[1], Platform::Mac),
        "This Mac is not a coordinator of “lab”; ask a coordinator for an invite."
    );
}

#[test]
fn no_networks_no_choices() {
    assert!(network_choices(&overview(vec![], vec![]), Platform::Mac).is_empty());
}

#[test]
fn pick_network_checks_the_argument_and_membership() {
    let choices = network_choices(
        &overview(vec![net("home", "coordinator")], vec![]),
        Platform::Mac,
    );
    assert_eq!(
        pick_network(&choices, "home", Platform::Mac).unwrap().name,
        "home"
    );
    assert!(pick_network(&choices, "gone", Platform::Mac).is_err());
    let long = "h".repeat(MAX_ARG_LEN + 1);
    let err = pick_network(&choices, &long, Platform::Mac).unwrap_err();
    assert!(!err.contains("hhhh"), "value not echoed: {err}");
    assert!(pick_network(&choices, "ho\nme", Platform::Mac).is_err());
    assert!(pick_network(&choices, "home\u{200B}", Platform::Mac).is_err());
}

// -- create options ---------------------------------------------------------

#[test]
fn defaults_are_single_use_24_hours() {
    let opts = create_options(None).unwrap();
    assert_eq!(
        opts,
        InviteOptions {
            expires: Some(Duration::from_secs(86_400)),
            hostname: None,
            reusable: false,
        }
    );
    assert_eq!(create_options(Some("  ")).unwrap(), opts);
    assert_eq!(create_options(Some("")).unwrap(), opts);
}

#[test]
fn hostname_is_trimmed_and_checked_with_rayfish_rule() {
    assert_eq!(
        create_options(Some(" laptop-2 \n"))
            .unwrap()
            .hostname
            .as_deref(),
        Some("laptop-2")
    );
    for bad in [
        "Laptop",
        "-laptop",
        "lap top",
        "lap_top",
        "laptop-",
        "lap\u{202E}",
    ] {
        assert!(create_options(Some(bad)).is_err(), "{bad:?} accepted");
    }
    let err = create_options(Some(&"a".repeat(64))).unwrap_err();
    assert!(err.contains("too long"), "{err}");
    assert!(create_options(Some(&"a".repeat(63))).is_ok());
    assert!(create_options(Some(&"a".repeat(MAX_ARG_LEN + 1))).is_err());
}

#[test]
fn invite_id_must_be_hex() {
    assert_eq!(check_invite_id("a0000001").unwrap(), "a0000001");
    for bad in ["", "xyz", "a000 0001", "a0\n", &"a".repeat(MAX_ARG_LEN + 1)] {
        assert!(check_invite_id(bad).is_err(), "{bad:?}");
    }
}

// -- session ----------------------------------------------------------------

const CODE: &str = "SECRETCODE123";

#[test]
fn session_keeps_the_code_for_the_open_window_only() {
    let mut s = Session::new();
    assert!(s.ticket().is_none(), "no window, no create");
    s.opened();
    let t = s.ticket().unwrap();
    assert!(s.store(t, "home", "a0000001", CODE.into()));
    assert_eq!(s.code(), Some(CODE));
    assert_eq!(s.shown_invite(), Some(("home", "a0000001")));

    // Revoking another invite keeps it; revoking this one forgets it.
    s.forget("home", "a0000002");
    assert_eq!(s.code(), Some(CODE));
    s.forget("work", "a0000001");
    assert_eq!(s.code(), Some(CODE));
    s.forget("home", "a0000001");
    assert_eq!(s.code(), None);

    // Close forgets.
    assert!(s.store(t, "home", "a0000003", CODE.into()));
    s.closed();
    assert_eq!(s.code(), None);
    assert!(!s.is_open());
}

#[test]
fn create_finishing_after_close_or_reopen_is_not_kept() {
    let mut s = Session::new();
    s.opened();
    let t = s.ticket().unwrap();
    s.closed();
    assert!(!s.store(t, "home", "a1", CODE.into()));
    assert_eq!(s.code(), None);

    // Reopened meanwhile: the old window's create is still not kept.
    s.opened();
    assert!(!s.current(t));
    assert!(!s.store(t, "home", "a1", CODE.into()));
    assert_eq!(s.code(), None);

    // Reopening also forgets a code shown before.
    let t2 = s.ticket().unwrap();
    assert!(s.store(t2, "home", "a2", CODE.into()));
    s.opened();
    assert_eq!(s.code(), None);
}

#[test]
fn debug_output_never_shows_the_code() {
    let mut s = Session::new();
    s.opened();
    let t = s.ticket().unwrap();
    s.store(t, "home", "a0000001", CODE.into());
    let dbg = format!("{s:?}");
    assert!(!dbg.contains(CODE), "{dbg}");
    assert!(dbg.contains("a0000001"));

    let view = CreatedView {
        network: "home".into(),
        id: "a0000001".into(),
        code: CODE.into(),
        expires: "24 hours".into(),
        hostname: None,
    };
    assert!(!format!("{view:?}").contains(CODE));
}

// -- rows -------------------------------------------------------------------

#[test]
fn rows_newest_first_with_statuses_and_revoke_only_when_unused() {
    let now = 1_700_000_000;
    let mut used = entry("a0000002", "redeemed", now - 500, now + 1000);
    used.redeemer = Some("b1b2b3b4b5".into());
    let mut named = entry("a0000005", "pending", now - 100, now + 23 * 3_600 + 59);
    named.hostname = Some("laptop".into());
    let mut reusable = entry("a0000009", "active", now, now + 86_400);
    reusable.reusable = true;
    let entries = vec![
        entry("a0000001", "pending", now - 600, now + 45 * 60),
        used,
        entry("a0000003", "revoked", now - 400, now + 1000),
        entry("a0000004", "expired", now - 300, now - 1),
        named,
        // Lazily expired by our clock (Rayfish said pending a moment ago).
        entry("a0000006", "pending", now - 50, now),
        entry(
            "a0000007",
            "refused: peer\u{1b}[31m too old",
            now - 40,
            now + 3 * 86_400,
        ),
        entry("a0000008", "weird\nstate", now - 30, now + 10),
        reusable,
    ];
    let rows = invite_rows(&entries, now, Some("a0000005"));
    let got: Vec<(&str, &str, &str, bool, bool)> = rows
        .iter()
        .map(|r| {
            (
                r.id.as_str(),
                r.status.as_str(),
                r.detail.as_str(),
                r.revocable,
                r.current,
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("a0000008", "weird?state", "", false, false),
            (
                "a0000007",
                "Refused: peer?[31m too old",
                "expires in 3 days",
                true,
                false
            ),
            ("a0000006", "Expired", "", false, false),
            (
                "a0000005",
                "Not used yet",
                "expires in 23 hours",
                true,
                true
            ),
            ("a0000004", "Expired", "", false, false),
            ("a0000003", "Revoked", "", false, false),
            ("a0000002", "Used", "by b1b2b3b4b5", false, false),
            (
                "a0000001",
                "Not used yet",
                "expires in 45 minutes",
                true,
                false
            ),
        ]
    );
    assert_eq!(rows[3].hostname.as_deref(), Some("laptop"));
}

#[test]
fn rows_are_capped() {
    let entries: Vec<InviteEntry> = (0..(MAX_ROWS as u64 + 20))
        .map(|i| entry(&format!("{i:08x}"), "pending", i, u64::MAX))
        .collect();
    let rows = invite_rows(&entries, 0, None);
    assert_eq!(rows.len(), MAX_ROWS);
    assert_eq!(
        rows[0].id,
        format!("{:08x}", MAX_ROWS as u64 + 19),
        "newest first"
    );
}

#[test]
fn spans_read_naturally() {
    assert_eq!(span(0), "1 minute");
    assert_eq!(span(59), "1 minute");
    assert_eq!(span(61), "2 minutes");
    assert_eq!(span(3_600), "1 hour");
    assert_eq!(span(86_400), "24 hours");
    assert_eq!(span(INVITE_EXPIRY.as_secs()), "24 hours");
    assert_eq!(span(2 * 86_400), "2 days");
    assert_eq!(span(u64::MAX), format!("{} days", u64::MAX / 86_400));
}

#[test]
fn revoke_views() {
    let v = RevokeView::of(&RevokeOutcome::Revoked {
        id: "a1".into(),
        message: "revoked invite 'a1'".into(),
    });
    assert_eq!(v.id, "a1");
    let v = RevokeView::of(&RevokeOutcome::AlreadyRevoked { id: "a1".into() });
    assert!(v.message.contains("already"));
}

// -- errors -----------------------------------------------------------------

#[test]
fn errors_are_one_line_and_never_carry_the_code() {
    let msg = format!("Rayfish: bad\ninvite {CODE} here");
    let line = clean_error(&msg, Some(CODE));
    assert_eq!(line, "Rayfish: bad?invite [invite code] here");
    assert_eq!(clean_error("plain", None), "plain");
    assert_eq!(clean_error("plain", Some("")), "plain");

    // The code sits right where the cleaner would cut: no prefix is left.
    let long = format!("{}{CODE}", "x".repeat(495));
    let line = clean_error(&long, Some(CODE));
    assert!(!line.contains("SECRET"), "{line}");
    assert!(line.chars().count() <= MAX_ERROR_CHARS + 1);
}

// -- QR ---------------------------------------------------------------------

/// The modules an SVG from `crate::qr::svg` draws, sampled at each module's
/// centre (the renderer merges dark runs into rectangles; quiet zone 4).
fn svg_modules(svg: &str, modules: usize) -> Vec<bool> {
    let size: usize = svg
        .split("width=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .and_then(|s| s.parse().ok())
        .expect("width");
    let mut px = vec![false; size * size];
    let data = svg
        .split("d=\"")
        .nth(2)
        .and_then(|s| s.split('"').next())
        .expect("dark path");
    for rect in data.split('M').filter(|r| !r.is_empty()) {
        // "{x} {y}h{w}v{h}h-{w}z"
        let nums: Vec<usize> = rect
            .split(|c: char| !c.is_ascii_digit())
            .filter(|n| !n.is_empty())
            .map(|n| n.parse().unwrap())
            .collect();
        let [x, y, w, h, _] = nums[..] else {
            panic!("rect {rect:?}")
        };
        for yy in y..y + h {
            for xx in x..x + w {
                px[yy * size + xx] = true;
            }
        }
    }
    let unit = size / (modules + 8);
    let mut out = Vec::with_capacity(modules * modules);
    for my in 0..modules {
        for mx in 0..modules {
            let cx = (mx + 4) * unit + unit / 2;
            let cy = (my + 4) * unit + unit / 2;
            out.push(px[cy * size + cx]);
        }
    }
    out
}

fn model(text: &str) -> (usize, Vec<bool>) {
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M).unwrap();
    let dark = code
        .to_colors()
        .iter()
        .map(|c| *c == qrcode::Color::Dark)
        .collect();
    (code.width(), dark)
}

/// The QR the window shows is exactly the encoder's matrix for the invite
/// code (and not for a code one character off): a reader of the SVG gets
/// the code back. Uses a code of the real shape (fake_ray's test vector).
#[test]
fn qr_svg_draws_exactly_the_code() {
    let code = nest_testkit::fake_ray::invite_code(200, 1, 1);
    let mut other = code.clone();
    let last = other.pop().unwrap();
    other.push(if last == 'A' { 'B' } else { 'A' });

    let svg = crate::qr::svg(&code).unwrap();
    let (width, dark) = model(&code);
    let drawn = svg_modules(&svg, width);
    assert_eq!(drawn, dark, "SVG modules differ from the encoder's");
    let (w2, dark2) = model(&other);
    assert!(
        w2 != width || drawn != dark2,
        "a different code draws differently"
    );
    assert!(!svg.contains(&code));
}
