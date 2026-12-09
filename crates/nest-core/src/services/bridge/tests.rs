use super::*;
use crate::ray::model::NetworkInfo;
use crate::ray::mutate::FirewallRule;
use crate::services::{Bind, HostOs, Ipv4Only, Reach, classify, ipv4_only_reach, reach};

const MESH: &str = "200:1234::1";
const MESH2: &str = "201:abcd::2";

fn ip6(s: &str) -> Ipv6Addr {
    s.parse().unwrap()
}

/// A service as a scan builds it from these listening addresses.
fn listening(port: u16, addrs: &[&str]) -> Service {
    let mut s = classify(
        addrs
            .iter()
            .map(|a| (SocketAddr::new(a.parse().unwrap(), port), None)),
    );
    assert_eq!(s.len(), 1);
    s.remove(0)
}

fn allow_all(index: usize, network: &str) -> FirewallRule {
    FirewallRule {
        index,
        direction: "in".into(),
        action: "allow".into(),
        protocol: "any".into(),
        port: "*".into(),
        peer: "any".into(),
        network: network.into(),
        suggested_by: None,
    }
}

fn fw(rules: Vec<FirewallRule>) -> FirewallList {
    FirewallList {
        default_inbound: "deny".into(),
        default_outbound: "allow".into(),
        reject: false,
        disabled: false,
        rules,
    }
}

fn overview(active: bool, nets: &[(&str, &str)]) -> Overview {
    Overview {
        endpoint_id: String::new(),
        short_id: String::new(),
        active,
        daemon_version: String::new(),
        networks: nets
            .iter()
            .map(|(name, ip)| NetworkInfo {
                name: (*name).into(),
                role: "member".into(),
                my_ipv6: ip6(ip),
                my_hostname: None,
                peers: 0,
                online: 0,
                incompatible: None,
                pending_requests: 0,
            })
            .collect(),
        pending_networks: Vec::new(),
        inactive_networks: Vec::new(),
        machines: Vec::new(),
    }
}

#[test]
fn setting_defaults_on_and_rejects_non_booleans() {
    assert_eq!(enabled_in_config(None), Ok(true));
    assert_eq!(enabled_in_config(Some("")), Ok(true));
    assert_eq!(
        enabled_in_config(Some("[ssh.users]\nx = \"bob\"\n")),
        Ok(true)
    );
    assert_eq!(enabled_in_config(Some("[services]\n")), Ok(true));
    assert_eq!(
        enabled_in_config(Some("[services]\nipv4_bridge = false\n")),
        Ok(false)
    );
    assert_eq!(
        enabled_in_config(Some("[services]\nipv4_bridge = true\nother = 1\n")),
        Ok(true)
    );
    // A typo in the value, the wrong shape, or a broken file: an error (the
    // engine then bridges nothing).
    assert!(enabled_in_config(Some("[services]\nipv4_bridge = \"off\"\n")).is_err());
    assert!(enabled_in_config(Some("services = 1\n")).is_err());
    assert!(enabled_in_config(Some("[services\n")).is_err());
    // The error never quotes the file (it may hold user names).
    let err = enabled_in_config(Some("[ssh.users]\nsecretname = \n")).unwrap_err();
    assert_eq!(err, "config.toml is not valid TOML (line 2)");
}

#[test]
fn mesh_addresses_are_200_slash_7_only() {
    for yes in ["200::1", "201:ffff::1", "2ff:1::", "3ff::1", MESH, MESH2] {
        assert!(is_mesh_addr(ip6(yes)), "{yes}");
    }
    for no in [
        "::",
        "::1",
        "fe80::1",
        "fd00::1:1",
        "2001:db8::1",
        "1ff::1",
        "400::1",
    ] {
        assert!(!is_mesh_addr(ip6(no)), "{no}");
    }
    let peer = |s: &str| SocketAddr::new(s.parse().unwrap(), 50000);
    assert!(is_mesh_peer(&peer("200:1::5")));
    assert!(!is_mesh_peer(&peer("::1")));
    assert!(!is_mesh_peer(&peer("192.168.1.5")));
    assert!(!is_mesh_peer(&peer("fe80::1")));
}

#[test]
fn listens_only_on_open_networks_mesh_addresses() {
    let o = overview(true, &[("home", MESH), ("work", MESH2)]);
    // Nothing open: nothing.
    assert!(open_mesh_addrs(&o, &fw(vec![])).is_empty());
    // `home` open: its address only.
    assert_eq!(
        open_mesh_addrs(&o, &fw(vec![allow_all(0, "home")])),
        vec![ip6(MESH)]
    );
    // Both open (an allow-all for every network).
    assert_eq!(
        open_mesh_addrs(&o, &fw(vec![allow_all(0, "any")])),
        vec![ip6(MESH), ip6(MESH2)]
    );
    // Firewall off, default allow: open.
    let mut off = fw(vec![]);
    off.disabled = true;
    assert_eq!(open_mesh_addrs(&o, &off).len(), 2);
    let mut allow = fw(vec![]);
    allow.default_inbound = "allow".into();
    assert_eq!(open_mesh_addrs(&o, &allow).len(), 2);
    // A deny-all before the open rule closes it.
    let mut deny = allow_all(0, "home");
    deny.action = "deny".into();
    assert!(open_mesh_addrs(&o, &fw(vec![deny, allow_all(1, "home")])).is_empty());
    // VPN on standby: nothing.
    let standby = overview(false, &[("home", MESH)]);
    assert!(open_mesh_addrs(&standby, &off).is_empty());
    // An address outside 200::/7 is never listened on, open or not.
    let odd = overview(true, &[("home", "fd00::1:1"), ("lan", "::")]);
    assert!(open_mesh_addrs(&odd, &off).is_empty());
    // One address shared by two networks: listed once.
    let same = overview(true, &[("home", MESH), ("work", MESH)]);
    assert_eq!(open_mesh_addrs(&same, &off), vec![ip6(MESH)]);
}

#[test]
fn plan_takes_rayfishs_candidates() {
    let mesh = [ip6(MESH)];
    let reserved = reserved_ports(22);
    let cases: [(u16, &[&str], bool); 12] = [
        (8000, &["0.0.0.0"], true),
        // Another IPv6 address does not cover the port...
        (8001, &["0.0.0.0", "::1", "fe80::1"], true),
        // ...`::` or the mesh address does.
        (8002, &["0.0.0.0", "::"], false),
        (8003, &["0.0.0.0", MESH], false),
        (8004, &["::"], false),
        // Loopback and specific addresses never.
        (8005, &["127.0.0.1"], false),
        (8006, &["127.0.0.1", "::1"], false),
        (8007, &["192.168.1.4"], false),
        // Port floor and Rayfish's SSH ports.
        (32767, &["0.0.0.0"], true),
        (32768, &["0.0.0.0"], false),
        (22, &["0.0.0.0"], false),
        (30022, &["0.0.0.0"], false),
    ];
    for (port, addrs, want) in cases {
        let s = listening(port, addrs);
        let p = plan(&[s], &mesh, &reserved, MAX_PORTS);
        assert_eq!(p.ports.contains(&port), want, "{port} {addrs:?}");
        assert!(p.too_many.is_empty());
    }
    // A wildcard bind without `0.0.0.0` (only `::`) is never one.
    let v6 = listening(9000, &["::"]);
    assert_eq!(v6.bind, Bind::Wildcard);
    assert!(plan(&[v6], &mesh, &reserved, MAX_PORTS).ports.is_empty());
    // Another configured mesh SSH port is skipped instead of 22.
    let ssh = listening(2222, &["0.0.0.0"]);
    let twenty_two = listening(22, &["0.0.0.0"]);
    let p = plan(&[ssh, twenty_two], &mesh, &reserved_ports(2222), MAX_PORTS);
    assert_eq!(p.ports, BTreeSet::from([22]));
}

#[test]
fn plan_caps_ports_lowest_first() {
    let services: Vec<Service> = (1000..1070)
        .rev()
        .map(|p| listening(p, &["0.0.0.0"]))
        .collect();
    let p = plan(&services, &[], &[], MAX_PORTS);
    assert_eq!(p.ports.len(), MAX_PORTS);
    assert_eq!(p.ports.first(), Some(&1000));
    assert_eq!(p.ports.last(), Some(&1063));
    assert_eq!(p.too_many, (1064..1070).collect());
}

#[test]
fn host_address_is_never_loopback() {
    for no in [
        "127.0.0.1",
        "127.9.9.9",
        "0.0.0.0",
        "169.254.1.1",
        "255.255.255.255",
        "224.0.0.1",
    ] {
        assert!(!usable_host_ipv4(no.parse().unwrap()), "{no}");
    }
    for yes in ["192.168.1.4", "10.0.0.2", "100.64.0.1", "203.0.113.9"] {
        assert!(usable_host_ipv4(yes.parse().unwrap()), "{yes}");
    }
}

fn running(ports: &[u16]) -> BridgeStatus {
    BridgeStatus {
        running: true,
        checked: true,
        enabled: true,
        open_addrs: vec![ip6(MESH)],
        host_ipv4: true,
        ports: ports
            .iter()
            .map(|p| BridgedPort {
                port: *p,
                addrs: vec![ip6(MESH)],
            })
            .collect(),
        ..BridgeStatus::default()
    }
}

/// Why a port is not bridged, from the engine's answer, in order.
#[test]
fn not_bridged_reasons() {
    use Ipv4Only as W;
    let e = |s: BridgeStatus| BridgeView::Engine(s);
    assert_eq!(not_bridged(&BridgeView::NotAsked, 80), Some(W::NotPassedOn));
    assert_eq!(not_bridged(&BridgeView::NoEngine, 80), Some(W::NoEngine));
    assert_eq!(
        not_bridged(&BridgeView::Unknown, 80),
        Some(W::EngineUnknown)
    );
    assert_eq!(not_bridged(&e(running(&[80])), 80), None);
    assert_eq!(not_bridged(&e(running(&[80])), 81), Some(W::NotYet));
    assert_eq!(
        not_bridged(&e(BridgeStatus::default()), 80),
        Some(W::NoEngine)
    );
    let unchecked = BridgeStatus {
        checked: false,
        ..running(&[])
    };
    assert_eq!(not_bridged(&e(unchecked), 80), Some(W::NotYet));
    let off = BridgeStatus {
        enabled: false,
        ..running(&[])
    };
    assert_eq!(not_bridged(&e(off), 80), Some(W::BridgeOff));
    let failed = BridgeStatus {
        failed: true,
        open_addrs: vec![],
        ..running(&[])
    };
    assert_eq!(not_bridged(&e(failed), 80), Some(W::CheckFailed));
    let closed = BridgeStatus {
        open_addrs: vec![],
        ..running(&[])
    };
    assert_eq!(not_bridged(&e(closed), 80), Some(W::NoOpenNetwork));
    let no_v4 = BridgeStatus {
        host_ipv4: false,
        ..running(&[])
    };
    assert_eq!(not_bridged(&e(no_v4), 80), Some(W::NoHostIpv4));
    let many = BridgeStatus {
        too_many: vec![80],
        ..running(&[])
    };
    assert_eq!(not_bridged(&e(many), 80), Some(W::TooMany));
    let busy = BridgeStatus {
        cannot_listen: vec![80],
        ..running(&[])
    };
    assert_eq!(not_bridged(&e(busy), 80), Some(W::CannotListen));
    // A port entry with no address bridges nothing.
    let empty = BridgeStatus {
        ports: vec![BridgedPort {
            port: 80,
            addrs: vec![],
        }],
        ..running(&[])
    };
    assert_eq!(not_bridged(&e(empty), 80), Some(W::NotYet));
}

/// The classification: OS × listener set × port × bridge state.
#[test]
fn reach_with_the_bridge_on_every_os() {
    const OSES: [HostOs; 3] = [HostOs::Linux, HostOs::Macos, HostOs::Windows];
    let open = fw(vec![allow_all(0, "home")]);
    let closed = fw(vec![]);
    let mesh = [ip6(MESH)];
    let views = [
        BridgeView::NotAsked,
        BridgeView::NoEngine,
        BridgeView::Unknown,
        BridgeView::Engine(running(&[8000, 40000])),
    ];
    for os in OSES {
        for view in &views {
            let bridged = matches!(view, BridgeView::Engine(_));
            let r = |s: &Service, f: &FirewallList| reach(s, f, &mesh, false, os, view);
            // IPv4 only, below the floor.
            let low = listening(8000, &["0.0.0.0"]);
            let want = match os {
                HostOs::Linux | HostOs::Macos => r(&low, &open),
                HostOs::Windows if bridged => Reach::Bridged,
                HostOs::Windows => {
                    Reach::Ipv4Only(ipv4_only_reach(os, 8000, view).expect("not bridged"))
                }
            };
            assert_eq!(r(&low, &open), want, "{os:?} {view:?}");
            if os != HostOs::Windows {
                assert!(matches!(want, Reach::Shared(_)), "{want:?}");
                assert_eq!(r(&low, &closed), Reach::NotShared);
            }
            // Bridged, but the firewall no longer lets anyone in (the network
            // was closed since the engine's last check): not reachable.
            if os == HostOs::Windows && bridged {
                assert_eq!(r(&low, &closed), Reach::NotShared);
            }
            // From the floor up: never, whatever the bridge reports.
            let high = listening(40000, &["0.0.0.0"]);
            let want_high = match os {
                HostOs::Windows => Ipv4Only::BridgeHighPort,
                _ => Ipv4Only::HighPort,
            };
            assert_eq!(r(&high, &open), Reach::Ipv4Only(want_high), "{os:?}");
            // Loopback, other addresses, `::`: as before, bridge or not.
            assert_eq!(
                r(&listening(8000, &["127.0.0.1"]), &open),
                Reach::LoopbackOnly
            );
            assert_eq!(
                r(&listening(8000, &["192.168.1.4"]), &open),
                Reach::OtherAddress
            );
            assert!(matches!(
                r(&listening(8000, &["0.0.0.0", "::"]), &open),
                Reach::Shared(_)
            ));
        }
    }
}

#[test]
fn status_wire_round_trip_and_older_shape() {
    use crate::link::codec::{decode, encode};
    let s = BridgeStatus {
        too_many: vec![9000],
        cannot_listen: vec![9001],
        ..running(&[80, 8080])
    };
    let back: BridgeStatus = decode(&encode(&s).unwrap()).unwrap();
    assert_eq!(back, s);
    // An empty map (an engine that knows none of the fields) reads as "not
    // running".
    let empty: BridgeStatus = decode(&[0x80]).unwrap();
    assert_eq!(empty, BridgeStatus::default());
    assert!(!empty.running);
    assert_eq!(
        s.sockets(),
        BTreeSet::from([
            SocketAddr::new(IpAddr::V6(ip6(MESH)), 80),
            SocketAddr::new(IpAddr::V6(ip6(MESH)), 8080),
        ])
    );
    assert!(s.bridges(80) && !s.bridges(9000));
}
