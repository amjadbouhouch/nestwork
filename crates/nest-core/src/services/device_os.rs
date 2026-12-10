//! The OS answer (M-R5): which operating system each device runs, as
//! reported by that device's Nestwork.
//!
//! Rayfish does not tell a peer's OS (`PeerStatus`, ray-proto/src/ipc.rs:
//! 1553-1600), so every engine answers one question on the mesh:
//!
//! - **Server** ([`serve`]): TCP on this machine's own mesh addresses only
//!   (`200::/7`, from Rayfish's status; never `::`, never a LAN or loopback
//!   address), port [`PORT`]. None while Rayfish is on standby. A connection
//!   from an address outside `200::/7` is closed at once. The request is at
//!   most [`MAX_REQUEST`] bytes and must be exactly [`REQUEST`]; anything
//!   else is closed without a reply. The reply is one line, `macos`,
//!   `windows`, `linux` or `other` ([`DeviceOs`], from the build), then the
//!   connection closes. The whole exchange (request read, reply written)
//!   has [`REQUEST_TIMEOUT`]. At most [`MAX_CONNECTIONS`] at once; more are
//!   closed as soon as they are accepted. A listener whose `accept` fails
//!   [`MAX_ACCEPT_ERRORS`] times in a row is dropped and bound again at the
//!   next check. A failed bind is logged once per engine start. Nothing
//!   from a request is logged, nor any address.
//! - **Client** ([`ask`]): connect within [`CONNECT_TIMEOUT`], send
//!   [`REQUEST`], read at most [`MAX_REPLY`] bytes within [`REPLY_TIMEOUT`];
//!   anything but one of the four lines is no answer.
//! - **When to ask** ([`ProbeBook`]): a peer is asked when Rayfish first
//!   shows it connected (`Active`) after the engine starts, and again each
//!   time it connects again; while it stays connected without an answer,
//!   again every [`RETRY_INTERVAL`]. At most once per [`MIN_INTERVAL`]
//!   (failures count), [`MAX_PROBES`] at once, only while this machine's
//!   Rayfish is up (not on standby).
//!
//! The word is shown, never checked: there is no signature. Rayfish ties a
//! mesh address to its peer; whatever answers on that address and port is
//! taken as that device's Nestwork. No answer (no Nestwork or an older one
//! on the peer, the network not open to us, a host firewall, standby, any
//! error) shows no OS; it is never inferred.
//!
//! Like any port, Rayfish's firewall decides who reaches it. The engine
//! keeps one narrow allow rule for this port on each network it is on
//! ([`rule`], orchestrator decision M-R6), with operator rights only; on
//! Windows, Windows Firewall must let it in too (Nestwork's
//! `Nestwork-Mesh-In` rule, [`super::host_fw`]). `nestwork services` leaves
//! this listener out ([`super::ScanSkip::skips`]); `share` and `unshare`
//! refuse its port, and `close` and `status` do not list its rule as a
//! share.

pub mod rule;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::bridge::{is_mesh_addr, is_mesh_peer};
use crate::ray::Overview;
use crate::ray::model::Online;

/// The TCP port of the OS answer, on every mesh address.
pub const PORT: u16 = 47318;

/// The one request: this exact line.
pub const REQUEST: &[u8] = b"nestwork-os/1\n";

/// Most request bytes the server reads.
pub const MAX_REQUEST: usize = 32;

/// Time the server gives one connection in all: to send the request and
/// take the reply.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

/// Most connections the server answers at once.
pub const MAX_CONNECTIONS: usize = 4;

/// A listener whose `accept` fails this many times in a row is dropped;
/// the next check binds it again.
pub const MAX_ACCEPT_ERRORS: u32 = 10;

/// Pause after a failed `accept`.
pub const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(200);

/// The server checks this machine's mesh addresses this often (and when the
/// engine's own Rayfish reading shows them changed).
pub const RESCAN: Duration = Duration::from_secs(15);

/// Most reply bytes the client reads.
pub const MAX_REPLY: usize = 16;

/// Client: time to connect.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Client: time to send the request and read the reply.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(2);

/// Most peers asked at once.
pub const MAX_PROBES: usize = 2;

/// A peer is asked at most once in this long.
pub const MIN_INTERVAL: Duration = Duration::from_secs(60);

/// A peer that stays connected without an answer (its last ask failed) is
/// asked again this long after that ask.
pub const RETRY_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// What a device's Nestwork says it runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceOs {
    Macos,
    Windows,
    Linux,
    /// Another OS (Nestwork built elsewhere).
    Other,
    /// A word this build does not know (from a newer engine over the
    /// control socket). Shown as nothing.
    #[serde(other)]
    Unknown,
}

impl DeviceOs {
    /// The OS this build runs on.
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            DeviceOs::Macos
        } else if cfg!(target_os = "windows") {
            DeviceOs::Windows
        } else if cfg!(target_os = "linux") {
            DeviceOs::Linux
        } else {
            DeviceOs::Other
        }
    }

    /// The server's reply line.
    pub const fn reply(self) -> &'static [u8] {
        match self {
            DeviceOs::Macos => b"macos\n",
            DeviceOs::Windows => b"windows\n",
            DeviceOs::Linux => b"linux\n",
            DeviceOs::Other | DeviceOs::Unknown => b"other\n",
        }
    }

    /// A reply as the client read it: exactly one of the four lines, else
    /// `None`.
    pub fn from_reply(bytes: &[u8]) -> Option<Self> {
        [
            DeviceOs::Macos,
            DeviceOs::Windows,
            DeviceOs::Linux,
            DeviceOs::Other,
        ]
        .into_iter()
        .find(|os| os.reply() == bytes)
    }

    /// The word a window shows; `None` for [`DeviceOs::Unknown`].
    pub const fn label(self) -> Option<&'static str> {
        match self {
            DeviceOs::Macos => Some("macOS"),
            DeviceOs::Windows => Some("Windows"),
            DeviceOs::Linux => Some("Linux"),
            DeviceOs::Other => Some("Other"),
            DeviceOs::Unknown => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------

/// Where the server listens for this Rayfish reading: this machine's mesh
/// address on every network, none while on standby or without a reading.
/// An address outside `200::/7` is never returned, whatever Rayfish says.
pub fn listen_addrs(overview: Option<&Overview>) -> BTreeSet<Ipv6Addr> {
    match overview {
        Some(o) if o.active => o
            .networks
            .iter()
            .map(|n| n.my_ipv6)
            .filter(|ip| is_mesh_addr(*ip))
            .collect(),
        _ => BTreeSet::new(),
    }
}

/// Whether the server answers a connection from `peer`: from a mesh
/// address only (anything else did not come over the mesh).
pub fn accepts(peer: &SocketAddr) -> bool {
    is_mesh_peer(peer)
}

/// Answer one connection: read the request (at most [`MAX_REQUEST`] bytes,
/// up to the first newline), and if it is exactly [`REQUEST`], write `os`'s
/// line and close; all of it within `limit`. Returns whether it answered.
/// Nothing is logged.
pub async fn answer<S>(mut stream: S, os: DeviceOs, limit: Duration) -> bool
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let exchange = async {
        let mut buf = [0u8; MAX_REQUEST];
        let mut len = 0;
        while len < buf.len() {
            let n = stream.read(&mut buf[len..]).await?;
            if n == 0 {
                break;
            }
            len += n;
            if buf[..len].contains(&b'\n') {
                break;
            }
        }
        if &buf[..len] != REQUEST {
            return Ok(false);
        }
        stream.write_all(os.reply()).await?;
        stream.shutdown().await?;
        Ok::<_, std::io::Error>(true)
    };
    matches!(timeout(limit, exchange).await, Ok(Ok(true)))
}

/// Server settings. [`ServeOptions::default`] is what the engine uses.
#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub port: u16,
    pub os: DeviceOs,
    pub request_timeout: Duration,
    pub max_connections: usize,
    pub rescan: Duration,
    /// [`ACCEPT_ERROR_PAUSE`].
    pub accept_error_pause: Duration,
    /// Listen on and accept from mesh addresses (`200::/7`) only. Always on
    /// outside tests (theirs use `::1`).
    pub mesh_only: bool,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            port: PORT,
            os: DeviceOs::current(),
            request_timeout: REQUEST_TIMEOUT,
            max_connections: MAX_CONNECTIONS,
            rescan: RESCAN,
            accept_error_pause: ACCEPT_ERROR_PAUSE,
            mesh_only: true,
        }
    }
}

/// A running server: where it listens, and a way to check at once.
#[derive(Debug, Clone, Default)]
pub struct ServerHandle {
    bound: Arc<Mutex<BTreeSet<SocketAddr>>>,
    rescan: Arc<Notify>,
}

impl ServerHandle {
    /// The sockets it listens on now.
    pub fn bound(&self) -> BTreeSet<SocketAddr> {
        self.bound.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Check the addresses now instead of at the next interval.
    pub fn rescan(&self) {
        self.rescan.notify_one();
    }
}

/// Start the server. `addrs` gives the addresses to listen on (normally
/// [`listen_addrs`] of a fresh Rayfish reading); it is called at start,
/// every [`ServeOptions::rescan`] and on [`ServerHandle::rescan`].
/// Listeners whose address is gone are closed with their connections; a
/// new address is bound, and so is one whose listener gave up after
/// [`MAX_ACCEPT_ERRORS`]. A failed bind is tried again at the next check;
/// the first one of this run is logged (no address). Everything closes
/// when `cancel` fires.
pub fn serve<F, Fut>(
    addrs: F,
    opts: ServeOptions,
    cancel: CancellationToken,
) -> (ServerHandle, JoinHandle<()>)
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = BTreeSet<Ipv6Addr>> + Send,
{
    let handle = ServerHandle::default();
    let h = handle.clone();
    let task = tokio::spawn(async move {
        let permits = Arc::new(Semaphore::new(opts.max_connections));
        let mut listeners: BTreeMap<Ipv6Addr, (CancellationToken, SocketAddr)> = BTreeMap::new();
        let mut warned = false;
        loop {
            let wanted = tokio::select! {
                _ = cancel.cancelled() => break,
                a = addrs() => a,
            };
            let wanted: BTreeSet<Ipv6Addr> = wanted
                .into_iter()
                .filter(|ip| !ip.is_unspecified() && (!opts.mesh_only || is_mesh_addr(*ip)))
                .collect();
            let before = listeners.len();
            // A cancelled token: its accept loop gave up; bind again below.
            listeners.retain(|ip, (token, _)| {
                let keep = keeps_listener(&wanted, ip, token);
                if !keep {
                    token.cancel();
                }
                keep
            });
            for &ip in &wanted {
                if listeners.contains_key(&ip) {
                    continue;
                }
                match bind(ip, opts.port) {
                    Ok((listener, local)) => {
                        let token = cancel.child_token();
                        tokio::spawn(accept_loop(
                            listener,
                            permits.clone(),
                            opts.clone(),
                            token.clone(),
                        ));
                        listeners.insert(ip, (token, local));
                    }
                    Err(e) => {
                        if !warned {
                            warned = true;
                            tracing::warn!(
                                port = opts.port,
                                error = ?e.kind(),
                                "device OS: cannot listen on a mesh address of this machine; \
                                 other devices see no OS for it until it can (tried again \
                                 every check, not logged again until the engine restarts)"
                            );
                        }
                    }
                }
            }
            if listeners.len() != before {
                tracing::debug!(
                    addresses = listeners.len(),
                    "device OS: answering on this machine's mesh addresses"
                );
            }
            *h.bound.lock().unwrap_or_else(|e| e.into_inner()) =
                listeners.values().map(|(_, a)| *a).collect();
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(opts.rescan) => {}
                _ = h.rescan.notified() => {}
            }
        }
        for (token, _) in listeners.values() {
            token.cancel();
        }
        h.bound.lock().unwrap_or_else(|e| e.into_inner()).clear();
    });
    (handle, task)
}

/// Whether the listener on `ip` stays: its address is still wanted and its
/// accept loop has not given up (cancelled its token).
fn keeps_listener(wanted: &BTreeSet<Ipv6Addr>, ip: &Ipv6Addr, token: &CancellationToken) -> bool {
    wanted.contains(ip) && !token.is_cancelled()
}

/// A listener on exactly `[ip]:port` (never `::`).
fn bind(ip: Ipv6Addr, port: u16) -> std::io::Result<(TcpListener, SocketAddr)> {
    let std = std::net::TcpListener::bind(SocketAddrV6::new(ip, port, 0, 0))?;
    std.set_nonblocking(true)?;
    let local = std.local_addr()?;
    Ok((TcpListener::from_std(std)?, local))
}

/// Where an accept loop gets connections: a [`TcpListener`], or a test
/// double.
trait Accept: Send + 'static {
    fn accept(&self) -> impl Future<Output = std::io::Result<(TcpStream, SocketAddr)>> + Send;
}

impl Accept for TcpListener {
    fn accept(&self) -> impl Future<Output = std::io::Result<(TcpStream, SocketAddr)>> + Send {
        TcpListener::accept(self)
    }
}

/// Answer connections until `token` is cancelled. After
/// [`MAX_ACCEPT_ERRORS`] failed accepts in a row it cancels `token` itself
/// and ends (closing the listener), so the server binds the address again.
async fn accept_loop<L: Accept>(
    listener: L,
    permits: Arc<Semaphore>,
    opts: ServeOptions,
    token: CancellationToken,
) {
    let mut errors = 0u32;
    loop {
        let accepted = tokio::select! {
            _ = token.cancelled() => break,
            a = listener.accept() => a,
        };
        let (stream, peer) = match accepted {
            Ok(v) => {
                errors = 0;
                v
            }
            Err(e) => {
                errors += 1;
                if errors >= MAX_ACCEPT_ERRORS {
                    tracing::debug!(
                        error = ?e.kind(),
                        "device OS: accept keeps failing; listener dropped, bound again \
                         at the next check"
                    );
                    token.cancel();
                    break;
                }
                // Out of descriptors and the like: wait a little.
                tokio::select! {
                    _ = token.cancelled() => break,
                    _ = tokio::time::sleep(opts.accept_error_pause) => continue,
                }
            }
        };
        if opts.mesh_only && !accepts(&peer) {
            continue;
        }
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            continue;
        };
        let token = token.child_token();
        let (os, limit) = (opts.os, opts.request_timeout);
        tokio::spawn(async move {
            let _permit = permit;
            tokio::select! {
                _ = token.cancelled() => {}
                _ = answer(stream, os, limit) => {}
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// Ask the OS answer at `addr`: connect within `connect_timeout`, then send
/// [`REQUEST`] and read the reply to its end within `reply_timeout`. `None`
/// for anything but exactly one of the four lines (no listener, a timeout,
/// more than [`MAX_REPLY`] bytes, another text).
pub async fn ask(
    addr: SocketAddr,
    connect_timeout: Duration,
    reply_timeout: Duration,
) -> Option<DeviceOs> {
    let mut stream = timeout(connect_timeout, TcpStream::connect(addr))
        .await
        .ok()?
        .ok()?;
    let mut buf = [0u8; MAX_REPLY + 1];
    let mut len = 0;
    timeout(reply_timeout, async {
        stream.write_all(REQUEST).await?;
        while len < buf.len() {
            let n = stream.read(&mut buf[len..]).await?;
            if n == 0 {
                break;
            }
            len += n;
        }
        Ok::<_, std::io::Error>(())
    })
    .await
    .ok()?
    .ok()?;
    if len > MAX_REPLY {
        return None;
    }
    DeviceOs::from_reply(&buf[..len])
}

// ---------------------------------------------------------------------------
// When to ask
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Entry {
    /// The last answer; `None`: none, or it failed.
    os: Option<DeviceOs>,
    last_try: Option<Instant>,
    /// Connected at the last reading.
    was_active: bool,
    /// Connected (again) since the last ask: ask when allowed.
    due: bool,
    running: bool,
    /// The last ask got no answer.
    failed: bool,
}

/// Which peers to ask and what they answered, per Rayfish endpoint id.
/// Pure: the engine feeds it each Rayfish reading and each answer.
#[derive(Debug, Clone)]
pub struct ProbeBook {
    peers: BTreeMap<String, Entry>,
    running: usize,
    max_running: usize,
    min_interval: Duration,
    retry_interval: Duration,
}

impl Default for ProbeBook {
    fn default() -> Self {
        Self::new(MAX_PROBES, MIN_INTERVAL, RETRY_INTERVAL)
    }
}

impl ProbeBook {
    pub fn new(max_running: usize, min_interval: Duration, retry_interval: Duration) -> Self {
        Self {
            peers: BTreeMap::new(),
            running: 0,
            max_running,
            min_interval,
            retry_interval,
        }
    }

    /// Take a Rayfish reading (`None`: no reading; nothing changes) and
    /// return the peers to ask now, with the mesh address to ask on. Each
    /// returned peer must be ended with [`ProbeBook::finish`].
    ///
    /// - Standby (this machine's Rayfish is down): every answer is
    ///   forgotten and nobody is asked; each peer is asked again once it
    ///   is connected after that.
    /// - A peer that connects (first time since start, or again) is due;
    ///   it is asked once its last ask is [`MIN_INTERVAL`] old.
    /// - A peer that stays connected while its last ask got no answer is
    ///   due again [`RETRY_INTERVAL`] after that ask (a network opened
    ///   later, a firewall fixed).
    /// - A peer Rayfish shows offline loses its answer; peers no longer
    ///   listed are forgotten.
    pub fn plan(&mut self, reading: Option<&Overview>, now: Instant) -> Vec<(String, Ipv6Addr)> {
        let Some(o) = reading else {
            return Vec::new();
        };
        if !o.active {
            for e in self.peers.values_mut() {
                e.os = None;
                e.was_active = false;
                e.due = false;
            }
            return Vec::new();
        }
        let listed: BTreeSet<&str> = o.machines.iter().map(|m| m.endpoint_id.as_str()).collect();
        self.peers
            .retain(|id, e| e.running || listed.contains(id.as_str()));
        let mut addrs = BTreeMap::new();
        for m in &o.machines {
            let e = self.peers.entry(m.endpoint_id.clone()).or_default();
            let active = m.state == Online::Online;
            if m.state == Online::Offline {
                e.os = None;
            }
            if active && !e.was_active {
                e.due = true;
            }
            let retry = e
                .last_try
                .is_some_and(|t| now.saturating_duration_since(t) >= self.retry_interval);
            if active && e.was_active && e.failed && !e.running && retry {
                e.due = true;
            }
            if !active {
                e.due = false;
            }
            e.was_active = active;
            addrs.insert(m.endpoint_id.as_str(), m.ipv6());
        }
        let mut start = Vec::new();
        for (id, e) in &mut self.peers {
            if !e.due || e.running || self.running >= self.max_running {
                continue;
            }
            if e.last_try
                .is_some_and(|t| now.saturating_duration_since(t) < self.min_interval)
            {
                continue;
            }
            e.due = false;
            match addrs.get(id.as_str()).copied().flatten() {
                Some(ip) if is_mesh_addr(ip) => {
                    e.running = true;
                    e.last_try = Some(now);
                    self.running += 1;
                    start.push((id.clone(), ip));
                }
                _ => {
                    e.os = None;
                    e.failed = true;
                    e.last_try = Some(now);
                }
            }
        }
        start
    }

    /// The answer of a peer [`ProbeBook::plan`] returned (`None`: no
    /// answer). Kept only if the peer is still connected and this machine
    /// not on standby.
    pub fn finish(&mut self, id: &str, os: Option<DeviceOs>) {
        if let Some(e) = self.peers.get_mut(id)
            && e.running
        {
            e.running = false;
            self.running = self.running.saturating_sub(1);
            e.failed = os.is_none();
            if e.was_active {
                e.os = os;
            }
        }
    }

    /// The answers to show, by endpoint id.
    pub fn shown(&self) -> BTreeMap<String, DeviceOs> {
        self.peers
            .iter()
            .filter_map(|(id, e)| e.os.map(|os| (id.clone(), os)))
            .collect()
    }
}

#[cfg(test)]
mod tests;
