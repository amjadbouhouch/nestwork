//! `Engine` API used by the control server, the CLI and (later) the UI. Slice S6.
//!
//! One engine per home ([`Engine::start`]) owns:
//! - this machine's [`Identity`] and its one [`ApprovalStore`] (clones share
//!   its mutex; other processes are kept in step by the approvals file lock);
//! - a peer cache: Rayfish `Status`, polled every [`EngineConfig::poll_interval`]
//!   only while something uses the engine (a control connection is open or a
//!   link session is active);
//! - `run/control.sock` (local control, see [`crate::control`]) and
//!   `run/link.sock` (nest-link, served by [`LinkServer`]). Windows: a
//!   named pipe recorded in `run/control.pipe` instead of the control socket,
//!   and no link socket yet (X-W3).
//!
//! - Windows: the IPv4 bridge ([`crate::services::bridge`], NW-60) when
//!   [`EngineConfig::ipv4_bridge`] is set: mesh connections to programs that
//!   listen on IPv4 only, on open networks.
//!
//! - the OS answer ([`crate::services::device_os`], M-R5) when
//!   [`EngineConfig::device_os`] is set: this machine's OS for peers that
//!   ask, on its mesh addresses (checked every `device_os::RESCAN` with
//!   its own Rayfish `Status` read, also while nobody uses the engine), and
//!   asking connected peers theirs ([`EngineView::peer_os`]); with
//!   [`EngineConfig::device_os_rule`], the Rayfish firewall rule that lets
//!   the machines on each network reach it ([`device_os::rule`], M-R6).
//!
//! - auto-accept of files ([`crate::ray::receive`], F-2) when
//!   [`EngineConfig::receive`] is set: every 3 s it reads Rayfish's file
//!   lists and, unless "Require approval" is on, saves the files offered to
//!   this machine into the user's Downloads (also while nobody uses the
//!   engine); [`EngineView::receive`] shows it.
//!
//! - a state version for menus ([`Engine::view`], [`Engine::watch`]): bumped
//!   only when what a menu shows changed (the polled overview, the Rayfish
//!   error, engine approvals), published on a `tokio::sync::watch` channel so
//!   every waiting long-poll wakes at once.
//!
//! The public methods of [`Engine`] are the control protocol: every
//! [`ControlRequest`] maps to one of them ([`Engine::handle`]). The approval
//! calls live in [`ApprovalsApi`] so the CLI can run them on the file when no
//! engine is running (the file lock makes that safe).

use std::collections::BTreeMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::approvals::{ApprovalStore, Approvals, MAX_ENDPOINT_ID_LEN, MAX_NAME_LEN, clean};
use crate::clip::{self, ClipOptions, ClipReport, ClipSettings, ClipStatus, ClipSync};
use crate::config::Paths;
use crate::control::server::{
    AcceptConfig, BoundSocket, Boundary, InstanceLock, Limits, ServerStats, accept_loop,
    prepare_run_dir_owned, serve_control,
};
#[cfg(windows)]
use crate::control::server::{bind_pipe, busy_reply};
#[cfg(unix)]
use crate::control::server::{bind_socket, busy_frame};
#[cfg(windows)]
use crate::control::transport::pipe::Proof;
use crate::control::{
    ControlError, ControlErrorCode, ControlRequest, ControlResponse, MAX_RESPONSE,
};
use crate::error::{NestError, Result};
use crate::identity::{Identity, PublicKey, private_fs};
use crate::link::rpc::{ClipboardContent, ClipboardPush, RpcError};
use crate::link::{LinkConfig, LinkHandler, LinkPeer, LinkServer, LocalInfo};
use crate::ray::receive::{self, ReceiveOptions, ReceiveView, Receiver};
use crate::ray::transfer::AcceptWatch;
use crate::ray::{Machine, Overview, RayClient};
use crate::services::bridge::BridgeStatus;
use crate::services::bridge::run::BridgeHandle;
use crate::services::device_os::{self, DeviceOs, ProbeBook, ServerHandle};
use crate::services::{self, PeerServices};

/// Default Rayfish poll period while the engine is in use.
pub const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Longest a [`Engine::watch`] long-poll waits (server-side cap; a client's
/// value is clamped to it). Below the client's 30 s reply timeout
/// ([`WATCH_REPLY_TIMEOUT`](crate::control::client::WATCH_REPLY_TIMEOUT)).
pub const WATCH_MAX_WAIT: Duration = Duration::from_secs(25);

/// Room left in a control frame for the `View` tag and map header.
const VIEW_FRAME_SLACK: usize = 1024;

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
    /// The nest-link socket; `None` when the engine has none (Windows until
    /// X-W3). Left out of the map when `None`, so an older CLI reading a
    /// Unix engine still gets the path it expects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_socket: Option<PathBuf>,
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

/// What a menu shows, as of `version` (`Overview` / `Watch` reply).
///
/// Every field defaults, so a newer client reads an older engine's reply.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EngineView {
    /// State version. Bumped by one for every change of the fields below;
    /// the same version always means the same content. It starts at the
    /// engine's start time in ms, so a restarted engine's versions are
    /// above the ones a client saw from the engine before.
    #[serde(default)]
    pub version: u64,
    /// The last Rayfish `Status`. `None` when Rayfish could not be read
    /// (`ray_error` says why) or has not been asked yet.
    ///
    /// RTTs (`Machine::rtt_ms`) are as of the last change, not live: a
    /// different RTT alone is not a change (it would wake every watcher on
    /// every poll while a peer is connected). `nestwork peers` is the live view.
    #[serde(default)]
    pub overview: Option<Overview>,
    /// Why the last Rayfish `Status` failed; `None` when it worked.
    #[serde(default)]
    pub ray_error: Option<String>,
    /// Engines waiting for approval (`nestwork pending`), oldest first.
    #[serde(default)]
    pub pending_engines: Vec<EngineEntry>,
    /// Number of approved engines (`nestwork machines`).
    #[serde(default)]
    pub approved_engines: usize,
    /// Why the approvals file could not be read; the two fields above are
    /// then empty.
    #[serde(default)]
    pub approvals_error: Option<String>,
    /// `overview` was cut so the reply fits one control frame: its machine
    /// list (sorted by name) lost its tail. `total_machines` has the count.
    #[serde(default)]
    pub truncated: bool,
    /// Machines in the full overview (more than listed when `truncated`).
    #[serde(default)]
    pub total_machines: usize,
    /// M-R5: what each peer's Nestwork answered when asked its OS, by
    /// endpoint id ([`crate::services::device_os`]); only peers that
    /// answered. Empty while Rayfish is on standby, and from an engine that
    /// does not ask (older, or [`EngineConfig::device_os`] off).
    #[serde(default)]
    pub peer_os: BTreeMap<String, DeviceOs>,
    /// F-2: the engine's receiving (Require approval, why offers wait,
    /// received files). `None` from an engine that does not accept files on
    /// its own (older, or [`EngineConfig::receive`] off).
    #[serde(default)]
    pub receive: Option<Box<ReceiveView>>,
}

impl EngineView {
    /// For display on the client: text that crossed the socket loses its
    /// control characters (the engine cleaned it already; this is the second
    /// fence, as for errors and services).
    pub fn cleaned(mut self) -> Self {
        use crate::ray::model::clean_text;
        let msg = |s: &mut Option<String>| {
            if let Some(t) = s.as_mut() {
                *t = clean(t, 2000);
            }
        };
        msg(&mut self.ray_error);
        msg(&mut self.approvals_error);
        for e in &mut self.pending_engines {
            e.fingerprint = clean(&e.fingerprint, MAX_ENDPOINT_ID_LEN);
            e.name = clean(&e.name, MAX_NAME_LEN);
            e.endpoint_id = clean(&e.endpoint_id, MAX_ENDPOINT_ID_LEN);
        }
        if let Some(o) = self.overview.as_mut() {
            for t in [&mut o.endpoint_id, &mut o.short_id, &mut o.daemon_version] {
                *t = clean_text(t);
            }
            for n in &mut o.networks {
                n.name = clean_text(&n.name);
                n.role = clean_text(&n.role);
                if let Some(h) = n.my_hostname.as_mut() {
                    *h = clean_text(h);
                }
            }
            for n in &mut o.pending_networks {
                *n = clean_text(n);
            }
            for (n, reason) in &mut o.inactive_networks {
                *n = clean_text(n);
                if let Some(r) = reason.as_mut() {
                    *r = clean_text(r);
                }
            }
            for m in &mut o.machines {
                m.endpoint_id = clean_text(&m.endpoint_id);
                m.short_id = clean_text(&m.short_id);
                if let Some(h) = m.hostname.as_mut() {
                    *h = clean_text(h);
                }
                if let Some(u) = m.user_identity.as_mut() {
                    *u = clean_text(u);
                }
                for n in &mut m.networks {
                    n.name = clean_text(&n.name);
                }
            }
        }
        self.keep_listed_os();
        self.receive = self.receive.map(|r| Box::new(r.cleaned()));
        self
    }

    /// Drop OS answers of machines the overview does not list.
    fn keep_listed_os(&mut self) {
        let listed: std::collections::BTreeSet<&str> = self
            .overview
            .iter()
            .flat_map(|o| o.machines.iter().map(|m| m.endpoint_id.as_str()))
            .collect();
        self.peer_os.retain(|id, _| listed.contains(id.as_str()));
    }
}

/// What decides whether a view changed: `view` without RTTs. Every other
/// field counts (state, link type, networks, approvals, errors).
fn compared(view: &EngineView) -> EngineView {
    let mut v = view.clone();
    if let Some(o) = v.overview.as_mut() {
        for m in &mut o.machines {
            m.rtt_ms = None;
        }
    }
    v
}

/// Encoded size of `view` (as a frame body), or `usize::MAX` if it does not
/// encode within the codec's limit.
fn encoded_len(view: &EngineView) -> usize {
    crate::link::codec::encode(view).map_or(usize::MAX, |b| b.len())
}

/// `view` as it may go on the wire: unchanged if its reply fits one control
/// frame ([`MAX_RESPONSE`]), else with the fewest machines dropped from the
/// end of the (name-sorted) list, `truncated` set. Should even no machine
/// fit (absurd network lists), the network lists go too.
fn fit_view(mut view: EngineView) -> EngineView {
    let budget = MAX_RESPONSE - VIEW_FRAME_SLACK;
    view.total_machines = view.overview.as_ref().map_or(0, |o| o.machines.len());
    if encoded_len(&view) <= budget {
        return view;
    }
    view.truncated = true;
    let all = match view.overview.as_mut() {
        Some(o) => std::mem::take(&mut o.machines),
        None => return view,
    };
    let all_os = std::mem::take(&mut view.peer_os);
    let with = |view: &mut EngineView, n: usize| {
        if let Some(o) = view.overview.as_mut() {
            o.machines = all[..n].to_vec();
        }
        // OS answers go with their machines.
        view.peer_os = all[..n]
            .iter()
            .filter_map(|m| all_os.get_key_value(&m.endpoint_id))
            .map(|(k, v)| (k.clone(), *v))
            .collect();
    };
    // Largest n in 0..=len that fits; 0 fits or nothing does.
    let (mut lo, mut hi) = (0, all.len());
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        with(&mut view, mid);
        if encoded_len(&view) <= budget {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    with(&mut view, lo);
    if lo == 0
        && encoded_len(&view) > budget
        && let Some(o) = view.overview.as_mut()
    {
        o.networks.clear();
        o.pending_networks.clear();
        o.inactive_networks.clear();
    }
    view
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

/// The pending engines of `d`, oldest request first.
fn pending_entries(d: &Approvals) -> Vec<EngineEntry> {
    let mut v: Vec<EngineEntry> = d
        .pending
        .iter()
        .filter_map(|p| EngineEntry::of(d, &p.key))
        .collect();
    v.sort_by_key(|e| e.first_seen);
    v
}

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
        Ok(pending_entries(&*self.store.snapshot().await?))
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
    /// Server-side cap of one `Watch` long-poll ([`WATCH_MAX_WAIT`]).
    pub watch_max_wait: Duration,
    /// Clipboard backend, watcher timing and dial deadlines (S8).
    pub clip: ClipOptions,
    /// Run the IPv4 bridge (Windows only; ignored elsewhere, where Rayfish
    /// does it). Off in [`EngineConfig::new`] so tests never listen on a
    /// mesh address; `nestwork daemon` and the app's engine turn it on.
    /// The user's `ipv4_bridge` setting (`config.toml`) is read at each
    /// check.
    pub ipv4_bridge: bool,
    /// Serve this machine's OS on its mesh addresses and ask connected
    /// peers theirs ([`crate::services::device_os`], M-R5). Off in
    /// [`EngineConfig::new`] so tests never listen on a mesh address nor
    /// poll Rayfish while idle; `nestwork daemon` and the app's engine turn
    /// it on.
    pub device_os: bool,
    /// Keep the OS answer's firewall rule on every network this machine is
    /// on ([`device_os::rule`], orchestrator decision M-R6): checked at start
    /// and every [`device_os::rule::CHECK_INTERVAL`], with operator rights.
    /// `None` (no rule kept) in [`EngineConfig::new`]; `nestwork daemon` and
    /// the app's engine set it along with [`EngineConfig::device_os`].
    pub device_os_rule: Option<device_os::rule::RuleConfig>,
    /// Accept files on their own into Downloads unless "Require approval"
    /// is on ([`crate::ray::receive`], F-2). `None` in [`EngineConfig::new`]
    /// so tests never poll Rayfish unasked; `nestwork daemon` and the app's
    /// engine set it.
    pub receive: Option<ReceiveOptions>,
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
            watch_max_wait: WATCH_MAX_WAIT,
            clip: ClipOptions::default(),
            ipv4_bridge: false,
            device_os: false,
            device_os_rule: None,
            receive: None,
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
    /// Where clients reach us: the control socket (Unix) or the pipe's
    /// name (Windows).
    control_endpoint: PathBuf,
    /// Windows: what the engine sends first on every control connection
    /// (`control::transport::pipe::Proof`). Never logged.
    #[cfg(windows)]
    control_proof: Proof,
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
    watch_max_wait: Duration,
    /// The published view; `version` grows by one per change.
    view: watch::Sender<Arc<EngineView>>,
    /// Serializes [`Engine::update_view`]; holds the last full (not
    /// truncated) view in its compared form ([`compared`]), `None` until the
    /// first update.
    view_last: tokio::sync::Mutex<Option<EngineView>>,
    /// Cancelled when the engine stops (ends open long-polls at once).
    shutdown: CancellationToken,
    /// The IPv4 bridge, when this engine runs one (Windows); set once the
    /// engine's sockets are up.
    bridge: std::sync::OnceLock<BridgeHandle>,
    /// [`EngineConfig::device_os`].
    device_os_on: bool,
    /// Which peers to ask their OS, and their answers.
    device_os: Mutex<ProbeBook>,
    /// The OS answer's server, when it runs.
    device_os_server: std::sync::OnceLock<ServerHandle>,
    /// Auto-accept of files, when [`EngineConfig::receive`] is set.
    receiver: Option<Arc<Receiver>>,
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
    ///
    /// Windows: the control endpoint is a named pipe with a random name
    /// (`control::server::bind_pipe`; refused if the name is taken), and the
    /// engine runs without a link socket (nest-link comes with X-W3), which
    /// it logs.
    pub async fn start(config: EngineConfig) -> Result<EngineHandle> {
        let paths = config.paths.clone();
        let owner = config.boundary.owner_uid;
        let (lock, identity, clip_settings) = {
            let paths = paths.clone();
            tokio::task::spawn_blocking(move || -> Result<(InstanceLock, Identity, ClipSettings)> {
                private_fs::ensure_private_dir(paths.home())?;
                prepare_run_dir_owned(&paths.run_dir(), owner)?;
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
        let first_version = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX / 2));
        let (view, _) = watch::channel(Arc::new(EngineView {
            version: first_version,
            ..EngineView::default()
        }));
        let cancel = CancellationToken::new();
        #[cfg(unix)]
        let control_endpoint = paths.control_socket();
        #[cfg(windows)]
        let pipe_name = config.boundary.control_pipe_name()?;
        #[cfg(windows)]
        let control_endpoint = PathBuf::from(&pipe_name);
        // What this engine sends first on every control connection
        // (`transport::pipe::Proof`); new per start, kept in the record only.
        #[cfg(windows)]
        let control_proof = Proof::random()?;
        let engine = Engine {
            inner: Arc::new(Inner {
                paths: paths.clone(),
                control_endpoint,
                #[cfg(windows)]
                control_proof,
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
                watch_max_wait: config.watch_max_wait,
                view,
                view_last: tokio::sync::Mutex::new(None),
                shutdown: cancel.clone(),
                bridge: std::sync::OnceLock::new(),
                device_os_on: config.device_os,
                device_os: Mutex::new(ProbeBook::default()),
                device_os_server: std::sync::OnceLock::new(),
                receiver: config
                    .receive
                    .clone()
                    .map(|opts| Arc::new(Receiver::new(paths.clone(), opts))),
            }),
        };

        #[cfg(unix)]
        let control = bind_socket(&paths.control_socket()).await?;
        #[cfg(windows)]
        let control = bind_pipe(&paths, &pipe_name, control_proof).await?;
        #[cfg(unix)]
        let link: Option<BoundSocket> = match bind_socket(&paths.link_socket()).await {
            Ok(l) => Some(l),
            Err(e) => {
                control.close().await;
                return Err(e);
            }
        };
        #[cfg(windows)]
        let link: Option<BoundSocket> = {
            tracing::info!(
                "{}; the engine runs without it",
                crate::control::transport::LINK_NOT_YET
            );
            None
        };
        let mut tasks = Vec::new();
        let mut socket_tasks = Vec::new();

        // Each accept task removes its socket file once its listener is
        // closed (`SocketFile::remove` probes the path, so it must be).
        let e = engine.clone();
        let limits = config.control.clone();
        let stats = engine.inner.control_stats.clone();
        let accept = accept_loop(
            control.listener,
            AcceptConfig {
                what: "control",
                boundary: config.boundary.clone(),
                max_connections: config.control.max_connections,
                #[cfg(unix)]
                busy_reply: Some(busy_frame()),
                #[cfg(windows)]
                busy_reply: Some(busy_reply(&control_proof)),
                stats: stats.clone(),
            },
            cancel.clone(),
            move |stream| serve_control(stream, e.clone(), limits.clone(), stats.clone()),
        );
        let file = control.file;
        socket_tasks.push(tokio::spawn(async move {
            accept.await;
            file.remove().await;
        }));

        if let Some(link) = link {
            let e = engine.clone();
            let accept = accept_loop(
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
            );
            let file = link.file;
            socket_tasks.push(tokio::spawn(async move {
                accept.await;
                file.remove().await;
            }));
        }

        tasks.push(tokio::spawn(poll_loop(engine.clone(), cancel.clone())));
        if cfg!(windows) && config.ipv4_bridge {
            let (handle, task) = services::bridge::run::spawn(
                services::bridge::run::RaySource::new(config.ray.clone(), paths.clone()),
                services::bridge::run::Options::default(),
                cancel.child_token(),
            );
            tasks.push(task);
            let _ = engine.inner.bridge.set(handle);
        }
        if config.device_os {
            let e = engine.clone();
            let (handle, task) = device_os::serve(
                move || {
                    let e = e.clone();
                    async move {
                        // A cached reading younger than the interval will do.
                        e.refresh_peers(device_os::RESCAN.saturating_sub(Duration::from_millis(1)))
                            .await;
                        device_os::listen_addrs(e.peers().as_deref())
                    }
                },
                device_os::ServeOptions::default(),
                cancel.child_token(),
            );
            tasks.push(task);
            let _ = engine.inner.device_os_server.set(handle);
        }
        if let Some(receiver) = engine.inner.receiver.clone() {
            tasks.push(tokio::spawn(receive::run(
                receiver,
                engine.clone(),
                cancel.child_token(),
            )));
        }
        if let Some(rule) = config.device_os_rule.clone() {
            let e = engine.clone();
            tasks.push(tokio::spawn(device_os::rule::run(
                move || {
                    let e = e.clone();
                    async move {
                        // A cached reading younger than the OS answer's
                        // rescan will do (it shows a joined network as soon).
                        e.refresh_peers(device_os::RESCAN).await;
                        e.peers()
                    }
                },
                rule,
                cancel.child_token(),
            )));
        }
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
            socket_tasks,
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

    /// Where clients reach this engine: its control socket (Unix) or its
    /// control pipe's name (Windows, `\\.\pipe\nestwork-…`).
    pub fn control_endpoint(&self) -> &Path {
        &self.inner.control_endpoint
    }

    /// Windows: this engine's proof (`control::server::serve_control`).
    #[cfg(windows)]
    pub(crate) fn control_proof(&self) -> &Proof {
        &self.inner.control_proof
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
        let before = self.peers();
        *self.inner.peers.lock().unwrap_or_else(|e| e.into_inner()) = Some(Fetched {
            at: Instant::now(),
            result,
        });
        if self.inner.device_os_on {
            let after = self.peers();
            if device_os::listen_addrs(before.as_deref())
                != device_os::listen_addrs(after.as_deref())
                && let Some(server) = self.inner.device_os_server.get()
            {
                server.rescan();
            }
            self.ask_os(after.as_deref());
        }
        self.update_view().await;
    }

    /// M-R5: ask the peers [`ProbeBook::plan`] picks for this reading, each
    /// in its own task (bounded by `device_os`'s connect and reply limits,
    /// ended at shutdown). Logs no peer.
    fn ask_os(&self, reading: Option<&Overview>) {
        let jobs = self
            .inner
            .device_os
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .plan(reading, Instant::now());
        for (id, ip) in jobs {
            let e = self.clone();
            tokio::spawn(async move {
                let at = SocketAddr::new(IpAddr::V6(ip), device_os::PORT);
                let os = tokio::select! {
                    _ = e.inner.shutdown.cancelled() => None,
                    r = device_os::ask(at, device_os::CONNECT_TIMEOUT, device_os::REPLY_TIMEOUT) => r,
                };
                tracing::debug!(answered = os.is_some(), "device OS: asked a peer");
                e.inner
                    .device_os
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .finish(&id, os);
                e.update_view().await;
            });
        }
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
            control_socket: self.inner.control_endpoint.clone(),
            // Windows: no link socket yet (X-W3).
            #[cfg(unix)]
            link_socket: Some(self.inner.paths.link_socket()),
            #[cfg(windows)]
            link_socket: None,
            rayfish,
            approved: d.approved.len(),
            pending: d.pending.len(),
        })
    }

    pub async fn pending(&self) -> Result<Vec<EngineEntry>> {
        self.inner.approvals.pending().await
    }

    /// The IPv4 bridge after its last check; `running: false` when this
    /// engine runs none (not Windows, or [`EngineConfig::ipv4_bridge`] off).
    pub fn bridge(&self) -> BridgeStatus {
        self.inner
            .bridge
            .get()
            .map_or_else(BridgeStatus::default, BridgeHandle::status)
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
        self.update_view().await;
        Ok(e)
    }

    pub async fn deny(&self, fingerprint: &str) -> Result<EngineEntry> {
        let e = self.inner.approvals.deny(fingerprint).await?;
        tracing::info!(fingerprint = %e.fingerprint, "engine denied");
        self.update_view().await;
        Ok(e)
    }

    pub async fn revoke(&self, fingerprint: &str) -> Result<EngineEntry> {
        let e = self.inner.approvals.revoke(fingerprint).await?;
        tracing::info!(fingerprint = %e.fingerprint, "engine revoked");
        self.update_view().await;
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
            ControlRequest::Overview => Ok(ControlResponse::View(self.view().await)),
            ControlRequest::Watch { since, wait_ms } => Ok(ControlResponse::View(
                self.watch(since, Duration::from_millis(wait_ms)).await,
            )),
            ControlRequest::Bridge => Ok(ControlResponse::Bridge(self.bridge())),
            ControlRequest::FilesApproval { on } => {
                self.files_approval(on).await.map(ControlResponse::Receive)
            }
            ControlRequest::FilesWatch { watch } => match self.files_watch(watch) {
                Some(view) => Ok(ControlResponse::Receive(view)),
                None => {
                    return ControlResponse::Error(ControlError::new(
                        ControlErrorCode::Unsupported,
                        "this engine does not follow received files",
                    ));
                }
            },
            ControlRequest::FilesCancel { id } => match self.files_cancel(id).await {
                Some(done) => done.map(ControlResponse::Canceled),
                None => {
                    return ControlResponse::Error(ControlError::new(
                        ControlErrorCode::Unsupported,
                        "this engine does not accept files on its own",
                    ));
                }
            },
            ControlRequest::FilesCancelOffer { id } => match self.files_cancel_offer(id).await {
                Some(done) => done.map(ControlResponse::Canceled),
                None => {
                    return ControlResponse::Error(ControlError::new(
                        ControlErrorCode::Unsupported,
                        "this engine does not accept files on its own",
                    ));
                }
            },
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
// State version for menus (S-M2)
// ---------------------------------------------------------------------------

impl Engine {
    /// The view as published now (no refresh).
    pub fn current_view(&self) -> Arc<EngineView> {
        self.inner.view.borrow().clone()
    }

    /// `nestwork` menu: the current view, Rayfish refreshed first if the
    /// cached answer is older than the poll interval (as [`Engine::status`]).
    pub async fn view(&self) -> EngineView {
        let _active = self.activity();
        tokio::select! {
            _ = self.inner.shutdown.cancelled() => {}
            _ = async {
                self.refresh_peers(self.inner.poll_interval).await;
                self.update_view().await;
            } => {}
        }
        (*self.current_view()).clone()
    }

    /// Long-poll: the view as soon as its version differs from `since`
    /// (newer, or `since` from another engine run or made up: at once), else
    /// the same view after `wait` (0 or above the cap: the cap,
    /// [`EngineConfig::watch_max_wait`]). Ends at once when the engine stops.
    ///
    /// No poller of its own: the caller counts as engine activity, so the
    /// regular poll loop refreshes Rayfish every poll interval meanwhile.
    /// RTTs in the answer are as of the last change (see [`EngineView::overview`]).
    pub async fn watch(&self, since: u64, wait: Duration) -> EngineView {
        let _active = self.activity();
        let cap = self.inner.watch_max_wait;
        let wait = if wait.is_zero() { cap } else { wait.min(cap) };
        let mut rx = self.inner.view.subscribe();
        tokio::select! {
            _ = self.inner.shutdown.cancelled() => {}
            _ = tokio::time::timeout(wait, async {
                // Never computed yet: compute first, so the first answer
                // has content instead of the empty start state.
                if self.inner.view_last.lock().await.is_none() {
                    self.refresh_peers(self.inner.poll_interval).await;
                    self.update_view().await;
                }
                let _ = rx.wait_for(|v| v.version != since).await;
            }) => {}
        }
        let v = rx.borrow().clone();
        (*v).clone()
    }

    /// Rebuild the view from the peer cache and the approvals file; publish
    /// it with the next version only if it differs from the last one,
    /// RTTs not counted ([`compared`]).
    async fn update_view(&self) {
        let mut last = self.inner.view_last.lock().await;
        let full = self.build_view().await;
        let key = compared(&full);
        if last.as_ref() == Some(&key) {
            return;
        }
        let wire = fit_view(full.clone());
        self.inner.view.send_modify(|v| {
            *v = Arc::new(EngineView {
                version: v.version.saturating_add(1),
                ..wire
            });
        });
        tracing::debug!(
            version = self.inner.view.borrow().version,
            "engine view changed"
        );
        *last = Some(key);
    }

    /// The view's content (version 0, not fitted to a frame).
    async fn build_view(&self) -> EngineView {
        let (overview, ray_error) = {
            let g = self.inner.peers.lock().unwrap_or_else(|e| e.into_inner());
            match g.as_ref().map(|f| &f.result) {
                Some(Ok(o)) => (Some((**o).clone()), None),
                Some(Err(e)) => (None, Some(e.clone())),
                None => (None, None),
            }
        };
        let (pending_engines, approved_engines, approvals_error) =
            match self.inner.approvals.store().snapshot().await {
                Ok(d) => (pending_entries(&d), d.approved.len(), None),
                Err(e) => (Vec::new(), 0, Some(e.to_string())),
            };
        let peer_os = self
            .inner
            .device_os
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shown();
        let mut view = EngineView {
            version: 0,
            overview,
            ray_error,
            pending_engines,
            approved_engines,
            approvals_error,
            truncated: false,
            total_machines: 0,
            peer_os,
            receive: self.inner.receiver.as_ref().map(|r| Box::new(r.view())),
        };
        view.keep_listed_os();
        view
    }
}

// ---------------------------------------------------------------------------
// Receiving files (F-2)

impl Engine {
    /// `nestwork files approval on|off`, the Files page's switch: save
    /// "Require approval" in `files.toml` and check again at once. An engine
    /// without auto-accept saves the file only (it applies when one runs).
    pub async fn files_approval(&self, on: bool) -> Result<ReceiveView> {
        let view = match &self.inner.receiver {
            Some(r) => r.set_require_approval(on).await?,
            None => {
                receive::save_setting(&self.inner.paths, on).await?;
                ReceiveView {
                    require_approval: on,
                    ..ReceiveView::default()
                }
            }
        };
        tracing::info!(on, "require approval for files set");
        self.update_view().await;
        Ok(view)
    }

    /// Follow a receive an app or CLI accept left running and mark its file
    /// when done (F-2). None without auto-accept.
    pub fn files_watch(&self, watch: AcceptWatch) -> Option<ReceiveView> {
        self.inner.receiver.as_ref().map(|r| r.watch(watch))
    }

    /// Stop the receive `id` and reject its offer (F-3,
    /// [`receive::cancel_receive`]); auto-accept holds that offer
    /// meanwhile and never saves it on its own. None without auto-accept.
    pub async fn files_cancel(&self, id: u64) -> Option<Result<receive::ReceiveCanceled>> {
        let r = self.inner.receiver.as_ref()?;
        let done = r.cancel(id).await;
        self.update_view().await;
        Some(done)
    }

    /// Reject the waiting offer `id` (F-3, a queued offer's Cancel,
    /// [`receive::cancel_offer`]): auto-accept never saves it on its own,
    /// from before the reject. None without auto-accept.
    pub async fn files_cancel_offer(&self, id: u64) -> Option<Result<receive::ReceiveCanceled>> {
        let r = self.inner.receiver.as_ref()?;
        let done = r.cancel_offer(id).await;
        self.update_view().await;
        Some(done)
    }
}

/// Auto-accept reads Rayfish's status through the engine's cache.
impl receive::ReceiveHost for Engine {
    async fn rayfish(&self) -> receive::Rayfish {
        self.refresh_peers(receive::RECEIVE_EVERY).await;
        match self.peers() {
            Some(o) if o.active => receive::Rayfish::Active,
            Some(_) => receive::Rayfish::Standby,
            None => receive::Rayfish::Unknown,
        }
    }

    fn overview(&self) -> Option<Arc<Overview>> {
        self.peers()
    }

    async fn changed(&self) {
        self.update_view().await;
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
            _ = async {
                engine.refresh_peers(max_age).await;
                // Approvals change without a Rayfish change too (a new
                // pending engine, a write by another process).
                engine.update_view().await;
            } => {}
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(engine.inner.poll_interval) => {}
        }
    }
}

/// A running engine. [`EngineHandle::shutdown`] stops it and removes both
/// sockets; dropping it does the same without waiting for the tasks (the
/// sockets are then removed by their accept tasks as they end, if the
/// runtime still runs; a socket left behind is removed at the next start).
pub struct EngineHandle {
    engine: Engine,
    cancel: CancellationToken,
    tasks: Vec<JoinHandle<()>>,
    /// Accept loops; each removes its socket file after closing its
    /// listener, so they are cancelled, never aborted.
    socket_tasks: Vec<JoinHandle<()>>,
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
        let tasks = std::mem::take(&mut self.socket_tasks)
            .into_iter()
            .chain(std::mem::take(&mut self.tasks));
        for t in tasks {
            let _ = tokio::time::timeout(Duration::from_secs(5), t).await;
        }
        tracing::info!("engine stopped");
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
        for t in &self.tasks {
            t.abort();
        }
        // `socket_tasks` end on the cancel and remove their sockets.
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

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use super::*;
    use crate::control::ControlResponse;
    use crate::link::codec::{decode, encode};
    use crate::ray::model::{MAX_TEXT_CHARS, NetworkInfo};
    use crate::ray::{Conn, MachineNetwork, Online};

    /// `link_socket` on the wire: a path stays a plain string (what a
    /// v0.1.0 CLI, whose field is a `PathBuf`, reads), `None` is left out of
    /// the map, and a map without it reads as `None`.
    #[test]
    fn status_link_socket_wire_format_stays_readable() {
        #[derive(Deserialize)]
        struct V010 {
            link_socket: PathBuf,
        }
        let s = EngineStatus {
            fingerprint: "nest:AAAA-BBBB-CCCC-DDDD-EEEE".into(),
            version: "0.1.0".into(),
            pid: 42,
            uptime_secs: 1,
            control_socket: "/h/run/control.sock".into(),
            link_socket: Some("/h/run/link.sock".into()),
            rayfish: RayfishState::default(),
            approved: 0,
            pending: 0,
        };
        let bytes = encode(&s).unwrap();
        let old: V010 = decode(&bytes).unwrap();
        assert_eq!(old.link_socket, PathBuf::from("/h/run/link.sock"));
        assert_eq!(decode::<EngineStatus>(&bytes).unwrap(), s);

        let none = EngineStatus {
            link_socket: None,
            ..s
        };
        let bytes = encode(&none).unwrap();
        assert!(!bytes.windows(11).any(|w| w == b"link_socket"), "{bytes:?}");
        assert_eq!(decode::<EngineStatus>(&bytes).unwrap(), none);
    }

    fn machine(i: usize, hostname: String, networks: usize) -> Machine {
        Machine {
            endpoint_id: format!("{i:064x}"),
            short_id: format!("{i:010x}"),
            hostname: Some(hostname),
            networks: (0..networks)
                .map(|n| MachineNetwork {
                    name: format!("net{n}"),
                    ipv6: Ipv6Addr::new(0xfd00, 0, 0, 0, 0, n as u16, 0, i as u16),
                    is_coordinator: false,
                    hostname: None,
                })
                .collect(),
            state: Online::Online,
            conn: Some(Conn::Direct),
            rtt_ms: Some(4.25),
            is_coordinator: false,
            own_device: false,
            user_identity: Some(format!("{i:064x}")),
            incompatible: false,
        }
    }

    fn overview(machines: Vec<Machine>, networks: usize, net_name: &str) -> Overview {
        Overview {
            endpoint_id: "ab".repeat(32),
            short_id: "ab".repeat(5),
            active: true,
            daemon_version: "0.5.21".into(),
            networks: (0..networks)
                .map(|n| NetworkInfo {
                    name: format!("{net_name}{n}"),
                    role: "member".into(),
                    my_ipv6: Ipv6Addr::LOCALHOST,
                    my_hostname: Some("me".into()),
                    peers: machines.len(),
                    online: machines.len(),
                    incompatible: None,
                    pending_requests: 0,
                })
                .collect(),
            pending_networks: Vec::new(),
            inactive_networks: Vec::new(),
            machines,
        }
    }

    /// 50 pending engines (the cap) with the longest names and ids.
    fn worst_pending() -> Vec<EngineEntry> {
        (0..crate::approvals::PENDING_CAP)
            .map(|i| EngineEntry {
                fingerprint: format!("nest:{i:04}-AAAA-AAAA-AAAA-AAAA"),
                state: EntryState::Pending,
                name: "\u{1D11E}".repeat(MAX_NAME_LEN),
                name_is_claimed: true,
                endpoint_id: "\u{1D11E}".repeat(MAX_ENDPOINT_ID_LEN),
                first_seen: u64::MAX,
                last_seen: u64::MAX,
                approved_at: 0,
                denied_at: 0,
            })
            .collect()
    }

    fn reply_len(view: &EngineView) -> usize {
        encode(&ControlResponse::View(view.clone())).unwrap().len()
    }

    #[test]
    fn view_of_500_machines_fits_one_control_response_untruncated() {
        // Realistic worst: 500 peers, 63-char names, each on 4 networks.
        let machines: Vec<Machine> = (0..500).map(|i| machine(i, "h".repeat(63), 4)).collect();
        // Every peer answered its OS (M-R5).
        let peer_os = machines
            .iter()
            .map(|m| (m.endpoint_id.clone(), DeviceOs::Windows))
            .collect();
        let view = fit_view(EngineView {
            overview: Some(overview(machines, 4, "home")),
            pending_engines: worst_pending(),
            peer_os,
            ..EngineView::default()
        });
        assert_eq!(view.peer_os.len(), 500);
        assert!(!view.truncated);
        assert_eq!(view.total_machines, 500);
        assert_eq!(view.overview.as_ref().unwrap().machines.len(), 500);
        assert!(reply_len(&view) <= MAX_RESPONSE, "{}", reply_len(&view));
    }

    #[test]
    fn hostile_500_machine_view_is_truncated_with_a_flag_and_fits() {
        // Hostnames at the stored bound, 4-byte chars: ~8 MiB untruncated.
        let long = "\u{1D11E}".repeat(MAX_TEXT_CHARS);
        let machines: Vec<Machine> = (0..500).map(|i| machine(i, long.clone(), 4)).collect();
        let full = EngineView {
            overview: Some(overview(machines.clone(), 4, "home")),
            pending_engines: worst_pending(),
            peer_os: machines
                .iter()
                .map(|m| (m.endpoint_id.clone(), DeviceOs::Linux))
                .collect(),
            ..EngineView::default()
        };
        assert!(encoded_len(&full) > MAX_RESPONSE);
        let view = fit_view(full);
        assert!(view.truncated);
        assert_eq!(view.total_machines, 500);
        let kept = &view.overview.as_ref().unwrap().machines;
        assert!(!kept.is_empty() && kept.len() < 500, "{}", kept.len());
        // The head of the sorted list is kept, in order.
        assert_eq!(kept[..], machines[..kept.len()]);
        let len = reply_len(&view);
        assert!(len <= MAX_RESPONSE, "{len}");
        // As many as fit: one more would not.
        let mut more = view.clone();
        more.overview.as_mut().unwrap().machines = machines[..kept.len() + 1].to_vec();
        more.peer_os
            .insert(machines[kept.len()].endpoint_id.clone(), DeviceOs::Linux);
        assert!(encoded_len(&more) > MAX_RESPONSE - VIEW_FRAME_SLACK);
        // Pending engines are never cut.
        assert_eq!(view.pending_engines.len(), crate::approvals::PENDING_CAP);
        // OS answers go with their machines (M-R5).
        assert_eq!(view.peer_os.len(), kept.len());
        assert!(
            kept.iter()
                .all(|m| view.peer_os.contains_key(&m.endpoint_id))
        );
    }

    #[test]
    fn absurd_network_lists_are_dropped_when_no_machine_fits() {
        let long = "\u{1D11E}".repeat(MAX_TEXT_CHARS);
        let view = fit_view(EngineView {
            overview: Some(overview(vec![machine(1, long.clone(), 1)], 200, &long)),
            ..EngineView::default()
        });
        assert!(view.truncated);
        let o = view.overview.as_ref().unwrap();
        assert!(o.machines.is_empty() && o.networks.is_empty());
        assert!(reply_len(&view) <= MAX_RESPONSE);
    }

    #[test]
    fn view_and_watch_decode_from_older_or_newer_peers() {
        // An engine without some field (older) or with an extra one (newer).
        #[derive(Serialize)]
        struct Sparse {
            r#type: &'static str,
            version: u64,
            something_new: bool,
        }
        let body = encode(&Sparse {
            r#type: "View",
            version: 7,
            something_new: true,
        })
        .unwrap();
        let ControlResponse::View(v) = decode(&body).unwrap() else {
            panic!("not a view")
        };
        assert_eq!(
            v,
            EngineView {
                version: 7,
                ..EngineView::default()
            }
        );
        // A Watch without its fields is `since: 0`, `wait_ms: 0` (= the cap).
        #[derive(Serialize)]
        struct BareWatch {
            r#type: &'static str,
        }
        let body = encode(&BareWatch { r#type: "Watch" }).unwrap();
        assert_eq!(
            decode::<ControlRequest>(&body).unwrap(),
            ControlRequest::Watch {
                since: 0,
                wait_ms: 0
            }
        );
        // A full view round-trips (named map).
        let view = EngineView {
            version: 3,
            overview: Some(overview(vec![machine(1, "desk".into(), 1)], 1, "home")),
            ray_error: Some("x".into()),
            pending_engines: worst_pending(),
            approved_engines: 2,
            approvals_error: None,
            truncated: true,
            total_machines: 9,
            peer_os: [(format!("{:064x}", 1), DeviceOs::Macos)]
                .into_iter()
                .collect(),
            receive: Some(Box::new(ReceiveView {
                require_approval: true,
                settings_error: None,
                paused: Some("Rayfish is on standby".into()),
                folder: "/Users/me/Downloads".into(),
                notes: vec![receive::OfferNote {
                    id: 4,
                    reason: receive::NOT_ENOUGH_SPACE.into(),
                }],
                queued: vec![5, 6],
                recent: vec![receive::ReceivedFile {
                    seq: 1,
                    name: "a.txt".into(),
                    from: "desk".into(),
                    shown_path: "/Users/me/Downloads/a.txt".into(),
                    path: "/Users/me/Downloads/a.txt".into(),
                    at: 1_700_000_000,
                    fresh: true,
                    unmarked: true,
                }],
            })),
        };
        let body = encode(&ControlResponse::View(view.clone())).unwrap();
        assert!(body.windows(15).any(|w| w == b"pending_engines"));
        assert_eq!(
            decode::<ControlResponse>(&body).unwrap(),
            ControlResponse::View(view)
        );
    }

    #[test]
    fn cleaned_view_loses_control_characters() {
        let bad = "a\u{1b}[2J\u{202e}b".to_owned();
        let mut m = machine(1, bad.clone(), 1);
        m.networks[0].name = bad.clone();
        let mut o = overview(vec![m], 1, &bad);
        o.pending_networks = vec![bad.clone()];
        o.inactive_networks = vec![(bad.clone(), Some(bad.clone()))];
        o.daemon_version = bad.clone();
        let mut pending = worst_pending();
        pending.truncate(1);
        pending[0].name = bad.clone();
        let v = EngineView {
            overview: Some(o),
            ray_error: Some(bad.clone()),
            pending_engines: pending,
            ..EngineView::default()
        }
        .cleaned();
        let text = format!("{v:?}");
        assert!(!text.contains("\\u{1b}"), "{text}");
        // OS answers of machines the overview does not list are dropped.
        let o = overview(vec![machine(1, "a".into(), 1)], 1, "home");
        let v = EngineView {
            overview: Some(o),
            peer_os: [
                (format!("{:064x}", 1), DeviceOs::Linux),
                (format!("{:064x}", 2), DeviceOs::Windows),
            ]
            .into_iter()
            .collect(),
            ..EngineView::default()
        }
        .cleaned();
        assert_eq!(
            v.peer_os,
            [(format!("{:064x}", 1), DeviceOs::Linux)]
                .into_iter()
                .collect()
        );
        assert!(!text.contains("\\u{202e}"), "{text}");
    }
}
