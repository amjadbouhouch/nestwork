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

/// The device rows of a submenu (the rows with a dot).
fn device_rows(all: &Row) -> Vec<&Row> {
    all.children.iter().filter(|r| r.icon.is_some()).collect()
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
[x] Nestwork — Connected  => down
----
This Mac: mbp.home.ray >
    Copy name  => copy \"mbp.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::1\"
----
Devices on home  (disabled)
(green) desktop — desktop.home.ray — Connected >
    Direct link, 4 ms round trip  (disabled)
    Copy name  => copy \"desktop.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::2\"
(ring) laptop — laptop.home.ray — Not checked >
    No live link  (disabled)
    Copy name  => copy \"laptop.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::3\"
(grey) nas — nas.home.ray — Not connected >
    No live link  (disabled)
    Copy name  => copy \"nas.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::4\"
----
2 waiting for approval…  => open Approvals
Add a device…  => open AddDevice
----
Open Nestwork…  => open Main
[x] Open at login  => open at login false
Nestwork 0.1.0 · Rayfish 0.5.21  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — connected
switch: Nestwork / Connected [on]
",
    );
}

#[test]
fn golden_starting() {
    golden(
        &input(EngineState::Unknown),
        "\
[ ] Nestwork — Starting…  (disabled)  => up
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork
switch: Nestwork / Starting… [off] (disabled)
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
[ ] Nestwork — Disconnected  (disabled)  => up
Rayfish is not installed  (disabled)
Set up Rayfish…  => open SetupRayfish
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish not installed
switch: Nestwork / Disconnected [off] (disabled)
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
[ ] Nestwork — Disconnected  (disabled)  => up
Rayfish is not running  (disabled)
Start Rayfish…  => open StartRayfish
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish not running
switch: Nestwork / Disconnected [off] (disabled)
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
[x] Nestwork — Connected  => down
Rayfish 0.5.19 is older than this Nestwork supports (0.5.21)  (disabled)
Update Rayfish…  => open UpdateRayfish
----
This Mac: mbp.home.ray >
    Copy name  => copy \"mbp.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::1\"
----
Devices on home  (disabled)
No other devices  (disabled)
----
Add a device…  => open AddDevice
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.5.19  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish 0.5.19 not supported
switch: Nestwork / Connected [on]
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
[x] Nestwork — Connected  => down
Rayfish 0.6.0 is newer than this Nestwork supports (0.5.21)  (disabled)
----
Not on a network yet  (disabled)
----
Join a network…  => open JoinNetwork
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.6.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish 0.6.0 not supported
switch: Nestwork / Connected [on]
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
[x] Nestwork — Connected  (disabled)  => down
The Rayfish app manages this connection  (disabled)
Open Rayfish  => open OpenRayfishApp
----
This Mac: mbp.home.ray >
"
        ),
        "{got}"
    );
    // Devices are still listed: Status works in app mode.
    assert!(
        got.contains("(green) desktop — desktop.home.ray — Connected >"),
        "{got}"
    );
    assert!(
        got.ends_with(
            "tooltip: Nestwork — managed by the Rayfish app\n\
             switch: Nestwork / Connected [on] (disabled)\n"
        ),
        "{got}"
    );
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
[ ] Nestwork — Disconnected  => up
Standby: mesh traffic off; peers still see this Mac  (disabled)
----
This Mac: mbp.home.ray >
"
        ),
        "{got}"
    );
    assert!(
        got.ends_with(
            "tooltip: Nestwork — standby (mesh traffic off; peers still see this Mac)\n\
             switch: Nestwork / Disconnected [off]\n"
        ),
        "{got}"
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
[x] Nestwork — Connected  => down
Nestwork engine is not running  (disabled)
Restart engine  => open RestartEngine
----
This Mac: mbp.home.ray >
    Copy name  => copy \"mbp.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::1\"
----
Devices on home  (disabled)
(green) desktop — desktop.home.ray — Connected >
    Direct link, 4 ms round trip  (disabled)
    Copy name  => copy \"desktop.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::2\"
(ring) laptop — laptop.home.ray — Not checked >
    No live link  (disabled)
    Copy name  => copy \"laptop.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::3\"
(grey) nas — nas.home.ray — Not connected >
    No live link  (disabled)
    Copy name  => copy \"nas.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::4\"
----
2 waiting for approval…  => open Approvals
Add a device…  => open AddDevice
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.5.21  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — connected; engine not running
switch: Nestwork / Connected [on]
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
[ ] Nestwork — Disconnected  (disabled)  => up
Rayfish is not running  (disabled)
Start Rayfish…  => open StartRayfish
Nestwork engine is not running  (disabled)
Restart engine  => open RestartEngine
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish not running; engine not running
switch: Nestwork / Disconnected [off] (disabled)
",
    );
}

#[test]
fn golden_no_networks() {
    golden(
        &reachable(overview(vec![], vec![])),
        "\
[x] Nestwork — Connected  => down
----
Not on a network yet  (disabled)
----
Join a network…  => open JoinNetwork
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.5.21  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — connected
switch: Nestwork / Connected [on]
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
[x] Nestwork — Connected  => down
----
Not on a network yet  (disabled)
----
Waiting to be admitted to work…  (disabled)
----
Join a network…  => open JoinNetwork
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.5.21  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — connected
switch: Nestwork / Connected [on]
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
[x] Nestwork — Connected  => down
----
This Mac: mbp.home.ray >
    Copy name on home  => copy \"mbp.home.ray\"
    Copy IPv6 address on home  => copy \"fd00:1::1\"
    Copy name on work  => copy \"mbp.work.ray\"
    Copy IPv6 address on work  => copy \"fd00:2::1\"
----
Devices on home  (disabled)
(green) desktop — desktop.home.ray — Connected >
    Direct link, 4 ms round trip  (disabled)
    Copy name on home  => copy \"desktop.home.ray\"
    Copy IPv6 address on home  => copy \"fd00:1::2\"
    Copy name on work  => copy \"desktop.work.ray\"
    Copy IPv6 address on work  => copy \"fd00:2::2\"
Devices on work  (disabled)
(green) server — server.work.ray — Connected >
    Direct link, 4 ms round trip  (disabled)
    Copy name  => copy \"server.work.ray\"
    Copy IPv6 address  => copy \"fd00:2::5\"
----
Add a device…  => open AddDevice
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.5.21  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — connected
switch: Nestwork / Connected [on]
",
    );
}

// -- devices ----------------------------------------------------------------

#[test]
fn device_states_link_lines_and_dots() {
    let h = [(1, "home")];
    let mut relay = machine(5, Some("relayed"), &h, Online::Online);
    relay.conn = Some(Conn::Relay);
    relay.rtt_ms = Some(123.4);
    let mut tor = machine(6, Some("onion"), &h, Online::Online);
    tor.conn = Some(Conn::Tor);
    tor.rtt_ms = None;
    let mut unknown_link = machine(7, Some("plain"), &h, Online::Online);
    unknown_link.conn = None;
    unknown_link.rtt_ms = Some(0.4);
    let mut o = home();
    o.machines.extend([relay, tor, unknown_link]);
    o.machines.sort_by(|a, b| a.name().cmp(b.name()));
    let m = MenuModel::build(&reachable(o));
    // Every device of the network is in "All devices (6)".
    let all = m.find("net/0/all").expect("all devices");
    assert_eq!(all.label, "All devices (6)");
    let rows: Vec<(String, Option<Dot>, String)> = device_rows(all)
        .into_iter()
        .map(|r| (r.label.clone(), r.icon, r.children[0].label.clone()))
        .collect();
    let want = [
        (
            "desktop — desktop.home.ray — Connected",
            Dot::Green,
            "Direct link, 4 ms round trip",
        ),
        (
            "laptop — laptop.home.ray — Not checked",
            Dot::Ring,
            "No live link",
        ),
        (
            "nas — nas.home.ray — Not connected",
            Dot::Grey,
            "No live link",
        ),
        (
            "onion — onion.home.ray — Connected",
            Dot::Green,
            "Link over Tor",
        ),
        (
            "plain — plain.home.ray — Connected",
            Dot::Green,
            "Link type unknown, <1 ms round trip",
        ),
        (
            "relayed — relayed.home.ray — Connected",
            Dot::Green,
            "Relayed link, 123 ms round trip",
        ),
    ];
    let want: Vec<(String, Option<Dot>, String)> = want
        .iter()
        .map(|(l, d, k)| ((*l).to_owned(), Some(*d), (*k).to_owned()))
        .collect();
    assert_eq!(rows, want);
    // The link line is text only.
    for r in device_rows(all) {
        assert!(!r.children[0].enabled);
        assert_eq!(r.children[0].action, None);
    }
}

#[test]
fn top_rows_are_connected_first_then_by_name_and_all_devices_lists_every_one() {
    let h = [(1, "home")];
    let o = overview(
        vec![net(1, "home", "member")],
        vec![
            machine(2, Some("alpha"), &h, Online::Offline),
            machine(3, Some("bravo"), &h, Online::Unknown),
            machine(4, Some("charlie"), &h, Online::Online),
            machine(5, Some("delta"), &h, Online::Offline),
            machine(6, Some("echo"), &h, Online::Online),
        ],
    );
    let m = MenuModel::build(&reachable(o));
    let top: Vec<&str> = (0..TOP_DEVICE_ROWS)
        .map(|k| m.find(&format!("net/0/dev/{k}")).unwrap().label.as_str())
        .collect();
    assert_eq!(
        top,
        [
            "charlie — charlie.home.ray — Connected",
            "echo — echo.home.ray — Connected",
            "alpha — alpha.home.ray — Not connected",
        ]
    );
    assert!(m.find("net/0/dev/3").is_none());
    let all = m.find("net/0/all").unwrap();
    assert_eq!(all.label, "All devices (5)");
    assert!(all.enabled);
    let names: Vec<&str> = device_rows(all)
        .into_iter()
        .map(|r| r.label.split(' ').next().unwrap())
        .collect();
    assert_eq!(names, ["alpha", "bravo", "charlie", "delta", "echo"]);
    // Last in the submenu: a separator, then "Open Nestwork…".
    let n = all.children.len();
    assert_eq!(all.children[n - 2].kind, RowKind::Separator);
    let open = &all.children[n - 1];
    assert_eq!(
        (
            open.id.as_str(),
            open.label.as_str(),
            open.enabled,
            open.action.clone()
        ),
        (
            "net/0/all/open",
            "Open Nestwork…",
            true,
            Some(Action::Open(OpenKind::Main))
        )
    );
    // Each one has its own submenu with the copy rows.
    assert_eq!(
        m.find("net/0/all/1/name/0").unwrap().action,
        Some(Action::Copy("bravo.home.ray".into()))
    );

    // Three or fewer: no "All devices" row.
    let m = MenuModel::build(&reachable(home()));
    assert!(m.find("net/0/all").is_none());
    assert!(m.find("net/0/dev/2").is_some());
}

#[test]
fn an_answered_ping_counts_as_connected_and_moves_the_device_up() {
    let h = [(1, "home")];
    let o = overview(
        vec![net(1, "home", "member")],
        vec![
            machine(2, Some("alpha"), &h, Online::Offline),
            machine(3, Some("bravo"), &h, Online::Offline),
            machine(4, Some("charlie"), &h, Online::Offline),
            machine(5, Some("zulu"), &h, Online::Unknown),
        ],
    );
    let mut i = reachable(o);
    let zulu = id(5);
    let first = |i: &MenuInput| {
        let m = MenuModel::build(i);
        let r = m.find("net/0/dev/0").unwrap().clone();
        (r.label, r.icon, r.children[0].label.clone())
    };

    i.idle_checks.insert(zulu.clone(), IdleCheck::Running);
    let m = MenuModel::build(&i);
    let z = &m.find("net/0/all").unwrap().children[3];
    assert_eq!(z.label, "zulu — zulu.home.ray — Checking…");
    assert_eq!(z.icon, Some(Dot::Ring));
    assert_eq!(z.children[0].label, "No live link");

    i.idle_checks.insert(zulu.clone(), IdleCheck::Answered);
    assert_eq!(
        first(&i),
        (
            "zulu — zulu.home.ray — Connected".into(),
            Some(Dot::Green),
            "Answered a ping".into()
        )
    );

    i.idle_checks.insert(zulu.clone(), IdleCheck::NoAnswer);
    let m = MenuModel::build(&i);
    let z = &m.find("net/0/all").unwrap().children[3];
    assert_eq!(z.label, "zulu — zulu.home.ray — Not connected");
    assert_eq!(z.icon, Some(Dot::Grey));
    assert_eq!(z.children[0].label, "No answer to a ping");

    // A check never overrides what Rayfish itself says.
    let mut o = home();
    o.machines[0].state = Online::Offline; // desktop
    let mut i = reachable(o);
    i.idle_checks.insert(id(2), IdleCheck::Answered);
    i.idle_checks.insert(id(4), IdleCheck::Answered); // nas, offline
    let l = labels(&MenuModel::build(&i));
    assert!(
        l.contains(&"desktop — desktop.home.ray — Not connected".to_string()),
        "{l:?}"
    );
    assert!(
        l.contains(&"nas — nas.home.ray — Not connected".to_string()),
        "{l:?}"
    );
}

/// `n` devices `<prefix>000…` on network (`net`, `name`), ids from `base`.
fn many(n: u16, base: u16, prefix: &str, net: u16, name: &str) -> Vec<Machine> {
    (0..n)
        .map(|i| {
            let mut m = machine(
                (i % 250) as u8,
                Some(&format!("{prefix}{i:03}")),
                &[(net, name)],
                Online::Online,
            );
            m.endpoint_id = format!("{:064x}", base + i);
            m.short_id = m.endpoint_id[..10].to_string();
            m
        })
        .collect()
}

#[test]
fn idle_devices_are_the_listed_idle_ones() {
    let mut machines = many(105, 0, "d", 1, "home");
    machines[1].state = Online::Unknown;
    machines[2].state = Online::Offline;
    machines[27].state = Online::Unknown;
    machines[102].state = Online::Unknown; // past the 100 listed
    let ids = |o: &Overview| -> Vec<String> {
        idle_devices(o)
            .iter()
            .map(|m| m.endpoint_id.clone())
            .collect()
    };
    let o = overview(vec![net(1, "home", "member")], machines);
    assert_eq!(ids(&o), vec![format!("{:064x}", 1), format!("{:064x}", 27)]);
    assert_eq!(ids(&home()), vec![id(3)]);
    // Not on a network: nothing listed, nothing pinged.
    let mut alone = home();
    alone.networks.clear();
    assert!(idle_devices(&alone).is_empty());
}

#[test]
fn a_network_lists_up_to_100_devices_and_says_how_many_more() {
    let o = overview(
        vec![net(1, "home", "member")],
        many(200, 0, "dev", 1, "home"),
    );
    let m = MenuModel::build(&reachable(o));
    let top = m
        .rows
        .iter()
        .filter(|r| r.id.starts_with("net/0/dev/"))
        .count();
    assert_eq!(top, TOP_DEVICE_ROWS);
    let all = m.find("net/0/all").unwrap();
    assert_eq!(all.label, format!("All devices ({MAX_GROUP_DEVICES})"));
    assert_eq!(device_rows(all).len(), MAX_GROUP_DEVICES);
    let more = m.find("net/0/more").expect("more row");
    assert_eq!(more.label, "100 more devices — run `nestwork peers`");
    assert!(!more.enabled);
    assert!(m.find("more").is_none(), "the engine sent the whole list");
    // The first 100 by name.
    let l = labels(&m);
    assert!(l.contains(&"dev000 — dev000.home.ray — Connected".to_string()));
    assert!(l.contains(&"dev099 — dev099.home.ray — Connected".to_string()));
    assert!(!l.iter().any(|x| x.starts_with("dev100")));
}

#[test]
fn all_devices_counts_exactly_what_its_network_lists() {
    // 30 on home, 40 on work (one of them also on home: listed under its
    // first network only).
    let mut machines = many(30, 0, "h", 1, "home");
    machines.extend(many(40, 100, "w", 2, "work"));
    machines[69].networks.push(MachineNetwork {
        name: "home".into(),
        ipv6: ip(1, 99),
        is_coordinator: false,
        hostname: Some("w039".into()),
    });
    let o = overview(
        vec![net(1, "home", "member"), net(2, "work", "member")],
        machines,
    );
    let m = MenuModel::build(&reachable(o));
    for (n, want) in [(0, 30), (1, 40)] {
        let all = m.find(&format!("net/{n}/all")).unwrap();
        assert_eq!(all.label, format!("All devices ({want})"));
        assert_eq!(device_rows(all).len(), want);
        assert_eq!(
            all.children.len(),
            want + 2,
            "plus separator and Open Nestwork…"
        );
        assert!(m.find(&format!("net/{n}/more")).is_none());
    }
    let work: Vec<&str> = m
        .find("net/1/all")
        .unwrap()
        .children
        .iter()
        .map(|r| r.label.as_str())
        .collect();
    assert!(
        work.contains(&"w039 — w039.work.ray — Connected"),
        "{work:?}"
    );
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
    // None is a valid Rayfish label: no Magic DNS name in any label.
    let l = labels(&m);
    assert!(l.contains(&"evil?gnp.exe — Connected".to_string()), "{l:?}");
    assert!(l.contains(&"zero?width — Connected".to_string()), "{l:?}");
    assert!(l.contains(&"two?lines — Connected".to_string()), "{l:?}");
    assert!(l.contains(&"party 🎉 — Connected".to_string()), "{l:?}");
    assert!(l.contains(&"R&D — Connected".to_string()), "{l:?}");
    assert!(
        l.contains(&format!("{}… — Connected", "x".repeat(63))),
        "{l:?}"
    );
    assert!(
        l.contains(&"This Mac: me??x — fd00:1::1".to_string()),
        "{l:?}"
    );
    assert!(!l.iter().any(|x| x.contains(".ray")), "{l:?}");
    // No "Copy name" either, only the address.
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
    assert!(labels(&m).contains(&"desktop — Connected".to_string()));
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
        l.contains(&"desktop (0202020202) — desktop.home.ray — Connected".to_string()),
        "{l:?}"
    );
    // "Desktop" is not a valid Rayfish label (upper case): no DNS name.
    assert!(
        l.contains(&"Desktop (0303030303) — Not connected".to_string()),
        "{l:?}"
    );
    assert!(
        l.contains(&"nas — nas.home.ray — Connected".to_string()),
        "{l:?}"
    );
}

#[test]
fn machine_without_hostname_shows_short_id_and_copies_address_only() {
    let o = overview(
        vec![net(1, "home", "member")],
        vec![machine(2, None, &[(1, "home")], Online::Online)],
    );
    let m = MenuModel::build(&reachable(o));
    let dev = m.find("net/0/dev/0").unwrap();
    assert_eq!(dev.label, "0202020202 — Connected");
    assert_eq!(dev.children.len(), 2);
    assert_eq!(dev.children[0].label, "Direct link, 4 ms round trip");
    assert_eq!(
        dev.children[1].action,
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
        got.contains(
            "Other devices  (disabled)\n(green) ghost — Connected >\n    Direct link, 4 ms round trip  (disabled)\n"
        ),
        "{got}"
    );
}

// -- Magic DNS names ----------------------------------------------------------

#[test]
fn dns_names_follow_each_networks_own_roster_name() {
    // Rayfish named the peer `box` on home and `box-1` on work (a clash).
    let mut peer = machine(2, Some("box"), &[(1, "home"), (2, "work")], Online::Online);
    peer.networks[1].hostname = Some("box-1".into());
    let mut o = overview(
        vec![net(1, "home", "member"), net(2, "work", "member")],
        vec![peer],
    );
    // This Mac has no name on work yet: no `mbp.work.ray` (it would not
    // resolve), only the address.
    o.networks[1].my_hostname = None;
    let m = MenuModel::build(&reachable(o));
    assert_eq!(m.find("this-mac").unwrap().label, "This Mac: mbp.home.ray");
    assert_eq!(
        copies(&m),
        [
            "mbp.home.ray",
            "fd00:1::1",
            "fd00:2::1",
            "box.home.ray",
            "fd00:1::2",
            "box-1.work.ray",
            "fd00:2::2",
        ]
    );
    assert_eq!(
        m.find("net/0/dev/0").unwrap().label,
        "box — box.home.ray — Connected"
    );
}

#[test]
fn a_name_two_machines_share_on_one_network_is_never_shown() {
    let h = [(1, "home")];
    let mut o = overview(
        vec![net(1, "home", "member")],
        vec![
            machine(2, Some("twin"), &h, Online::Online),
            machine(3, Some("twin"), &h, Online::Online),
            // Same name as this Mac.
            machine(4, Some("mbp"), &h, Online::Online),
        ],
    );
    o.machines.sort_by(|a, b| a.name().cmp(b.name()));
    let m = MenuModel::build(&reachable(o));
    let l = labels(&m);
    assert!(!l.iter().any(|x| x.contains(".ray")), "{l:?}");
    assert!(
        l.contains(&"This Mac: mbp — fd00:1::1".to_string()),
        "{l:?}"
    );
    for c in copies(&m) {
        assert!(c.parse::<Ipv6Addr>().is_ok(), "copied {c:?}");
    }
}

#[test]
fn this_mac_falls_back_when_its_name_is_not_a_dns_name() {
    let mut o = home();
    o.networks[0].my_hostname = Some("My Mac".into());
    let m = MenuModel::build(&reachable(o));
    assert_eq!(
        m.find("this-mac").unwrap().label,
        "This Mac: My Mac — fd00:1::1"
    );
    let mut o = home();
    o.networks[0].my_hostname = None;
    let m = MenuModel::build(&reachable(o));
    assert_eq!(
        m.find("this-mac").unwrap().label,
        "This Mac: aaaaaaaaaa — fd00:1::1"
    );
}

// -- small parts ------------------------------------------------------------

#[test]
fn rtt_text_shows_only_real_times() {
    assert_eq!(rtt_text(0.0).as_deref(), Some("<1 ms"));
    assert_eq!(rtt_text(0.4).as_deref(), Some("<1 ms"));
    assert_eq!(rtt_text(12.5).as_deref(), Some("13 ms"));
    assert_eq!(rtt_text(600_000.0).as_deref(), Some("600000 ms"));
    for bad in [f64::NAN, f64::INFINITY, -1.0, 600_001.0] {
        assert_eq!(rtt_text(bad), None, "{bad}");
    }
}

#[test]
fn dot_images_are_round_and_transparent_outside() {
    let px = DOT_IMAGE_PX as usize;
    let at = |img: &[u8], x: usize, y: usize| {
        let i = (y * px + x) * 4;
        [img[i], img[i + 1], img[i + 2], img[i + 3]]
    };
    for dot in [Dot::Green, Dot::Grey, Dot::Ring] {
        let img = dot_rgba(dot);
        assert_eq!(img.len(), px * px * 4);
        assert_eq!(at(&img, 0, 0)[3], 0, "{dot:?} corner");
        assert_eq!(at(&img, px - 1, px - 1)[3], 0, "{dot:?} corner");
        // On the circle's edge band.
        assert_eq!(at(&img, px / 2, px / 2 - 7)[3], 255, "{dot:?} edge");
    }
    assert_eq!(
        at(&dot_rgba(Dot::Green), px / 2, px / 2),
        [0x34, 0xc7, 0x59, 255]
    );
    assert_eq!(
        at(&dot_rgba(Dot::Grey), px / 2, px / 2),
        [0x8e, 0x8e, 0x93, 255]
    );
    // A ring is empty in the middle.
    assert_eq!(at(&dot_rgba(Dot::Ring), px / 2, px / 2)[3], 0);
}

// -- idle checks ------------------------------------------------------------

#[test]
fn idle_checks_ping_each_device_at_most_once_a_minute() {
    let t0 = Instant::now();
    let ids = vec![id(2), id(3), id(2)];
    let mut c = IdleChecks::new();
    assert_eq!(c.due_ids(&ids, t0), vec![id(2), id(3)], "once each");
    assert_eq!(
        c.view(t0),
        HashMap::from([(id(2), IdleCheck::Running), (id(3), IdleCheck::Running)])
    );
    // The menu opens again: nothing new to ping.
    assert!(c.due_ids(&ids, t0 + Duration::from_secs(10)).is_empty());
    assert!(
        c.due_ids(&ids, t0 + IDLE_CHECK_EVERY - Duration::from_millis(1))
            .is_empty()
    );

    c.record_id(&id(2), true, t0 + Duration::from_secs(1));
    c.record_id(&id(3), false, t0 + Duration::from_secs(8));
    c.record_id(&id(9), true, t0); // never started: ignored
    let now = t0 + Duration::from_secs(9);
    assert_eq!(
        c.view(now),
        HashMap::from([(id(2), IdleCheck::Answered), (id(3), IdleCheck::NoAnswer)])
    );

    // After a minute: pinged again; the old answer counts until it expires.
    let again = t0 + IDLE_CHECK_EVERY;
    assert_eq!(c.due_ids(&ids, again), vec![id(2), id(3)]);
    assert_eq!(c.view(again).get(&id(2)), Some(&IdleCheck::Answered));
    // id(2)'s answer (at t0+1s) expired; its new ping runs.
    let later = t0 + Duration::from_secs(1) + IDLE_CHECK_VALID_FOR;
    assert_eq!(c.view(later).get(&id(2)), Some(&IdleCheck::Running));
    assert_eq!(c.view(later).get(&id(3)), Some(&IdleCheck::NoAnswer));
}

#[test]
fn idle_check_results_expire_and_a_lost_ping_stops_running() {
    let t0 = Instant::now();
    let mut c = IdleChecks::new();
    c.due_ids(&[id(2), id(3)], t0);
    c.record_id(&id(2), true, t0 + Duration::from_secs(2));
    // id(3)'s ping never reports.
    let limit = t0 + IDLE_CHECK_TIMEOUT + IDLE_CHECK_GRACE;
    assert_eq!(
        c.view(limit - Duration::from_millis(1)).get(&id(3)),
        Some(&IdleCheck::Running)
    );
    assert_eq!(c.view(limit).get(&id(3)), None, "not running forever");
    let expiry = t0 + Duration::from_secs(2) + IDLE_CHECK_VALID_FOR;
    assert_eq!(
        c.view(expiry - Duration::from_millis(1)).get(&id(2)),
        Some(&IdleCheck::Answered)
    );
    assert_eq!(c.view(expiry), HashMap::new(), "Not checked again");
}

#[test]
fn at_most_four_pings_run_at_once_and_the_rest_wait_their_turn() {
    let t0 = Instant::now();
    let ids: Vec<String> = (2..9u8).map(id).collect(); // 7 devices
    let mut c = IdleChecks::new();
    let first = c.due_ids(&ids, t0);
    assert_eq!(first, ids[..MAX_RUNNING_CHECKS].to_vec());
    // Waiting ones show "Checking…" too.
    let v = c.view(t0);
    assert_eq!(v.len(), 7);
    assert!(v.values().all(|s| *s == IdleCheck::Running));
    // Opening the menu again starts nothing more: the slots are taken.
    assert!(c.due_ids(&ids, t0 + Duration::from_secs(1)).is_empty());

    // Each ended ping hands its slot to the next in line, oldest first.
    let t1 = t0 + Duration::from_secs(2);
    assert_eq!(c.record_id(&ids[0], true, t1), vec![ids[4].clone()]);
    assert_eq!(c.record_id(&ids[1], false, t1), vec![ids[5].clone()]);
    assert_eq!(c.record_id(&ids[2], false, t1), vec![ids[6].clone()]);
    assert!(c.record_id(&ids[3], true, t1).is_empty(), "line is empty");
    // A second report for the same ping changes nothing.
    assert!(c.record_id(&ids[3], false, t1).is_empty());
    assert_eq!(c.view(t1).get(&ids[3]), Some(&IdleCheck::Answered));
}

#[test]
fn a_lost_ping_frees_its_slot_after_the_time_limit_and_grace() {
    let t0 = Instant::now();
    let ids: Vec<String> = (2..8u8).map(id).collect(); // 6 devices
    let mut c = IdleChecks::new();
    assert_eq!(c.due_ids(&ids, t0).len(), MAX_RUNNING_CHECKS);
    // None of the four ever reports.
    let before = t0 + IDLE_CHECK_TIMEOUT + IDLE_CHECK_GRACE - Duration::from_millis(1);
    assert!(c.record_id(&id(99), true, before).is_empty());
    let after = t0 + IDLE_CHECK_TIMEOUT + IDLE_CHECK_GRACE;
    assert_eq!(
        c.record_id(&id(99), true, after),
        vec![ids[4].clone(), ids[5].clone()]
    );
}

#[test]
fn due_and_record_return_the_machines_to_ping() {
    let t0 = Instant::now();
    let mut machines = many(6, 0, "d", 1, "home");
    for m in &mut machines {
        m.state = Online::Unknown;
    }
    let o = overview(vec![net(1, "home", "member")], machines);
    let names = |ms: &[Machine]| -> Vec<String> { ms.iter().map(|m| m.display_name()).collect() };
    let mut c = IdleChecks::new();
    assert_eq!(names(&c.due(&o, t0)), ["d000", "d001", "d002", "d003"]);
    // The newest reading: d004 left the list, d005 is still idle.
    let mut newer = o.clone();
    newer.machines.retain(|m| m.display_name() != "d004");
    let next = c.record(&o.machines[0].endpoint_id, true, Some(&newer), t0);
    assert_eq!(
        names(&next),
        ["d005"],
        "d004 is dropped, its turn passes on"
    );
    assert_eq!(c.view(t0).get(&o.machines[4].endpoint_id), None);
    // Rayfish now reports d005 online: not pinged either.
    let mut c = IdleChecks::new();
    c.due(&o, t0);
    let mut online = o.clone();
    online.machines[4].state = Online::Online;
    online.machines[5].state = Online::Online;
    assert!(
        c.record(&o.machines[0].endpoint_id, true, Some(&online), t0)
            .is_empty()
    );
    // No reading at all: nothing to ping.
    let mut c = IdleChecks::new();
    c.due(&o, t0);
    assert!(
        c.record(&o.machines[0].endpoint_id, true, None, t0)
            .is_empty()
    );
}

#[test]
fn a_ping_counts_as_answered_only_with_a_reply() {
    let report = |probes: Vec<Option<f64>>| PingReport {
        peer_name: "desktop".into(),
        network: "home".into(),
        conn: Conn::Direct,
        probes,
    };
    assert!(!idle_check_replied(None), "error or time limit");
    assert!(!idle_check_replied(Some(&report(vec![]))));
    assert!(!idle_check_replied(Some(&report(vec![None]))));
    assert!(idle_check_replied(Some(&report(vec![Some(3.0)]))));
    assert!(idle_check_replied(Some(&report(vec![None, Some(3.0)]))));
}

// -- switch -----------------------------------------------------------------

#[test]
fn switch_row_says_what_rayfish_reports_and_matches_the_fallback_row() {
    let check = |i: &MenuInput, line: &str, on: bool, enabled: bool| {
        let m = MenuModel::build(i);
        assert_eq!(
            m.switch,
            SwitchRow {
                title: "Nestwork".into(),
                line: line.into(),
                on,
                enabled,
                accessibility_label: "Nestwork connection".into(),
            }
        );
        assert_eq!(m.switch.item_title(), format!("Nestwork — {line}"));
        // The fallback check row carries the same facts.
        let r = m.find(SWITCH_ROW_ID).unwrap();
        assert_eq!(r.label, format!("Nestwork — {line}"));
        assert_eq!(r.kind, RowKind::Check(on));
        assert_eq!(r.enabled, enabled);
        assert_eq!(r.action, Some(Action::SetConnected(!on)));
    };
    check(&reachable(home()), "Connected", true, true);
    let mut standby = home();
    standby.active = false;
    check(&reachable(standby), "Disconnected", false, true);

    let mut i = reachable(home());
    i.pending_connected = Some(false);
    check(&i, "Disconnecting…", false, false);
    i.pending_connected = Some(true);
    check(&i, "Connecting…", true, false);
    let mut i = reachable(home());
    i.toggle_busy = true;
    check(&i, "Connected", true, false);

    check(&input(EngineState::Unknown), "Starting…", false, false);
    // No daemon: no mesh traffic.
    let mut i = input(EngineState::Reachable(view(None)));
    i.setup = Setup::NotInstalled;
    check(&i, "Disconnected", false, false);
    i.setup = Setup::NotRunning;
    check(&i, "Disconnected", false, false);
    // Rayfish may run but could not be read: no claim either way.
    i.setup = Setup::Problem("Rayfish does not answer: timed out".into());
    check(&i, "Status unknown", false, false);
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
        got.starts_with(
            "[ ] Nestwork — Disconnecting…  (disabled)  => up\n----\nThis Mac: mbp.home.ray >\n"
        ),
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
[x] Nestwork — Connecting…  (disabled)  => down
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
[ ] Nestwork — Disconnected  (disabled)  => up
Rayfish's service is not owned by root; Nestwork will not start it  (disabled)
Update Rayfish…  => open UpdateRayfish
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish service not safe to start
switch: Nestwork / Disconnected [off] (disabled)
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
[x] Nestwork — Connected  => down
The Rayfish socket is not owned by root; Nestwork sends it no changes  (disabled)
----
This Mac: mbp.home.ray >
"
        ),
        "{got}"
    );
    assert!(
        got.ends_with(
            "tooltip: Nestwork — Rayfish needs attention\n\
             switch: Nestwork / Connected [on]\n"
        ),
        "{got}"
    );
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

// -- Windows (X-WA1) ----------------------------------------------------------

/// `i` as the Windows app builds it: the platform, and no local facts (the
/// app has no Rayfish service probes on Windows yet, X-WA2).
fn on_windows(mut i: MenuInput) -> MenuInput {
    i.platform = Platform::Windows;
    i.setup = Setup::detect(i.engine.overview(), &LocalFacts::default(), false);
    i
}

#[test]
fn platform_names_this_computer() {
    assert_eq!(Platform::Mac.this_device(), "This Mac");
    assert_eq!(Platform::Windows.this_device(), "This PC");
    let want = if cfg!(windows) {
        Platform::Windows
    } else {
        Platform::Mac
    };
    assert_eq!(Platform::current(), want);
}

/// The window texts that name this computer take the platform as input,
/// so both are tested on every OS.
#[test]
fn window_texts_name_this_computer() {
    use super::approvals::ray_list;
    use super::invite::{NetworkChoice, not_coordinator_message, pick_network};
    let lab = NetworkChoice {
        name: "lab".into(),
        coordinator: false,
        coordinators: Vec::new(),
        note: None,
    };
    for (platform, this) in [(Platform::Mac, "Mac"), (Platform::Windows, "PC")] {
        // The Add page's note on a network this computer only belongs to.
        let choices = super::invite::network_choices(&home(), platform);
        assert!(choices.iter().any(|c| !c.coordinator), "{choices:?}");
        for c in &choices {
            assert_eq!(c.note.is_some(), !c.coordinator, "{c:?}");
            if let Some(note) = &c.note {
                assert!(note.starts_with(&format!("This {this} is not")), "{note}");
            }
        }
        assert_eq!(
            not_coordinator_message(&lab, platform),
            format!("This {this} is not a coordinator of “lab”; ask a coordinator for an invite.")
        );
        assert_eq!(
            pick_network(std::slice::from_ref(&lab), "gone", platform).unwrap_err(),
            format!("That network is not active on this {this} (any more).")
        );
        assert_eq!(
            ray_list(Vec::new(), 0, platform).message.unwrap(),
            format!("This {this} coordinates no network, so no join requests come here.")
        );
    }
}

#[test]
fn golden_windows_connected_says_this_pc() {
    let mut o = home();
    o.machines[0].conn = Some(Conn::Direct);
    let i = on_windows(reachable(o));
    assert_eq!(i.setup, Setup::Ready);
    let got = text(&i);
    assert!(
        got.starts_with(
            "\
[x] Nestwork — Connected  => down
----
This PC: mbp.home.ray >
    Copy name  => copy \"mbp.home.ray\"
    Copy IPv6 address  => copy \"fd00:1::1\"
----
"
        ),
        "{got}"
    );
    assert!(
        !got.contains("This Mac") && !got.contains("this Mac"),
        "{got}"
    );
    // The same model as macOS apart from the name, main window included
    // (X-WA4).
    let mac = text(&reachable({
        let mut o = home();
        o.machines[0].conn = Some(Conn::Direct);
        o
    }));
    assert_eq!(got.replace("This PC", "This Mac"), mac);
    assert!(
        got.ends_with(
            "\
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0 · Rayfish 0.5.21  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — connected
switch: Nestwork / Connected [on]
"
        ),
        "{got}"
    );
}

#[test]
fn golden_windows_this_pc_without_a_dns_name() {
    let mut o = home();
    o.networks[0].my_hostname = Some("My PC".into());
    let m = MenuModel::build(&on_windows(reachable(o)));
    assert_eq!(
        m.find("this-mac").unwrap().label,
        "This PC: My PC — fd00:1::1"
    );
}

#[test]
fn golden_windows_standby_says_this_pc() {
    let mut o = home();
    o.active = false;
    let i = on_windows(reachable(o));
    assert_eq!(i.setup, Setup::Standby);
    let got = text(&i);
    assert!(
        got.starts_with(
            "\
[ ] Nestwork — Disconnected  => up
Standby: mesh traffic off; peers still see this PC  (disabled)
----
This PC: mbp.home.ray >
"
        ),
        "{got}"
    );
    assert!(
        got.ends_with(
            "tooltip: Nestwork — standby (mesh traffic off; peers still see this PC)\n\
             switch: Nestwork / Disconnected [off]\n"
        ),
        "{got}"
    );
}

/// No daemon answers: Windows cannot tell "not installed" from "stopped"
/// or a hung service (no service facts), says only what it saw, and points
/// at the installer instead of a setup window.
#[test]
fn golden_windows_rayfish_not_answering_points_at_the_installer() {
    let mut v = view(None);
    v.ray_error = Some("Rayfish daemon is not running".into());
    let i = on_windows(input(EngineState::Reachable(v)));
    assert_eq!(i.setup, Setup::NotInstalled);
    golden(
        &i,
        "\
[ ] Nestwork — Disconnected  (disabled)  => up
Rayfish does not answer  (disabled)
To install, update or start Rayfish, run the Nestwork installer again with -WithRayfish  (disabled)
----
Open Nestwork…  => open Main
[ ] Open at login  (disabled)  => open at login true
Nestwork 0.1.0  (disabled)
Quit Nestwork  => quit
tooltip: Nestwork — Rayfish not answering
switch: Nestwork / Disconnected [off] (disabled)
",
    );
    // A stopped service (never detected on Windows today) reads the same.
    for setup in [Setup::NotRunning, Setup::UnsafeService] {
        let mut j = i.clone();
        j.setup = setup;
        assert_eq!(text(&j), text(&i));
    }
}

#[test]
fn golden_windows_older_rayfish_points_at_the_installer() {
    let mut o = overview(vec![net(1, "home", "member")], vec![]);
    o.daemon_version = "0.5.19".into();
    let i = on_windows(reachable(o));
    let got = text(&i);
    assert!(
        got.starts_with(
            "\
[x] Nestwork — Connected  => down
Rayfish 0.5.19 is older than this Nestwork supports (0.5.21)  (disabled)
To install, update or start Rayfish, run the Nestwork installer again with -WithRayfish  (disabled)
----
This PC: mbp.home.ray >
"
        ),
        "{got}"
    );
}

/// Every model state on Windows: no row opens a setup step or Rayfish.app
/// (both macOS only until X-WA2); Join, Add a device, Approvals, Restart
/// engine and the main window (X-WA4) stay.
#[test]
fn windows_menu_offers_no_setup_window_or_rayfish_app() {
    fn opens(rows: &[Row], out: &mut Vec<OpenKind>) {
        for r in rows {
            if let Some(Action::Open(k)) = &r.action {
                out.push(*k);
            }
            opens(&r.children, out);
        }
    }
    let mut older = home();
    older.daemon_version = "0.5.19".into();
    let mut coordinator = home();
    coordinator.networks[0].role = "coordinator".into();
    coordinator.networks[0].pending_requests = 1;
    let mut cases = vec![
        on_windows(reachable(home())),
        on_windows(reachable(older)),
        on_windows(reachable(coordinator.clone())),
        on_windows(reachable(overview(vec![], vec![]))),
        on_windows(input(EngineState::Unreachable {
            fallback: Ok(coordinator),
        })),
        on_windows(input(EngineState::Unreachable {
            fallback: Err("Rayfish daemon is not running".into()),
        })),
    ];
    for setup in [
        Setup::NotInstalled,
        Setup::NotRunning,
        Setup::UnsafeService,
        Setup::AppMode,
        Setup::Problem("x".into()),
    ] {
        let mut i = on_windows(reachable(home()));
        i.setup = setup;
        cases.push(i);
    }
    let mut seen = Vec::new();
    for i in &cases {
        let mut kinds = Vec::new();
        opens(&MenuModel::build(i).rows, &mut kinds);
        for k in &kinds {
            assert!(
                matches!(
                    k,
                    OpenKind::JoinNetwork
                        | OpenKind::AddDevice
                        | OpenKind::Approvals
                        | OpenKind::RestartEngine
                        | OpenKind::Main
                ),
                "{k:?} offered on Windows:\n{}",
                text(i)
            );
        }
        seen.extend(kinds);
    }
    for k in [
        OpenKind::JoinNetwork,
        OpenKind::AddDevice,
        OpenKind::Approvals,
        OpenKind::RestartEngine,
        OpenKind::Main,
    ] {
        assert!(seen.contains(&k), "{k:?} never offered");
    }
}

/// The main window is offered on macOS and Windows (X-WA4): "Open
/// Nestwork…" in the footer and at the end of "All devices (N)", and "Add a
/// device…" opens its Add page (nest-app `windows.rs`).
#[test]
fn open_nestwork_is_offered_on_macos_and_windows() {
    let h = [(1, "home")];
    let mut o = home();
    o.machines.extend([
        machine(5, Some("five"), &h, Online::Online),
        machine(6, Some("six"), &h, Online::Online),
        machine(7, Some("seven"), &h, Online::Online),
    ]);
    o.machines.sort_by(|a, b| a.name().cmp(b.name()));
    assert!(Platform::Mac.has_main_window());
    assert!(Platform::Windows.has_main_window());

    for i in [reachable(o.clone()), on_windows(reachable(o.clone()))] {
        let m = MenuModel::build(&i);
        assert_eq!(m.action("open-main"), Some(&Action::Open(OpenKind::Main)));
        assert_eq!(m.find("open-main").unwrap().label, OPEN_MAIN_LABEL);
        assert_eq!(m.action("add"), Some(&Action::Open(OpenKind::AddDevice)));
        let all = m.find("net/0/all").expect("all devices");
        let last = all.children.last().unwrap();
        assert_eq!(last.action, Some(Action::Open(OpenKind::Main)));
        assert_eq!(last.label, OPEN_MAIN_LABEL);
        assert!(last.enabled);
    }
}

/// App mode (what Rayfish answered) gets a Windows line of its own: there
/// is no Rayfish app on Windows, so no "Open Rayfish" row either.
#[test]
fn windows_app_mode_has_no_open_rayfish_row() {
    let mut i = on_windows(reachable(home()));
    i.setup = Setup::AppMode;
    let got = text(&i);
    assert!(
        got.contains(&format!("{WINDOWS_APP_MODE}  (disabled)\n----\nThis PC")),
        "{got}"
    );
    assert!(!got.contains("Rayfish app"), "{got}");
    assert!(
        got.contains("tooltip: Nestwork — Rayfish in app mode\n"),
        "{got}"
    );
    assert!(!got.contains("Open Rayfish"), "{got}");
    assert!(!got.contains("-WithRayfish"), "{got}");
}

/// No WebView2 runtime: the tray still works (toggle, copy, restart, quit);
/// rows that open a window are disabled and one line says why.
#[test]
fn golden_windows_without_webview() {
    let mut o = home();
    o.networks[0].role = "coordinator".into();
    o.networks[0].pending_requests = 1;
    let mut i = on_windows(input(EngineState::Unreachable { fallback: Ok(o) }));
    i.webview_missing = true;
    let got = text(&i);
    assert!(
        got.contains(
            "\
----
1 waiting for approval…  (disabled)  => open Approvals
Add a device…  (disabled)  => open AddDevice
WebView2 runtime needed to open Nestwork's windows  (disabled)
----
"
        ),
        "{got}"
    );
    // The app only knows the pipe gave no answer (no engine or a hung one).
    assert!(
        got.contains("Nestwork engine does not answer  (disabled)\n"),
        "{got}"
    );
    assert!(
        got.contains("tooltip: Nestwork — connected; engine not answering\n"),
        "{got}"
    );
    assert!(!got.contains("not running"), "{got}");
    // Not a window: still enabled.
    assert!(got.contains("[x] Nestwork — Connected  => down\n"), "{got}");
    assert!(
        got.contains("Restart engine  => open RestartEngine\n"),
        "{got}"
    );
    // "Open Nestwork…" opens a window: disabled, in the footer and at the
    // end of "All devices (N)" alike.
    assert!(
        got.contains("----\nOpen Nestwork…  (disabled)  => open Main\n[ ] Open at login"),
        "{got}"
    );
    assert!(!got.contains("Open Nestwork…  => open Main"), "{got}");
    assert!(
        got.contains("Copy name  => copy \"mbp.home.ray\"\n"),
        "{got}"
    );
    assert!(got.contains("Quit Nestwork  => quit\n"), "{got}");

    // Not on a network: Join is disabled too.
    let mut j = on_windows(reachable(overview(vec![], vec![])));
    j.webview_missing = true;
    let m = MenuModel::build(&j);
    assert_eq!(m.action("add"), None);
    assert!(m.find("add").is_some_and(|r| !r.enabled));
    assert_eq!(m.find("webview").unwrap().label, WEBVIEW_MISSING);

    // Rayfish not answering, no network rows: the line is still there.
    let mut v = view(None);
    v.ray_error = Some("Rayfish daemon is not running".into());
    let mut k = on_windows(input(EngineState::Reachable(v)));
    k.webview_missing = true;
    assert!(MenuModel::build(&k).find("webview").is_some());

    // With a runtime: no such line.
    i.webview_missing = false;
    assert!(MenuModel::build(&i).find("webview").is_none());
}

fn files_waiting(n: u64) -> FilesReading {
    use nest_core::ray::transfer::{FilePeer, IncomingFile};
    FilesReading::Read(nest_core::ray::transfer::FileQueues {
        waiting: (0..n)
            .map(|id| IncomingFile {
                id,
                from: FilePeer {
                    id: "0123456789".into(),
                    key: None,
                    name: None,
                },
                name: "f".into(),
                size: 1,
                own_device: false,
                needs_ok: false,
            })
            .collect(),
        ..Default::default()
    })
}

/// F-1: files waiting for this computer get one row that opens the
/// window on its Files page; none when nothing waits or nothing was read.
#[test]
fn files_waiting_row_opens_the_files_page() {
    let mut i = reachable(home());
    assert!(MenuModel::build(&i).find("files").is_none());
    i.files = FilesReading::Failed("down".into());
    assert!(MenuModel::build(&i).find("files").is_none());
    i.files = files_waiting(0);
    assert!(MenuModel::build(&i).find("files").is_none());

    i.files = files_waiting(1);
    let m = MenuModel::build(&i);
    let row = m.find("files").unwrap();
    assert_eq!(row.label, "1 file waiting…");
    assert_eq!(m.action("files"), Some(&Action::Open(OpenKind::Files)));
    let got = m.render_text();
    assert!(
        got.contains("1 file waiting…  => open Files\nAdd a device…  => open AddDevice\n"),
        "{got}"
    );

    i.files = files_waiting(3);
    assert_eq!(
        MenuModel::build(&i).find("files").unwrap().label,
        "3 files waiting…"
    );

    // Windows without a webview: the row is there but cannot open.
    let mut w = on_windows(i.clone());
    w.webview_missing = true;
    let m = MenuModel::build(&w);
    assert!(!m.find("files").unwrap().enabled);
    assert_eq!(m.action("files"), None);
}

/// F-2: the newest file saved into Downloads in the last hour gets a row
/// that opens the Files page; none when it is older or nothing arrived.
#[test]
fn received_row_shows_the_newest_fresh_file() {
    use nest_core::ray::receive::{ReceiveView, ReceivedFile};
    let mut i = reachable(home());
    assert!(MenuModel::build(&i).find("received").is_none());
    let file = |name: &str, fresh: bool| ReceivedFile {
        name: name.into(),
        fresh,
        ..ReceivedFile::default()
    };
    let with = |recent: Vec<ReceivedFile>| {
        let EngineState::Reachable(mut v) = reachable(home()).engine else {
            unreachable!()
        };
        v.receive = Some(Box::new(ReceiveView {
            recent,
            ..ReceiveView::default()
        }));
        EngineState::Reachable(v)
    };
    i.engine = with(vec![file("old.pdf", false)]);
    assert!(MenuModel::build(&i).find("received").is_none());
    i.engine = with(vec![
        file(&format!("{}.pdf", "x".repeat(60)), true),
        file("a.pdf", true),
    ]);
    let m = MenuModel::build(&i);
    let row = m.find("received").unwrap();
    assert_eq!(row.label, format!("Received {}…", "x".repeat(40)));
    assert_eq!(m.action("received"), Some(&Action::Open(OpenKind::Files)));
}

#[test]
fn file_lists_are_read_only_with_a_rayfish_status_reading() {
    assert_eq!(
        EngineState::Unknown.files_not_read(),
        Some(FilesReading::NotRead)
    );
    let no_status = Some(FilesReading::Failed(FILES_NO_STATUS.into()));
    assert_eq!(
        EngineState::Reachable(view(None)).files_not_read(),
        no_status
    );
    assert_eq!(
        EngineState::Unreachable {
            fallback: Err("Rayfish is not running".into())
        }
        .files_not_read(),
        no_status
    );
    // The engine or the app's own reading: both read the lists.
    assert_eq!(
        EngineState::Reachable(view(Some(home()))).files_not_read(),
        None
    );
    assert_eq!(
        EngineState::Unreachable {
            fallback: Ok(home())
        }
        .files_not_read(),
        None
    );
}

/// F-3: offers the engine only queues for a free receive slot are no
/// question: the menu does not count them (approval on: it does).
#[test]
fn queued_offers_are_not_counted_as_waiting() {
    use nest_core::ray::receive::ReceiveView;
    let mut i = reachable(home());
    i.files = files_waiting(3);
    let EngineState::Reachable(v) = &mut i.engine else {
        unreachable!()
    };
    v.receive = Some(Box::new(ReceiveView {
        queued: vec![1, 2],
        ..ReceiveView::default()
    }));
    assert_eq!(
        MenuModel::build(&i).find("files").unwrap().label,
        "1 file waiting…"
    );
    if let EngineState::Reachable(v) = &mut i.engine
        && let Some(r) = v.receive.as_mut()
    {
        r.queued = vec![0, 1, 2];
    }
    assert!(MenuModel::build(&i).find("files").is_none(), "badge 0");
    if let EngineState::Reachable(v) = &mut i.engine
        && let Some(r) = v.receive.as_mut()
    {
        r.require_approval = true;
    }
    assert_eq!(
        MenuModel::build(&i).find("files").unwrap().label,
        "3 files waiting…"
    );
}
