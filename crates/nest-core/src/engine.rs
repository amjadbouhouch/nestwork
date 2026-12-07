//! `Engine` API used by the control server, the CLI and (later) the UI. Slice S6.
//!
//! One engine per home ([`Engine::start`]) owns:
//! - this machine's [`Identity`] and its one [`ApprovalStore`] (clones share
//!   its mutex; other processes are kept in step by the approvals file lock);
//! - a peer cache: Rayfish `Status`, polled every [`EngineConfig::poll_interval`]
//!   only while something uses the engine (a control connection is open or a
//!   link session is active);
//! - `run/control.sock` (local control, see [`crate::control`]) and
//!   `run/link.sock` (nest-link, served by [`LinkServer`]).
//!
//! The public methods of [`Engine`] are the control protocol: every
//! [`ControlRequest`] maps to one of them ([`Engine::handle`]). The approval
//! calls live in [`ApprovalsApi`] so the CLI can run them on the file when no
//! engine is running (the file lock makes that safe).

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::approvals::{ApprovalStore, Approvals, MAX_ENDPOINT_ID_LEN, MAX_NAME_LEN, clean};
use crate::clip::{self, ClipOptions, ClipReport, ClipSettings, ClipStatus, ClipSync};
use crate::config::Paths;
use crate::control::server::{
    AcceptConfig, Boundary, InstanceLock, Limits, ServerStats, SocketFile, accept_loop,
    bind_socket, busy_frame, prepare_run_dir, serve_control,
};
use crate::control::{ControlError, ControlErrorCode, ControlRequest, ControlResponse};
use crate::error::{NestError, Result};
use crate::identity::{Identity, PublicKey, private_fs};
use crate::link::rpc::{ClipboardContent, ClipboardPush, RpcError};
use crate::link::{LinkConfig, LinkHandler, LinkPeer, LinkServer, LocalInfo};
use crate::ray::{Machine, Overview, RayClient};
use crate::services::{self, PeerServices};

/// Default Rayfish poll period while the engine is in use.
pub const POLL_INTERVAL: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// API types (also the control protocol's payloads; msgpack named maps)
// ---------------------------------------------------------------------------

/// What `nestwork engine status` shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineStatus {
    /// This engine's identity fingerprint (`nest:XXXX-…`).
    pub fingerprint: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub uptime_secs: u64,
    #[serde(default)]
    pub control_socket: PathBuf,
    #[serde(default)]
    pub link_socket: PathBuf,
    #[serde(default)]
    pub rayfish: RayfishState,
    /// Approved engines (`nestwork machines`).
    #[serde(default)]
    pub approved: usize,
    /// Engines waiting for approval (`nestwork pending`).
    #[serde(default)]
    pub pending: usize,
}

/// Rayfish as the engine last saw it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RayfishState {
    #[serde(default)]
    pub reachable: bool,
    /// The error when not reachable, else the daemon version.
    #[serde(default)]
    pub detail: String,
    /// Our Rayfish endpoint id (empty if never reached).
    #[serde(default)]
    pub endpoint_id: String,
    /// Machines on our Rayfish networks (deduplicated).
    #[serde(default)]
    pub mesh_machines: Option<usize>,
    /// Seconds since this was fetched.
    #[serde(default)]
    pub age_secs: u64,
}

/// Where an engine key stands on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryState {
    Approved,
    Pending,
    Denied,
    #[serde(other)]
    Unknown,
}

/// One engine on our approvals list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineEntry {
    /// Full fingerprint (`nest:XXXX-XXXX-XXXX-XXXX-XXXX`).
    pub fingerprint: String,
    pub state: EntryState,
    /// Pending/denied: the name the other engine *claimed* (never used to
    /// decide anything). Approved: the name chosen when approving (the
    /// claimed one unless `--name` was given).
    #[serde(default)]
    pub name: String,
    /// True when `name` is only what the other machine claimed.
    #[serde(default)]
    pub name_is_claimed: bool,
    /// Rayfish endpoint id the other engine claimed.
    #[serde(default)]
    pub endpoint_id: String,
    /// Unix seconds (0 = unknown).
    #[serde(default)]
    pub first_seen: u64,
    #[serde(default)]
    pub last_seen: u64,
    #[serde(default)]
    pub approved_at: u64,
    #[serde(default)]
    pub denied_at: u64,
}

impl EngineEntry {
    fn of(d: &Approvals, key: &PublicKey) -> Option<Self> {
        let base = |state, name: &str, endpoint_id: &str, claimed| EngineEntry {
            fingerprint: key.fingerprint(),
            state,
            name: name.to_owned(),
            name_is_claimed: claimed,
            endpoint_id: endpoint_id.to_owned(),
            first_seen: 0,
            last_seen: 0,
            approved_at: 0,
            denied_at: 0,
        };
        if let Some(a) = d.approved_entry(key) {
            return Some(EngineEntry {
                approved_at: a.approved_at,
                ..base(EntryState::Approved, &a.name, &a.endpoint_id, false)
            });
        }
        if let Some(p) = d.pending.iter().find(|p| &p.key == key) {
            return Some(EngineEntry {
                first_seen: p.first_seen,
                last_seen: p.last_seen,
                ..base(EntryState::Pending, &p.name, &p.endpoint_id, true)
            });
        }
        d.denied
            .iter()
            .find(|x| &x.key == key)
            .map(|x| EngineEntry {
                denied_at: x.denied_at,
                ..base(EntryState::Denied, &x.name, &x.endpoint_id, true)
            })
    }
}

// ---------------------------------------------------------------------------
// Approvals API (engine and offline CLI)
// ---------------------------------------------------------------------------

/// The approval calls of the [`Engine`] API, over one [`ApprovalStore`].
/// The engine uses its own store; the CLI builds one on the file when no
/// engine runs (`approve` while the engine is down).
#[derive(Debug, Clone)]
pub struct ApprovalsApi {
    store: ApprovalStore,
}

impl ApprovalsApi {
    pub fn new(store: ApprovalStore) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &ApprovalStore {
        &self.store
    }

    /// Engines waiting for approval, oldest request first.
    pub async fn pending(&self) -> Result<Vec<EngineEntry>> {
        let d = self.store.snapshot().await?;
        let mut v: Vec<EngineEntry> = d
            .pending
            .iter()
            .filter_map(|p| EngineEntry::of(&d, &p.key))
            .collect();
        v.sort_by_key(|e| e.first_seen);
        Ok(v)
    }

    /// Approved engines, oldest approval first.
    pub async fn machines(&self) -> Result<Vec<EngineEntry>> {
        let d = self.store.snapshot().await?;
        let mut v: Vec<EngineEntry> = d
            .approved
            .iter()
            .filter_map(|p| EngineEntry::of(&d, &p.key))
            .collect();
        v.sort_by_key(|e| e.approved_at);
        Ok(v)
    }

    /// The stored engine whose fingerprint is or starts with `fingerprint`
    /// (≥ 8 characters). Errors: unknown (names `nestwork pending`),
    /// ambiguous (lists every match by full fingerprint).
    pub async fn lookup(&self, fingerprint: &str) -> Result<EngineEntry> {
        let d = self.store.snapshot().await?;
        let key = d.resolve(fingerprint)?;
        EngineEntry::of(&d, &key).ok_or_else(|| NestError::UnknownEngine {
            fingerprint: fingerprint.to_owned(),
        })
    }

    /// Approve a pending (or denied) engine. `name` replaces its claimed name.
    pub async fn approve(&self, fingerprint: &str, name: Option<&str>) -> Result<EngineEntry> {
        let name = name.map(str::to_owned);
        self.change(fingerprint, move |d, key, now| {
            d.approve(key, name.as_deref(), now).map(|_| ())
        })
        .await
    }

    /// Refuse a pending engine.
    pub async fn deny(&self, fingerprint: &str) -> Result<EngineEntry> {
        self.change(fingerprint, |d, key, now| d.deny(key, now))
            .await
    }

    /// Withdraw an approval; open link connections of that engine are cut
    /// at their next request.
    pub async fn revoke(&self, fingerprint: &str) -> Result<EngineEntry> {
        self.change(fingerprint, |d, key, now| d.revoke(key, now))
            .await
    }

    /// Resolve `fingerprint` and apply `op` to that key.
    ///
    /// First a dry run on the current snapshot, which touches nothing on
    /// disk: an unknown fingerprint or a refused change (e.g. "already
    /// denied") fails without creating the home or the lock file. Then the
    /// real run under the store's locks, resolving again (the file may have
    /// changed in between).
    async fn change<F>(&self, fingerprint: &str, op: F) -> Result<EngineEntry>
    where
        F: Fn(&mut Approvals, &PublicKey, u64) -> Result<()> + Send + Sync + 'static,
    {
        let mut dry = (*self.store.snapshot().await?).clone();
        let key = dry.resolve(fingerprint)?;
        op(&mut dry, &key, 0)?;
        let fp = fingerprint.to_owned();
        self.store
            .update(move |d, now| {
                let key = d.resolve(&fp)?;
                op(d, &key, now)?;
                Ok((EngineEntry::of(d, &key), true))
            })
            .await?
            .ok_or_else(|| NestError::UnknownEngine {
                fingerprint: fingerprint.to_owned(),
            })
    }
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// How to start an engine.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub paths: Paths,
    pub ray: RayClient,
    /// Name and Rayfish endpoint id this engine claims in link handshakes.
    /// `None`: learned from Rayfish `Status` (tests set it; no Rayfish there).
    pub local: Option<LocalInfo>,
    /// Who may connect and own `run/`. Only `Boundary::default()` outside
    /// tests (overrides need the `test-boundary` feature).
    pub boundary: Boundary,
    /// Control socket caps and timeouts.
    pub control: Limits,
    /// Most link connections at once (handshaking or authenticated).
    pub max_link_connections: usize,
    pub link: LinkConfig,
    pub poll_interval: Duration,
    /// Clipboard backend, watcher timing and dial deadlines (S8).
    pub clip: ClipOptions,
}

impl EngineConfig {
    pub fn new(paths: Paths, ray: RayClient) -> Self {
        Self {
            paths,
            ray,
            local: None,
            boundary: Boundary::default(),
            control: Limits::default(),
            max_link_connections: 32,
            link: LinkConfig::default(),
            poll_interval: POLL_INTERVAL,
            clip: ClipOptions::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

/// The engine's link handler. Ping is answered by [`LinkServer`] itself;
/// the server has checked the peer's approval before any method runs.
#[derive(Debug)]
pub struct EngineLinkHandler {
    clip: Arc<ClipSync>,
}

impl EngineLinkHandler {
    pub fn new(clip: Arc<ClipSync>) -> Self {
        Self { clip }
    }
}

impl LinkHandler for EngineLinkHandler {
    /// S9: this machine's listening TCP ports. The link server calls it for
    /// approved engines only.
    async fn list_services(
        &self,
        _peer: &crate::link::LinkPeer,
    ) -> std::result::Result<crate::link::rpc::ServiceList, crate::link::rpc::RpcError> {
        crate::services::list_for_link().await
    }

    fn clipboard_push(
        &self,
        peer: &LinkPeer,
        push: ClipboardPush,
    ) -> impl Future<Output = std::result::Result<(), RpcError>> + Send {
        self.clip.receive(peer, push)
    }

    fn clipboard_get(
        &self,
        peer: &LinkPeer,
    ) -> impl Future<Output = std::result::Result<ClipboardContent, RpcError>> + Send {
        self.clip.serve_get(peer)
    }
}

struct Fetched {
    at: Instant,
    result: std::result::Result<Arc<Overview>, String>,
}

struct LinkState {
    /// The local info is final (given, or learned from Rayfish).
    known: bool,
    local: LocalInfo,
    server: LinkServer<EngineLinkHandler>,
}

struct Inner {
    paths: Paths,
    identity: Arc<Identity>,
    approvals: ApprovalsApi,
    ray: RayClient,
    poll_interval: Duration,
    link_config: LinkConfig,
    started: Instant,
    /// Number of users (open control connections + link sessions).
    activity: watch::Sender<usize>,
    peers: Mutex<Option<Fetched>>,
    /// One Rayfish refresh at a time.
    refresh: tokio::sync::Mutex<()>,
    link: RwLock<LinkState>,
    link_handler: Arc<EngineLinkHandler>,
    clip: Arc<ClipSync>,
    control_stats: Arc<ServerStats>,
    link_stats: Arc<ServerStats>,
}

/// Handle on a running engine. Cheap to clone. Its methods are the control
/// protocol; a UI calls them in-process.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("home", &self.inner.paths.home())
            .field("fingerprint", &self.inner.identity.fingerprint())
            .finish_non_exhaustive()
    }
}

/// Marks the engine as in use while alive (the peer cache polls Rayfish).
pub struct ActivityGuard {
    tx: watch::Sender<usize>,
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        self.tx.send_modify(|n| *n = n.saturating_sub(1));
    }
}

impl Engine {
    /// Check `home` and `run/`, take the single-instance lock, load (or
    /// create) the identity, bind both sockets and start serving.
    ///
    /// Refused: `run/` (or home) a symlink, not private, or owned by another
    /// uid; another engine holding the lock (`EngineAlreadyRunning`); a live
    /// socket at either path.
    pub async fn start(config: EngineConfig) -> Result<EngineHandle> {
        let paths = config.paths.clone();
        let owner = config.boundary.owner_uid;
        let (lock, identity, clip_settings) = {
            let paths = paths.clone();
            tokio::task::spawn_blocking(move || -> Result<(InstanceLock, Identity, ClipSettings)> {
                private_fs::ensure_private_dir(paths.home())?;
                prepare_run_dir(&paths.run_dir(), owner)?;
                let lock = InstanceLock::acquire(&paths)?;
                let identity = Identity::load_or_create(&paths)?;
                // Unreadable settings keep auto mode off (fail closed).
                let clip_settings = ClipSettings::load(&paths).unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "clipboard settings unreadable; auto mode stays off");
                    ClipSettings::default()
                });
                Ok((lock, identity, clip_settings))
            })
            .await
            .map_err(|e| NestError::Io(std::io::Error::other(format!("engine start: {e}"))))??
        };
        let identity = Arc::new(identity);
        let store = ApprovalStore::new(&paths);
        let clip = Arc::new(ClipSync::new(
            paths.clone(),
            config.ray.clone(),
            identity.clone(),
            store.clone(),
            config.clip.clone(),
            clip_settings.auto,
        )?);
        if clip.auto() {
            // Saved on: what is on the clipboard now was not copied for us to send.
            clip.take_baseline().await;
        }
        let link_handler = Arc::new(EngineLinkHandler::new(clip.clone()));
        let (local, known) = match config.local.clone() {
            Some(l) => (l, true),
            None => (
                LocalInfo {
                    name: String::new(),
                    endpoint_id: String::new(),
                },
                false,
            ),
        };
        let server = LinkServer::new(
            identity.clone(),
            local.clone(),
            store.clone(),
            link_handler.clone(),
            config.link.clone(),
        );
        let (activity, _) = watch::channel(0usize);
        let engine = Engine {
            inner: Arc::new(Inner {
                paths: paths.clone(),
                identity,
                approvals: ApprovalsApi::new(store),
                ray: config.ray.clone(),
                poll_interval: config.poll_interval,
                link_config: config.link.clone(),
                started: Instant::now(),
                activity,
                peers: Mutex::new(None),
                refresh: tokio::sync::Mutex::new(()),
                link: RwLock::new(LinkState {
                    known,
                    local,
                    server,
                }),
                link_handler,
                clip,
                control_stats: Arc::new(ServerStats::default()),
                link_stats: Arc::new(ServerStats::default()),
            }),
        };

        let control = bind_socket(&paths.control_socket()).await?;
        let link = match bind_socket(&paths.link_socket()).await {
            Ok(l) => l,
            Err(e) => {
                control.file.remove();
                return Err(e);
            }
        };
        let cancel = CancellationToken::new();
        let mut tasks = Vec::new();

        let e = engine.clone();
        let limits = config.control.clone();
        let stats = engine.inner.control_stats.clone();
        tasks.push(tokio::spawn(accept_loop(
            control.listener,
            AcceptConfig {
                what: "control",
                boundary: config.boundary.clone(),
                max_connections: config.control.max_connections,
                busy_reply: Some(busy_frame()),
                stats: stats.clone(),
            },
            cancel.clone(),
            move |stream| serve_control(stream, e.clone(), limits.clone(), stats.clone()),
        )));

        let e = engine.clone();
        tasks.push(tokio::spawn(accept_loop(
            link.listener,
            AcceptConfig {
                what: "link",
                boundary: config.boundary.clone(),
                max_connections: config.max_link_connections,
                busy_reply: None,
                stats: engine.inner.link_stats.clone(),
            },
            cancel.clone(),
            move |stream| {
                let e = e.clone();
                async move {
                    let _active = e.activity();
                    let server = e.link_server().await;
                    if let Err(err) = server.serve(stream).await {
                        tracing::debug!(error = %err, "link: connection ended");
                    }
                }
            },
        )));

        tasks.push(tokio::spawn(poll_loop(engine.clone(), cancel.clone())));
        tasks.push(tokio::spawn(clip::watcher::run(
            engine.inner.clip.clone(),
            engine.clone(),
            cancel.clone(),
        )));

        tracing::info!(
            fingerprint = %engine.inner.identity.fingerprint(),
            "engine started"
        );
        Ok(EngineHandle {
            engine,
            cancel,
            tasks,
            sockets: vec![control.file, link.file],
            _lock: Some(lock),
        })
    }

    pub fn paths(&self) -> &Paths {
        &self.inner.paths
    }

    pub fn identity(&self) -> &Arc<Identity> {
        &self.inner.identity
    }

    pub fn approvals(&self) -> &ApprovalsApi {
        &self.inner.approvals
    }

    /// The info this engine claims in link handshakes right now.
    pub fn local_info(&self) -> LocalInfo {
        let g = self.inner.link.read().unwrap_or_else(|e| e.into_inner());
        g.local.clone()
    }

    /// Counters of the control socket (tests, diagnostics).
    pub fn control_stats(&self) -> &ServerStats {
        &self.inner.control_stats
    }

    /// Counters of the link socket (tests, diagnostics).
    pub fn link_stats(&self) -> &ServerStats {
        &self.inner.link_stats
    }

    /// Mark the engine as in use until the guard drops (Rayfish is polled
    /// meanwhile).
    pub fn activity(&self) -> ActivityGuard {
        self.inner.activity.send_modify(|n| *n += 1);
        ActivityGuard {
            tx: self.inner.activity.clone(),
        }
    }

    /// Last Rayfish overview, if one was fetched successfully.
    pub fn peers(&self) -> Option<Arc<Overview>> {
        let g = self.inner.peers.lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref().and_then(|f| f.result.as_ref().ok().cloned())
    }

    /// Refresh the peer cache unless it is younger than `max_age`.
    async fn refresh_peers(&self, max_age: Duration) {
        let fresh = |inner: &Inner| {
            let g = inner.peers.lock().unwrap_or_else(|e| e.into_inner());
            g.as_ref().is_some_and(|f| f.at.elapsed() < max_age)
        };
        if fresh(&self.inner) {
            return;
        }
        let _one = self.inner.refresh.lock().await;
        if fresh(&self.inner) {
            return;
        }
        let result = self
            .inner
            .ray
            .overview()
            .await
            .map(Arc::new)
            .map_err(|e| e.to_string());
        if let Err(e) = &result {
            tracing::debug!(error = %e, "rayfish status failed");
        }
        *self.inner.peers.lock().unwrap_or_else(|e| e.into_inner()) = Some(Fetched {
            at: Instant::now(),
            result,
        });
    }

    /// The link server to use for a new connection. While our own name and
    /// endpoint id are unknown (Rayfish not reached yet), try Rayfish first.
    async fn link_server(&self) -> LinkServer<EngineLinkHandler> {
        {
            let g = self.inner.link.read().unwrap_or_else(|e| e.into_inner());
            if g.known {
                return g.server.clone();
            }
        }
        self.refresh_peers(Duration::from_secs(2)).await;
        let mut g = self.inner.link.write().unwrap_or_else(|e| e.into_inner());
        if !g.known
            && let Some(o) = self.peers()
        {
            let local = LocalInfo {
                name: clean(o.my_hostname().unwrap_or_default(), MAX_NAME_LEN),
                endpoint_id: clean(&o.endpoint_id, MAX_ENDPOINT_ID_LEN),
            };
            g.server = LinkServer::new(
                self.inner.identity.clone(),
                local.clone(),
                self.inner.approvals.store().clone(),
                self.inner.link_handler.clone(),
                self.inner.link_config.clone(),
            );
            g.local = local;
            g.known = true;
        }
        g.server.clone()
    }

    /// Engine state for `nestwork engine status`. Refreshes Rayfish if the
    /// cached answer is older than the poll interval.
    pub async fn status(&self) -> Result<EngineStatus> {
        let _active = self.activity();
        self.refresh_peers(self.inner.poll_interval).await;
        let rayfish = {
            let g = self.inner.peers.lock().unwrap_or_else(|e| e.into_inner());
            match g.as_ref() {
                Some(Fetched { at, result: Ok(o) }) => RayfishState {
                    reachable: true,
                    detail: o.daemon_version.clone(),
                    endpoint_id: o.endpoint_id.clone(),
                    mesh_machines: Some(o.machines.len()),
                    age_secs: at.elapsed().as_secs(),
                },
                Some(Fetched { at, result: Err(e) }) => RayfishState {
                    reachable: false,
                    detail: e.clone(),
                    age_secs: at.elapsed().as_secs(),
                    ..RayfishState::default()
                },
                None => RayfishState::default(),
            }
        };
        let d = self.inner.approvals.store().snapshot().await?;
        Ok(EngineStatus {
            fingerprint: self.inner.identity.fingerprint(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            pid: std::process::id(),
            uptime_secs: self.inner.started.elapsed().as_secs(),
            control_socket: self.inner.paths.control_socket(),
            link_socket: self.inner.paths.link_socket(),
            rayfish,
            approved: d.approved.len(),
            pending: d.pending.len(),
        })
    }

    pub async fn pending(&self) -> Result<Vec<EngineEntry>> {
        self.inner.approvals.pending().await
    }

    pub async fn machines(&self) -> Result<Vec<EngineEntry>> {
        self.inner.approvals.machines().await
    }

    pub async fn lookup(&self, fingerprint: &str) -> Result<EngineEntry> {
        self.inner.approvals.lookup(fingerprint).await
    }

    pub async fn approve(&self, fingerprint: &str, name: Option<&str>) -> Result<EngineEntry> {
        let e = self.inner.approvals.approve(fingerprint, name).await?;
        tracing::info!(fingerprint = %e.fingerprint, "engine approved");
        Ok(e)
    }

    pub async fn deny(&self, fingerprint: &str) -> Result<EngineEntry> {
        let e = self.inner.approvals.deny(fingerprint).await?;
        tracing::info!(fingerprint = %e.fingerprint, "engine denied");
        Ok(e)
    }

    pub async fn revoke(&self, fingerprint: &str) -> Result<EngineEntry> {
        let e = self.inner.approvals.revoke(fingerprint).await?;
        tracing::info!(fingerprint = %e.fingerprint, "engine revoked");
        Ok(e)
    }

    /// Run one control request: the serialized form of the methods above.
    pub async fn handle(&self, req: ControlRequest) -> ControlResponse {
        let entry = |r: Result<EngineEntry>| r.map(|entry| ControlResponse::Entry { entry });
        let entries =
            |r: Result<Vec<EngineEntry>>| r.map(|entries| ControlResponse::Entries { entries });
        let res = match req {
            ControlRequest::Status => self.status().await.map(ControlResponse::Status),
            ControlRequest::Pending => entries(self.pending().await),
            ControlRequest::Machines => entries(self.machines().await),
            ControlRequest::Lookup { fingerprint } => entry(self.lookup(&fingerprint).await),
            ControlRequest::Approve { fingerprint, name } => {
                entry(self.approve(&fingerprint, name.as_deref()).await)
            }
            ControlRequest::Deny { fingerprint } => entry(self.deny(&fingerprint).await),
            ControlRequest::Revoke { fingerprint } => entry(self.revoke(&fingerprint).await),
            ControlRequest::ClipPush { peer } => {
                self.clip_push(&peer).await.map(ControlResponse::ClipDone)
            }
            ControlRequest::ClipPull { peer } => {
                self.clip_pull(&peer).await.map(ControlResponse::ClipDone)
            }
            ControlRequest::ClipAuto { on } => self.clip_auto(on).await.map(ControlResponse::Clip),
            ControlRequest::ClipStatus => Ok(ControlResponse::Clip(self.clip_status())),
            ControlRequest::ListServices { peer } => self
                .list_services(&peer)
                .await
                .map(ControlResponse::Services),
            ControlRequest::Unknown => {
                return ControlResponse::Error(ControlError::new(
                    ControlErrorCode::Unsupported,
                    "this engine does not know that request; is it older than the CLI?",
                ));
            }
        };
        res.unwrap_or_else(|e| ControlResponse::Error(ControlError::from_nest(&e)))
    }
}

// ---------------------------------------------------------------------------
// Clipboard (S8)
// ---------------------------------------------------------------------------

impl Engine {
    /// The engine's clipboard state (tests, diagnostics).
    pub fn clip(&self) -> &Arc<ClipSync> {
        &self.inner.clip
    }

    /// `name` in Rayfish status now, and the identity to claim when dialing it.
    async fn machine_to_dial(&self, name: &str) -> Result<(Machine, LocalInfo)> {
        let overview = self.inner.ray.overview().await?;
        let machine = overview.find(name)?.clone();
        Ok((machine, self.dial_identity().await))
    }

    /// Our link identity, learned from Rayfish first if still unknown.
    async fn dial_identity(&self) -> LocalInfo {
        let _ = self.link_server().await;
        self.local_info()
    }

    /// `nestwork clip push <peer>`: send this machine's clipboard text.
    pub async fn clip_push(&self, peer: &str) -> Result<ClipReport> {
        let _active = self.activity();
        self.inner.clip.push_to(self.machine_to_dial(peer)).await
    }

    /// `nestwork clip pull <peer>`: set this machine's clipboard to the peer's text.
    pub async fn clip_pull(&self, peer: &str) -> Result<ClipReport> {
        let _active = self.activity();
        let (machine, local) = self.machine_to_dial(peer).await?;
        self.inner.clip.pull(&machine, &local).await
    }

    /// `nestwork clip auto on|off`: saved in `clip.toml`, kept across restarts.
    pub async fn clip_auto(&self, on: bool) -> Result<ClipStatus> {
        self.inner.clip.set_auto(on).await
    }

    pub fn clip_status(&self) -> ClipStatus {
        self.inner.clip.status()
    }
}

// ---------------------------------------------------------------------------
// Services of another machine (S9)
// ---------------------------------------------------------------------------

impl Engine {
    /// `nestwork services <peer>`: the peer engine's listening services,
    /// asked over nest-link like `clip pull`. The peer answers approved
    /// engines only (`NotApproved` names our fingerprint), and we use the
    /// answer only from an engine approved here (by key). Every step has a
    /// deadline (Rayfish client, dial, link read/write;
    /// [`DialOptions::call_timeout`](crate::link::DialOptions::call_timeout));
    /// the link is closed in the background, bounded.
    pub async fn list_services(&self, peer: &str) -> Result<PeerServices> {
        let _active = self.activity();
        let (machine, local) = self.machine_to_dial(peer).await?;
        let dialer = self.inner.clip.dialer();
        let mut link = dialer.dial(&machine, &local).await?;
        let label = link.label().to_owned();
        let res = async {
            dialer
                .ensure_approved(&link, &machine, "nothing was listed", NestError::Services)
                .await?;
            services::remote(&mut link).await
        }
        .await;
        dialer.close_later(link);
        let list = res?;
        tracing::info!(peer = %label, count = list.len(), "services listed");
        Ok(PeerServices::new(label, &list))
    }
}

/// Auto mode sends to the machines of the (cached) Rayfish status.
impl clip::watcher::Targets for Engine {
    async fn targets(&self) -> Result<(Vec<Machine>, LocalInfo)> {
        let _active = self.activity();
        self.refresh_peers(self.inner.poll_interval).await;
        let machines = self.peers().map(|o| o.machines.clone()).ok_or_else(|| {
            NestError::Engine("Rayfish status is not available; is Rayfish running?".into())
        })?;
        Ok((machines, self.dial_identity().await))
    }
}

/// Poll Rayfish every `poll_interval` while the engine is in use.
async fn poll_loop(engine: Engine, cancel: CancellationToken) {
    let mut active = engine.inner.activity.subscribe();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            r = active.wait_for(|n| *n > 0) => if r.is_err() { return },
        }
        // A silent Rayfish must not hold up shutdown until its timeout.
        let max_age = engine
            .inner
            .poll_interval
            .saturating_sub(Duration::from_millis(1));
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = engine.refresh_peers(max_age) => {}
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(engine.inner.poll_interval) => {}
        }
    }
}

/// A running engine. [`EngineHandle::shutdown`] stops it and removes both
/// sockets; dropping it does the same without waiting for the tasks.
pub struct EngineHandle {
    engine: Engine,
    cancel: CancellationToken,
    tasks: Vec<JoinHandle<()>>,
    sockets: Vec<SocketFile>,
    _lock: Option<InstanceLock>,
}

impl std::fmt::Debug for EngineHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineHandle")
            .field("engine", &self.engine)
            .finish_non_exhaustive()
    }
}

impl EngineHandle {
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Stop accepting, end every connection, remove both sockets, release
    /// the lock.
    pub async fn shutdown(mut self) {
        self.cancel.cancel();
        for t in std::mem::take(&mut self.tasks) {
            let _ = tokio::time::timeout(Duration::from_secs(5), t).await;
        }
        self.remove_sockets();
        tracing::info!("engine stopped");
    }

    fn remove_sockets(&mut self) {
        for s in std::mem::take(&mut self.sockets) {
            s.remove();
        }
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
        for t in &self.tasks {
            t.abort();
        }
        self.remove_sockets();
    }
}

impl Engine {
    /// Current number of users: open control connections and link
    /// sessions (tests, diagnostics).
    pub fn active_users(&self) -> usize {
        *self.inner.activity.borrow()
    }

    /// Control connections being served now (tests).
    pub fn active_control_connections(&self) -> usize {
        self.inner.control_stats.active.load(Ordering::SeqCst)
    }
}
