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
//!
//! [`MeshNode`] / [`mesh_pair`] go one step further, as on real machines:
//! each engine has its own fake Rayfish listing the others at `::1` and its
//! own testkit SSH server, and dials peers over mesh SSH `direct-streamlocal`
//! to their `run/link.sock` (S8 clipboard, S9 `services <peer>`, S10 e2e).

// Windows (X-W1): `TestEngine` runs there too (control pipe, no link
// socket). Dialing, `TwoEngines` and the mesh nodes stay Unix only until
// nest-link, the fake Rayfish and the SSH server have Windows transports
// (plan-xplat X-W2, X-W3).

#[cfg(unix)]
use std::net::Ipv6Addr;
#[cfg(unix)]
use std::sync::Arc;
use std::time::Duration;

use nest_core::Paths;
#[cfg(unix)]
use nest_core::approvals::PeerClaim;
use nest_core::clip::MemoryClipboard;
use nest_core::engine::{Engine, EngineConfig, EngineHandle};
#[cfg(unix)]
use nest_core::files::FilesOptions;
#[cfg(unix)]
use nest_core::identity::PublicKey;
#[cfg(unix)]
use nest_core::link::{DialOptions, DialTarget, LinkClient};
use nest_core::link::{LinkConfig, LocalInfo};
use nest_core::ray::RayClient;
#[cfg(unix)]
use nest_core::ssh::ConnectOptions;
#[cfg(unix)]
use tokio::net::UnixStream;

#[cfg(unix)]
use crate::fake_ray::{
    FakeRay, FakeStatus, Kind, RayPeerState, RayRole, Reply, endpoint_hex, network, peer,
};
use crate::homes::TempHome;
#[cfg(unix)]
use crate::ssh_server::TestSshServer;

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
    #[cfg(unix)]
    pub fn target(&self) -> DialTarget {
        DialTarget {
            endpoint_id: format!("ep-{}", self.name),
            name: self.name.clone(),
        }
    }

    /// Connect to `other`'s `run/link.sock` and run the handshake as this
    /// engine. `NotApproved` until `other` approved us.
    #[cfg(unix)]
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
#[cfg(unix)]
pub struct TwoEngines {
    pub a: TestEngine,
    pub b: TestEngine,
}

#[cfg(unix)]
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

/// Wait (up to 5 s) until nothing holds `run/engine.lock`. The stopped
/// engine closed its lock file, but a child process another test forked at
/// that moment can hold a copy of the descriptor until it execs, so an
/// immediate restart could see `EngineAlreadyRunning` (seen on macOS CI).
/// Waiting here, not retrying the start, keeps the home: a failed start
/// would consume it.
#[cfg(unix)]
async fn wait_for_lock_free(paths: &Paths) {
    let lock = paths.engine_lock();
    for _ in 0..100 {
        let free = std::fs::OpenOptions::new()
            .read(true)
            .open(&lock)
            .map(|f| f.try_lock().is_ok())
            .unwrap_or(true);
        if free {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "{} still locked 5 s after the engine stopped",
        lock.display()
    );
}

fn link_config() -> LinkConfig {
    LinkConfig {
        handshake_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        write_timeout: Duration::from_secs(5),
        ..LinkConfig::default()
    }
}

// ---------------------------------------------------------------------------
// Engines reachable over mesh SSH (S8, S9, S10)
//
// Unix only (fake Rayfish, SSH server and nest-link have no Windows
// transport yet).

/// Login user of every [`MeshNode`]'s SSH server.
#[cfg(unix)]
pub const MESH_USER: &str = "alice";

/// A machine of a test mesh: Rayfish seed (endpoint id `endpoint_hex(seed)`)
/// and host name.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeshSpec {
    pub seed: u8,
    pub name: &'static str,
}

/// Short deadlines for dialing a peer engine over mesh SSH as [`MESH_USER`];
/// `deadline` bounds the whole dial.
#[cfg(unix)]
pub fn mesh_dial_options(deadline: Duration) -> DialOptions {
    DialOptions {
        ssh: ConnectOptions {
            user: Some(MESH_USER.into()),
            connect_timeout: Duration::from_secs(4),
            op_timeout: Duration::from_secs(4),
            ..ConnectOptions::default()
        },
        files: FilesOptions {
            request_timeout: Duration::from_secs(4),
            deadline: Duration::from_secs(5),
        },
        link: LinkConfig {
            handshake_timeout: Duration::from_secs(4),
            read_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
            ..LinkConfig::default()
        },
        deadline,
    }
}

/// Rayfish `Status` as `me` sees it: every other spec of `all` online
/// (`Active`) at `::1` on network "home".
#[cfg(unix)]
pub fn mesh_roster(me: MeshSpec, all: &[MeshSpec]) -> FakeStatus {
    let peers = all
        .iter()
        .filter(|s| s.seed != me.seed)
        .map(|s| {
            let mut p = peer(s.seed, Some(s.name), RayPeerState::Active);
            p.ipv6 = Ipv6Addr::LOCALHOST;
            p
        })
        .collect();
    FakeStatus::new(me.seed).network(network("home", RayRole::Member, peers))
}

#[cfg(unix)]
type Configure = Arc<dyn Fn(&mut EngineConfig) + Send + Sync>;

/// One engine reachable over mesh SSH, as on a real peer: a testkit SSH
/// server (user [`MESH_USER`]) whose login home holds `.nestwork` (a symlink
/// to the engine's home), so a dial finds `run/link.sock` there; its own
/// fake Rayfish lists the other machines at `::1`.
#[cfg(unix)]
pub struct MeshNode {
    eng: Option<TestEngine>,
    spec: MeshSpec,
    configure: Configure,
    ssh: TestSshServer,
    ssh_home: TempHome,
    ray: FakeRay,
}

#[cfg(unix)]
impl MeshNode {
    /// Start `me` (Rayfish lists the others of `all`). The engine talks to
    /// this node's fake Rayfish, has endpoint id `endpoint_hex(me.seed)`,
    /// dials with [`mesh_dial_options`] (10 s), then `configure` adjusts it
    /// (also on every [`MeshNode::restart`]).
    pub async fn start(
        me: MeshSpec,
        all: &[MeshSpec],
        configure: impl Fn(&mut EngineConfig) + Send + Sync + 'static,
    ) -> Self {
        let ray = FakeRay::start();
        ray.on(Kind::status(), Reply::status(mesh_roster(me, all)));
        let configure: Configure = Arc::new(configure);
        let eng = Self::start_engine(TempHome::new().unwrap(), me, &ray, &configure).await;
        let ssh_home = TempHome::new().unwrap();
        std::os::unix::fs::symlink(eng.paths().home(), ssh_home.root().join(".nestwork")).unwrap();
        let ssh = TestSshServer::builder()
            .allow_user(MESH_USER)
            .home_dir(ssh_home.root())
            .start()
            .await
            .unwrap();
        Self {
            eng: Some(eng),
            spec: me,
            configure,
            ssh,
            ssh_home,
            ray,
        }
    }

    async fn start_engine(
        home: TempHome,
        me: MeshSpec,
        ray: &FakeRay,
        configure: &Configure,
    ) -> TestEngine {
        let ray_socket = ray.socket().to_owned();
        let configure = configure.clone();
        TestEngine::start_with(home, me.name, move |cfg| {
            cfg.ray = RayClient::new(ray_socket).with_timeout(Duration::from_secs(3));
            cfg.local = Some(LocalInfo {
                name: me.name.to_owned(),
                endpoint_id: endpoint_hex(me.seed),
            });
            cfg.clip.dial = mesh_dial_options(Duration::from_secs(10));
            configure(cfg);
        })
        .await
        .unwrap()
    }

    pub fn spec(&self) -> MeshSpec {
        self.spec
    }

    pub fn test_engine(&self) -> &TestEngine {
        self.eng.as_ref().expect("engine running")
    }

    pub fn engine(&self) -> &Engine {
        self.test_engine().engine()
    }

    /// The engine's home (`NEST_HOME` for a CLI run as this machine).
    pub fn home(&self) -> &TempHome {
        self.test_engine().home()
    }

    pub fn fingerprint(&self) -> String {
        self.test_engine().fingerprint()
    }

    pub fn key(&self) -> PublicKey {
        self.engine().identity().public_key()
    }

    /// This machine's mesh SSH server.
    pub fn ssh(&self) -> &TestSshServer {
        &self.ssh
    }

    /// The SSH login's home directory (exists; holds `.nestwork`).
    pub fn ssh_home(&self) -> &std::path::Path {
        self.ssh_home.root()
    }

    /// This machine's fake Rayfish.
    pub fn ray(&self) -> &FakeRay {
        &self.ray
    }

    /// Stop the engine, run `between` on its home, start it again (same
    /// home, configuration, Rayfish and SSH server).
    pub async fn restart(&mut self, between: impl FnOnce(&TempHome)) {
        let home = self.eng.take().expect("engine running").stop().await;
        between(&home);
        wait_for_lock_free(home.paths()).await;
        self.eng = Some(Self::start_engine(home, self.spec, &self.ray, &self.configure).await);
    }

    /// Write `config.toml` with `[ssh.ports]`: how this machine reaches each peer.
    pub fn write_ports(&self, ports: &[(MeshSpec, u16)]) {
        let mut text = String::from("[ssh.ports]\n");
        for (s, port) in ports {
            text.push_str(&format!("{:?} = {port}\n", endpoint_hex(s.seed)));
        }
        std::fs::write(self.engine().paths().config_file(), text).unwrap();
    }

    /// Approve `key` (claimed as `spec`) here, as `nestwork approve` would.
    pub async fn approve(&self, key: PublicKey, spec: MeshSpec) {
        let claim = PeerClaim {
            key,
            name: spec.name.to_owned(),
            endpoint_id: endpoint_hex(spec.seed),
        };
        self.engine()
            .approvals()
            .store()
            .update(move |d, now| {
                d.admit(&claim, now);
                d.approve(&claim.key, None, now)?;
                Ok(((), true))
            })
            .await
            .unwrap();
    }
}

/// Two mesh nodes, each reaching the other's SSH server (`[ssh.ports]`);
/// nobody approved yet. `configure_a`/`configure_b` as in [`MeshNode::start`].
#[cfg(unix)]
pub async fn mesh_pair(
    a: MeshSpec,
    configure_a: impl Fn(&mut EngineConfig) + Send + Sync + 'static,
    b: MeshSpec,
    configure_b: impl Fn(&mut EngineConfig) + Send + Sync + 'static,
) -> (MeshNode, MeshNode) {
    let all = [a, b];
    let a = MeshNode::start(a, &all, configure_a).await;
    let b = MeshNode::start(b, &all, configure_b).await;
    a.write_ports(&[(b.spec, b.ssh.port())]);
    b.write_ports(&[(a.spec, a.ssh.port())]);
    (a, b)
}
