//! Two engines with separate temp homes talking over nest-link. Slices S5/S6.
//!
//! Each [`TestEngine`] is a real [`Engine`] (sockets, lock, identity,
//! approvals) in its own [`TempHome`], with a fixed link identity
//! (`name`, endpoint id `ep-<name>`) instead of one learned from Rayfish, and
//! a Rayfish socket path where nothing listens (or a `FakeRay`, via
//! [`TestEngine::start_with`]). [`TestEngine::dial`] connects to the other
//! engine's `run/link.sock` over a real `UnixStream` and runs the nest-link
//! handshake, as S8 will over SSH `direct-streamlocal`.
//!
//! ```ignore
//! let two = TwoEngines::start().await;
//! assert!(two.a.dial(&two.b).await.is_err());      // not approved yet → b lists a as pending
//! two.approve_each_other().await;
//! two.a.dial(&two.b).await.unwrap().ping().await.unwrap();
//! ```

use std::time::Duration;

use nest_core::Paths;
use nest_core::clip::MemoryClipboard;
use nest_core::engine::{Engine, EngineConfig, EngineHandle};
use nest_core::link::{DialTarget, LinkClient, LinkConfig, LocalInfo};
use nest_core::ray::RayClient;
use tokio::net::UnixStream;

use crate::homes::TempHome;

/// One engine in its own temp home.
pub struct TestEngine {
    name: String,
    home: TempHome,
    handle: Option<EngineHandle>,
}

impl TestEngine {
    /// The config [`TestEngine::start`] uses: link identity `name` /
    /// `ep-<name>`, no Rayfish (a socket path nothing listens on), Rayfish
    /// polled every 100 ms while in use, 5 s link timeouts, an in-memory clipboard.
    pub fn config(home: &TempHome, name: &str) -> EngineConfig {
        let mut cfg = EngineConfig::new(
            home.paths().clone(),
            RayClient::new(home.root().join("no-rayfish.sock"))
                .with_timeout(Duration::from_secs(2)),
        );
        cfg.local = Some(LocalInfo {
            name: name.to_owned(),
            endpoint_id: format!("ep-{name}"),
        });
        cfg.poll_interval = Duration::from_millis(100);
        cfg.link = link_config();
        // Tests never touch the real clipboard (AGENTS.md); S8 tests swap in
        // their own `MemoryClipboard` to drive it.
        cfg.clip.clipboard = std::sync::Arc::new(MemoryClipboard::new());
        cfg
    }

    /// Start an engine named `name` in a fresh temp home.
    pub async fn start(name: &str) -> nest_core::Result<Self> {
        let home = TempHome::new()?;
        Self::start_with(home, name, |_| {}).await
    }

    /// Start an engine in `home` (new or reused), after `configure` adjusts
    /// [`TestEngine::config`].
    pub async fn start_with(
        home: TempHome,
        name: &str,
        configure: impl FnOnce(&mut EngineConfig),
    ) -> nest_core::Result<Self> {
        let mut cfg = Self::config(&home, name);
        configure(&mut cfg);
        let handle = Engine::start(cfg).await?;
        Ok(Self {
            name: name.to_owned(),
            home,
            handle: Some(handle),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn home(&self) -> &TempHome {
        &self.home
    }

    pub fn paths(&self) -> &Paths {
        self.home.paths()
    }

    pub fn engine(&self) -> &Engine {
        self.handle
            .as_ref()
            .expect("engine is running until stop()")
            .engine()
    }

    /// This engine's identity fingerprint.
    pub fn fingerprint(&self) -> String {
        self.engine().identity().fingerprint()
    }

    /// How another engine dials this one.
    pub fn target(&self) -> DialTarget {
        DialTarget {
            endpoint_id: format!("ep-{}", self.name),
            name: self.name.clone(),
        }
    }

    /// Connect to `other`'s `run/link.sock` and run the handshake as this
    /// engine. `NotApproved` until `other` approved us.
    pub async fn dial(&self, other: &TestEngine) -> nest_core::Result<LinkClient<UnixStream>> {
        let stream = tokio::time::timeout(
            Duration::from_secs(5),
            UnixStream::connect(other.paths().link_socket()),
        )
        .await
        .map_err(|_| nest_core::NestError::Timeout {
            op: "connect link.sock".into(),
            after: Duration::from_secs(5),
        })??;
        let engine = self.engine();
        LinkClient::connect(
            stream,
            engine.identity(),
            &engine.local_info(),
            &other.target(),
            engine.approvals().store(),
            &link_config(),
        )
        .await
    }

    /// Stop the engine (sockets removed, lock released) and keep its home,
    /// e.g. to act on it offline and start it again with [`TestEngine::start_with`].
    pub async fn stop(mut self) -> TempHome {
        if let Some(h) = self.handle.take() {
            h.shutdown().await;
        }
        self.home
    }
}

/// Two engines, `a` and `b`, in separate homes.
pub struct TwoEngines {
    pub a: TestEngine,
    pub b: TestEngine,
}

impl TwoEngines {
    pub async fn start() -> Self {
        Self {
            a: TestEngine::start("a").await.expect("start engine a"),
            b: TestEngine::start("b").await.expect("start engine b"),
        }
    }

    /// Each engine dials the other once (so it is listed as pending there),
    /// then each approves the other by full fingerprint.
    pub async fn approve_each_other(&self) {
        for (from, to) in [(&self.a, &self.b), (&self.b, &self.a)] {
            if to.engine().lookup(&from.fingerprint()).await.is_err() {
                let _ = from.dial(to).await;
            }
            to.engine()
                .approve(&from.fingerprint(), Some(from.name()))
                .await
                .expect("approve");
        }
    }
}

fn link_config() -> LinkConfig {
    LinkConfig {
        handshake_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        write_timeout: Duration::from_secs(5),
        ..LinkConfig::default()
    }
}
