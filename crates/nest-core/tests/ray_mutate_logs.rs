//! Invite codes never reach logs or errors (S2). This file holds exactly one
//! test, in its own test binary, so its subscriber is the process-wide
//! default and no other test shares the global dispatcher: tracing-core
//! caches each callsite's interest process-wide, and a callsite first hit by
//! another test thread without a subscriber would be cached as "never"
//! (tracing-core 0.1.36 callsite.rs `Rebuilder`). Do not add tests here.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// fake Rayfish, test SSH server, engines or Unix sockets.
#![cfg(unix)]

use std::fmt::Debug;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nest_core::ray::RayClient;
use nest_core::ray::mutate::{InviteCode, InviteOptions, JoinOptions, RayAdmin, SocketOwner};
use nest_testkit::fake_ray::{FakeRay, FakeStatus, Kind, Reply, network, peer};
use ray_proto::ipc::{IpcMessage, NetworkRole, PeerState};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<String>>);

struct Visit<'a>(&'a Mutex<String>);

impl tracing::field::Visit for Visit<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn Debug) {
        let mut s = self.0.lock().unwrap();
        s.push_str(&format!("{}={:?} ", field.name(), value));
    }
}

impl tracing::Subscriber for Capture {
    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, attrs: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        attrs.record(&mut Visit(&self.0));
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut Visit(&self.0));
    }
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        self.0.lock().unwrap().push_str(event.metadata().name());
        event.record(&mut Visit(&self.0));
        self.0.lock().unwrap().push('\n');
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

fn join_sample() -> IpcMessage {
    IpcMessage::Join {
        network_key: String::new(),
        name: None,
        hostname: None,
        transport: None,
        invite: None,
        coordinator: None,
        auto_accept_firewall: false,
        auto_accept_files: false,
    }
}

#[tokio::test]
async fn invite_code_never_in_logs_or_errors() {
    let capture = Capture::default();
    tracing::subscriber::set_global_default(capture.clone())
        .expect("the only subscriber in this test binary");
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(FakeStatus::new(1).network(network(
            "home",
            NetworkRole::Coordinator,
            vec![peer(2, Some("desktop"), PeerState::Active)],
        ))),
    );
    let admin =
        RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser);

    let created = admin
        .invite_create("home", InviteOptions::default())
        .await
        .unwrap();
    let code = created.code.clone();
    assert!(!format!("{created:?}").contains(&code));

    // Join with that code: daemon refuses, then a hang hits the timeout.
    let parsed = InviteCode::parse(&code).unwrap();
    assert!(!format!("{parsed:?}").contains(&code));
    ray.once(
        Kind::of(&join_sample()),
        Reply::error("join denied: invite rejected: invite expired"),
    );
    let e1 = admin
        .join(&parsed, JoinOptions::default())
        .await
        .unwrap_err();
    ray.once(Kind::of(&join_sample()), Reply::hang());
    let e2 = admin
        .clone()
        .with_join_timeout(Duration::from_millis(200))
        .join(&parsed, JoinOptions::default())
        .await
        .unwrap_err();
    let bad = InviteCode::parse(&code[..code.len() - 1]).unwrap_err();

    let logs = capture.0.lock().unwrap().clone();
    assert!(logs.contains("code_len"), "logging must run: {logs}");
    for text in [
        logs,
        e1.to_string(),
        format!("{e1:?}"),
        e2.to_string(),
        format!("{e2:?}"),
        bad.to_string(),
        format!("{bad:?}"),
    ] {
        assert!(!text.contains(&code), "invite code leaked: {text}");
        assert!(
            !text.contains(&code[..12]),
            "invite code part leaked: {text}"
        );
    }
}
