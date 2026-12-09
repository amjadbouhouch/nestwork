//! Nestwork's IPv4 bridge: the sockets (NW-60). High review.
//!
//! [`spawn`] starts the check loop. Each check asks a [`Source`] for the
//! state of this machine ([`Snapshot`]: the setting, standby, the open
//! networks' mesh addresses, the listeners and their programs, Windows
//! Firewall's block rules, an IPv4 address to go on to), works out the
//! ports with [`plan`], and brings its listeners in line: one listener per
//! (open mesh address, port), each connection passed on to
//! `<host IPv4>:<port>` from a socket bound to that address first. A
//! listener that is no longer wanted (the program stopped or grew an IPv6
//! listener, the network was closed, the address changed, the setting went
//! off, a block rule appeared) is closed together with its connections.
//! When a check fails, everything is closed until one works. The next check
//! starts [`RESCAN_INTERVAL`] after one ends.
//!
//! If the loop ends for any reason, a panic included, dropping its state
//! closes every listener and connection, and the status says it stopped.
//!
//! The engine starts it on Windows only, with [`RaySource`]. It is plain
//! tokio code, so the tests run it on every OS, with a test source whose
//! "mesh address" is `::1` and whose program address is `127.0.0.1`
//! (loopback only: a test never listens on a wildcard or mesh address).
//!
//! Limits: [`MAX_PORTS`] ports, [`MAX_CONNECTIONS_PER_PORT`] connections
//! per port over all its addresses (more wait in the listen backlog),
//! [`MAX_CONNECTIONS_PER_PEER`] per mesh address and [`MAX_CONNECTIONS`] in
//! all (more are closed at once), [`IDLE_TIMEOUT`] without a byte either
//! way, [`CONNECT_TIMEOUT`] to reach the program, [`BUFFER_BYTES`] per
//! direction. Logs name ports and counts only, never a peer.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{
    BUFFER_BYTES, BridgeStatus, BridgedPort, CONNECT_TIMEOUT, HOST_REFRESH, IDLE_TIMEOUT,
    MAX_CONNECTIONS, MAX_CONNECTIONS_PER_PEER, MAX_CONNECTIONS_PER_PORT, MAX_PORTS, PlanInput,
    RESCAN_INTERVAL, all_mesh_addrs, enabled_in_config, is_mesh_peer, open_mesh_addrs, plan,
    reserved_ports, winfw,
};
use crate::config::Paths;
use crate::ray::RayClient;
use crate::ray::mutate::RayAdmin;
use crate::services::{ScanSkip, Service, classify, listening};

/// One look at this machine, for one check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The `ipv4_bridge` setting. When false the other fields are not read.
    pub enabled: bool,
    /// Why the setting could not be read (the bridge is then off).
    pub config_error: Option<String>,
    /// Rayfish is on standby: nothing is bridged.
    pub standby: bool,
    /// Where to listen: the open networks' mesh addresses.
    pub open_addrs: Vec<Ipv6Addr>,
    /// Every mesh address of this machine (a program on one covers its port).
    pub mesh_addrs: Vec<Ipv6Addr>,
    /// Listening ports, without the bridge's own listeners.
    pub services: Vec<Service>,
    /// The executable paths of the programs listening on each port.
    pub programs: BTreeMap<u16, Vec<String>>,
    /// Ports never bridged ([`reserved_ports`]).
    pub reserved: Vec<u16>,
    /// Windows Firewall as it applies on a Private network; `None`: not
    /// known, nothing is bridged.
    pub firewall: Option<winfw::Rules>,
    /// The IPv4 address connections go on to; `None`: nothing is bridged.
    pub upstream: Option<Ipv4Addr>,
}

/// Where the check loop gets a [`Snapshot`]. `held`: the sockets the bridge
/// listens on now, to leave out of the listener scan. `Err`: the state
/// could not be read (a fixed text for the log; no peer data).
pub trait Source: Send + Sync + 'static {
    fn snapshot(
        &self,
        held: &BTreeSet<SocketAddr>,
    ) -> impl Future<Output = std::result::Result<Snapshot, String>> + Send;
}

/// Timing and limits. [`Options::default`] is what the engine uses.
#[derive(Debug, Clone)]
pub struct Options {
    pub rescan: Duration,
    pub max_ports: usize,
    pub max_connections_per_port: usize,
    pub max_connections_per_peer: usize,
    pub max_connections: usize,
    pub idle_timeout: Duration,
    pub connect_timeout: Duration,
    /// Accept connections from mesh addresses (`200::/7`) only. Always on
    /// outside tests (theirs come from `::1`).
    pub mesh_peers_only: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            rescan: RESCAN_INTERVAL,
            max_ports: MAX_PORTS,
            max_connections_per_port: MAX_CONNECTIONS_PER_PORT,
            max_connections_per_peer: MAX_CONNECTIONS_PER_PEER,
            max_connections: MAX_CONNECTIONS,
            idle_timeout: IDLE_TIMEOUT,
            connect_timeout: CONNECT_TIMEOUT,
            mesh_peers_only: true,
        }
    }
}

/// A running bridge: its last state, and a way to check again at once.
#[derive(Debug, Clone)]
pub struct BridgeHandle {
    status: Arc<Mutex<BridgeStatus>>,
    rescan: Arc<Notify>,
}

impl BridgeHandle {
    /// The state after the last check.
    pub fn status(&self) -> BridgeStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Check now instead of at the next interval.
    pub fn rescan(&self) {
        self.rescan.notify_one();
    }
}

/// Start the check loop. It runs until `cancel` is cancelled, which also
/// closes every listener and connection it opened.
pub fn spawn<S: Source>(
    source: S,
    opts: Options,
    cancel: CancellationToken,
) -> (BridgeHandle, JoinHandle<()>) {
    let handle = BridgeHandle {
        status: Arc::new(Mutex::new(BridgeStatus {
            running: true,
            ..BridgeStatus::default()
        })),
        rescan: Arc::new(Notify::new()),
    };
    let h = handle.clone();
    let task = tokio::spawn(async move {
        // Dropped on every way out of this block, a panic included: that
        // closes every listener (`Supervisor`'s `Drop`).
        let mut sup = Supervisor::new(opts, cancel.clone(), h.status.clone());
        loop {
            let held = sup.held();
            let snap = source.snapshot(&held).await;
            sup.apply(snap);
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(sup.opts.rescan) => {}
                _ = h.rescan.notified() => {}
            }
        }
        tracing::debug!("ipv4 bridge stopped");
    });
    (handle, task)
}

/// One (mesh address, port) the bridge wants.
type Slot = (Ipv6Addr, u16);

enum SlotState {
    /// Listening; cancelling the token closes the listener and its
    /// connections.
    Bound(CancellationToken),
    /// The address could not be listened on; tried again at each check,
    /// logged the first time only.
    Failed,
}

/// Connections per mesh address, over all ports.
type PeerCounts = Arc<Mutex<HashMap<IpAddr, usize>>>;

/// What the check loop keeps between checks.
struct Supervisor {
    opts: Options,
    cancel: CancellationToken,
    status: Arc<Mutex<BridgeStatus>>,
    slots: BTreeMap<Slot, SlotState>,
    /// One semaphore per bridged port, shared by its addresses.
    port_permits: BTreeMap<u16, Arc<Semaphore>>,
    /// Where connections go on to; read when a connection arrives.
    upstream: Arc<Mutex<Option<Ipv4Addr>>>,
    /// Bridged connections over every port.
    total: Arc<Semaphore>,
    peers: PeerCounts,
    /// What was logged last, so a state is logged once, not every check.
    logged_failure: bool,
    logged_config: Option<String>,
    logged_too_many: BTreeSet<u16>,
    logged_no_host: bool,
    logged_blocked: BTreeSet<u16>,
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        for state in self.slots.values() {
            if let SlotState::Bound(token) = state {
                token.cancel();
            }
        }
        if !self.cancel.is_cancelled() {
            tracing::error!("ipv4 bridge stopped after an error; nothing is passed on");
            *self.status.lock().unwrap_or_else(|e| e.into_inner()) = BridgeStatus {
                running: true,
                stopped: true,
                checked: true,
                ..BridgeStatus::default()
            };
        }
    }
}

impl Supervisor {
    fn new(opts: Options, cancel: CancellationToken, status: Arc<Mutex<BridgeStatus>>) -> Self {
        let total = Arc::new(Semaphore::new(opts.max_connections));
        Self {
            opts,
            cancel,
            status,
            slots: BTreeMap::new(),
            port_permits: BTreeMap::new(),
            upstream: Arc::new(Mutex::new(None)),
            total,
            peers: PeerCounts::default(),
            logged_failure: false,
            logged_config: None,
            logged_too_many: BTreeSet::new(),
            logged_no_host: false,
            logged_blocked: BTreeSet::new(),
        }
    }

    /// The sockets listened on now.
    fn held(&self) -> BTreeSet<SocketAddr> {
        self.slots
            .iter()
            .filter(|(_, s)| matches!(s, SlotState::Bound(_)))
            .map(|((ip, port), _)| SocketAddr::new(IpAddr::V6(*ip), *port))
            .collect()
    }

    fn bound_ports(&self) -> BTreeSet<u16> {
        self.slots
            .iter()
            .filter(|(_, s)| matches!(s, SlotState::Bound(_)))
            .map(|((_, port), _)| *port)
            .collect()
    }

    /// One check's result → listeners, and the status published.
    fn apply(&mut self, snap: std::result::Result<Snapshot, String>) {
        let status = self.apply_inner(snap);
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = status;
    }

    fn apply_inner(&mut self, snap: std::result::Result<Snapshot, String>) -> BridgeStatus {
        let mut status = BridgeStatus {
            running: true,
            checked: true,
            ..BridgeStatus::default()
        };
        let snap = match snap {
            Ok(s) => {
                if self.logged_failure {
                    tracing::info!("ipv4 bridge: checks work again");
                }
                self.logged_failure = false;
                s
            }
            Err(e) => {
                if !self.logged_failure {
                    tracing::warn!(
                        error = %e,
                        "ipv4 bridge: cannot check this machine's state; nothing is bridged until it can"
                    );
                }
                self.logged_failure = true;
                self.reconcile(&BTreeSet::new());
                status.enabled = true;
                status.failed = true;
                return status;
            }
        };
        if snap.config_error != self.logged_config {
            if let Some(e) = &snap.config_error {
                tracing::warn!(error = %e, "ipv4 bridge: the setting cannot be read; the bridge is off");
            }
            self.logged_config = snap.config_error.clone();
        }
        if !snap.enabled {
            self.reconcile(&BTreeSet::new());
            return status;
        }
        status.enabled = true;
        status.standby = snap.standby;
        status.open_addrs = if snap.standby {
            Vec::new()
        } else {
            snap.open_addrs.clone()
        };
        status.host_ipv4 = snap.upstream.is_some();
        *self.upstream.lock().unwrap_or_else(|e| e.into_inner()) = snap.upstream;
        if status.open_addrs.is_empty() {
            self.reconcile(&BTreeSet::new());
            return status;
        }

        let plan = plan(
            &snap.services,
            &PlanInput {
                mesh: &snap.mesh_addrs,
                reserved: &snap.reserved,
                firewall: snap.firewall.as_ref(),
                programs: &snap.programs,
                max: self.opts.max_ports,
            },
        );
        if plan.too_many != self.logged_too_many {
            if !plan.too_many.is_empty() {
                tracing::warn!(
                    max = self.opts.max_ports,
                    not_bridged = plan.too_many.len(),
                    "ipv4 bridge: more ports qualify than it passes on; the lowest are passed on"
                );
            }
            self.logged_too_many = plan.too_many.clone();
        }
        for port in plan.firewall_blocked.difference(&self.logged_blocked) {
            tracing::info!(
                port,
                "ipv4 bridge: Windows Firewall blocks this port's program on private networks; not passed on"
            );
        }
        self.logged_blocked = plan.firewall_blocked.clone();
        // Without an address to go on to, a bridged port could only accept
        // and drop: hold none (rf:src/v4bridge.rs:494-502).
        let no_host = snap.upstream.is_none() && snap.firewall.is_some();
        if no_host && !self.logged_no_host {
            tracing::info!(
                "ipv4 bridge: this machine has no IPv4 address to pass connections on to"
            );
        }
        self.logged_no_host = no_host;
        let wanted: BTreeSet<Slot> = if snap.upstream.is_some() {
            plan.ports
                .iter()
                .flat_map(|p| status.open_addrs.iter().map(move |a| (*a, *p)))
                .collect()
        } else {
            BTreeSet::new()
        };
        self.reconcile(&wanted);

        status.firewall_unknown = plan.firewall_unknown;
        status.too_many = plan.too_many.into_iter().collect();
        status.reserved = plan.reserved.into_iter().collect();
        status.specific_ipv4 = plan.specific_ipv4.into_iter().collect();
        status.firewall_blocked = plan.firewall_blocked.into_iter().collect();
        let mut by_port: BTreeMap<u16, Vec<Ipv6Addr>> = BTreeMap::new();
        let mut failed: BTreeSet<u16> = BTreeSet::new();
        for ((ip, port), state) in &self.slots {
            match state {
                SlotState::Bound(_) => by_port.entry(*port).or_default().push(*ip),
                SlotState::Failed => {
                    failed.insert(*port);
                }
            }
        }
        status.cannot_listen = failed
            .into_iter()
            .filter(|p| !by_port.contains_key(p))
            .collect();
        status.ports = by_port
            .into_iter()
            .map(|(port, addrs)| BridgedPort { port, addrs })
            .collect();
        status
    }

    /// Listen on every slot in `wanted`, close every other one. Logs one
    /// line per port that starts or stops being bridged.
    fn reconcile(&mut self, wanted: &BTreeSet<Slot>) {
        let before = self.bound_ports();
        self.slots.retain(|slot, state| {
            if wanted.contains(slot) {
                return true;
            }
            if let SlotState::Bound(token) = state {
                token.cancel();
            }
            false
        });
        for &(ip, port) in wanted {
            if matches!(self.slots.get(&(ip, port)), Some(SlotState::Bound(_))) {
                continue;
            }
            let first_try = !self.slots.contains_key(&(ip, port));
            match bind(ip, port) {
                Ok(listener) => {
                    let token = self.cancel.child_token();
                    let permits = self
                        .port_permits
                        .entry(port)
                        .or_insert_with(|| {
                            Arc::new(Semaphore::new(self.opts.max_connections_per_port))
                        })
                        .clone();
                    tokio::spawn(serve_port(
                        listener,
                        port,
                        Conn {
                            upstream: self.upstream.clone(),
                            total: self.total.clone(),
                            peers: self.peers.clone(),
                            max_per_peer: self.opts.max_connections_per_peer,
                            idle_timeout: self.opts.idle_timeout,
                            connect_timeout: self.opts.connect_timeout,
                            mesh_peers_only: self.opts.mesh_peers_only,
                        },
                        permits,
                        token.clone(),
                    ));
                    self.slots.insert((ip, port), SlotState::Bound(token));
                }
                Err(e) => {
                    if first_try {
                        tracing::warn!(
                            port,
                            error = %e,
                            "ipv4 bridge: cannot listen on the mesh address for this port"
                        );
                    }
                    self.slots.insert((ip, port), SlotState::Failed);
                }
            }
        }
        let after = self.bound_ports();
        // A port's semaphore lives while one of its addresses is bound (the
        // connections it carries keep their own reference).
        self.port_permits.retain(|port, _| after.contains(port));
        for port in after.difference(&before) {
            tracing::info!(port, "ipv4 bridge: port passed on to the mesh");
        }
        for port in before.difference(&after) {
            tracing::info!(port, "ipv4 bridge: port no longer passed on");
        }
    }
}

/// A listener on exactly `[ip]:port` (never `::`; the caller passes a mesh
/// address, or `::1` in tests).
fn bind(ip: Ipv6Addr, port: u16) -> std::io::Result<TcpListener> {
    let std = std::net::TcpListener::bind(SocketAddrV6::new(ip, port, 0, 0))?;
    std.set_nonblocking(true)?;
    TcpListener::from_std(std)
}

/// What each connection needs.
#[derive(Clone)]
struct Conn {
    upstream: Arc<Mutex<Option<Ipv4Addr>>>,
    total: Arc<Semaphore>,
    peers: PeerCounts,
    max_per_peer: usize,
    idle_timeout: Duration,
    connect_timeout: Duration,
    mesh_peers_only: bool,
}

/// One connection counted against its peer's limit until dropped.
struct PeerSlot {
    peers: PeerCounts,
    ip: IpAddr,
}

impl PeerSlot {
    fn take(peers: &PeerCounts, ip: IpAddr, max: usize) -> Option<Self> {
        let mut map = peers.lock().unwrap_or_else(|e| e.into_inner());
        let n = map.entry(ip).or_insert(0);
        if *n >= max {
            return None;
        }
        *n += 1;
        Some(Self {
            peers: peers.clone(),
            ip,
        })
    }
}

impl Drop for PeerSlot {
    fn drop(&mut self) {
        let mut map = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = map.get_mut(&self.ip) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                map.remove(&self.ip);
            }
        }
    }
}

/// Accept on one bridged listener until `token` is cancelled; then every
/// connection it carries is closed too. `permits`: the port's, shared by
/// its addresses.
async fn serve_port(
    listener: TcpListener,
    port: u16,
    conn: Conn,
    permits: Arc<Semaphore>,
    token: CancellationToken,
) {
    let mut backoff = Duration::ZERO;
    loop {
        let port_permit = tokio::select! {
            _ = token.cancelled() => break,
            p = permits.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => break,
            },
        };
        let accepted = tokio::select! {
            _ = token.cancelled() => break,
            a = listener.accept() => a,
        };
        let (stream, peer) = match accepted {
            Ok(v) => {
                backoff = Duration::ZERO;
                v
            }
            Err(e) => {
                // Out of descriptors and the like: wait, growing to 1 s.
                backoff = (backoff * 2).clamp(Duration::from_millis(50), Duration::from_secs(1));
                tracing::debug!(port, error = %e, "ipv4 bridge: accept failed");
                tokio::select! {
                    _ = token.cancelled() => break,
                    _ = tokio::time::sleep(backoff) => continue,
                }
            }
        };
        if conn.mesh_peers_only && !is_mesh_peer(&peer) {
            tracing::debug!(
                port,
                "ipv4 bridge: connection not from a mesh address; closed"
            );
            continue;
        }
        let Some(peer_slot) = PeerSlot::take(&conn.peers, peer.ip(), conn.max_per_peer) else {
            tracing::debug!(
                port,
                "ipv4 bridge: per-peer connection limit reached; closed"
            );
            continue;
        };
        let Ok(total_permit) = conn.total.clone().try_acquire_owned() else {
            tracing::debug!(port, "ipv4 bridge: connection limit reached; closed");
            continue;
        };
        let conn = conn.clone();
        let token = token.child_token();
        tokio::spawn(async move {
            let _held: (OwnedSemaphorePermit, OwnedSemaphorePermit, PeerSlot) =
                (port_permit, total_permit, peer_slot);
            tokio::select! {
                _ = token.cancelled() => {}
                _ = carry(stream, port, &conn) => {}
            }
        });
    }
    tracing::debug!(port, "ipv4 bridge: listener closed");
}

/// A socket bound to `host` (any port), to connect from. Binding first
/// means a connection can only leave from an address this machine still
/// has: after a network change, an old address no longer binds and nothing
/// is sent.
pub(crate) fn outbound(host: Ipv4Addr) -> std::io::Result<TcpSocket> {
    let socket = TcpSocket::new_v4()?;
    socket.bind(SocketAddr::from((host, 0)))?;
    Ok(socket)
}

/// Join one accepted connection to the program at `<upstream>:<port>`.
async fn carry(inbound: TcpStream, port: u16, conn: &Conn) {
    let upstream = *conn.upstream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(host) = upstream else {
        return;
    };
    let socket = match outbound(host) {
        Ok(s) => s,
        Err(e) => {
            tracing::debug!(port, error = %e, "ipv4 bridge: this machine's IPv4 address is gone");
            return;
        }
    };
    let _ = inbound.set_nodelay(true);
    let out = match timeout(
        conn.connect_timeout,
        socket.connect(SocketAddr::from((host, port))),
    )
    .await
    {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            tracing::debug!(port, error = %e, "ipv4 bridge: the program refused the connection");
            return;
        }
        Err(_) => {
            tracing::debug!(port, "ipv4 bridge: the program did not answer in time");
            return;
        }
    };
    let _ = out.set_nodelay(true);
    pipe(inbound, out, conn.idle_timeout, BUFFER_BYTES).await;
}

/// Copy both ways at once until both directions have ended, one fails, or
/// `idle` passes with no byte read or written either way. One buffer of
/// `buf` bytes per direction; an end of stream is passed on as a shutdown
/// of the other side's write half.
pub(crate) async fn pipe(a: TcpStream, b: TcpStream, idle: Duration, buf: usize) {
    let start = Instant::now();
    // Milliseconds since `start` of the last byte moved.
    let last = AtomicU64::new(0);
    let touch = || {
        let ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        last.store(ms, Ordering::Relaxed);
    };
    let (ar, aw) = a.into_split();
    let (br, bw) = b.into_split();
    let copy =
        async { tokio::try_join!(one_way(ar, bw, buf, &touch), one_way(br, aw, buf, &touch)) };
    let watchdog = async {
        loop {
            let quiet = start
                .elapsed()
                .saturating_sub(Duration::from_millis(last.load(Ordering::Relaxed)));
            if quiet >= idle {
                return;
            }
            tokio::time::sleep(idle - quiet).await;
        }
    };
    tokio::select! {
        _ = copy => {}
        _ = watchdog => {}
    }
}

/// One direction of [`pipe`].
async fn one_way(
    mut from: OwnedReadHalf,
    mut to: OwnedWriteHalf,
    buf: usize,
    touch: &(impl Fn() + Sync),
) -> std::io::Result<()> {
    let mut b = vec![0u8; buf];
    loop {
        let n = from.read(&mut b).await?;
        if n == 0 {
            to.shutdown().await?;
            return Ok(());
        }
        touch();
        to.write_all(&b[..n]).await?;
        touch();
    }
}

// ---------------------------------------------------------------------------
// The engine's source: config.toml, Rayfish, the listener scan, Windows
// ---------------------------------------------------------------------------

/// Windows Firewall's rules and the IPv4 address, as last read.
#[derive(Default)]
struct HostCache {
    /// When the last reading ended; `None`: never read.
    at: Option<Instant>,
    /// `None`: the last reading failed.
    value: Option<(winfw::Rules, Option<Ipv4Addr>)>,
    refreshing: bool,
}

/// The production [`Source`]: the setting from `config.toml`, the networks
/// and firewall from Rayfish (one request each, each with the client's
/// timeout), Rayfish's mesh SSH port, the listener scan, and Windows
/// Firewall's rules with the IPv4 address ([`winfw::SCRIPT`]; read again in
/// the background when older than [`HOST_REFRESH`], the first time before
/// the check goes on).
#[derive(Clone)]
pub struct RaySource {
    ray: RayClient,
    paths: Paths,
    host: Arc<Mutex<HostCache>>,
}

impl std::fmt::Debug for RaySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RaySource").finish_non_exhaustive()
    }
}

impl RaySource {
    pub fn new(ray: RayClient, paths: Paths) -> Self {
        Self {
            ray,
            paths,
            host: Arc::default(),
        }
    }

    /// The cached reading; read now when there is none yet, in the
    /// background when it is old.
    async fn host(&self) -> Option<(winfw::Rules, Option<Ipv4Addr>)> {
        let (never, stale) = {
            let mut c = self.host.lock().unwrap_or_else(|e| e.into_inner());
            let never = c.at.is_none();
            let stale = c.at.is_none_or(|at| at.elapsed() >= HOST_REFRESH) && !c.refreshing;
            if stale {
                c.refreshing = true;
            }
            (never, stale)
        };
        if stale {
            let cache = self.host.clone();
            let refresh = async move {
                let value = read_host().await;
                let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
                c.value = value;
                c.at = Some(Instant::now());
                c.refreshing = false;
            };
            if never {
                refresh.await;
            } else {
                tokio::spawn(refresh);
            }
        }
        self.host
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .value
            .clone()
    }
}

/// Run [`winfw::SCRIPT`] (Windows; with [`crate::services::host_fw`]'s
/// deadline and spawn rules). `None` on any failure, and off Windows.
#[cfg(windows)]
async fn read_host() -> Option<(winfw::Rules, Option<Ipv4Addr>)> {
    use crate::services::host_fw;
    let root = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
    let powershell = host_fw::Program::new(
        root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
        &["-NoProfile", "-NonInteractive", "-Command", winfw::SCRIPT],
    );
    let ran = host_fw::run_capped(
        &powershell,
        &[],
        host_fw::WINDOWS_DEADLINE,
        winfw::MAX_OUTPUT,
    )
    .await?;
    if ran.code != Some(0) {
        return None;
    }
    winfw::parse(&String::from_utf8_lossy(&ran.out))
}

#[cfg(not(windows))]
async fn read_host() -> Option<(winfw::Rules, Option<Ipv4Addr>)> {
    None
}

/// A check's error for the log: which step failed, never the error's own
/// text (Rayfish's messages can carry network names, which other machines
/// choose).
fn fixed(step: &str) -> String {
    format!("cannot read {step}")
}

impl Source for RaySource {
    async fn snapshot(&self, held: &BTreeSet<SocketAddr>) -> std::result::Result<Snapshot, String> {
        let path = self.paths.config_file();
        let read = tokio::task::spawn_blocking(move || match std::fs::read_to_string(&path) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("config.toml cannot be read ({:?})", e.kind())),
        })
        .await
        .map_err(|_| "config.toml read task failed".to_owned())?;
        let enabled = read.and_then(|text| enabled_in_config(text.as_deref()));
        let enabled = match enabled {
            Ok(on) => on,
            Err(e) => {
                return Ok(Snapshot {
                    config_error: Some(e),
                    ..Snapshot::default()
                });
            }
        };
        if !enabled {
            return Ok(Snapshot::default());
        }
        let overview = self
            .ray
            .overview()
            .await
            .map_err(|_| fixed("Rayfish status"))?;
        let mut snap = Snapshot {
            enabled: true,
            standby: !overview.active,
            mesh_addrs: all_mesh_addrs(&overview),
            ..Snapshot::default()
        };
        if snap.standby {
            return Ok(snap);
        }
        let admin = RayAdmin::new(self.ray.clone());
        let fw = admin
            .firewall_list(None)
            .await
            .map_err(|_| fixed("Rayfish firewall list"))?;
        let open_addrs = open_mesh_addrs(&overview, &fw);
        if open_addrs.is_empty() {
            // Nothing to listen on: skip the rest.
            return Ok(snap);
        }
        let ssh = admin
            .ssh_status()
            .await
            .map_err(|_| fixed("Rayfish mesh SSH port"))?;
        snap.reserved = reserved_ports(if ssh.port == 0 {
            crate::ssh::DEFAULT_SSH_PORT
        } else {
            ssh.port
        });
        let all = listening(&ScanSkip {
            sockets: held.clone(),
            engine_pid: None,
        })
        .await
        .map_err(|_| fixed("listening ports"))?;
        for l in &all {
            snap.programs
                .entry(l.socket.port())
                .or_default()
                .push(l.path.clone());
        }
        snap.services = classify(all.into_iter().map(|l| (l.socket, Some(l.name))));
        if let Some((rules, ipv4)) = self.host().await {
            snap.firewall = Some(rules);
            snap.upstream = ipv4;
        }
        snap.open_addrs = open_addrs;
        Ok(snap)
    }
}
