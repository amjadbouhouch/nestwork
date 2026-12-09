//! Nestwork's IPv4 bridge: the sockets (NW-60). High review.
//!
//! [`spawn`] starts the check loop: every [`RESCAN_INTERVAL`] it asks a
//! [`Source`] for the state of this machine ([`Snapshot`]: the setting, the
//! open networks' mesh addresses, the listening ports, an IPv4 address to
//! go on to), works out the ports with [`plan`], and brings its listeners
//! in line: one listener per (open mesh address, port), each connection
//! passed on to `<host IPv4>:<port>`. A listener that is no longer wanted
//! (the program stopped or grew an IPv6 listener, the network was closed,
//! the address changed, the setting went off) is closed together with its
//! connections. When a check fails, everything is closed until one works.
//!
//! The engine starts it on Windows only, with [`RaySource`]. It is plain
//! tokio code, so the tests run it on every OS, with a test source whose
//! "mesh address" is `::1` and whose program address is `127.0.0.1`
//! (loopback only: a test never listens on a wildcard or mesh address).
//!
//! Limits: [`MAX_PORTS`] ports, [`MAX_CONNECTIONS_PER_PORT`] connections
//! per port (more wait in the listen backlog), [`MAX_CONNECTIONS`] in all
//! (more are closed at once), [`IDLE_TIMEOUT`] without a byte either way,
//! [`CONNECT_TIMEOUT`] to reach the program, [`BUFFER_BYTES`] per
//! direction. Logs name ports and counts only, never a peer.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{
    BUFFER_BYTES, BridgeStatus, BridgedPort, CONNECT_TIMEOUT, IDLE_TIMEOUT, MAX_CONNECTIONS,
    MAX_CONNECTIONS_PER_PORT, MAX_PORTS, RESCAN_INTERVAL, all_mesh_addrs, enabled_in_config,
    is_mesh_peer, open_mesh_addrs, plan, reserved_ports, usable_host_ipv4,
};
use crate::config::Paths;
use crate::ray::RayClient;
use crate::ray::mutate::RayAdmin;
use crate::services::{Service, scan_except};

/// One look at this machine, for one check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The `ipv4_bridge` setting. When false the other fields are not read.
    pub enabled: bool,
    /// Why the setting could not be read (the bridge is then off).
    pub config_error: Option<String>,
    /// Where to listen: the open networks' mesh addresses.
    pub open_addrs: Vec<Ipv6Addr>,
    /// Every mesh address of this machine (a program on one covers its port).
    pub mesh_addrs: Vec<Ipv6Addr>,
    /// Listening ports, without the bridge's own listeners.
    pub services: Vec<Service>,
    /// Ports never bridged ([`reserved_ports`]).
    pub reserved: Vec<u16>,
    /// The IPv4 address connections go on to; `None`: nothing is bridged.
    pub upstream: Option<Ipv4Addr>,
}

/// Where the check loop gets a [`Snapshot`]. `held`: the sockets the bridge
/// listens on now, to leave out of the listener scan. `Err`: the state
/// could not be read (text for the log; no peer data).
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
        let mut sup = Supervisor::new(opts, cancel.clone());
        loop {
            let held = sup.held();
            let snap = source.snapshot(&held).await;
            let status = sup.apply(snap);
            *h.status.lock().unwrap_or_else(|e| e.into_inner()) = status;
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(sup.opts.rescan) => {}
                _ = h.rescan.notified() => {}
            }
        }
        sup.stop_all();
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

/// What the check loop keeps between checks.
struct Supervisor {
    opts: Options,
    cancel: CancellationToken,
    slots: BTreeMap<Slot, SlotState>,
    /// Where connections go on to; read when a connection arrives.
    upstream: Arc<Mutex<Option<Ipv4Addr>>>,
    /// Bridged connections over every port.
    total: Arc<Semaphore>,
    /// What was logged last, so a state is logged once, not every check.
    logged_failure: bool,
    logged_config: Option<String>,
    logged_too_many: BTreeSet<u16>,
    logged_no_host: bool,
}

impl Supervisor {
    fn new(opts: Options, cancel: CancellationToken) -> Self {
        let total = Arc::new(Semaphore::new(opts.max_connections));
        Self {
            opts,
            cancel,
            slots: BTreeMap::new(),
            upstream: Arc::new(Mutex::new(None)),
            total,
            logged_failure: false,
            logged_config: None,
            logged_too_many: BTreeSet::new(),
            logged_no_host: false,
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

    /// One check's result → listeners, and the status to publish.
    fn apply(&mut self, snap: std::result::Result<Snapshot, String>) -> BridgeStatus {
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
                tracing::warn!(error = %e, "ipv4 bridge: config.toml unreadable; the bridge is off");
            }
            self.logged_config = snap.config_error.clone();
        }
        if !snap.enabled {
            self.reconcile(&BTreeSet::new());
            return status;
        }
        status.enabled = true;
        status.open_addrs = snap.open_addrs.clone();
        status.host_ipv4 = snap.upstream.is_some();
        *self.upstream.lock().unwrap_or_else(|e| e.into_inner()) = snap.upstream;

        let plan = plan(
            &snap.services,
            &snap.mesh_addrs,
            &snap.reserved,
            self.opts.max_ports,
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
        // Without an address to go on to, a bridged port could only accept
        // and drop: hold none (rf:src/v4bridge.rs:494-502).
        let no_host = snap.upstream.is_none() && !snap.open_addrs.is_empty();
        if no_host && !self.logged_no_host {
            tracing::info!(
                "ipv4 bridge: this machine has no IPv4 address to pass connections on to"
            );
        }
        self.logged_no_host = no_host;
        let wanted: BTreeSet<Slot> = if snap.upstream.is_some() {
            plan.ports
                .iter()
                .flat_map(|p| snap.open_addrs.iter().map(move |a| (*a, *p)))
                .collect()
        } else {
            BTreeSet::new()
        };
        self.reconcile(&wanted);

        status.too_many = plan.too_many.into_iter().collect();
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
                    tokio::spawn(serve_port(
                        listener,
                        port,
                        Conn {
                            upstream: self.upstream.clone(),
                            total: self.total.clone(),
                            idle_timeout: self.opts.idle_timeout,
                            connect_timeout: self.opts.connect_timeout,
                            mesh_peers_only: self.opts.mesh_peers_only,
                        },
                        self.opts.max_connections_per_port,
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
        for port in after.difference(&before) {
            tracing::info!(port, "ipv4 bridge: port passed on to the mesh");
        }
        for port in before.difference(&after) {
            tracing::info!(port, "ipv4 bridge: port no longer passed on");
        }
    }

    fn stop_all(&mut self) {
        self.reconcile(&BTreeSet::new());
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
    idle_timeout: Duration,
    connect_timeout: Duration,
    mesh_peers_only: bool,
}

/// Accept on one bridged listener until `token` is cancelled; then every
/// connection it carries is closed too.
async fn serve_port(
    listener: TcpListener,
    port: u16,
    conn: Conn,
    per_port: usize,
    token: CancellationToken,
) {
    let permits = Arc::new(Semaphore::new(per_port));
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
        let Ok(total_permit) = conn.total.clone().try_acquire_owned() else {
            tracing::debug!(port, "ipv4 bridge: connection limit reached; closed");
            continue;
        };
        let conn = conn.clone();
        let token = token.child_token();
        tokio::spawn(async move {
            let _permits: (OwnedSemaphorePermit, OwnedSemaphorePermit) =
                (port_permit, total_permit);
            tokio::select! {
                _ = token.cancelled() => {}
                _ = carry(stream, port, &conn) => {}
            }
        });
    }
    tracing::debug!(port, "ipv4 bridge: listener closed");
}

/// Join one accepted connection to the program at `<upstream>:<port>`.
async fn carry(inbound: TcpStream, port: u16, conn: &Conn) {
    let upstream = *conn.upstream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(host) = upstream else {
        return;
    };
    let _ = inbound.set_nodelay(true);
    let out = match timeout(
        conn.connect_timeout,
        TcpStream::connect(SocketAddr::from((host, port))),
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

/// Copy both ways until both sides have finished, an error, or `idle`
/// passes with no byte read and no write finishing. One buffer of
/// `buf` bytes per direction; an end of stream is passed on as a shutdown
/// of the other side's write half.
pub(crate) async fn pipe(a: TcpStream, b: TcpStream, idle: Duration, buf: usize) {
    let (mut ar, mut aw) = a.into_split();
    let (mut br, mut bw) = b.into_split();
    let mut abuf = vec![0u8; buf];
    let mut bbuf = vec![0u8; buf];
    let (mut a_open, mut b_open) = (true, true);
    while a_open || b_open {
        let step = timeout(idle, async {
            tokio::select! {
                r = ar.read(&mut abuf), if a_open => (true, r),
                r = br.read(&mut bbuf), if b_open => (false, r),
            }
        })
        .await;
        let Ok((from_a, read)) = step else {
            return;
        };
        let (data, writer, open) = if from_a {
            (&abuf, &mut bw, &mut a_open)
        } else {
            (&bbuf, &mut aw, &mut b_open)
        };
        match read {
            Ok(0) => {
                *open = false;
                if !matches!(timeout(idle, writer.shutdown()).await, Ok(Ok(()))) {
                    return;
                }
            }
            Ok(n) => {
                if !matches!(
                    timeout(idle, writer.write_all(&data[..n])).await,
                    Ok(Ok(()))
                ) {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

// ---------------------------------------------------------------------------
// The engine's source: config.toml, Rayfish, the listener scan
// ---------------------------------------------------------------------------

/// The production [`Source`]: the setting from `config.toml`, the networks
/// and firewall from Rayfish (one request each, each with the client's
/// timeout), Rayfish's mesh SSH port, the listener scan, and the host's
/// IPv4 address ([`host_ipv4`]).
#[derive(Debug, Clone)]
pub struct RaySource {
    ray: RayClient,
    paths: Paths,
}

impl RaySource {
    pub fn new(ray: RayClient, paths: Paths) -> Self {
        Self { ray, paths }
    }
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
        let admin = RayAdmin::new(self.ray.clone());
        let fw = admin
            .firewall_list(None)
            .await
            .map_err(|_| fixed("Rayfish firewall list"))?;
        let open_addrs = open_mesh_addrs(&overview, &fw);
        let upstream = tokio::task::spawn_blocking(host_ipv4)
            .await
            .map_err(|_| fixed("host IPv4 address"))?;
        let mut snap = Snapshot {
            enabled: true,
            mesh_addrs: all_mesh_addrs(&overview),
            upstream,
            ..Snapshot::default()
        };
        if open_addrs.is_empty() {
            // Nothing to listen on: skip the listener scan.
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
        snap.services = scan_except(held)
            .await
            .map_err(|_| fixed("listening ports"))?;
        snap.open_addrs = open_addrs;
        Ok(snap)
    }
}

/// A check's error for the log: which step failed, never the error's own
/// text (Rayfish's messages can carry network names, which other machines
/// choose).
fn fixed(step: &str) -> String {
    format!("cannot read {step}")
}

/// This machine's IPv4 address on its default route, if it is usable
/// ([`usable_host_ipv4`]): the source address Windows picks for a UDP
/// socket "connected" to a documentation address (192.0.2.1, TEST-NET-1).
/// Connecting a UDP socket sends nothing.
pub fn host_ipv4() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if usable_host_ipv4(ip) => Some(ip),
        _ => None,
    }
}
