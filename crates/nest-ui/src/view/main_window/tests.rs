//! Main window (M-R2): the view matches the menu, texts, page arguments,
//! one ping per device.

use std::collections::HashMap;
use std::net::Ipv6Addr;
use std::time::{Duration, Instant};

use nest_core::engine::EngineView;
use nest_core::ray::model::{Conn, Machine, MachineNetwork, NetworkInfo, Online, Overview};

use super::*;
use crate::view::{
    FilesReading, IdleCheck, LocalFacts, MenuModel, Platform, Row, SWITCH_ROW_ID, Setup,
};

// -- fixtures ---------------------------------------------------------------

fn id(seed: u8) -> String {
    format!("{seed:02x}").repeat(32)
}

fn ip(net: u16, seed: u16) -> Ipv6Addr {
    Ipv6Addr::new(0xfd00, net, 0, 0, 0, 0, 0, seed)
}

fn machine(seed: u8, host: Option<&str>, nets: &[(u16, &str)], state: Online) -> Machine {
    Machine {
        endpoint_id: id(seed),
        short_id: id(seed)[..10].to_string(),
        hostname: host.map(str::to_owned),
        networks: nets
            .iter()
            .map(|(n, name)| MachineNetwork {
                name: (*name).to_owned(),
                ipv6: ip(*n, u16::from(seed)),
                is_coordinator: false,
                hostname: host.map(str::to_owned),
            })
            .collect(),
        state,
        conn: (state == Online::Online).then_some(Conn::Direct),
        rtt_ms: (state == Online::Online).then_some(4.2),
        is_coordinator: false,
        own_device: false,
        user_identity: None,
        incompatible: false,
    }
}

fn net(n: u16, name: &str, role: &str) -> NetworkInfo {
    NetworkInfo {
        name: name.to_owned(),
        role: role.to_owned(),
        my_ipv6: ip(n, 1),
        my_hostname: Some("mbp".into()),
        peers: 0,
        online: 0,
        incompatible: None,
        pending_requests: 0,
    }
}

fn overview(networks: Vec<NetworkInfo>, machines: Vec<Machine>) -> Overview {
    Overview {
        endpoint_id: id(0xaa),
        short_id: id(0xaa)[..10].to_string(),
        active: true,
        daemon_version: "0.5.21".into(),
        networks,
        pending_networks: Vec::new(),
        inactive_networks: Vec::new(),
        machines,
    }
}

fn home() -> Overview {
    let h = [(1, "home")];
    overview(
        vec![net(1, "home", "coordinator")],
        vec![
            machine(2, Some("desktop"), &h, Online::Online),
            machine(3, Some("laptop"), &h, Online::Unknown),
            machine(4, Some("nas"), &h, Online::Offline),
            machine(5, Some("tablet"), &h, Online::Unknown),
        ],
    )
}

fn installed() -> LocalFacts {
    LocalFacts {
        app_installed: false,
        service: Some(crate::setup::ServiceFacts {
            program: Some("/usr/local/bin/ray".into()),
            safe: true,
        }),
        socket: crate::setup::SocketFact::Root,
    }
}

fn input(engine: EngineState) -> MenuInput {
    let setup = Setup::detect(engine.overview(), &installed(), false);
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
        idle_checks: HashMap::new(),
        files: FilesReading::NotRead,
    }
}

fn reachable(o: Overview) -> MenuInput {
    input(EngineState::Reachable(EngineView {
        version: 7,
        overview: Some(o),
        ..EngineView::default()
    }))
}

fn build(i: &MenuInput) -> MainView {
    MainView::build(i, &Pings::new(), Instant::now())
}

fn report(probes: Vec<Option<f64>>, conn: Conn, network: &str) -> PingReport {
    PingReport {
        peer_name: "x".into(),
        network: network.into(),
        conn,
        probes,
    }
}

/// Every device row of the menu, at any depth, by label start (name).
fn menu_rows(m: &MenuModel) -> Vec<Row> {
    fn walk(out: &mut Vec<Row>, rows: &[Row]) {
        for r in rows {
            if r.icon.is_some() {
                out.push(r.clone());
            }
            walk(out, &r.children);
        }
    }
    let mut out = Vec::new();
    walk(&mut out, &m.rows);
    out
}

// -- the view ---------------------------------------------------------------

/// The window and the menu say the same about every device: state word,
/// dot, `.ray` name and link line.
#[test]
fn every_device_says_what_its_menu_row_says() {
    let mut i = reachable(home());
    i.idle_checks = HashMap::from([(id(3), IdleCheck::Answered), (id(5), IdleCheck::Running)]);
    let menu = MenuModel::build(&i);
    let view = build(&i);
    let devices: Vec<&DeviceView> = view.groups.iter().flat_map(|g| &g.devices).collect();
    assert_eq!(devices.len(), 4);
    for d in devices {
        let row = menu_rows(&menu)
            .into_iter()
            .find(|r| r.label.starts_with(&format!("{} —", d.name)))
            .unwrap_or_else(|| panic!("no menu row for {}", d.name));
        let want = match &d.ray_name {
            Some(n) => format!("{} — {n} — {}", d.name, d.state),
            None => format!("{} — {}", d.name, d.state),
        };
        assert_eq!(row.label, want);
        assert_eq!(Some(d.dot), row.icon.map(dot_name));
        assert_eq!(d.link.as_deref(), Some(row.children[0].label.as_str()));
    }
    let laptop = view.device(&id(3)).unwrap();
    assert_eq!(
        (laptop.state.as_str(), laptop.dot, laptop.link.as_deref()),
        ("Connected", "green", Some("Answered a ping"))
    );
    let tablet = view.device(&id(5)).unwrap();
    assert_eq!((tablet.state.as_str(), tablet.dot), ("Checking…", "ring"));
}

#[test]
fn this_device_comes_first_with_its_addresses_and_networks() {
    let both = [(1, "home"), (2, "work")];
    let o = overview(
        vec![net(1, "home", "coordinator"), net(2, "work", "member")],
        vec![
            machine(2, Some("desktop"), &both, Online::Online),
            machine(6, Some("server"), &[(2, "work")], Online::Offline),
        ],
    );
    let view = build(&reachable(o));
    let me = view.this_device.as_ref().unwrap();
    assert_eq!(
        (
            me.name.as_str(),
            me.state.as_str(),
            me.dot,
            me.this_device,
            me.key.as_str()
        ),
        ("mbp", "This Mac", "self", true, id(0xaa).as_str())
    );
    assert_eq!(me.ray_name.as_deref(), Some("mbp.home.ray"));
    assert_eq!(me.link, None);
    assert_eq!(me.ping, None, "this Mac is not pinged");
    assert_eq!(
        me.addresses,
        vec![
            AddressView {
                network: "home".into(),
                ray_name: Some("mbp.home.ray".into()),
                ipv6: "fd00:1::1".into(),
            },
            AddressView {
                network: "work".into(),
                ray_name: Some("mbp.work.ray".into()),
                ipv6: "fd00:2::1".into(),
            },
        ]
    );
    assert_eq!(me.networks, ["home (coordinator)", "work"]);

    // Grouped like the menu: a machine on both networks once, under its first.
    let titles: Vec<&str> = view.groups.iter().map(|g| g.title.as_str()).collect();
    assert_eq!(titles, ["Devices on home", "Devices on work"]);
    let desktop = &view.groups[0].devices[0];
    assert_eq!(desktop.name, "desktop");
    assert_eq!(desktop.ray_name.as_deref(), Some("desktop.home.ray"));
    assert_eq!(desktop.addresses.len(), 2);
    assert_eq!(
        desktop.addresses[1].ray_name.as_deref(),
        Some("desktop.work.ray")
    );
    assert_eq!(
        desktop.link.as_deref(),
        Some("Direct link, 4 ms round trip")
    );
    assert_eq!(desktop.networks, ["home", "work"]);
    assert_eq!(view.groups[1].devices[0].name, "server");
    assert_eq!(view.status, "Connected");
    assert!(view.connected);
    assert!(view.notices.is_empty(), "{:?}", view.notices);
}

#[test]
fn search_text_holds_names_addresses_and_short_id() {
    let view = build(&reachable(home()));
    let d = view.device(&id(2)).unwrap();
    assert_eq!(d.search, "desktop 0202020202 desktop.home.ray fd00:1::2");
    let me = view.this_device.as_ref().unwrap();
    assert!(me.search.contains("mbp.home.ray"), "{}", me.search);
}

#[test]
fn a_shared_name_has_no_ray_name_and_gets_the_short_id() {
    let h = [(1, "home")];
    let o = overview(
        vec![net(1, "home", "member")],
        vec![
            machine(2, Some("box"), &h, Online::Online),
            machine(3, Some("box"), &h, Online::Online),
        ],
    );
    let view = build(&reachable(o));
    for d in &view.groups[0].devices {
        assert_eq!(d.ray_name, None);
        assert_eq!(d.addresses[0].ray_name, None);
        assert!(d.name.starts_with("box ("), "{}", d.name);
    }
}

#[test]
fn hostile_names_are_one_clean_line() {
    let h = [(1, "home")];
    let mut evil = machine(2, Some("<b>x</b>\n\u{202E}evil"), &h, Online::Online);
    evil.networks[0].hostname = evil.hostname.clone();
    let view = build(&reachable(overview(
        vec![net(1, "home", "member")],
        vec![evil],
    )));
    let d = &view.groups[0].devices[0];
    assert!(
        !d.name.contains('\n') && !d.name.contains('\u{202E}'),
        "{:?}",
        d.name
    );
    assert_eq!(d.ray_name, None, "not a DNS label: no .ray name");
    // Text stays text: the page inserts it with textContent.
    assert!(d.name.contains("<b>"));
}

#[test]
fn a_long_group_lists_100_and_says_how_many_more() {
    let h = [(1, "home")];
    let machines = (0..105u8)
        .map(|k| {
            let mut m = machine(k.wrapping_add(10), None, &h, Online::Offline);
            m.endpoint_id = format!("{:064x}", u64::from(k) + 1);
            m.short_id = m.endpoint_id[..10].to_owned();
            m
        })
        .collect();
    let view = build(&reachable(overview(
        vec![net(1, "home", "member")],
        machines,
    )));
    assert_eq!(view.groups[0].devices.len(), 100);
    assert_eq!(
        view.groups[0].more.as_deref(),
        Some("5 more devices — run `nestwork peers`")
    );
}

#[test]
fn empty_network_says_so() {
    let view = build(&reachable(overview(
        vec![net(1, "home", "member")],
        Vec::new(),
    )));
    assert_eq!(view.groups.len(), 1);
    assert_eq!(view.groups[0].empty.as_deref(), Some("No other devices"));
}

// -- notices and states -----------------------------------------------------

#[test]
fn starting_shows_nothing_but_the_status() {
    let view = build(&input(EngineState::Unknown));
    assert_eq!(view.status, "Starting…");
    assert!(view.notices.is_empty());
    assert_eq!(view.this_device, None);
    assert!(view.groups.is_empty());
    assert_eq!(view.add_mode(), AddMode::Wait);
    assert_eq!(view.add.text, "Reading Rayfish's status…");
    assert_eq!(view.add.help, None);
    assert!(!view.switch_enabled);
    assert!(!view.switch_allows(true) && !view.switch_allows(false));
}

#[test]
fn engine_down_with_a_fallback_reading_says_so_and_still_lists_devices() {
    let view = build(&input(EngineState::Unreachable {
        fallback: Ok(home()),
    }));
    assert_eq!(view.notices, ["Nestwork engine is not running"]);
    assert_eq!(view.groups[0].devices.len(), 4);
}

#[test]
fn no_reading_says_no_devices_are_listed() {
    let mut i = input(EngineState::Unreachable {
        fallback: Err("Rayfish is not running".into()),
    });
    i.setup = Setup::NotRunning;
    let view = build(&i);
    assert_eq!(
        view.notices,
        [
            "Rayfish is not running",
            "Nestwork engine is not running",
            "No reading of Rayfish's status, so no devices are listed",
        ]
    );
    assert_eq!(view.status, "Disconnected");
    assert_eq!(view.add_mode(), AddMode::Wait);
    assert!(!view.switch_enabled, "greyed as in the menu");
}

#[test]
fn standby_and_pending_joins_and_truncation_are_noticed() {
    let mut o = home();
    o.active = false;
    o.pending_networks = (0..7).map(|k| format!("n{k}")).collect();
    let mut i = input(EngineState::Reachable(EngineView {
        version: 7,
        overview: Some(o),
        truncated: true,
        total_machines: 10,
        ..EngineView::default()
    }));
    i.setup = Setup::Standby;
    let view = build(&i);
    assert_eq!(view.status, "Disconnected");
    assert!(!view.connected);
    assert_eq!(
        view.notices,
        [
            "Standby: mesh traffic off; peers still see this Mac",
            "Waiting to be admitted to n0…",
            "Waiting to be admitted to n1…",
            "Waiting to be admitted to n2…",
            "Waiting to be admitted to n3…",
            "Waiting to be admitted to n4…",
            "…and 2 more networks",
            "6 more devices — run `nestwork peers`",
        ]
    );
}

#[test]
fn add_page_shows_invite_or_join() {
    let view = build(&reachable(home()));
    assert_eq!(view.add_mode(), AddMode::Invite);
    // M-R7: how the code is used moved to the (i) help.
    assert_eq!(
        view.add.help.as_deref(),
        Some(
            "On the new device, choose Join a network… in Nestwork's menu and paste the code, or run “nestwork join” there. A code works once and expires in 24 hours. Share it only with the person setting up that device; it shows only while this page is open."
        )
    );
    assert_eq!(
        view.add.text,
        "Create an invite, then enter its code on the new device."
    );

    let view = build(&reachable(overview(Vec::new(), Vec::new())));
    assert_eq!(view.add_mode(), AddMode::Join);
    assert_eq!(view.add.text, "This Mac is not on a network yet.");
    assert_eq!(view.add.help, None);
    assert_eq!(view.notices, ["This Mac is not on a network yet"]);
    assert_eq!(view.this_device.as_ref().unwrap().addresses, Vec::new());
}

// -- the switch (M-R4) ------------------------------------------------------

/// The window's switch is the menu's: same line, on/off, greyed state and
/// error line, from the same input.
#[test]
fn switch_matches_the_menu() {
    let menu_switch = |i: &MenuInput| {
        let m = MenuModel::build(i);
        let row = m.find(SWITCH_ROW_ID).expect("switch row").clone();
        let error = m.find("toggle-error").map(|r| r.label.clone());
        (row, error)
    };

    let i = reachable(home());
    let view = build(&i);
    let (row, error) = menu_switch(&i);
    assert_eq!(view.status, "Connected");
    assert!(view.connected && view.switch_enabled);
    assert_eq!(row.enabled, view.switch_enabled);
    assert_eq!(error, None);
    assert_eq!(view.toggle_error, None);
    assert!(view.switch_allows(false), "on: may turn off");
    assert!(!view.switch_allows(true), "already on");

    // A click runs: greyed in both, nothing more may start.
    let mut busy = reachable(home());
    busy.toggle_busy = true;
    let view = build(&busy);
    assert!(!view.switch_enabled);
    assert!(!menu_switch(&busy).0.enabled);
    assert!(!view.switch_allows(false));

    // Accepted, not read yet.
    let mut pending = reachable(home());
    pending.pending_connected = Some(false);
    let view = build(&pending);
    assert_eq!(view.status, "Disconnecting…");
    assert!(!view.switch_enabled);

    // A failed click: the menu's own line under the switch.
    let mut failed = reachable(home());
    failed.toggle_error = Some("Rayfish said no\nsecond line".into());
    let view = build(&failed);
    let (_, error) = menu_switch(&failed);
    assert!(error.is_some());
    assert_eq!(view.toggle_error, error);
    assert!(!view.toggle_error.unwrap().contains('\n'));

    // Off: may turn on.
    let mut o = home();
    o.active = false;
    let mut off = reachable(o);
    off.setup = Setup::Standby;
    let view = build(&off);
    assert_eq!(view.status, "Disconnected");
    assert_eq!(menu_switch(&off).0.enabled, view.switch_enabled);
    assert_eq!(view.switch_allows(true), view.switch_enabled);
    assert!(!view.switch_allows(false));
}

// -- per platform (X-WA4) ---------------------------------------------------

/// `i` built for `platform`; everything else (the setup too) unchanged.
fn on(platform: Platform, mut i: MenuInput) -> MenuInput {
    i.platform = platform;
    i
}

/// The window's states that name this computer: starting, ready with
/// devices, on no network, standby, engine down with a reading, no reading.
fn platform_cases() -> Vec<MenuInput> {
    let mut standby = home();
    standby.active = false;
    let mut standby = reachable(standby);
    standby.setup = Setup::Standby;
    let mut no_reading = input(EngineState::Unreachable {
        fallback: Err("Rayfish is not running".into()),
    });
    no_reading.setup = Setup::Ready;
    vec![
        input(EngineState::Unknown),
        reachable(home()),
        reachable(overview(Vec::new(), Vec::new())),
        standby,
        input(EngineState::Unreachable {
            fallback: Ok(home()),
        }),
        no_reading,
    ]
}

/// Every text of the window names this computer as the menu does: "Mac" on
/// macOS, "PC" on Windows, and nothing else differs but the engine line
/// (the Windows app knows only that the pipe gave no answer).
#[test]
fn every_text_names_this_computer_per_platform() {
    for i in platform_cases() {
        let mac = format!("{:?}", build(&on(Platform::Mac, i.clone())));
        let win = format!("{:?}", build(&on(Platform::Windows, i)));
        assert!(!win.contains("Mac"), "{win}");
        assert!(
            !mac.contains("This PC") && !mac.contains("this PC"),
            "{mac}"
        );
        assert_eq!(
            mac.replace("This Mac", "This PC")
                .replace("this Mac", "this PC")
                .replace(
                    "Nestwork engine is not running",
                    "Nestwork engine does not answer"
                ),
            win
        );
    }
}

/// The Windows texts, word for word.
#[test]
fn windows_texts_say_this_pc() {
    let w = |i: MenuInput| build(&on(Platform::Windows, i));

    let view = w(reachable(home()));
    let me = view.this_device.as_ref().unwrap();
    assert_eq!(me.state, "This PC");
    assert_eq!(me.dot, "self");
    assert_eq!(
        view.add.text,
        "Create an invite, then enter its code on the new device."
    );

    let view = w(reachable(overview(Vec::new(), Vec::new())));
    assert_eq!(view.notices, ["This PC is not on a network yet"]);
    assert_eq!(view.add.text, "This PC is not on a network yet.");

    let mut o = home();
    o.active = false;
    let mut i = reachable(o);
    i.setup = Setup::Standby;
    assert_eq!(
        w(i).notices,
        ["Standby: mesh traffic off; peers still see this PC"]
    );

    let mut i = input(EngineState::Unreachable {
        fallback: Err("Rayfish is not running".into()),
    });
    i.setup = Setup::Ready;
    let view = w(i);
    assert_eq!(
        view.notices,
        [
            "Nestwork engine does not answer",
            "No reading of Rayfish's status, so no devices are listed",
        ]
    );
    assert_eq!(view.add.text, "Nestwork cannot read Rayfish's status now.");
}

// -- page arguments ---------------------------------------------------------

#[test]
fn device_keys_are_full_lowercase_endpoint_ids() {
    assert!(check_device_key(&id(2)).is_ok());
    for bad in [
        String::new(),
        id(2)[..63].to_owned(),
        format!("{}0", id(2)),
        id(0xab).to_uppercase(),
        format!("{}g", &id(2)[..63]),
        "x".repeat(10_000),
        format!("{}\n", &id(2)[..63]),
    ] {
        let err = check_device_key(&bad).unwrap_err();
        assert_eq!(err, "That is not a device id.");
    }
}

#[test]
fn copy_gives_exactly_a_shown_name_or_address() {
    let view = build(&reachable(home()));
    assert_eq!(
        view.copy_text(&id(2), CopyKind::Name, 0).unwrap(),
        "desktop.home.ray"
    );
    assert_eq!(
        view.copy_text(&id(2), CopyKind::Ipv6, 0).unwrap(),
        "fd00:1::2"
    );
    assert_eq!(
        view.copy_text(&id(0xaa), CopyKind::Ipv6, 0).unwrap(),
        "fd00:1::1"
    );
    assert_eq!(
        view.copy_text(&id(0xaa), CopyKind::Name, 0).unwrap(),
        "mbp.home.ray"
    );
    assert!(
        view.copy_text(&id(2), CopyKind::Ipv6, 1).is_err(),
        "no second network"
    );
    assert!(
        view.copy_text(&id(9), CopyKind::Ipv6, 0).is_err(),
        "not listed"
    );
    assert!(view.copy_text("desktop", CopyKind::Ipv6, 0).is_err());

    // No .ray name shown: nothing to copy.
    let h = [(1, "home")];
    let o = overview(
        vec![net(1, "home", "member")],
        vec![machine(2, None, &h, Online::Online)],
    );
    let view = build(&reachable(o));
    assert!(view.copy_text(&id(2), CopyKind::Name, 0).is_err());
    assert_eq!(
        view.copy_text(&id(2), CopyKind::Ipv6, 0).unwrap(),
        "fd00:1::2"
    );
}

#[test]
fn ping_target_is_a_listed_peer_never_this_device() {
    let o = home();
    assert_eq!(ping_target(Some(&o), &id(3)).unwrap().endpoint_id, id(3));
    assert!(ping_target(Some(&o), &id(0xaa)).is_err(), "this Mac");
    assert!(ping_target(Some(&o), &id(9)).is_err());
    assert!(ping_target(None, &id(3)).is_err());
    assert!(ping_target(Some(&o), "laptop").is_err());
}

/// F-2: a drop on This Mac / This PC sends nothing (the page never asks,
/// and Rust refuses it with its own text).
#[test]
fn send_target_is_a_listed_peer_never_this_device() {
    let o = home();
    assert_eq!(send_target(Some(&o), &id(3)).unwrap().endpoint_id, id(3));
    assert_eq!(
        send_target(Some(&o), &id(0xaa)).unwrap_err(),
        "Those files are already on this computer; nothing was sent."
    );
    assert!(send_target(Some(&o), &id(9)).is_err());
    assert!(send_target(None, &id(3)).is_err());
    assert!(send_target(Some(&o), "laptop").is_err());
}

// -- pings ------------------------------------------------------------------

#[test]
fn ping_limit_and_texts() {
    // RayClient::ping's own limit: 5 s + 15 s dial + 5 × (0.5 s + 1 s).
    assert_eq!(ping_limit(), Duration::from_millis(27_500));
    assert_eq!(ping_timed_out(), "Rayfish did not answer within 28 s");
}

#[test]
fn one_ping_per_device_at_a_time() {
    let t0 = Instant::now();
    let mut p = Pings::new();
    let a = p.start(&id(2), t0).expect("first click");
    assert!(
        p.start(&id(2), t0 + Duration::from_millis(5)) == Err(PingRefused::AlreadyRunning),
        "double click"
    );
    let other = p.start(&id(3), t0).expect("another device may run at once");

    let v = p.view(&id(2), t0 + Duration::from_secs(1));
    assert!(v.running);
    assert_eq!(v.button, "Pinging…");
    // M-R7: the button says it; no waiting line.
    assert_eq!(v.result, None);
    assert_eq!(v.details, None);

    p.finish(&id(2), a, Ok(report(vec![Some(3.0)], Conn::Direct, "home")));
    assert!(!p.view(&id(2), t0).running);
    let b = p
        .start(&id(2), t0 + Duration::from_secs(2))
        .expect("free again");
    assert_ne!(a, b);
    // A late report of the first ping does not overwrite the second.
    p.finish(&id(2), a, Err("old".into()));
    assert!(p.view(&id(2), t0 + Duration::from_secs(3)).running);
    p.finish(&id(3), other, Err("Rayfish: peer not found\n".into()));
    let v = p.view(&id(3), t0);
    assert_eq!(
        v.result.as_deref(),
        Some("The ping did not finish: Rayfish: peer not found?")
    );
    assert!(v.failed);
    assert_eq!(v.details, None);
}

#[test]
fn a_ping_that_never_reports_frees_the_button() {
    let t0 = Instant::now();
    let mut p = Pings::new();
    p.start(&id(2), t0).unwrap();
    let late = t0 + ping_limit() + PING_GRACE;
    assert!(p.view(&id(2), late - Duration::from_millis(1)).running);
    let v = p.view(&id(2), late);
    assert!(!v.running);
    assert_eq!(
        v.result.as_deref(),
        Some("The last ping did not report back.")
    );
    assert!(v.failed);
    assert!(p.start(&id(2), late).is_ok());
}

#[test]
fn at_most_four_pings_run_and_a_fifth_is_refused_on_its_device() {
    let t0 = Instant::now();
    let mut p = Pings::new();
    let tickets: Vec<PingTicket> = (2..6u8)
        .map(|k| p.start(&id(k), t0).expect("within the limit"))
        .collect();
    assert_eq!(p.running(t0), MAX_RUNNING_PINGS);
    assert_eq!(MAX_RUNNING_PINGS, 4);

    // The fifth device is refused, not queued, and says why.
    assert_eq!(p.start(&id(6), t0), Err(PingRefused::TooMany));
    assert_eq!(p.running(t0), 4, "nothing started");
    let v = p.view(&id(6), t0);
    assert!(!v.running);
    assert_eq!(v.button, "Ping");
    assert_eq!(
        v.result.as_deref(),
        Some("4 pings are already running in this window. Try again when one ends.")
    );
    assert!(v.failed);
    assert_eq!(too_many_pings(), v.result.unwrap());
    // A device whose ping runs is not affected by the refusal.
    assert!(p.view(&id(2), t0).running);

    // One ends: the fifth may start now.
    p.finish(&id(2), tickets[0], Err("x".into()));
    assert!(p.start(&id(6), t0).is_ok());
    assert_eq!(p.start(&id(7), t0), Err(PingRefused::TooMany));

    // A lost ping frees its slot after its limit plus the grace time.
    let late = t0 + ping_limit() + PING_GRACE;
    assert_eq!(p.running(late), 0);
    assert!(p.start(&id(7), late).is_ok());
}

#[test]
fn pings_of_devices_that_left_the_reading_are_dropped() {
    let t0 = Instant::now();
    let mut p = Pings::new();
    // home() lists 02..05. 09 is not in it.
    let a = p.start(&id(2), t0).unwrap();
    let gone = p.start(&id(9), t0).unwrap();
    p.finish(&id(2), a, Ok(report(vec![Some(1.0)], Conn::Direct, "home")));
    p.finish(
        &id(9),
        gone,
        Ok(report(vec![Some(1.0)], Conn::Direct, "home")),
    );
    assert_eq!(p.start(&id(8), t0), Ok(PingTicket(3)));

    p.prune(Some(&home()), t0);
    assert_eq!(
        p.view(&id(2), t0).result.as_deref(),
        Some("1 ms"),
        "kept: listed"
    );
    assert_eq!(p.view(&id(9), t0), never_pinged(), "dropped: not listed");
    assert!(
        p.view(&id(8), t0).running,
        "kept while running: holds its slot"
    );

    // No reading: only running pings stay.
    p.prune(None, t0);
    assert_eq!(p.view(&id(2), t0), never_pinged());
    assert!(p.view(&id(8), t0).running);
    let late = t0 + ping_limit() + PING_GRACE;
    p.prune(None, late);
    assert_eq!(p.entries.len(), 0);
}

#[test]
fn closing_the_window_forgets_results_but_keeps_running_slots() {
    let t0 = Instant::now();
    let mut p = Pings::new();
    let a = p.start(&id(2), t0).unwrap();
    p.finish(&id(2), a, Ok(report(vec![Some(1.0)], Conn::Direct, "home")));
    for k in 3..7u8 {
        p.start(&id(k), t0).unwrap();
    }
    p.window_closed(t0);
    assert_eq!(p.view(&id(2), t0), never_pinged(), "result forgotten");
    assert_eq!(p.running(t0), 4, "still running, still counted");
    assert_eq!(p.start(&id(2), t0), Err(PingRefused::TooMany));
}

/// A device never pinged: the button only (M-R7: no hint text).
fn never_pinged() -> PingView {
    PingView {
        running: false,
        button: "Ping".into(),
        result: None,
        failed: false,
        details: None,
    }
}

#[test]
fn unpinged_device_shows_only_the_button() {
    assert_eq!(Pings::new().view(&id(2), Instant::now()), never_pinged());
}

/// M-R7: one result beside the button; the probes go behind "Details".
#[test]
fn report_shows_one_result() {
    let one = |probes: Vec<Option<f64>>| {
        let v = report_view(&report(probes, Conn::Direct, "home"));
        (v.result.unwrap(), v.failed)
    };
    assert_eq!(one(vec![Some(8.6); 5]), ("9 ms".to_owned(), false));
    assert_eq!(
        one(vec![Some(2.0), Some(4.0), None, Some(3.0), None]),
        ("3 ms · 2 of 5 lost".to_owned(), false)
    );
    assert_eq!(one(vec![Some(0.2)]), ("<1 ms".to_owned(), false));
    assert_eq!(one(vec![None; 5]), ("No reply".to_owned(), true));
    assert_eq!(
        one(Vec::new()),
        ("Rayfish sent no probes.".to_owned(), true)
    );
    // Replies whose times are not readable: no average to show.
    assert_eq!(
        one(vec![Some(f64::NAN), Some(f64::INFINITY)]),
        ("2 of 2 answered".to_owned(), false)
    );
}

#[test]
fn report_details_list_each_probe_and_the_summary() {
    let details = |probes: Vec<Option<f64>>, conn: Conn, network: &str| {
        report_view(&report(probes, conn, network)).details
    };
    let v = details(
        vec![Some(12.4), None, Some(0.3), Some(30.0), Some(f64::NAN)],
        Conn::Relay,
        "home",
    )
    .unwrap();
    assert_eq!(
        v.lines,
        [
            "Probe 1: 12 ms",
            "Probe 2: no reply",
            "Probe 3: <1 ms",
            "Probe 4: 30 ms",
            "Probe 5: time not readable",
        ]
    );
    assert_eq!(v.bars, [Some(12.4), None, Some(0.3), Some(30.0), None]);
    assert_eq!(v.via.as_deref(), Some("Relayed link on home"));
    assert!(
        v.summary
            .starts_with("4 of 5 probes answered (20% lost); round trip min <1 ms"),
        "{}",
        v.summary
    );

    let v = details(vec![Some(2.0), Some(4.0)], Conn::Direct, "").unwrap();
    assert_eq!(
        v.summary,
        "2 of 2 probes answered (0% lost); round trip min 2 ms, avg 3 ms, max 4 ms."
    );
    assert_eq!(v.via.as_deref(), Some("Direct link"));

    let v = details(vec![None; 5], Conn::Unknown, "home").unwrap();
    assert_eq!(v.summary, "No reply to any of the 5 probes.");
    assert_eq!(v.via.as_deref(), Some("Link type unknown on home"));

    assert_eq!(details(Vec::new(), Conn::Direct, "home"), None);

    // A hostile network name from the daemon is cleaned.
    let v = details(vec![Some(1.0)], Conn::Tor, "a\nb\u{202E}").unwrap();
    let via = v.via.unwrap();
    assert!(!via.contains('\n') && !via.contains('\u{202E}'), "{via:?}");
}

#[test]
fn the_view_carries_each_devices_ping() {
    let t0 = Instant::now();
    let mut pings = Pings::new();
    let t = pings.start(&id(2), t0).unwrap();
    pings.finish(&id(2), t, Ok(report(vec![Some(5.0)], Conn::Direct, "home")));
    let view = MainView::build(&reachable(home()), &pings, t0);
    let ping = view.device(&id(2)).unwrap().ping.as_ref().unwrap();
    assert_eq!(ping.result.as_deref(), Some("5 ms"));
    assert_eq!(ping.details.as_ref().unwrap().lines, ["Probe 1: 5 ms"]);
    let other = view.device(&id(3)).unwrap().ping.as_ref().unwrap();
    assert_eq!(*other, never_pinged());
}

// -- wire shape -------------------------------------------------------------

/// What main.js reads, decoded from the named-map encoding serde produces
/// for it; `deny_unknown_fields` on the Add page proves it carries its text,
/// (i) help and mode only.
#[derive(serde::Deserialize)]
struct Push {
    kind: String,
    page: Option<String>,
    view: Option<ViewShape>,
}

#[derive(serde::Deserialize)]
struct ViewShape {
    switch_enabled: bool,
    this_device: Option<DeviceShape>,
    groups: Vec<GroupShape>,
    add: AddShape,
}

#[derive(serde::Deserialize)]
struct GroupShape {
    devices: Vec<DeviceShape>,
}

#[derive(serde::Deserialize)]
struct DeviceShape {
    state: String,
    dot: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct AddShape {
    text: String,
    help: Option<String>,
    mode: String,
}

fn decode(p: &MainPush) -> Push {
    rmp_serde::from_slice(&rmp_serde::to_vec_named(p).unwrap()).unwrap()
}

#[test]
fn pushes_are_tagged_and_the_add_page_has_text_and_mode() {
    let show = decode(&MainPush::Show {
        page: Page::AddDevice,
    });
    assert_eq!(show.kind, "show");
    assert_eq!(show.page.as_deref(), Some("add_device"));
    assert!(show.view.is_none());

    let view = decode(&MainPush::View {
        view: Box::new(build(&reachable(home()))),
    });
    assert_eq!(view.kind, "view");
    let v = view.view.unwrap();
    assert_eq!(v.this_device.unwrap().state, "This Mac");
    assert_eq!(v.groups[0].devices[0].dot, "green");
    assert_eq!(v.add.mode, "invite");
    assert!(v.switch_enabled);

    #[derive(serde::Deserialize, Debug, PartialEq)]
    #[serde(deny_unknown_fields)]
    struct DroppedShape {
        kind: String,
        drop: u64,
        x: i32,
        y: i32,
    }
    let bytes = rmp_serde::to_vec_named(&MainPush::Dropped {
        drop: 4,
        x: 10,
        y: -2,
    })
    .unwrap();
    assert_eq!(
        rmp_serde::from_slice::<DroppedShape>(&bytes).unwrap(),
        DroppedShape {
            kind: "dropped".into(),
            drop: 4,
            x: 10,
            y: -2
        }
    );
}

/// The Add page's secrets live only while the page is shown, the invite
/// code only with the invite part; a reload counts as leaving (M-R4).
#[test]
fn add_page_secrets_follow_the_page() {
    let mut add = AddPage::default();
    assert!(!add.is_shown());
    assert!(!add.invite_live(Some(AddMode::Invite)), "not shown");
    assert_eq!(add.page(Page::Devices), AddChange::Same);
    assert_eq!(add.page(Page::AddDevice), AddChange::Shown);
    assert_eq!(add.page(Page::AddDevice), AddChange::Same, "shown again");
    assert!(add.invite_live(Some(AddMode::Invite)));
    // The invite part is left while the page stays shown.
    assert!(!add.invite_live(Some(AddMode::Join)));
    assert!(!add.invite_live(Some(AddMode::Wait)));
    assert!(!add.invite_live(None), "no view yet");
    assert_eq!(add.page(Page::Files), AddChange::Left);
    assert!(!add.invite_live(Some(AddMode::Invite)));

    // Reload: shown → left, then the new page reports again.
    assert_eq!(add.page(Page::AddDevice), AddChange::Shown);
    assert_eq!(add.reloaded(), AddChange::Left);
    assert!(!add.is_shown());
    assert_eq!(add.reloaded(), AddChange::Same);
    assert_eq!(add.page(Page::AddDevice), AddChange::Shown);
}

/// The page names its page with the same words Rust sends (M-R4).
#[test]
fn page_names_from_the_page() {
    let page = |s: &str| rmp_serde::from_slice::<Page>(&rmp_serde::to_vec(s).unwrap());
    assert_eq!(page("devices").unwrap(), Page::Devices);
    assert_eq!(page("add_device").unwrap(), Page::AddDevice);
    assert_eq!(page("files").unwrap(), Page::Files);
    for bad in ["AddDevice", "add", "", "invite", "Devices"] {
        assert!(page(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn copy_kind_comes_from_name_or_ipv6_only() {
    let kind = |s: &str| rmp_serde::from_slice::<CopyKind>(&rmp_serde::to_vec(s).unwrap());
    assert_eq!(kind("name").unwrap(), CopyKind::Name);
    assert_eq!(kind("ipv6").unwrap(), CopyKind::Ipv6);
    for bad in ["text", "Name", "IPV6", ""] {
        assert!(kind(bad).is_err(), "{bad:?}");
    }
}

// -- device OS (M-R5) ---------------------------------------------------------

#[test]
fn each_device_shows_the_os_its_nestwork_reported_and_nothing_else() {
    use nest_core::services::device_os::DeviceOs;
    let o = home();
    let ids: Vec<String> = o.machines.iter().map(|m| m.endpoint_id.clone()).collect();
    let mut i = reachable(o);
    if let EngineState::Reachable(v) = &mut i.engine {
        v.peer_os = [
            (ids[0].clone(), DeviceOs::Windows),
            (ids[1].clone(), DeviceOs::Linux),
            (ids[2].clone(), DeviceOs::Unknown),
        ]
        .into_iter()
        .collect();
    }
    let view = build(&i);
    let d = |k: &str| view.device(k).unwrap();
    assert_eq!(d(&ids[0]).os_icon.kind, "windows");
    assert_eq!(d(&ids[0]).os_icon.label, "Windows");
    assert_eq!(d(&ids[0]).system.as_deref(), Some("System: Windows"));
    assert_eq!(d(&ids[1]).os_icon.kind, "linux");
    // A word this build does not know, and no answer: the plain computer.
    assert_eq!(d(&ids[2]).os_icon, os_icon(None));
    assert_eq!(d(&ids[2]).os_icon.label, "Unknown system");
    assert_eq!(d(&ids[2]).system, None);
    assert_eq!(d(&ids[3]).os_icon, os_icon(None));

    // This computer: this build's OS, with its icon.
    let me = view.this_device.as_ref().unwrap();
    assert_eq!(me.os_icon, os_icon(Some(DeviceOs::current())));
    assert_ne!(me.os_icon.label, "Unknown system");
    assert_eq!(
        me.system.as_deref().map(|s| s.starts_with("System: ")),
        Some(true)
    );
}

#[test]
fn without_the_engine_no_peer_os_is_shown() {
    let view = build(&input(EngineState::Unreachable {
        fallback: Ok(home()),
    }));
    assert!(
        view.groups[0]
            .devices
            .iter()
            .all(|d| d.os_icon == os_icon(None) && d.system.is_none())
    );
}

#[test]
fn os_words_and_lines() {
    use nest_core::services::device_os::DeviceOs;
    assert_eq!(os_word(Some(DeviceOs::Macos)).as_deref(), Some("macOS"));
    assert_eq!(os_word(Some(DeviceOs::Other)).as_deref(), Some("Other"));
    assert_eq!(os_word(None), None);
    assert_eq!(
        system_line(Some(DeviceOs::Macos)).as_deref(),
        Some("System: macOS")
    );
    assert_eq!(system_line(Some(DeviceOs::Unknown)), None);
}

/// M-R6: each answer maps to one icon and name; another OS and no answer
/// are the plain computer (never guessed from a device's name).
#[test]
fn os_icons_map_each_answer() {
    use nest_core::services::device_os::DeviceOs;
    let cases = [
        (Some(DeviceOs::Macos), "macos", "macOS"),
        (Some(DeviceOs::Windows), "windows", "Windows"),
        (Some(DeviceOs::Linux), "linux", "Linux"),
        (Some(DeviceOs::Other), "computer", "Other system"),
        (Some(DeviceOs::Unknown), "computer", "Unknown system"),
        (None, "computer", "Unknown system"),
    ];
    for (os, kind, label) in cases {
        assert_eq!(os_icon(os), OsIcon { kind, label }, "{os:?}");
    }
}

/// A device named like an OS still shows the plain computer without an
/// answer.
#[test]
fn os_icon_is_never_guessed_from_names() {
    let mut o = home();
    for (m, name) in o
        .machines
        .iter_mut()
        .zip(["macbook", "windows-pc", "ubuntu"])
    {
        m.hostname = Some(name.into());
        m.networks[0].hostname = Some(name.into());
    }
    let view = build(&reachable(o));
    let devices: Vec<&DeviceView> = view.groups.iter().flat_map(|g| &g.devices).collect();
    assert_eq!(devices.len(), 4);
    for d in devices {
        assert_eq!(d.os_icon, os_icon(None), "{}", d.name);
    }
}

// -- rename (R-1) -------------------------------------------------------------

#[test]
fn only_this_device_offers_rename_and_only_on_a_network() {
    let view = build(&reachable(home()));
    assert_eq!(
        view.this_device.as_ref().unwrap().rename.as_deref(),
        Some("mbp")
    );
    for d in view.groups.iter().flat_map(|g| &g.devices) {
        assert_eq!(d.rename, None, "{}: a device renames only itself", d.name);
    }
    // Rayfish lists no name: Rename starts from an empty field.
    let mut o = home();
    o.networks[0].my_hostname = None;
    let view = build(&reachable(o));
    assert_eq!(
        view.this_device.as_ref().unwrap().rename.as_deref(),
        Some("")
    );
    // On no network there is no name to change.
    let view = build(&reachable(overview(Vec::new(), Vec::new())));
    assert_eq!(view.this_device.as_ref().unwrap().rename, None);
}

fn two_networks() -> Overview {
    overview(
        vec![net(1, "home", "coordinator"), net(2, "work", "member")],
        Vec::new(),
    )
}

fn rename_line(network: &str, name: &str) -> nest_core::ray::mutate::RenameLine {
    nest_core::ray::mutate::RenameLine {
        network: network.into(),
        old: Some("mbp".into()),
        result: nest_core::ray::mutate::RenameResult::Renamed { name: name.into() },
    }
}

#[test]
fn a_new_name_shows_at_once_until_the_reading_has_it() {
    use super::rename::{Renames, SHOW_FOR};
    let t0 = Instant::now();
    let mut renames = Renames::default();
    renames.done(
        "tower",
        &[rename_line("home", "tower-1"), rename_line("work", "tower")],
        t0,
    );

    // The reading still has the old name: the view shows the new one.
    let o = two_networks();
    let mut view = build(&reachable(o.clone()));
    renames.apply(
        &mut view,
        Some(&o),
        Platform::Mac,
        t0 + Duration::from_secs(1),
    );
    let me = view.this_device.as_ref().unwrap();
    assert_eq!(me.name, "tower-1");
    assert_eq!(me.rename.as_deref(), Some("tower-1"));
    assert_eq!(me.ray_name.as_deref(), Some("tower-1.home.ray"));
    let names: Vec<_> = me.addresses.iter().map(|a| a.ray_name.clone()).collect();
    assert_eq!(
        names,
        vec![
            Some("tower-1.home.ray".into()),
            Some("tower.work.ray".into())
        ]
    );
    assert!(me.search.contains("tower-1"), "{}", me.search);

    // The reading has it on one network: that one shows the reading's.
    let mut o2 = two_networks();
    o2.networks[0].my_hostname = Some("tower-1".into());
    let mut view = build(&reachable(o2.clone()));
    renames.apply(
        &mut view,
        Some(&o2),
        Platform::Mac,
        t0 + Duration::from_secs(2),
    );
    let me = view.this_device.as_ref().unwrap();
    assert_eq!(me.name, "tower-1");
    assert_eq!(me.addresses[1].ray_name.as_deref(), Some("tower.work.ray"));

    // Everywhere: nothing is overridden any more, and it is forgotten.
    o2.networks[1].my_hostname = Some("tower".into());
    let mut view = build(&reachable(o2.clone()));
    let before = view.clone();
    renames.apply(
        &mut view,
        Some(&o2),
        Platform::Mac,
        t0 + Duration::from_secs(3),
    );
    assert_eq!(view, before);
    let mut view = build(&reachable(o.clone()));
    let before = view.clone();
    renames.apply(
        &mut view,
        Some(&o),
        Platform::Mac,
        t0 + Duration::from_secs(4),
    );
    assert_eq!(view, before, "forgotten: the old reading shows again");

    // A reading that never catches up: shown for SHOW_FOR at most.
    let mut renames = Renames::default();
    renames.done("tower", &[rename_line("home", "tower")], t0);
    let mut view = build(&reachable(o.clone()));
    let before = view.clone();
    renames.apply(&mut view, Some(&o), Platform::Mac, t0 + SHOW_FOR);
    assert_eq!(view, before);
}

#[test]
fn a_rename_that_changed_nothing_overrides_nothing() {
    use super::rename::Renames;
    use nest_core::ray::mutate::{RenameLine, RenameResult};
    let t0 = Instant::now();
    let mut renames = Renames::default();
    renames.done(
        "tower",
        &[RenameLine {
            network: "home".into(),
            old: Some("mbp".into()),
            result: RenameResult::Failed {
                reason: "no".into(),
            },
        }],
        t0,
    );
    let o = two_networks();
    let mut view = build(&reachable(o.clone()));
    let before = view.clone();
    renames.apply(&mut view, Some(&o), Platform::Mac, t0);
    assert_eq!(view, before);
}

/// The view shows a new `.ray` name by the same rule as a reading's: not
/// when another device on that network has the name (it could answer for
/// that device).
#[test]
fn a_new_name_another_device_has_gets_no_ray_name() {
    use super::rename::Renames;
    let t0 = Instant::now();
    let mut renames = Renames::default();
    // A member takes the name as asked; "work" already has a `tower`.
    renames.done(
        "tower",
        &[rename_line("home", "tower"), rename_line("work", "tower")],
        t0,
    );
    let o = overview(
        vec![net(1, "home", "coordinator"), net(2, "work", "member")],
        vec![machine(5, Some("tower"), &[(2, "work")], Online::Online)],
    );
    let mut view = build(&reachable(o.clone()));
    renames.apply(&mut view, Some(&o), Platform::Mac, t0);
    let me = view.this_device.as_ref().unwrap();
    assert_eq!(me.name, "tower");
    let names: Vec<_> = me.addresses.iter().map(|a| a.ray_name.clone()).collect();
    assert_eq!(names, vec![Some("tower.home.ray".into()), None]);
    let work = me
        .addresses
        .iter()
        .position(|a| a.network == "work")
        .unwrap();
    assert!(
        view.copy_text(&me.key, CopyKind::Name, work).is_err(),
        "Copy name never gives the other device's address"
    );
}

/// Rayfish did not answer in time: the name may or may not be the new one,
/// so that network shows no `.ray` name (neither the old nor the new) until
/// the reading tells.
#[test]
fn a_name_not_confirmed_shows_no_ray_name() {
    use super::rename::Renames;
    use nest_core::ray::mutate::{RenameLine, RenameResult};
    let t0 = Instant::now();
    let mut renames = Renames::default();
    renames.done(
        "tower",
        &[
            RenameLine {
                network: "home".into(),
                old: Some("mbp".into()),
                result: RenameResult::NotConfirmed,
            },
            RenameLine {
                network: "work".into(),
                old: Some("mbp".into()),
                result: RenameResult::NotTried,
            },
        ],
        t0,
    );
    let o = two_networks();
    let mut view = build(&reachable(o.clone()));
    renames.apply(&mut view, Some(&o), Platform::Mac, t0);
    let me = view.this_device.as_ref().unwrap();
    assert_eq!(me.name, "tower");
    assert_eq!(me.ray_name, None);
    let names: Vec<_> = me.addresses.iter().map(|a| a.ray_name.clone()).collect();
    // "work" was not tried: it keeps its name and its `.ray` name.
    assert_eq!(names, vec![None, Some("mbp.work.ray".into())]);

    // The reading has a name for "home" now (either one): it shows that.
    let mut o2 = o.clone();
    o2.networks[0].my_hostname = Some("tower".into());
    let mut view = build(&reachable(o2.clone()));
    let before = view.clone();
    renames.apply(&mut view, Some(&o2), Platform::Mac, t0);
    assert_eq!(view, before);
}
