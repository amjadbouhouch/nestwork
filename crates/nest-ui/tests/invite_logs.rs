//! The Add a device page's invite commands never put the invite code in tracing output (S-M7).
//! This file holds exactly one test, in its own test binary, so its
//! subscriber is the process-wide default and no other test shares the
//! global dispatcher (tracing-core caches each callsite's interest
//! process-wide; see nest-core/tests/ray_mutate_logs.rs). Do not add tests
//! here.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// the fake Rayfish daemon is Unix only.
#![cfg(unix)]

use std::fmt::Debug;
use std::sync::{Arc, Mutex};

use nest_core::clip::MemoryClipboard;
use nest_core::ray::RayClient;
use nest_core::ray::mutate::{RayAdmin, SocketOwner};
use nest_testkit::fake_ray::{
    FakeRay, FakeStatus, Kind, RayMessage, RayPeerState, RayRole, Reply, network, peer,
};
use nest_ui::view::invite::{InviteService, WINDOW_LABEL};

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
        self.0.lock().unwrap().push_str(attrs.metadata().name());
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

#[tokio::test]
async fn invite_code_never_in_tracing_output() {
    let capture = Capture::default();
    tracing::subscriber::set_global_default(capture.clone())
        .expect("the only subscriber in this test binary");

    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(FakeStatus::new(1).network(network(
            "home",
            RayRole::Coordinator,
            vec![peer(2, Some("desktop"), RayPeerState::Active)],
        ))),
    );
    let admin =
        RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser);
    let clip = MemoryClipboard::new();
    let svc = InviteService::new(admin, Arc::new(clip.clone()));
    svc.page_opened();

    // Create → show → copy → list → a failing create → revoke → close.
    let created = svc
        .create(WINDOW_LABEL, "home", Some("laptop"))
        .await
        .unwrap();
    let code = created.code.clone();
    assert!(!format!("{created:?}").contains(&code));
    let svg = svc.qr(WINDOW_LABEL).unwrap();
    assert!(!svg.contains(&code));
    svc.copy(WINDOW_LABEL).unwrap();
    assert_eq!(clip.writes(), std::slice::from_ref(&code));
    svc.list(WINDOW_LABEL, "home").await.unwrap();
    ray.once(
        Kind::of(&RayMessage::InviteCreate {
            network: String::new(),
            expires_secs: 0,
            hostname: None,
            reusable: false,
        }),
        Reply::error(format!("refused {code}")),
    );
    let err = svc.create(WINDOW_LABEL, "home", None).await.unwrap_err();
    assert!(!err.contains(&code), "{err}");
    assert!(svc.qr("setup").is_err());
    svc.revoke(WINDOW_LABEL, "home", &created.id).await.unwrap();
    svc.page_closed();
    assert!(!format!("{svc:?}").contains(&code));

    let logs = capture.0.lock().unwrap().clone();
    // The capture works: nest-core's own debug events are in it.
    assert!(logs.contains("invite created"), "{logs}");
    assert!(logs.contains("code_len="), "{logs}");
    assert!(
        !logs.contains(&code),
        "invite code leaked into tracing output"
    );
    // No long prefix of it either.
    assert!(!logs.contains(&code[..code.len() / 2]));
}
