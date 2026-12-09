//! The join path of the setup flow (S-M6; the main window's Add a device
//! page since M-R4) never puts the invite code in a log, an error or the
//! page's view. This file holds exactly one test, in its own
//! test binary, so its subscriber is the process-wide default and no other
//! test shares the global dispatcher: tracing-core caches each callsite's
//! interest process-wide, and a callsite first hit by another test thread
//! without a subscriber would be cached as "never" (tracing-core 0.1.36
//! callsite.rs `Rebuilder`; same setup as nest-core's ray_mutate_logs.rs).
//! Do not add tests here.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// the fake Rayfish daemon is Unix only.
#![cfg(unix)]

use std::fmt::Debug;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nest_core::ray::RayClient;
use nest_core::ray::mutate::{RayAdmin, SocketOwner};
use nest_testkit::fake_ray::{
    FakeRay, FakeStatus, Kind, RayMessage, RayRole, Reply, invite_code, network,
};
use nest_ui::setup::SetupState;
use nest_ui::setup::flow::{Entry, Flow, join};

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

fn join_kind() -> Kind {
    Kind::of(&RayMessage::Join {
        network_key: String::new(),
        name: None,
        hostname: None,
        transport: None,
        invite: None,
        coordinator: None,
        auto_accept_firewall: false,
        auto_accept_files: false,
    })
}

#[tokio::test]
async fn invite_code_never_in_logs_errors_or_view() {
    let capture = Capture::default();
    tracing::subscriber::set_global_default(capture.clone())
        .expect("the only subscriber in this test binary");
    let ray = FakeRay::start();
    ray.on(
        Kind::status(),
        Reply::status(FakeStatus::new(1).network(network("home", RayRole::Member, vec![]))),
    );
    let admin =
        RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser);
    let code = invite_code(7, 8, 9);
    let pasted = format!("  {code}\n");

    let mut flow = Flow::new(Entry::AddDevice);
    flow.detected(
        SetupState::Ready {
            active: true,
            auto_update: false,
            needs_operator: false,
        },
        true,
    );
    let mut texts = Vec::new();
    let mut run = |flow: &mut Flow, result| {
        texts.push(format!("{result:?}"));
        flow.network_done(result);
        texts.push(format!("{:?}", flow.view()));
        texts.push(format!("{flow:?}"));
    };

    // Refused by Rayfish, then a timeout, then queued, then a bad checksum.
    ray.once(
        join_kind(),
        Reply::error("join denied: invite rejected: invite expired"),
    );
    run(&mut flow, join(&admin, &pasted).await);
    ray.once(join_kind(), Reply::hang());
    let short = admin.clone().with_join_timeout(Duration::from_millis(200));
    run(&mut flow, join(&short, &pasted).await);
    ray.once(
        join_kind(),
        Reply::ok(
            "join request sent - waiting for coordinator approval (run `ray status` to check)",
        ),
    );
    run(&mut flow, join(&admin, &pasted).await);
    run(&mut flow, join(&admin, &code[..code.len() - 1]).await);
    assert_eq!(ray.request_kinds(), ["Join", "Join", "Join"]);

    let logs = capture.0.lock().unwrap().clone();
    assert!(logs.contains("code_len"), "logging must run: {logs}");
    texts.push(logs);
    for text in texts {
        assert!(!text.contains(&code), "invite code leaked: {text}");
        assert!(
            !text.contains(&code[..12]),
            "invite code part leaked: {text}"
        );
        assert!(
            !text.contains(&code[code.len() - 12..]),
            "invite code part leaked: {text}"
        );
    }
}
