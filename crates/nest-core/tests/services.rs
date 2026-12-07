//! `services::scan` with real ephemeral listeners, and the remote list over
//! nest-link between two engines (slice S9). No Rayfish, loopback only.

use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};

#[cfg(unix)]
use nest_core::NestError;
use nest_core::services::{self, Bind};
#[cfg(unix)]
use nest_testkit::two_engines::TwoEngines;

#[tokio::test]
async fn scan_classifies_loopback_v4_wildcard_and_v6_wildcard() {
    let lo = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let v4 = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let v6 = TcpListener::bind((Ipv6Addr::UNSPECIFIED, 0)).unwrap();
    let port = |l: &TcpListener| l.local_addr().unwrap().port();

    let all = services::scan().await.unwrap();
    let find = |p: u16| {
        all.iter()
            .find(|s| s.port == p)
            .unwrap_or_else(|| panic!("port {p} missing from scan: {all:?}"))
    };
    let s = find(port(&lo));
    assert_eq!(s.bind, Bind::Loopback, "{s:?}");
    assert_eq!(
        s.addrs,
        vec!["127.0.0.1".parse::<std::net::IpAddr>().unwrap()]
    );
    assert!(
        s.process_label().is_some(),
        "our own process has a name: {s:?}"
    );
    assert_eq!(find(port(&v4)).bind, Bind::Wildcard);
    assert_eq!(find(port(&v6)).bind, Bind::Wildcard);
    // Sorted, one entry per port.
    assert!(all.windows(2).all(|w| w[0].port < w[1].port));

    // A closed listener is gone from the next scan.
    let gone = port(&lo);
    drop(lo);
    let again = services::scan().await.unwrap();
    assert!(again.iter().all(|s| s.port != gone));
}

/// Unix only until nest-link runs on Windows (X-W3).
#[cfg(unix)]
#[tokio::test]
async fn remote_services_list_via_link_refuses_unapproved_engine() {
    let two = TwoEngines::start().await;
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = probe.local_addr().unwrap().port();

    // Not approved: the handshake fails, no list.
    match two.a.dial(&two.b).await {
        Err(NestError::NotApproved { .. }) => {}
        Err(e) => panic!("expected NotApproved, got {e}"),
        Ok(_) => panic!("an unapproved engine got a link"),
    }

    two.approve_each_other().await;
    let mut client = two.a.dial(&two.b).await.unwrap();
    let list = services::remote(&mut client).await.unwrap();
    let mine = list
        .iter()
        .find(|s| s.port == port)
        .unwrap_or_else(|| panic!("port {port} missing: {list:?}"));
    assert_eq!(mine.bind, Some(Bind::Loopback));
    client.close().await;
}
