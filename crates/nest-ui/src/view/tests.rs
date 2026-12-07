//! Golden text of the tray menu for every state (S-M5), plus unit tests.

use std::net::Ipv6Addr;

use nest_core::engine::{EngineEntry, EngineView, EntryState};
use nest_core::ray::model::{Conn, Machine, MachineNetwork, NetworkInfo, Online, Overview};

use super::*;

// -- fixtures ---------------------------------------------------------------

fn id(seed: u8) -> String {
    format!("{seed:02x}").repeat(32)
}

fn ip(net: u16, seed: u16) -> Ipv6Addr {
    Ipv6Addr::new(0xfd00, net, 0, 0, 0, 0, 0, seed)
}

/// Peer `seed` on `nets` (network index, name).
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
        vec![net(1, "home", "member")],
        vec![
            machine(2, Some("desktop"), &h, Online::Online),
            machine(3, Some("laptop"), &h, Online::Unknown),
            machine(4, Some("nas"), &h, Online::Offline),
        ],
    )
}

fn view(o: Option<Overview>) -> EngineView {
    EngineView {
        version: 7,
        overview: o,
        ..EngineView::default()
    }
}

/// The standalone service is installed (plist, safe program), socket root.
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
    }
}

fn reachable(o: Overview) -> MenuInput {
    input(EngineState::Reachable(view(Some(o))))
}

fn text(i: &MenuInput) -> String {
    MenuModel::build(i).render_text()
}

#[track_caller]
fn golden(i: &MenuInput, want: &str) {
    let got = text(i);
    assert_eq!(got, want, "\n--- got ---\n{got}--- want ---\n{want}");
}

fn pending_engine(name: &str) -> EngineEntry {
    EngineEntry {
        fingerprint: "nest:AAAA-BBBB-CCCC-DDDD-EEEE".into(),
        state: EntryState::Pending,
        name: name.into(),
        name_is_claimed: true,
        endpoint_id: id(9),
        first_seen: 0,
        last_seen: 0,
        approved_at: 0,
        denied_at: 0,
    }
}

/// Every label of the model, at any depth.
fn labels(m: &MenuModel) -> Vec<String> {
    fn walk(out: &mut Vec<String>, rows: &[Row]) {
        for r in rows {
            out.push(r.label.clone());
            walk(out, &r.children);
        }
    }
    let mut out = Vec::new();
    walk(&mut out, &m.rows);
    out
}

/// Every copy action's text, at any depth.
fn copies(m: &MenuModel) -> Vec<String> {
    fn walk(out: &mut Vec<String>, rows: &[Row]) {
        for r in rows {
            if let Some(Action::Copy(t)) = &r.action {
                out.push(t.clone());
            }
            walk(out, &r.children);
        }
    }
    let mut out = Vec::new();
    walk(&mut out, &m.rows);
    out
}

// -- golden: states ---------------------------------------------------------

#[test]
fn golden_connected_with_devices() {
    let mut o = home();
    o.networks[0].role = "coordinator".into();
    o.networks[0].pending_requests = 1;
    o.machines[0].conn = Some(Conn::Direct);
    let mut v = view(Some(o));
    v.pending_engines = vec![pending_engine("kitchen")];
    let mut i = input(EngineState::Reachable(v));
    i.open_at_login = Some(true);
    golden(
        &i,
        "\
[x] Connected  => down
This Mac: mbp — fd00:1::1 >
    Copy name  => copy \"mbp.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::1\"
----
Devices on home  (disabled)
● desktop — direct >
    Copy name  => copy \"desktop.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::2\"
◐ laptop — idle >
    Copy name  => copy \"laptop.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::3\"
○ nas — offline >
    Copy name  => copy \"nas.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::4\"
----
2 waiting for approval…  => open Approvals
Add a device…  => open AddDevice
----
[x] Open at login  => open at login false
Nestwork 0.1.0 · Rayfish 0.5.21  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — connected
",
    );
}

#[test]
fn golden_starting() {
    golden(
        &input(EngineState::Unknown),
        "\
[ ] Connected  (disabled)  => up
Starting…  (disabled)
----
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork
",
    );
}

#[test]
fn golden_rayfish_not_installed() {
    let mut v = view(None);
    v.ray_error = Some("Rayfish daemon is not running".into());
    let mut i = input(EngineState::Reachable(v));
    i.setup = Setup::detect(None, &LocalFacts::default(), false);
    assert_eq!(i.setup, Setup::NotInstalled);
    golden(
        &i,
        "\
[ ] Connected  (disabled)  => up
Rayfish is not installed  (disabled)
Set up Rayfish…  => open SetupRayfish
----
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish not installed
",
    );
}

#[test]
fn golden_rayfish_not_running() {
    let mut v = view(None);
    v.ray_error = Some("Rayfish daemon is not running".into());
    let i = input(EngineState::Reachable(v));
    assert_eq!(i.setup, Setup::NotRunning);
    golden(
        &i,
        "\
[ ] Connected  (disabled)  => up
Rayfish is not running  (disabled)
Start Rayfish…  => open StartRayfish
----
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish not running
",
    );
}

#[test]
fn golden_rayfish_older_version() {
    let mut o = overview(vec![net(1, "home", "member")], vec![]);
    o.daemon_version = "0.5.19".into();
    let i = reachable(o);
    golden(
        &i,
        "\
[x] Connected  => down
Rayfish 0.5.19 is older than this Nestwork supports (0.5.21)  (disabled)
Update Rayfish…  => open UpdateRayfish
This Mac: mbp — fd00:1::1 >
    Copy name  => copy \"mbp.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::1\"
----
Devices on home  (disabled)
No other devices  (disabled)
----
Add a device…  => open AddDevice
----
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.5.19  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish 0.5.19 not supported
",
    );
}

#[test]
fn golden_rayfish_newer_version_offers_no_downgrade() {
    let mut o = overview(vec![], vec![]);
    o.daemon_version = "0.6.0".into();
    let i = reachable(o);
    golden(
        &i,
        "\
[x] Connected  => down
Rayfish 0.6.0 is newer than this Nestwork supports (0.5.21)  (disabled)
Not on a network yet  (disabled)
----
Join a network…  => open JoinNetwork
----
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.6.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish 0.6.0 not supported
",
    );
}

#[test]
fn golden_app_mode() {
    let mut i = reachable(home());
    i.setup = Setup::detect(
        i.engine.overview(),
        &LocalFacts {
            app_installed: true,
            ..LocalFacts::default()
        },
        false,
    );
    assert_eq!(i.setup, Setup::AppMode);
    let got = text(&i);
    assert!(
        got.starts_with(
            "\
[x] Connected  (disabled)  => down
The Rayfish app manages this connection  (disabled)
Open Rayfish  => open OpenRayfishApp
This Mac: mbp — fd00:1::1 >
"
        ),
        "{got}"
    );
    // Devices are still listed: Status works in app mode.
    assert!(got.contains("● desktop — direct >"), "{got}");
    assert!(got.ends_with("tooltip: Nestwork — managed by the Rayfish app\n"));
}

#[test]
fn golden_standby() {
    let mut o = home();
    o.active = false;
    let i = reachable(o);
    assert_eq!(i.setup, Setup::Standby);
    let got = text(&i);
    assert!(
        got.starts_with(
            "\
[ ] Connected  => up
Standby: mesh traffic off; peers still see this Mac  (disabled)
This Mac: mbp — fd00:1::1 >
"
        ),
        "{got}"
    );
    assert!(
        got.ends_with("tooltip: Nestwork — standby (mesh traffic off; peers still see this Mac)\n")
    );
}

#[test]
fn golden_engine_down_shows_fallback_and_restart() {
    let mut o = home();
    o.networks[0].role = "coordinator".into();
    o.networks[0].pending_requests = 2;
    let i = input(EngineState::Unreachable { fallback: Ok(o) });
    golden(
        &i,
        "\
[x] Connected  => down
Nestwork engine is not running  (disabled)
Restart engine  => open RestartEngine
This Mac: mbp — fd00:1::1 >
    Copy name  => copy \"mbp.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::1\"
----
Devices on home  (disabled)
● desktop — direct >
    Copy name  => copy \"desktop.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::2\"
◐ laptop — idle >
    Copy name  => copy \"laptop.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::3\"
○ nas — offline >
    Copy name  => copy \"nas.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::4\"
----
2 waiting for approval…  => open Approvals
Add a device…  => open AddDevice
----
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.5.21  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — connected; engine not running
",
    );
}

#[test]
fn golden_engine_and_rayfish_down() {
    let mut i = input(EngineState::Unreachable {
        fallback: Err("Rayfish daemon is not running".into()),
    });
    assert_eq!(i.setup, Setup::NotRunning);
    i.setup = Setup::NotRunning;
    golden(
        &i,
        "\
[ ] Connected  (disabled)  => up
Rayfish is not running  (disabled)
Start Rayfish…  => open StartRayfish
Nestwork engine is not running  (disabled)
Restart engine  => open RestartEngine
----
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish not running; engine not running
",
    );
}

#[test]
fn golden_no_networks() {
    golden(
        &reachable(overview(vec![], vec![])),
        "\
[x] Connected  => down
Not on a network yet  (disabled)
----
Join a network…  => open JoinNetwork
----
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.5.21  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — connected
",
    );
}

#[test]
fn golden_pending_join() {
    let mut o = overview(vec![], vec![]);
    o.pending_networks = vec!["work".into()];
    golden(
        &reachable(o),
        "\
[x] Connected  => down
Not on a network yet  (disabled)
----
Waiting to be admitted to work…  (disabled)
----
Join a network…  => open JoinNetwork
----
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.5.21  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — connected
",
    );
}

#[test]
fn many_pending_joins_are_capped() {
    let mut o = overview(vec![], vec![]);
    o.pending_networks = (0..8).map(|i| format!("n{i}")).collect();
    let got = text(&reachable(o));
    assert!(got.contains("Waiting to be admitted to n4…"), "{got}");
    assert!(!got.contains("n5…"), "{got}");
    assert!(got.contains("…and 3 more networks  (disabled)"), "{got}");
}

#[test]
fn golden_two_networks_machine_on_both_listed_once() {
    let both = [(1, "home"), (2, "work")];
    let o = overview(
        vec![net(1, "home", "coordinator"), net(2, "work", "member")],
        vec![
            machine(2, Some("desktop"), &both, Online::Online),
            machine(5, Some("server"), &[(2, "work")], Online::Online),
        ],
    );
    golden(
        &reachable(o),
        "\
[x] Connected  => down
This Mac: mbp — fd00:1::1 >
    Copy name on home  => copy \"mbp.home.ray\"
    Copy IPv6 address on home  => copy \"fd00:1::1\"
    Copy name on work  => copy \"mbp.work.ray\"
    Copy IPv6 address on work  => copy \"fd00:2::1\"
----
Devices on home  (disabled)
● desktop — direct >
    Copy name on home  => copy \"desktop.home.ray\"
    Copy IPv6 address on home  => copy \"fd00:1::2\"
    Copy name on work  => copy \"desktop.work.ray\"
    Copy IPv6 address on work  => copy \"fd00:2::2\"
Devices on work  (disabled)
● server — direct >
    Copy name  => copy \"server.work.ray\"
    Copy IPv6 address  => copy \"fd00:2::5\"
----
Add a device…  => open AddDevice
----
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.5.21  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — connected
",
    );
}

// -- devices ----------------------------------------------------------------

#[test]
fn online_idle_offline_and_link_types_are_distinct_and_no_rtt() {
    let h = [(1, "home")];
    let mut relay = machine(5, Some("relayed"), &h, Online::Online);
    relay.conn = Some(Conn::Relay);
    relay.rtt_ms = Some(123.4);
    let mut tor = machine(6, Some("onion"), &h, Online::Online);
    tor.conn = Some(Conn::Tor);
    let mut unknown_link = machine(7, Some("plain"), &h, Online::Online);
    unknown_link.conn = None;
    let mut o = home();
    o.machines.extend([relay, tor, unknown_link]);
    o.machines.sort_by(|a, b| a.name().cmp(b.name()));
    let m = MenuModel::build(&reachable(o));
    let l = labels(&m);
    for want in [
        "● desktop — direct",
        "● relayed — relay",
        "● onion — tor",
        "● plain — online",
        "◐ laptop — idle",
        "○ nas — offline",
    ] {
        assert!(l.iter().any(|x| x == want), "missing {want:?} in {l:?}");
    }
    let all = m.render_text();
    assert!(!all.contains("ms"), "no RTT in the menu: {all}");
    assert!(!all.contains("123"), "no RTT in the menu: {all}");
}

#[test]
fn two_hundred_devices_show_25_rows_and_a_more_row() {
    let h = [(1, "home")];
    let machines: Vec<Machine> = (0..200u16)
        .map(|i| {
            let mut m = machine(
                (i % 250) as u8,
                Some(&format!("dev{i:03}")),
                &h,
                Online::Online,
            );
            m.endpoint_id = format!("{i:064x}");
            m.short_id = m.endpoint_id[..10].to_string();
            m
        })
        .collect();
    let o = overview(vec![net(1, "home", "member")], machines);
    let m = MenuModel::build(&reachable(o));
    let devices = m.rows.iter().filter(|r| r.id.starts_with("dev/")).count();
    assert_eq!(devices, MAX_DEVICE_ROWS);
    let more = m.find("more").expect("more row");
    assert_eq!(more.label, "175 more devices — run `nestwork peers`");
    assert!(!more.enabled);
    // First 25 by name.
    assert!(m.rows.iter().any(|r| r.label == "● dev000 — direct"));
    assert!(m.rows.iter().any(|r| r.label == "● dev024 — direct"));
    assert!(!m.rows.iter().any(|r| r.label == "● dev025 — direct"));
}

#[test]
fn truncated_view_says_more_exist() {
    let h = [(1, "home")];
    let o = overview(
        vec![net(1, "home", "member")],
        vec![machine(2, Some("desktop"), &h, Online::Online)],
    );
    let mut v = view(Some(o));
    v.truncated = true;
    v.total_machines = 480;
    let m = MenuModel::build(&input(EngineState::Reachable(v)));
    assert_eq!(
        m.find("more").map(|r| r.label.as_str()),
        Some("479 more devices — run `nestwork peers`")
    );
}

#[test]
fn hostile_names_become_safe_single_line_labels() {
    let h = [(1, "home")];
    let long = "x".repeat(300);
    let hostile = [
        "evil\u{202E}gnp.exe",
        "zero\u{200B}width",
        long.as_str(),
        "R&D",
        "two\nlines",
        "party 🎉",
        "tab\there",
        "\u{2066}iso\u{2069}",
        "line\u{2028}sep",
    ];
    let machines: Vec<Machine> = hostile
        .iter()
        .enumerate()
        .map(|(i, n)| machine(10 + i as u8, Some(n), &h, Online::Online))
        .collect();
    let mut o = overview(vec![net(1, "home", "member")], machines);
    o.networks[0].my_hostname = Some("me\u{202E}\nx".into());
    let m = MenuModel::build(&reachable(o));
    for l in labels(&m) {
        assert!(
            !l.chars().any(nest_core::ray::model::is_unsafe_char),
            "{l:?}"
        );
        assert!(l.chars().count() <= 63 + 30, "too long: {l:?}");
    }
    let l = labels(&m);
    assert!(l.contains(&"● evil?gnp.exe — direct".to_string()), "{l:?}");
    assert!(l.contains(&"● zero?width — direct".to_string()), "{l:?}");
    assert!(l.contains(&"● two?lines — direct".to_string()), "{l:?}");
    assert!(l.contains(&"● party 🎉 — direct".to_string()), "{l:?}");
    assert!(l.contains(&"● R&D — direct".to_string()), "{l:?}");
    assert!(
        l.contains(&format!("● {}… — direct", "x".repeat(63))),
        "{l:?}"
    );
    assert!(
        l.contains(&"This Mac: me??x — fd00:1::1".to_string()),
        "{l:?}"
    );
    // None of these is a valid Rayfish label: no "Copy name", only the address.
    for c in copies(&m) {
        assert!(c.parse::<Ipv6Addr>().is_ok(), "copied {c:?}");
    }
}

#[test]
fn hostile_network_name_is_safe_and_never_copied() {
    let bad = "w\u{202E}rk&\nx";
    let o = overview(
        vec![net(1, bad, "member")],
        vec![machine(2, Some("desktop"), &[(1, bad)], Online::Online)],
    );
    let m = MenuModel::build(&reachable(o));
    assert!(labels(&m).contains(&"Devices on w?rk&?x".to_string()));
    for c in copies(&m) {
        assert!(c.parse::<Ipv6Addr>().is_ok(), "copied {c:?}");
    }
}

#[test]
fn duplicate_names_get_the_short_id() {
    let h = [(1, "home")];
    let o = overview(
        vec![net(1, "home", "member")],
        vec![
            machine(2, Some("desktop"), &h, Online::Online),
            machine(3, Some("Desktop"), &h, Online::Offline),
            machine(4, Some("nas"), &h, Online::Online),
        ],
    );
    let l = labels(&MenuModel::build(&reachable(o)));
    assert!(
        l.contains(&"● desktop (0202020202) — direct".to_string()),
        "{l:?}"
    );
    assert!(
        l.contains(&"○ Desktop (0303030303) — offline".to_string()),
        "{l:?}"
    );
    assert!(l.contains(&"● nas — direct".to_string()), "{l:?}");
}

#[test]
fn machine_without_hostname_shows_short_id_and_copies_address_only() {
    let o = overview(
        vec![net(1, "home", "member")],
        vec![machine(2, None, &[(1, "home")], Online::Online)],
    );
    let m = MenuModel::build(&reachable(o));
    let dev = m.find("dev/0").unwrap();
    assert_eq!(dev.label, "● 0202020202 — direct");
    assert_eq!(dev.children.len(), 1);
    assert_eq!(
        dev.children[0].action,
        Some(Action::Copy("fd00:1::2".into()))
    );
}

#[test]
fn machine_without_networks_is_not_dropped() {
    let mut m = machine(2, Some("ghost"), &[(1, "home")], Online::Online);
    m.networks.clear();
    let o = overview(vec![net(1, "home", "member")], vec![m]);
    let got = text(&reachable(o));
    assert!(got.contains("No other devices"), "{got}");
    assert!(
        got.contains("Other devices  (disabled)\n● ghost — direct >  (disabled)\n"),
        "{got}"
    );
}

// -- copy -------------------------------------------------------------------

#[test]
fn copy_text_is_exactly_the_mesh_name_or_the_address() {
    assert_eq!(
        mesh_name("desktop", "home").as_deref(),
        Some("desktop.home.ray")
    );
    assert_eq!(
        mesh_name("desk-1", "my-net2").as_deref(),
        Some("desk-1.my-net2.ray")
    );
    for (h, n) in [
        ("Desktop", "home"),
        ("desk top", "home"),
        ("desk&top", "home"),
        ("-desk", "home"),
        ("desktop", "home\n"),
        ("desktop", ""),
        ("", "home"),
        ("d\u{200B}", "home"),
    ] {
        assert_eq!(mesh_name(h, n), None, "{h:?}.{n:?}");
    }
    assert_eq!(mesh_name(&"a".repeat(64), "home"), None);
    assert_eq!(copy_ipv6("fd00:0:0:0:0:0:0:1".parse().unwrap()), "fd00::1");
    assert_eq!(
        copy_ipv6("fd7a:115c:a1e0:ab12:4843:cd96:6258:b240".parse().unwrap()),
        "fd7a:115c:a1e0:ab12:4843:cd96:6258:b240"
    );
}

// -- toggle -----------------------------------------------------------------

#[test]
fn toggle_disabled_cases() {
    let toggle = |i: &MenuInput| MenuModel::build(i).find("connected").unwrap().clone();

    let ok = reachable(home());
    assert!(toggle(&ok).enabled);
    assert_eq!(toggle(&ok).kind, RowKind::Check(true));

    let mut busy = ok.clone();
    busy.toggle_busy = true;
    assert!(!toggle(&busy).enabled, "in flight");
    assert_eq!(MenuModel::build(&busy).action("connected"), None);

    let mut app = ok.clone();
    app.setup = Setup::AppMode;
    assert!(!toggle(&app).enabled, "app mode");

    let mut none = input(EngineState::Reachable(view(None)));
    assert!(!toggle(&none).enabled, "Rayfish down");
    none.setup = Setup::NotInstalled;
    assert!(!toggle(&none).enabled, "not installed");

    let down = input(EngineState::Unreachable {
        fallback: Err("x".into()),
    });
    assert!(!toggle(&down).enabled, "engine and Rayfish down");

    // Engine down but Rayfish answers: the app toggles Rayfish itself.
    let fallback = input(EngineState::Unreachable {
        fallback: Ok(home()),
    });
    assert!(toggle(&fallback).enabled);

    // Standby: enabled, unchecked, click sends Up.
    let mut o = home();
    o.active = false;
    let standby = reachable(o);
    assert_eq!(
        MenuModel::build(&standby).action("connected"),
        Some(&Action::SetConnected(true))
    );
}

#[test]
fn app_refusal_shows_app_mode_not_an_error() {
    let o = home();
    let s = Setup::detect(Some(&o), &LocalFacts::default(), true);
    assert_eq!(s, Setup::AppMode);
    let mut i = reachable(o);
    i.setup = s;
    let got = text(&i);
    assert!(got.contains("The Rayfish app manages this connection"));
    assert!(!got.contains("Could not change"));
}

#[test]
fn toggle_error_is_one_capped_clean_line() {
    let mut i = reachable(home());
    i.toggle_error = Some(format!("bad\nthing {}", "y".repeat(500)));
    let m = MenuModel::build(&i);
    let e = m.find("toggle-error").unwrap();
    assert!(
        e.label.starts_with("Could not change: bad?thing yyy"),
        "{}",
        e.label
    );
    assert!(e.label.chars().count() <= "Could not change: ".len() + MAX_ERROR_CHARS + 1);
    assert!(!e.enabled);
}

#[test]
fn golden_disconnecting_while_reading_still_says_active() {
    let mut i = reachable(home());
    i.pending_connected = Some(false);
    let got = text(&i);
    assert!(
        got.starts_with("[ ] Disconnecting…  (disabled)  => up\nThis Mac: mbp — fd00:1::1 >\n"),
        "{got}"
    );
}

#[test]
fn golden_connecting_while_reading_still_says_standby() {
    let mut o = home();
    o.active = false;
    let mut i = reachable(o);
    i.pending_connected = Some(true);
    let got = text(&i);
    assert!(
        got.starts_with(
            "\
[x] Connecting…  (disabled)  => down
Standby: mesh traffic off; peers still see this Mac  (disabled)
"
        ),
        "{got}"
    );
    // Same rows as the plain menu: the label and check change in place.
    let mut plain = i.clone();
    plain.pending_connected = None;
    assert!(MenuModel::build(&i).same_shape(&MenuModel::build(&plain)));
}

#[test]
fn pending_toggle_clears_on_a_matching_reading() {
    let t0 = std::time::Instant::now();
    let p = Some(PendingToggle {
        wanted: false,
        since: t0,
    });
    let soon = t0 + std::time::Duration::from_secs(1);
    // Reading still active (old): kept.
    assert_eq!(PendingToggle::settle(p, Some(true), soon), p);
    // No Rayfish reading at all: kept (until the time limit).
    assert_eq!(PendingToggle::settle(p, None, soon), p);
    // Reading now in standby: cleared, the reading shows it.
    assert_eq!(PendingToggle::settle(p, Some(false), soon), None);
    assert_eq!(PendingToggle::settle(None, Some(true), soon), None);
}

#[test]
fn pending_toggle_clears_after_ten_seconds_even_if_the_reading_disagrees() {
    let t0 = std::time::Instant::now();
    let p = Some(PendingToggle {
        wanted: true,
        since: t0,
    });
    let just_before = t0 + PENDING_TOGGLE_FOR - std::time::Duration::from_millis(1);
    assert_eq!(PendingToggle::settle(p, Some(false), just_before), p);
    assert_eq!(
        PendingToggle::settle(p, Some(false), t0 + PENDING_TOGGLE_FOR),
        None
    );
    assert_eq!(
        PendingToggle::settle(p, None, t0 + PENDING_TOGGLE_FOR * 3),
        None
    );
    assert_eq!(PENDING_TOGGLE_FOR, std::time::Duration::from_secs(10));
}

#[test]
fn in_flight_guard_allows_one_at_a_time() {
    let f = InFlight::new();
    assert!(!f.busy());
    let g = f.try_start().expect("first");
    assert!(f.busy());
    assert!(f.try_start().is_none(), "second click while running");
    assert!(f.clone().try_start().is_none(), "clones share the slot");
    drop(g);
    assert!(!f.busy());
    assert!(f.try_start().is_some(), "free again");
}

#[test]
fn in_flight_guard_frees_on_panic() {
    let f = InFlight::new();
    let f2 = f.clone();
    let r = std::panic::catch_unwind(move || {
        let _g = f2.try_start().unwrap();
        panic!("boom");
    });
    assert!(r.is_err());
    assert!(!f.busy());
}

// -- setup / versions -------------------------------------------------------

/// The menu uses S-M3's detection: every `SetupState` maps onto a menu
/// state, and the facts the menu has (local files + the overview) reach the
/// same states the Setup window sees.
#[test]
fn detect_table() {
    use crate::setup::{ServiceFacts, SocketFact};
    let mut o = home();
    let none = LocalFacts::default();
    let installed = installed();
    let unsafe_service = LocalFacts {
        service: Some(ServiceFacts {
            program: Some("/Users/x/ray".into()),
            safe: false,
        }),
        socket: SocketFact::Missing,
        ..LocalFacts::default()
    };
    let app = LocalFacts {
        app_installed: true,
        ..installed.clone()
    };
    let untrusted = LocalFacts {
        socket: SocketFact::Untrusted,
        ..installed.clone()
    };
    assert_eq!(Setup::detect(None, &none, false), Setup::NotInstalled);
    assert_eq!(Setup::detect(None, &installed, false), Setup::NotRunning);
    assert_eq!(
        Setup::detect(None, &unsafe_service, false),
        Setup::UnsafeService
    );
    assert_eq!(Setup::detect(None, &app, false), Setup::AppMode);
    assert_eq!(Setup::detect(None, &none, true), Setup::AppMode);
    assert_eq!(Setup::detect(Some(&o), &installed, false), Setup::Ready);
    assert_eq!(Setup::detect(Some(&o), &app, false), Setup::AppMode);
    assert!(matches!(
        Setup::detect(Some(&o), &untrusted, false),
        Setup::Problem(_)
    ));
    o.active = false;
    assert_eq!(Setup::detect(Some(&o), &installed, false), Setup::Standby);
    o.daemon_version = "0.5.3".into();
    assert_eq!(
        Setup::detect(Some(&o), &installed, false),
        Setup::OtherVersion {
            side: VersionSide::Older,
            version: "0.5.3".into()
        }
    );
    // S-M3 rule: a pre-release sorts before its release.
    o.daemon_version = "0.5.21-dev".into();
    assert!(matches!(
        Setup::detect(Some(&o), &installed, false),
        Setup::OtherVersion {
            side: VersionSide::Older,
            ..
        }
    ));
    o.daemon_version = "0.6.0".into();
    assert!(matches!(
        Setup::detect(Some(&o), &installed, false),
        Setup::OtherVersion {
            side: VersionSide::Newer,
            ..
        }
    ));
    o.daemon_version = "garbage\u{202E}".into();
    assert_eq!(
        Setup::detect(Some(&o), &installed, false),
        Setup::OtherVersion {
            side: VersionSide::Newer,
            version: "garbage?".into()
        }
    );
}

#[test]
fn every_setup_state_maps_to_a_menu_state() {
    use crate::setup::SetupState as S;
    let table = [
        (S::NotInstalled, Setup::NotInstalled),
        (
            S::Ready {
                active: true,
                auto_update: true,
                needs_operator: false,
            },
            Setup::Ready,
        ),
        (
            S::Ready {
                active: false,
                auto_update: false,
                needs_operator: true,
            },
            Setup::Standby,
        ),
        (
            S::Outdated {
                version: String::new(),
                auto_update: false,
            },
            Setup::OtherVersion {
                side: VersionSide::Older,
                version: "(no version)".into(),
            },
        ),
        (
            S::TooNew {
                version: "1.0.0".into(),
                auto_update: false,
            },
            Setup::OtherVersion {
                side: VersionSide::Newer,
                version: "1.0.0".into(),
            },
        ),
        (S::Stopped { safe: true }, Setup::NotRunning),
        (S::Stopped { safe: false }, Setup::UnsafeService),
        (S::AppMode { running: false }, Setup::AppMode),
        (
            S::Unreachable("timed\nout".into()),
            Setup::Problem("Rayfish does not answer: timed?out".into()),
        ),
    ];
    for (state, want) in table {
        assert_eq!(Setup::of(&state), want, "{state:?}");
    }
    assert!(matches!(Setup::of(&S::UntrustedSocket), Setup::Problem(_)));
    assert!(matches!(Setup::of(&S::Unsupported), Setup::Problem(_)));
}

#[test]
fn golden_unsafe_service_offers_update() {
    let mut v = view(None);
    v.ray_error = Some("Rayfish daemon is not running".into());
    let mut i = input(EngineState::Reachable(v));
    i.setup = Setup::UnsafeService;
    golden(
        &i,
        "\
[ ] Connected  (disabled)  => up
Rayfish's service is not owned by root; Nestwork will not start it  (disabled)
Update Rayfish…  => open UpdateRayfish
----
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish service not safe to start
",
    );
}

#[test]
fn golden_problem_is_one_line_without_action() {
    let mut i = reachable(home());
    i.setup = Setup::of(&crate::setup::SetupState::UntrustedSocket);
    let got = text(&i);
    assert!(
        got.starts_with(
            "\
[x] Connected  => down
The Rayfish socket is not owned by root; Nestwork sends it no changes  (disabled)
This Mac: mbp — fd00:1::1 >
"
        ),
        "{got}"
    );
    assert!(got.ends_with("tooltip: Nestwork — Rayfish needs attention\n"));
}

/// "Restart engine" (S-M6): disabled with "Restarting engine…" while it
/// runs, a failure shown as one line under it, same rows either way (the
/// menu is updated in place).
#[test]
fn restart_engine_busy_and_error_rows() {
    let base = input(EngineState::Unreachable {
        fallback: Ok(home()),
    });
    let idle = MenuModel::build(&base);
    let row = idle.find("engine-action").unwrap();
    assert_eq!(row.label, "Restart engine");
    assert!(row.enabled);
    assert_eq!(
        idle.action("engine-action"),
        Some(&Action::Open(OpenKind::RestartEngine))
    );

    let mut busy = base.clone();
    busy.engine_busy = true;
    let m = MenuModel::build(&busy);
    let row = m.find("engine-action").unwrap();
    assert_eq!(row.label, "Restarting engine…");
    assert!(!row.enabled);
    assert_eq!(
        m.action("engine-action"),
        None,
        "a click while busy does nothing"
    );
    assert!(m.same_shape(&idle), "updated in place");

    let mut failed = base.clone();
    failed.engine_error = Some("launchctl bootstrap failed (exit 5)\nmore".into());
    let got = MenuModel::build(&failed).render_text();
    assert!(
        got.contains(
            "Restart engine  => open RestartEngine\n\
             Could not restart the engine: launchctl bootstrap failed (exit 5)?more  (disabled)\n"
        ),
        "{got}"
    );
}

// -- rendering helpers ------------------------------------------------------

/// muda 0.20.0's macOS title rule, copied from
/// muda-0.20.0/src/platform_impl/macos/util.rs:18-33, to prove that
/// `menu_text` round-trips through it.
fn muda_strip_mnemonic(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                out.push('&');
            }
            '&' => {}
            c => out.push(c),
        }
    }
    out
}

#[test]
fn ampersands_survive_muda_mnemonic_stripping() {
    for label in ["R&D", "a&&b", "&", "&&&", "Tom & Jerry's & co", "plain"] {
        assert_eq!(muda_strip_mnemonic(&menu_text(label)), label);
    }
    // Without the escape the native menu would show something else.
    assert_eq!(muda_strip_mnemonic("R&D"), "RD");
}

#[test]
fn same_shape_allows_in_place_updates() {
    let a = MenuModel::build(&reachable(home()));
    // Text and state changes only: same shape.
    let mut o = home();
    o.machines[1].state = Online::Online;
    o.machines[2].hostname = Some("nas2".into());
    o.daemon_version = "0.5.21+build".into();
    let b = MenuModel::build(&reachable(o));
    assert_ne!(a, b);
    assert!(a.same_shape(&b));
    // Busy toggle: same shape too.
    let mut busy = reachable(home());
    busy.toggle_busy = true;
    assert!(a.same_shape(&MenuModel::build(&busy)));

    // A new device: rows change, rebuild.
    let mut more = home();
    more.machines
        .push(machine(9, Some("zeta"), &[(1, "home")], Online::Online));
    assert!(!a.same_shape(&MenuModel::build(&reachable(more))));
    // Standby adds its state line: rebuild (the menu closed on the click anyway).
    let mut standby = home();
    standby.active = false;
    assert!(!a.same_shape(&MenuModel::build(&reachable(standby))));
    // Engine down: rows change.
    let down = input(EngineState::Unreachable {
        fallback: Ok(home()),
    });
    assert!(!a.same_shape(&MenuModel::build(&down)));
}

#[test]
fn row_ids_are_unique() {
    let both = [(1, "home"), (2, "work")];
    let mut o = overview(
        vec![net(1, "home", "coordinator"), net(2, "work", "member")],
        (0..40u8)
            .map(|i| machine(i + 2, Some(&format!("d{i:02}")), &both, Online::Online))
            .collect(),
    );
    o.pending_networks = vec!["x".into(), "y".into()];
    let m = MenuModel::build(&reachable(o));
    fn walk(ids: &mut Vec<String>, rows: &[Row]) {
        for r in rows {
            ids.push(r.id.clone());
            walk(ids, &r.children);
        }
    }
    let mut ids = Vec::new();
    walk(&mut ids, &m.rows);
    let n = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), n);
}

#[test]
fn open_at_login_row() {
    let login = |i: &MenuInput| MenuModel::build(i).find("login").unwrap().clone();
    let mut i = reachable(home());
    // Unknown: disabled.
    assert!(!login(&i).enabled);
    i.open_at_login = Some(false);
    assert_eq!(login(&i).kind, RowKind::Check(false));
    assert_eq!(
        MenuModel::build(&i).action("login"),
        Some(&Action::SetOpenAtLogin(true))
    );
    i.open_at_login = Some(true);
    assert_eq!(
        MenuModel::build(&i).action("login"),
        Some(&Action::SetOpenAtLogin(false))
    );
    i.login_busy = true;
    assert_eq!(MenuModel::build(&i).action("login"), None, "in flight");
    i.login_busy = false;
    i.login_error = Some("refusing /x: it is a symlink\n".into());
    let m = MenuModel::build(&i);
    let e = m.find("login-error").unwrap();
    assert_eq!(
        e.label,
        "Could not change Open at login: refusing /x: it is a symlink?"
    );
    assert!(!e.enabled);
}

#[test]
fn disabled_rows_have_no_click_action() {
    let m = MenuModel::build(&input(EngineState::Unknown));
    assert_eq!(m.action("connected"), None);
    assert_eq!(m.action("login"), None);
    assert_eq!(m.action("quit"), Some(&Action::Quit));
    assert_eq!(m.action("nope"), None);
}
