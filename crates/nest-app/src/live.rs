//! Keeps the menu live without polling Rayfish itself (S-M5, plan §2.3).
//!
//! One background task holds a `Watch` long-poll on the engine
//! ([`ControlClient::watch`]: the engine answers when its view changes, or
//! after its 25 s cap; reply timeout 30 s). The engine is then the only
//! Rayfish poller. When the engine does not answer, the task reads Rayfish
//! `Status` itself every [`Timing::fallback_every`] (5 s) and asks the engine
//! again on each tick; as soon as it answers, the task goes back to `Watch`.
//!
//! Every wait has a floor, so repeated errors or an engine that answers "no
//! change" at once never turn into a busy loop.
//!
//! Windows (X-WA1): no local install facts yet (X-WA2); [`Sources`] reports
//! none, and the menu says only what the `Status` reads found.

use std::future::Future;
use std::time::Duration;

use nest_core::Paths;
use nest_core::control::client::ControlClient;
use nest_core::engine::EngineView;
use nest_core::ray::RayClient;
use nest_core::ray::model::{Overview, clean_message};
use nest_core::ray::mutate::SocketOwner;
use nest_ui::setup::{self, ProbePaths};
use nest_ui::view::{EngineState, LocalFacts};
use tokio::time::{Instant, sleep};

/// How often the loop may ask.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Engine down: read Rayfish and retry the engine this often.
    pub fallback_every: Duration,
    /// Least time between two `Watch` calls that changed nothing.
    pub min_watch_gap: Duration,
}

pub const TIMING: Timing = Timing {
    fallback_every: Duration::from_secs(5),
    min_watch_gap: Duration::from_secs(1),
};

/// One update for the menu.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub engine: EngineState,
    pub local: LocalFacts,
}

/// Where the loop reads from. [`Sources`] in the app; fakes in tests.
pub trait Source: Send + Sync + 'static {
    /// Engine long-poll (`Watch{since}`).
    fn watch(&self, since: u64) -> impl Future<Output = nest_core::Result<EngineView>> + Send;
    /// Engine view, answered at once (`Overview`): "is it back?".
    fn overview(&self) -> impl Future<Output = nest_core::Result<EngineView>> + Send;
    /// The app's own Rayfish `Status` read.
    fn ray_overview(&self) -> impl Future<Output = nest_core::Result<Overview>> + Send;
    /// Local install facts (file checks).
    fn local_facts(&self) -> impl Future<Output = LocalFacts> + Send;
}

/// The real sources: the engine's control socket, the Rayfish socket and
/// S-M3's file probes (the same the Setup window uses).
#[derive(Debug, Clone)]
pub struct Sources {
    control: ControlClient,
    ray: RayClient,
    probe: ProbePaths,
}

impl Sources {
    /// `owner`: who the app's `RayAdmin` accepts as the socket's owner.
    pub fn new(paths: &Paths, owner: SocketOwner) -> Self {
        let ray = RayClient::from_env();
        // Windows: no uid; the probe paths are not used there (local_facts).
        #[cfg(target_os = "macos")]
        let uid = rustix::process::getuid().as_raw();
        #[cfg(windows)]
        let uid = 0;
        let probe = nest_ui::setup::flow::probe_paths(ray.socket(), owner, uid);
        Self {
            control: ControlClient::new(paths),
            ray,
            probe,
        }
    }

    /// Sources over a given engine socket and Rayfish client (tests).
    #[cfg(test)]
    pub fn from_parts(control: ControlClient, ray: RayClient) -> Self {
        let probe = ProbePaths {
            socket: ray.socket().to_owned(),
            ..ProbePaths::system()
        };
        Self {
            control,
            ray,
            probe,
        }
    }
}

impl Source for Sources {
    async fn watch(&self, since: u64) -> nest_core::Result<EngineView> {
        self.control.watch(since).await
    }

    async fn overview(&self) -> nest_core::Result<EngineView> {
        self.control.overview().await
    }

    async fn ray_overview(&self) -> nest_core::Result<Overview> {
        self.ray.overview().await
    }

    async fn local_facts(&self) -> LocalFacts {
        if cfg!(windows) {
            return LocalFacts::default();
        }
        let probe = self.probe.clone();
        tokio::task::spawn_blocking(move || LocalFacts {
            app_installed: std::fs::symlink_metadata(&probe.app).is_ok(),
            service: setup::service_facts(&probe),
            socket: setup::socket_fact(&probe.socket, &probe.trusted_uids),
        })
        .await
        .unwrap_or_default()
    }
}

/// Run forever, calling `publish` with every new reading (also unchanged
/// ones; the tray skips those).
pub async fn run<S: Source>(src: S, timing: Timing, mut publish: impl FnMut(Snapshot) + Send) {
    let mut since = 0u64;
    loop {
        // Watch mode.
        let started = Instant::now();
        match src.watch(since).await {
            Ok(view) => {
                let unchanged = view.version == since;
                since = view.version;
                let local = src.local_facts().await;
                publish(Snapshot {
                    engine: EngineState::Reachable(view),
                    local,
                });
                if unchanged {
                    // A long-poll that returned at once with nothing new
                    // (not an engine at its cap): do not spin on it.
                    let floor = started + timing.min_watch_gap;
                    if Instant::now() < floor {
                        tokio::time::sleep_until(floor).await;
                    }
                }
            }
            Err(_) => {
                // Fallback mode, until the engine answers again. Its error
                // text is not shown: the menu says "engine is not running".
                since = fallback(&src, timing, &mut publish).await;
            }
        }
    }
}

/// Read Rayfish every `fallback_every` until the engine answers; returns
/// the version the engine answered with (after publishing its view).
async fn fallback<S: Source>(
    src: &S,
    timing: Timing,
    publish: &mut (impl FnMut(Snapshot) + Send),
) -> u64 {
    loop {
        let fallback = src
            .ray_overview()
            .await
            .map_err(|e| clean_message(&e.to_string()));
        let local = src.local_facts().await;
        publish(Snapshot {
            engine: EngineState::Unreachable { fallback },
            local,
        });
        sleep(timing.fallback_every).await;
        if let Ok(view) = src.overview().await {
            let version = view.version;
            let local = src.local_facts().await;
            publish(Snapshot {
                engine: EngineState::Reachable(view),
                local,
            });
            return version;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use nest_core::NestError;

    use super::*;

    /// Scripted engine + Rayfish. `up` switches the engine on/off; while up,
    /// `watch` waits `watch_wait` and returns the current version (bumped
    /// with `bump`), or returns at once when `since` differs.
    #[derive(Clone, Default)]
    struct Fake(Arc<FakeInner>);

    #[derive(Default)]
    struct FakeInner {
        up: AtomicBool,
        version: AtomicUsize,
        watch_wait: Mutex<Duration>,
        /// `watch` answers at once with the same version (a broken engine).
        instant_same: AtomicBool,
        watches: AtomicUsize,
        overviews: AtomicUsize,
        ray_reads: AtomicUsize,
    }

    impl Fake {
        fn new(up: bool, version: usize) -> Self {
            let f = Fake::default();
            f.0.up.store(up, Ordering::SeqCst);
            f.0.version.store(version, Ordering::SeqCst);
            *f.0.watch_wait.lock().unwrap() = Duration::from_millis(200);
            f
        }

        fn view(&self) -> EngineView {
            EngineView {
                version: self.0.version.load(Ordering::SeqCst) as u64,
                ..EngineView::default()
            }
        }

        fn down() -> NestError {
            NestError::EngineUnavailable {
                socket: "/nonexistent/control.sock".into(),
            }
        }
    }

    impl Source for Fake {
        async fn watch(&self, since: u64) -> nest_core::Result<EngineView> {
            self.0.watches.fetch_add(1, Ordering::SeqCst);
            if !self.0.up.load(Ordering::SeqCst) {
                return Err(Fake::down());
            }
            if self.0.instant_same.load(Ordering::SeqCst) {
                return Ok(EngineView {
                    version: since,
                    ..EngineView::default()
                });
            }
            let wait = *self.0.watch_wait.lock().unwrap();
            let deadline = Instant::now() + wait;
            loop {
                if !self.0.up.load(Ordering::SeqCst) {
                    return Err(NestError::Protocol("closed".into()));
                }
                let v = self.view();
                if v.version != since || Instant::now() >= deadline {
                    return Ok(v);
                }
                sleep(Duration::from_millis(5)).await;
            }
        }

        async fn overview(&self) -> nest_core::Result<EngineView> {
            self.0.overviews.fetch_add(1, Ordering::SeqCst);
            if self.0.up.load(Ordering::SeqCst) {
                Ok(self.view())
            } else {
                Err(Fake::down())
            }
        }

        async fn ray_overview(&self) -> nest_core::Result<Overview> {
            self.0.ray_reads.fetch_add(1, Ordering::SeqCst);
            Err(NestError::RayUnavailable {
                socket: "/nonexistent/ray.sock".into(),
            })
        }

        async fn local_facts(&self) -> LocalFacts {
            LocalFacts::default()
        }
    }

    const FAST: Timing = Timing {
        fallback_every: Duration::from_millis(100),
        min_watch_gap: Duration::from_millis(100),
    };

    type Log = Arc<Mutex<Vec<(Instant, Snapshot)>>>;

    fn start(fake: &Fake, timing: Timing) -> (Log, tokio::task::JoinHandle<()>) {
        let log: Log = Arc::default();
        let l = log.clone();
        let task = tokio::spawn(run(fake.clone(), timing, move |s| {
            l.lock().unwrap().push((Instant::now(), s));
        }));
        (log, task)
    }

    /// Wait (up to `within`) until `f` holds for the log.
    async fn until(log: &Log, within: Duration, f: impl Fn(&[(Instant, Snapshot)]) -> bool) {
        let deadline = Instant::now() + within;
        while !f(&log.lock().unwrap()) {
            assert!(
                Instant::now() < deadline,
                "condition not met within {within:?}; log: {:?}",
                log.lock()
                    .unwrap()
                    .iter()
                    .map(|(_, s)| s.engine.clone())
                    .collect::<Vec<_>>()
            );
            sleep(Duration::from_millis(5)).await;
        }
    }

    fn last_version(log: &[(Instant, Snapshot)]) -> Option<u64> {
        match log.last().map(|(_, s)| &s.engine) {
            Some(EngineState::Reachable(v)) => Some(v.version),
            _ => None,
        }
    }

    fn last_is_fallback(log: &[(Instant, Snapshot)]) -> bool {
        matches!(
            log.last().map(|(_, s)| &s.engine),
            Some(EngineState::Unreachable { .. })
        )
    }

    #[tokio::test]
    async fn model_follows_engine_versions() {
        let fake = Fake::new(true, 10);
        let (log, task) = start(&fake, FAST);
        until(&log, Duration::from_secs(5), |l| {
            last_version(l) == Some(10)
        })
        .await;
        fake.0.version.store(11, Ordering::SeqCst);
        until(&log, Duration::from_secs(5), |l| {
            last_version(l) == Some(11)
        })
        .await;
        fake.0.version.store(12, Ordering::SeqCst);
        until(&log, Duration::from_secs(5), |l| {
            last_version(l) == Some(12)
        })
        .await;
        task.abort();
        // Never asked Rayfish itself while the engine answered.
        assert_eq!(fake.0.ray_reads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn engine_gone_falls_back_within_one_interval_then_resumes_watch() {
        let fake = Fake::new(true, 10);
        let (log, task) = start(&fake, FAST);
        until(&log, Duration::from_secs(5), |l| {
            last_version(l) == Some(10)
        })
        .await;

        let gone = Instant::now();
        fake.0.up.store(false, Ordering::SeqCst);
        until(&log, Duration::from_secs(5), last_is_fallback).await;
        // The in-flight Watch fails at once (connection closed) and the first
        // fallback reading follows immediately: well within one interval
        // plus the fake's 5 ms poll (margin for a loaded machine).
        let first_fallback = log
            .lock()
            .unwrap()
            .iter()
            .find(|(_, s)| matches!(s.engine, EngineState::Unreachable { .. }))
            .map(|(t, _)| *t)
            .unwrap();
        assert!(
            first_fallback - gone < FAST.fallback_every * 10,
            "fallback after {:?}",
            first_fallback - gone
        );
        assert!(fake.0.ray_reads.load(Ordering::SeqCst) >= 1);

        // Engine back (restarted: higher version) → Watch again.
        fake.0.version.store(20, Ordering::SeqCst);
        fake.0.up.store(true, Ordering::SeqCst);
        until(&log, Duration::from_secs(5), |l| {
            last_version(l) == Some(20)
        })
        .await;
        let watches = fake.0.watches.load(Ordering::SeqCst);
        fake.0.version.store(21, Ordering::SeqCst);
        until(&log, Duration::from_secs(5), |l| {
            last_version(l) == Some(21)
        })
        .await;
        assert!(
            fake.0.watches.load(Ordering::SeqCst) > watches,
            "back on Watch"
        );
        let reads = fake.0.ray_reads.load(Ordering::SeqCst);
        sleep(FAST.fallback_every * 3).await;
        assert_eq!(
            fake.0.ray_reads.load(Ordering::SeqCst),
            reads,
            "no Rayfish reads once the engine is back"
        );
        task.abort();
    }

    #[tokio::test]
    async fn engine_down_at_start_reads_rayfish_every_interval_no_busy_loop() {
        let fake = Fake::new(false, 0);
        let (log, task) = start(&fake, FAST);
        until(&log, Duration::from_secs(5), last_is_fallback).await;
        let window = FAST.fallback_every * 10;
        sleep(window).await;
        task.abort();
        let reads = fake.0.ray_reads.load(Ordering::SeqCst);
        let probes = fake.0.overviews.load(Ordering::SeqCst);
        // About one read and one engine probe per interval: ~11 in the
        // window. A busy loop would make thousands; allow scheduling slack.
        assert!((3..=15).contains(&reads), "rayfish reads: {reads}");
        assert!(probes <= 15, "engine probes: {probes}");
        assert_eq!(
            fake.0.watches.load(Ordering::SeqCst),
            1,
            "only the first Watch"
        );
        // Every published fallback carries the Rayfish error (cleaned).
        for (_, s) in log.lock().unwrap().iter() {
            match &s.engine {
                EngineState::Unreachable { fallback: Err(e) } => assert!(!e.is_empty()),
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    /// The real sources end to end: a test engine and a fake Rayfish (no
    /// daemon, no network). Engine up → its view; engine stopped → the app's
    /// own Rayfish read (fallback data, not an empty menu); engine started
    /// again → its view.
    #[tokio::test]
    async fn real_engine_then_fallback_then_engine_again() {
        use nest_testkit::fake_ray::{
            FakeStatus, Kind, RayPeerState, RayRole, Reply, network, peer,
        };
        use nest_testkit::homes::TempHome;
        use nest_testkit::two_engines::TestEngine;

        let status = |name: &str| {
            FakeStatus::new(1).network(network(
                "home",
                RayRole::Member,
                vec![peer(2, Some(name), RayPeerState::Active)],
            ))
        };
        let names = |o: &Overview| -> Vec<String> {
            o.machines.iter().map(|m| m.name().to_owned()).collect()
        };
        let ray = nest_testkit::fake_ray::FakeRay::start();
        ray.on(Kind::status(), Reply::status(status("desk")));
        let sock = ray.socket().to_owned();
        let configure = |sock: std::path::PathBuf| {
            move |c: &mut nest_core::engine::EngineConfig| {
                c.ray = RayClient::new(sock).with_timeout(Duration::from_secs(2));
                c.poll_interval = Duration::from_millis(100);
                c.watch_max_wait = Duration::from_secs(1);
            }
        };
        let engine = TestEngine::start_with(TempHome::new().unwrap(), "a", configure(sock.clone()))
            .await
            .unwrap();
        let src = Sources::from_parts(
            ControlClient::new(engine.paths()),
            RayClient::new(&sock).with_timeout(Duration::from_secs(2)),
        );
        let timing = Timing {
            fallback_every: Duration::from_millis(200),
            min_watch_gap: Duration::from_millis(100),
        };
        let log: Log = Arc::default();
        let l = log.clone();
        let task = tokio::spawn(run(src, timing, move |s| {
            l.lock().unwrap().push((Instant::now(), s));
        }));
        let reachable_with = |want: &'static str| {
            move |l: &[(Instant, Snapshot)]| match l.last().map(|(_, s)| &s.engine) {
                Some(EngineState::Reachable(v)) => {
                    v.overview.as_ref().is_some_and(|o| names(o) == [want])
                }
                _ => false,
            }
        };
        let within = Duration::from_secs(10);
        until(&log, within, reachable_with("desk")).await;

        ray.on(Kind::status(), Reply::status(status("desk2")));
        until(&log, within, reachable_with("desk2")).await;

        let home = engine.stop().await;
        until(&log, within, |l| {
            matches!(
                l.last().map(|(_, s)| &s.engine),
                Some(EngineState::Unreachable { fallback: Ok(o) }) if names(o) == ["desk2"]
            )
        })
        .await;

        ray.on(Kind::status(), Reply::status(status("desk3")));
        let engine = TestEngine::start_with(home, "a", configure(sock.clone()))
            .await
            .unwrap();
        until(&log, within, reachable_with("desk3")).await;
        task.abort();
        drop(engine);
    }

    #[tokio::test]
    async fn engine_answering_unchanged_at_once_is_not_a_busy_loop() {
        let fake = Fake::new(true, 10);
        fake.0.instant_same.store(true, Ordering::SeqCst);
        let (_log, task) = start(&fake, FAST);
        sleep(FAST.min_watch_gap * 10).await;
        task.abort();
        let watches = fake.0.watches.load(Ordering::SeqCst);
        // One per min_watch_gap (~11); thousands without the floor.
        assert!((2..=15).contains(&watches), "watches: {watches}");
    }
}
