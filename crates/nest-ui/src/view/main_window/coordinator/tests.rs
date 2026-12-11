//! Make coordinator (C-1): which devices get the action, the page's
//! arguments, waiting grants, lines.

use std::net::Ipv6Addr;
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::ray::model::{MachineNetwork, NetworkInfo, Online};
use nest_core::ray::mutate::{CoordinatorEntry, Coordinators};

use super::*;
use crate::view::main_window::Pings;
use crate::view::{EngineState, FilesReading, LocalFacts, MenuInput, Platform, Setup};

fn id(seed: u8) -> String {
    format!("{seed:02x}").repeat(32)
}

fn ip(net: u16, seed: u16) -> Ipv6Addr {
    Ipv6Addr::new(0xfd00, net, 0, 0, 0, 0, 0, seed)
}

/// A machine on `nets` as (network, holds its key).
fn machine(seed: u8, host: &str, nets: &[(&str, bool)]) -> Machine {
    Machine {
        endpoint_id: id(seed),
        short_id: id(seed)[..10].to_string(),
        hostname: Some(host.to_owned()),
        networks: nets
            .iter()
            .enumerate()
            .map(|(i, (name, key))| MachineNetwork {
                name: (*name).to_owned(),
                ipv6: ip(i as u16 + 1, u16::from(seed)),
                is_coordinator: *key,
                hostname: Some(host.to_owned()),
            })
            .collect(),
        state: Online::Unknown,
        conn: None,
        rtt_ms: None,
        is_coordinator: nets.iter().any(|(_, k)| *k),
        own_device: false,
        user_identity: None,
        incompatible: false,
    }
}

fn net(name: &str, role: &str) -> NetworkInfo {
    NetworkInfo {
        name: name.to_owned(),
        role: role.to_owned(),
        my_ipv6: ip(1, 1),
        my_hostname: Some("mbp".into()),
        peers: 0,
        online: 0,
        incompatible: None,
        pending_requests: 0,
    }
}

/// This computer coordinates "home" and "lab", is a member of "work".
/// `phone` is on home and lab; `tablet` holds home's key; `server` is on
/// work only.
fn reading() -> Overview {
    Overview {
        endpoint_id: id(1),
        short_id: id(1)[..10].to_string(),
        active: true,
        daemon_version: "0.5.21".into(),
        networks: vec![
            net("home", "coordinator"),
            net("lab", "coordinator"),
            net("work", "member"),
        ],
        pending_networks: vec![],
        inactive_networks: vec![],
        machines: vec![
            machine(2, "phone", &[("home", false), ("lab", false)]),
            machine(3, "server", &[("work", true)]),
            machine(4, "tablet", &[("home", true)]),
        ],
    }
}

fn input(o: Overview) -> MenuInput {
    let engine = EngineState::Unreachable { fallback: Ok(o) };
    let setup = Setup::detect(engine.overview(), &LocalFacts::default(), false);
    MenuInput {
        platform: Platform::Mac,
        webview_missing: false,
        engine,
        setup,
        toggle_busy: false,
        toggle_error: None,
        pending_connected: None,
        open_at_login: None,
        login_busy: false,
        login_error: None,
        engine_busy: false,
        engine_error: None,
        app_version: "0.1.0".into(),
        idle_checks: Default::default(),
        files: FilesReading::NotRead,
    }
}

fn view(o: &Overview, grants: &mut Grants, now: Instant) -> MainView {
    let mut v = MainView::build(&input(o.clone()), &Pings::new(), now);
    grants.apply(&mut v, Some(o), now);
    v
}

fn device(v: &MainView, seed: u8) -> &super::super::DeviceView {
    v.device(&id(seed)).expect("device")
}

#[test]
fn the_action_shows_where_this_computer_coordinates_and_the_device_has_no_key() {
    let o = reading();
    let now = Instant::now();
    let v = view(&o, &mut Grants::new(), now);
    let phone = device(&v, 2);
    // On two networks: one action each, the network in the label.
    assert_eq!(
        phone
            .coordinate
            .iter()
            .map(|c| (c.network.as_str(), c.label.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("home", "Make coordinator of home"),
            ("lab", "Make coordinator of lab"),
        ]
    );
    assert_eq!(
        phone.coordinate[0].confirm,
        "phone will be able to add and remove devices on home. This cannot be undone."
    );
    assert!(
        phone
            .coordinate
            .iter()
            .all(|c| c.waiting.is_none() && c.busy.is_none())
    );
    assert!(!phone.coordinator);
    // A key holder: no action, says Coordinator.
    let tablet = device(&v, 4);
    assert!(tablet.coordinate.is_empty());
    assert!(tablet.coordinator);
    // On a network this computer does not coordinate: no action.
    let server = device(&v, 3);
    assert!(server.coordinate.is_empty());
    assert!(server.coordinator);
    // This computer coordinates: Coordinator, never the action.
    let me = v.this_device.as_ref().unwrap();
    assert!(me.coordinator && me.coordinate.is_empty());
}

#[test]
fn one_network_reads_make_coordinator() {
    let mut o = reading();
    o.networks.retain(|n| n.name != "lab");
    for m in &mut o.machines {
        m.networks.retain(|n| n.name != "lab");
    }
    let v = view(&o, &mut Grants::new(), Instant::now());
    let labels: Vec<&str> = device(&v, 2)
        .coordinate
        .iter()
        .map(|c| c.label.as_str())
        .collect();
    assert_eq!(labels, vec![CONFIRM_BUTTON]);
}

#[test]
fn not_a_coordinator_anywhere_shows_no_action() {
    let mut o = reading();
    for n in &mut o.networks {
        n.role = "member".into();
    }
    let v = view(&o, &mut Grants::new(), Instant::now());
    assert!(
        v.groups
            .iter()
            .flat_map(|g| &g.devices)
            .all(|d| d.coordinate.is_empty())
    );
    assert!(!v.this_device.as_ref().unwrap().coordinator);
}

#[test]
fn the_page_arguments_are_checked_against_the_reading() {
    let o = reading();
    let g = Grants::new();
    let t = g.target(Some(&o), &id(2), "home").unwrap();
    assert_eq!(
        t,
        Target {
            network: "home".into(),
            key: id(2),
            name: "phone".into(),
            shown: "home".into(),
        }
    );
    for (key, shown, why) in [
        ("phone".to_owned(), "home", "That is not a device id."),
        (
            id(1),
            "home",
            "This computer is a coordinator there already.",
        ),
        (id(9), "home", "That device is not in the list (any more)."),
        (
            id(3),
            "work",
            "This computer does not coordinate that network (any more).",
        ),
        (
            id(2),
            "school",
            "This computer does not coordinate that network (any more).",
        ),
        (
            id(4),
            "lab",
            "That device is not on that network (any more).",
        ),
        (id(4), "home", "That device is a coordinator there already."),
    ] {
        assert_eq!(
            g.target(Some(&o), &key, shown).unwrap_err(),
            why,
            "{key} {shown}"
        );
    }
    assert!(g.target(None, &id(2), "home").is_err());
}

#[test]
fn a_network_is_found_by_the_name_the_view_shows() {
    let mut o = reading();
    o.networks[0].name = "ho\u{7}me".into();
    o.machines[0].networks[0].name = "ho\u{7}me".into();
    let g = Grants::new();
    let shown = clean_name("ho\u{7}me");
    let t = g.target(Some(&o), &id(2), &shown).unwrap();
    // Rayfish gets its own name back, never the page's text.
    assert_eq!(t.network, "ho\u{7}me");
}

#[test]
fn a_queued_grant_waits_with_cancel_and_cancel_clears_it() {
    let o = reading();
    let now = Instant::now();
    let mut g = Grants::new();
    let t = g.target(Some(&o), &id(2), "home").unwrap();
    g.start(t.clone(), Op::Grant).unwrap();
    let v = view(&o, &mut g, now);
    assert_eq!(
        device(&v, 2).coordinate[0].busy.as_deref(),
        Some("Making phone a coordinator…")
    );
    // One change at a time.
    let other = g.target(Some(&o), &id(2), "lab").unwrap();
    assert!(g.start(other, Op::Grant).is_err());
    g.grant_finished(&t, Ok(GrantOutcome::Queued), now);
    let v = view(&o, &mut g, now);
    let home = &device(&v, 2).coordinate[0];
    assert_eq!(
        home.waiting.as_deref(),
        Some("Waiting for phone to come online")
    );
    assert_eq!(home.busy, None);
    assert_eq!(device(&v, 2).coordinate[1].waiting, None);

    g.start(t.clone(), Op::Cancel).unwrap();
    let v = view(&o, &mut g, now);
    assert_eq!(
        device(&v, 2).coordinate[0].busy.as_deref(),
        Some("Canceling…")
    );
    g.cancel_finished(&t, Ok("cancelled".into()), now);
    let v = view(&o, &mut g, now);
    assert_eq!(device(&v, 2).coordinate[0].waiting, None);
    assert_eq!(
        device(&v, 2).coordinator_note,
        Some(CoordinatorNote {
            text: "Canceled: phone will not get the key of home.".into(),
            failed: false,
        })
    );
}

#[test]
fn granted_leaves_a_line_that_goes_after_a_minute() {
    let o = reading();
    let now = Instant::now();
    let mut g = Grants::new();
    let t = g.target(Some(&o), &id(2), "home").unwrap();
    g.start(t.clone(), Op::Grant).unwrap();
    g.grant_finished(&t, Ok(GrantOutcome::Granted), now);
    assert!(!g.is_running());
    let v = view(&o, &mut g, now);
    assert_eq!(
        device(&v, 2).coordinator_note,
        Some(CoordinatorNote {
            text: "phone is now a coordinator of home.".into(),
            failed: false,
        })
    );
    let v = view(&o, &mut g, now + NOTE_FOR + Duration::from_secs(1));
    assert_eq!(device(&v, 2).coordinator_note, None);
}

#[test]
fn failures_are_lines_shown_as_errors() {
    let o = reading();
    let now = Instant::now();
    let mut g = Grants::new();
    let t = g.target(Some(&o), &id(2), "home").unwrap();
    for (result, text) in [
        (
            Err(NestError::RayPermission {
                hint: "Grant access with: sudo ray set-operator $USER".into(),
            }),
            "phone was not made a coordinator: Rayfish refused the request: permission denied. \
             Grant access with: sudo ray set-operator $USER",
        ),
        (
            Ok(GrantOutcome::NotConfirmed),
            "Not confirmed: Rayfish did not answer within 90 s. phone may have the key \
             already; look again in a moment.",
        ),
    ] {
        g.start(t.clone(), Op::Grant).unwrap();
        g.grant_finished(&t, result, now);
        let v = view(&o, &mut g, now);
        assert_eq!(
            device(&v, 2).coordinator_note,
            Some(CoordinatorNote {
                text: text.into(),
                failed: true,
            })
        );
    }
}

#[test]
fn rayfish_list_says_which_grants_wait() {
    let o = reading();
    let now = Instant::now();
    let mut g = Grants::new();
    assert_eq!(
        Grants::networks_to_read(Some(&o)),
        vec!["home".to_owned(), "lab".to_owned()]
    );
    assert!(Grants::networks_to_read(None).is_empty());
    let list = |waiting: bool| Coordinators {
        network: "lab".into(),
        this_coordinates: true,
        entries: vec![CoordinatorEntry {
            name: "phone".into(),
            short_id: id(2)[..10].into(),
            endpoint_id: Some(id(2)),
            this_device: false,
            waiting,
        }],
    };
    g.read_finished("lab", Ok(list(true)));
    let v = view(&o, &mut g, now);
    assert!(device(&v, 2).coordinate[1].waiting.is_some());
    // A failed read keeps what was known.
    g.read_finished(
        "lab",
        Err(NestError::Ray {
            message: "x".into(),
        }),
    );
    let v = view(&o, &mut g, now);
    assert!(device(&v, 2).coordinate[1].waiting.is_some());
    g.read_finished("lab", Ok(list(false)));
    let v = view(&o, &mut g, now);
    assert!(device(&v, 2).coordinate[1].waiting.is_none());
}
