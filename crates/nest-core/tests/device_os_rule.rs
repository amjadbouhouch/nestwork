//! The OS answer's firewall rule (orchestrator decision M-R6) against the
//! strict fake Rayfish: what the engine reads and sends, field by field.
//! Unix and Windows alike (the fake's socket or named pipe).

use std::time::{Duration, Instant};

use nest_core::engine::EngineConfig;
use nest_core::ray::mutate::{RayAdmin, SocketOwner};
use nest_core::ray::{Overview, RayClient};
use nest_core::services::device_os::rule::{self, RuleConfig, RuleKeeper};
use nest_core::services::{self, device_os};
use nest_testkit::fake_ray::{
    Auth, Direction, FakeRay, FakeRule, FakeStatus, FwAction, Kind, Protocol, Reply, network, peer,
};
use nest_testkit::homes::TempHome;
use nest_testkit::two_engines::TestEngine;
use ray_proto::ipc::{FirewallRuleView, IpcMessage, NetworkRole, PeerState};

/// Self = seed 1, member of `home` and `work`.
fn roster(active: bool) -> FakeStatus {
    let mut s = FakeStatus::new(1)
        .network(network(
            "home",
            NetworkRole::Member,
            vec![peer(2, Some("desktop"), PeerState::Active)],
        ))
        .network(network(
            "work",
            NetworkRole::Member,
            vec![peer(3, Some("laptop"), PeerState::Active)],
        ));
    s.active = active;
    s
}

fn fake(active: bool) -> FakeRay {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(roster(active)));
    ray
}

/// Admin that trusts the fake's socket (owned by the test user).
fn admin(ray: &FakeRay) -> RayAdmin {
    RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser)
}

async fn overview(ray: &FakeRay) -> Overview {
    RayClient::new(ray.socket()).overview().await.unwrap()
}

/// The `FirewallAdd` the engine sends for `network`.
fn add(network: &str) -> IpcMessage {
    IpcMessage::FirewallAdd {
        direction: ray_proto::Direction::In,
        action: ray_proto::Action::Allow,
        protocol: ray_proto::Protocol::Tcp,
        port: Some("47318".into()),
        peer: None,
        network: Some(network.into()),
    }
}

/// How `FirewallShow` lists the rule (rf:src/firewall.rs:1196-1229).
fn shown(network: &str) -> FirewallRuleView {
    FirewallRuleView {
        direction: ray_proto::Direction::In,
        action: ray_proto::Action::Allow,
        protocol: ray_proto::Protocol::Tcp,
        port: "47318".into(),
        peer: "any".into(),
        network: network.into(),
        suggested_by: None,
    }
}

/// Requests other than `Status`, in order.
fn changes(ray: &FakeRay) -> Vec<IpcMessage> {
    ray.take_requests()
        .into_iter()
        .filter(|m| !matches!(m, IpcMessage::Status))
        .collect()
}

/// The fake's rules, without the seeded `allow in icmp`
/// (rf:src/firewall.rs:294-317).
fn tcp_rules(ray: &FakeRay) -> Vec<FirewallRuleView> {
    ray.firewall_rules()
        .into_iter()
        .filter(|r| r.protocol != ray_proto::Protocol::Icmp)
        .collect()
}

/// `IpcMessage` has no `PartialEq`: compare field by field through `Debug`.
fn assert_same(sent: Vec<IpcMessage>, want: &[IpcMessage]) {
    assert_eq!(format!("{sent:?}"), format!("{want:?}"));
}

/// The fake's rule seed for this machine's own rule on `network`.
fn our_rule(network: &str) -> FakeRule {
    FakeRule::new(Direction::In, FwAction::Allow, Protocol::Tcp)
        .ports(device_os::PORT, device_os::PORT)
        .network(network)
}

#[tokio::test]
async fn missing_rule_is_added_once_per_network_then_nothing_is_sent() {
    let ray = fake(true);
    let a = admin(&ray);
    let o = overview(&ray).await;
    ray.take_requests();
    let mut k = RuleKeeper::default();
    let now = Instant::now();
    assert_eq!(
        rule::check(&mut k, &a, Some(&o), now).await,
        ["home", "work"]
    );
    assert_same(
        changes(&ray),
        &[IpcMessage::FirewallShow, add("home"), add("work")],
    );
    let mut rules = tcp_rules(&ray);
    rules.sort_by(|x, y| x.network.cmp(&y.network));
    assert_eq!(rules, [shown("home"), shown("work")]);
    // Present: the next checks only read.
    for i in 1..4 {
        assert!(
            rule::check(&mut k, &a, Some(&o), now + rule::CHECK_INTERVAL * i)
                .await
                .is_empty()
        );
        assert_same(changes(&ray), &[IpcMessage::FirewallShow]);
    }
}

#[tokio::test]
async fn present_rule_from_an_earlier_run_sends_nothing() {
    let ray = fake(true);
    ray.add_rule(our_rule("home")).add_rule(our_rule("work"));
    let o = overview(&ray).await;
    ray.take_requests();
    let mut k = RuleKeeper::default();
    assert!(
        rule::check(&mut k, &admin(&ray), Some(&o), Instant::now())
            .await
            .is_empty()
    );
    assert_same(changes(&ray), &[IpcMessage::FirewallShow]);
}

#[tokio::test]
async fn a_network_joined_while_running_gets_its_rule_at_the_next_check() {
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(FakeStatus::new(1).network(network("home", NetworkRole::Member, vec![]))),
    );
    let a = admin(&ray);
    let mut k = RuleKeeper::default();
    let now = Instant::now();
    let o = overview(&ray).await;
    assert_eq!(rule::check(&mut k, &a, Some(&o), now).await, ["home"]);
    // Joined `work`.
    ray.on(Kind::status(), Reply::status(roster(true)));
    let o = overview(&ray).await;
    ray.take_requests();
    assert_eq!(
        rule::check(&mut k, &a, Some(&o), now + rule::CHECK_INTERVAL).await,
        ["work"]
    );
    assert_same(changes(&ray), &[IpcMessage::FirewallShow, add("work")]);
}

#[tokio::test]
async fn not_operator_is_one_refused_add_then_nothing_until_the_pause_ends() {
    let ray = fake(true);
    ray.set_auth(Auth::NotOperator);
    let a = admin(&ray);
    let o = overview(&ray).await;
    ray.take_requests();
    let mut k = RuleKeeper::default();
    let now = Instant::now();
    assert!(rule::check(&mut k, &a, Some(&o), now).await.is_empty());
    // One add (refused); the second network is not tried.
    assert_same(changes(&ray), &[IpcMessage::FirewallShow, add("home")]);
    assert!(tcp_rules(&ray).is_empty());
    for i in 1..30 {
        assert!(
            rule::check(&mut k, &a, Some(&o), now + rule::CHECK_INTERVAL * i)
                .await
                .is_empty()
        );
        assert_same(changes(&ray), &[IpcMessage::FirewallShow]);
    }
    // Granted meanwhile: the try after the pause works.
    ray.set_auth(Auth::Operator);
    assert_eq!(
        rule::check(&mut k, &a, Some(&o), now + rule::REFUSED_PAUSE).await,
        ["home", "work"]
    );
}

#[tokio::test]
async fn standby_or_no_rayfish_reads_and_sends_nothing() {
    let ray = fake(false);
    let o = overview(&ray).await;
    assert!(!o.active);
    ray.take_requests();
    let mut k = RuleKeeper::default();
    assert!(
        rule::check(&mut k, &admin(&ray), Some(&o), Instant::now())
            .await
            .is_empty()
    );
    assert!(ray.take_requests().is_empty());
    // No reading (Rayfish down): nothing either.
    assert!(
        rule::check(&mut k, &admin(&ray), None, Instant::now())
            .await
            .is_empty()
    );
    assert!(ray.take_requests().is_empty());
}

#[tokio::test]
async fn a_rule_the_user_deletes_is_readded_once_then_left_alone() {
    let ray = fake(true);
    ray.add_rule(our_rule("home")).add_rule(our_rule("work"));
    let a = admin(&ray);
    let o = overview(&ray).await;
    let mut k = RuleKeeper::default();
    let now = Instant::now();
    assert!(rule::check(&mut k, &a, Some(&o), now).await.is_empty());
    // What `ray firewall remove <index>` does.
    let delete_home = async || {
        let list = a.firewall_list(None).await.unwrap();
        let r = list
            .rules
            .iter()
            .find(|r| rule::is_rule_shape(r) && r.network == "home")
            .unwrap();
        a.firewall_remove(r).await.unwrap();
    };
    delete_home().await;
    assert_eq!(rule::check(&mut k, &a, Some(&o), now).await, ["home"]);
    delete_home().await;
    ray.take_requests();
    for i in 1..4 {
        assert!(
            rule::check(&mut k, &a, Some(&o), now + rule::CHECK_INTERVAL * i)
                .await
                .is_empty()
        );
        assert_same(changes(&ray), &[IpcMessage::FirewallShow]);
    }
    assert_eq!(tcp_rules(&ray), [shown("work")]);
}

#[tokio::test]
async fn a_deny_rule_for_the_port_is_never_overridden() {
    let ray = fake(true);
    ray.add_deny_rule(device_os::PORT, Some("home"));
    let o = overview(&ray).await;
    ray.take_requests();
    let mut k = RuleKeeper::default();
    assert_eq!(
        rule::check(&mut k, &admin(&ray), Some(&o), Instant::now()).await,
        ["work"]
    );
    assert_same(changes(&ray), &[IpcMessage::FirewallShow, add("work")]);
    // The deny is still there.
    assert!(
        tcp_rules(&ray)
            .iter()
            .any(|r| r.action == ray_proto::Action::Deny && r.network == "home")
    );
}

#[tokio::test]
async fn close_leaves_the_rule_and_lists_it_as_letting_in_47318() {
    let ray = fake(true);
    ray.add_rule(our_rule("home"));
    let a = admin(&ray);
    assert!(matches!(
        a.open_network("home", false).await.unwrap(),
        nest_core::ray::mutate::OpenOutcome::Opened { .. }
    ));
    let closed = a.close_network("home").await.unwrap();
    assert_eq!(closed.removed.len(), 1);
    assert!(services::is_open_rule(&closed.removed[0], "home"));
    let after = closed.after.unwrap();
    // It still lets machines in (TCP 47318 only), so it is listed; the CLI
    // names it apart (cmd/close.rs) rather than failing.
    assert_eq!(after.allowed.len(), 1, "{:?}", after.allowed);
    assert!(
        rule::is_rule_shape(&after.allowed[0]),
        "{:?}",
        after.allowed
    );
    assert_eq!(tcp_rules(&ray), [shown("home")]);
}

#[tokio::test]
async fn the_engine_adds_the_rule_at_start() {
    let ray = fake(true);
    let home = TempHome::new().unwrap();
    let socket = ray.socket().to_owned();
    let engine = TestEngine::start_with(home, "rule", |cfg: &mut EngineConfig| {
        cfg.ray = RayClient::new(&socket);
        cfg.device_os_rule = Some(RuleConfig {
            admin: RayAdmin::new(RayClient::new(&socket))
                .with_socket_owner(SocketOwner::CurrentUser),
            interval: Duration::from_millis(50),
        });
    })
    .await
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while tcp_rules(&ray).len() < 2 {
        assert!(Instant::now() < deadline, "timed out waiting for the rule");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Several more checks: still one rule each, no more adds.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let adds: Vec<IpcMessage> = ray
        .take_requests()
        .into_iter()
        .filter(|m| matches!(m, IpcMessage::FirewallAdd { .. }))
        .collect();
    assert_same(adds, &[add("home"), add("work")]);
    assert_eq!(tcp_rules(&ray).len(), 2);
    engine.stop().await;
}

#[tokio::test]
async fn an_engine_without_the_setting_sends_nothing() {
    let ray = fake(true);
    let home = TempHome::new().unwrap();
    let socket = ray.socket().to_owned();
    let engine = TestEngine::start_with(home, "norule", |cfg: &mut EngineConfig| {
        cfg.ray = RayClient::new(&socket);
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        ray.take_requests()
            .iter()
            .all(|m| !matches!(m, IpcMessage::FirewallShow | IpcMessage::FirewallAdd { .. }))
    );
    engine.stop().await;
}
