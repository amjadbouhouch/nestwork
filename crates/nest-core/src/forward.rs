//! Local `127.0.0.1` listener forwarded to a peer port via SSH `direct-tcpip`. Slice S9. High review.
//!
//! [`bind_local`] binds `127.0.0.1:<local port>` and `[::1]:<same port>`
//! (never a wildcard or another address: there is no parameter for it, and
//! [`LocalListeners`] can only come from [`bind_local`]). Binding `::1` too
//! keeps another local user from taking `[::1]:<port>` and receiving the
//! connections of clients that try `localhost` as `::1` first. For each accepted
//! connection, opens a `direct-tcpip` channel to `127.0.0.1:<remote port>`
//! as seen from the peer, then copies bytes both ways. This is how a
//! loopback-only service on another machine is reached: Rayfish never
//! bridges loopback listeners onto the mesh (rf:src/v4bridge.rs:21-35), but
//! its SSH server accepts `direct-tcpip` to loopback.
//!
//! Limits and deadlines:
//! - at most [`ForwardOptions::max_connections`] connections at once; more
//!   are accepted and closed at once (a [`ForwardEvent::Refused`]);
//! - every channel open is bounded by the session's op timeout
//!   (`SshSession::open_direct_tcpip`); a peer that never answers fails that
//!   connection with `Timeout` and the listener keeps running;
//! - data on an open connection has no idle deadline (a database
//!   connection may idle for hours), as with `ssh -L`;
//! - one failed or dropped connection does not stop the others;
//! - the forward ends when the SSH session closes (peer offline, keepalive
//!   lost) or on [`LocalForward::stop`].
//!
//! Anyone on this machine can connect to the local port while it is open
//! (as with `ssh -L`); it is never reachable from other machines.
//!
//! `SO_REUSEADDR`: on Linux it is on, so a port whose last forward is still
//! in TIME_WAIT can be bound again at once; Linux still refuses a port with a
//! live listener (even on a wildcard address). On macOS it stays off: there
//! it would let us bind `127.0.0.1:<port>` next to another program's
//! `0.0.0.0:<port>` listener. A busy-port error says whether something
//! answers on the port (another program) or nothing does (likely a recent
//! forward still closing).
//!
//! Events never carry data: ids, sizes and error text only.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::error::{NestError, Result};
use crate::ssh::SshSession;

/// The local addresses a forward listens on.
pub const LOCAL_HOST: Ipv4Addr = Ipv4Addr::LOCALHOST;
pub const LOCAL_HOST_V6: Ipv6Addr = Ipv6Addr::LOCALHOST;
/// Fresh ports tried for `--local 0` when `[::1]` has the port `127.0.0.1` got.
const PICK_ATTEMPTS: usize = 5;
/// How long the busy-port probe waits for a connect on loopback.
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);
/// Where the peer connects for us: its own loopback.
pub const REMOTE_HOST: &str = "127.0.0.1";
/// Default cap of simultaneous forwarded connections.
pub const DEFAULT_MAX_CONNECTIONS: usize = 64;
/// How often the accept loop checks that the SSH session is still up.
const SESSION_CHECK: Duration = Duration::from_millis(500);
/// Pause after a failed `accept` (e.g. out of file descriptors), so a
/// persistent error does not spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
/// Events buffered for a slow reader; more are dropped.
const EVENT_BUFFER: usize = 256;

/// Knobs for [`local_with`].
#[derive(Debug, Clone)]
pub struct ForwardOptions {
    pub max_connections: usize,
}

impl Default for ForwardOptions {
    fn default() -> Self {
        Self {
            max_connections: DEFAULT_MAX_CONNECTIONS,
        }
    }
}

/// Something that happened to one forwarded connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardEvent {
    /// The peer opened the channel; bytes flow.
    Opened { id: u64 },
    /// The channel could not be opened (port closed there, refused, timed
    /// out). The local connection was closed; the forward keeps running.
    Failed { id: u64, error: String },
    /// The connection ended. Byte counts: local → peer, peer → local.
    Closed { id: u64, sent: u64, received: u64 },
    /// Over the connection cap: closed at once.
    Refused { id: u64, max: usize },
    /// `accept` failed (the listener keeps going).
    AcceptError { error: String },
}

/// Why a forward ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardEnd {
    /// [`LocalForward::stop`] was called.
    Stopped,
    /// The SSH session closed: the peer went offline or dropped us.
    SessionClosed,
}

/// A running forward. Dropping it stops the listener and every connection.
#[derive(Debug)]
pub struct LocalForward {
    local_addrs: Vec<SocketAddr>,
    remote_port: u16,
    stop: CancellationToken,
    task: Option<JoinHandle<ForwardEnd>>,
    events: mpsc::Receiver<ForwardEvent>,
}

impl LocalForward {
    /// The IPv4 address: `127.0.0.1:<port>`.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addrs[0]
    }

    /// Every bound address: `127.0.0.1:<port>`, then `[::1]:<port>` when
    /// IPv6 loopback exists on this host.
    pub fn local_addrs(&self) -> &[SocketAddr] {
        &self.local_addrs
    }

    pub fn remote_port(&self) -> u16 {
        self.remote_port
    }

    /// Next event; `None` once the forward has ended (by itself or stopped)
    /// and every buffered event was read. Then [`Self::ended`] says why.
    pub async fn next_event(&mut self) -> Option<ForwardEvent> {
        self.events.recv().await
    }

    /// Wait until the forward ends by itself (session closed) or is stopped.
    /// Cancel-safe: call it again after a `select!` dropped it.
    pub async fn ended(&mut self) -> ForwardEnd {
        match self.task.as_mut() {
            Some(task) => {
                let end = task.await.unwrap_or(ForwardEnd::Stopped);
                self.task = None;
                end
            }
            None => ForwardEnd::Stopped,
        }
    }

    /// Stop accepting, close every forwarded connection, wait for that.
    pub async fn stop(&mut self) -> ForwardEnd {
        self.stop.cancel();
        self.ended().await
    }
}

impl Drop for LocalForward {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// The loopback listeners of one forward: `127.0.0.1:<port>` and, when the
/// host has IPv6 loopback, `[::1]:<port>`. Only [`bind_local`] makes one.
#[derive(Debug)]
pub struct LocalListeners {
    v4: TcpListener,
    v6: Option<TcpListener>,
    port: u16,
}

impl LocalListeners {
    pub fn port(&self) -> u16 {
        self.port
    }

    /// `127.0.0.1:<port>`, then `[::1]:<port>` if bound.
    pub fn addrs(&self) -> Vec<SocketAddr> {
        let mut out = vec![SocketAddr::V4(SocketAddrV4::new(LOCAL_HOST, self.port))];
        if self.v6.is_some() {
            out.push(SocketAddr::V6(SocketAddrV6::new(
                LOCAL_HOST_V6,
                self.port,
                0,
                0,
            )));
        }
        out
    }

    /// False when the host has no IPv6 loopback: only `127.0.0.1` is bound.
    pub fn has_ipv6(&self) -> bool {
        self.v6.is_some()
    }

    async fn accept(&self) -> std::io::Result<(TcpStream, SocketAddr)> {
        match &self.v6 {
            Some(v6) => tokio::select! {
                r = self.v4.accept() => r,
                r = v6.accept() => r,
            },
            None => self.v4.accept().await,
        }
    }
}

/// One listening socket. `SO_REUSEADDR` only on Linux (see the module docs).
fn listen_on(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let socket = match addr {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    socket.set_reuseaddr(cfg!(target_os = "linux"))?;
    socket.bind(addr)?;
    socket.listen(128)
}

/// `EAFNOSUPPORT` (no IPv6 sockets at all). The number differs per OS and
/// means something else on the other one, so it is gated.
#[cfg(target_os = "linux")]
const EAFNOSUPPORT: i32 = 97;
/// `EAFNOSUPPORT` on macOS and the BSDs (`sys/errno.h`).
#[cfg(all(unix, not(target_os = "linux")))]
const EAFNOSUPPORT: i32 = 47;
/// `WSAEAFNOSUPPORT` (winsock2.h): Windows sockets report this code.
#[cfg(windows)]
const EAFNOSUPPORT: i32 = 10047;

/// The host cannot use `::1` at all (no IPv6, or no loopback address).
fn ipv6_unavailable(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::AddrNotAvailable | ErrorKind::Unsupported
    ) || e.raw_os_error() == Some(EAFNOSUPPORT)
}

/// Bind the forward's local port on `127.0.0.1` and `[::1]` (0 = any free
/// port, the same on both). A port in use on either address is an error;
/// with `0`, a port `[::1]` already has is skipped and another tried. When
/// the host has no IPv6 loopback, only `127.0.0.1` is bound
/// ([`LocalListeners::has_ipv6`]).
pub async fn bind_local(port: u16) -> Result<LocalListeners> {
    let attempts = if port == 0 { PICK_ATTEMPTS } else { 1 };
    let mut last = None;
    for _ in 0..attempts {
        let v4_addr = SocketAddr::V4(SocketAddrV4::new(LOCAL_HOST, port));
        let v4 = match listen_on(v4_addr) {
            Ok(l) => l,
            Err(e) => return Err(bind_error(v4_addr, e).await),
        };
        let got = v4.local_addr()?.port();
        let v6_addr = SocketAddr::V6(SocketAddrV6::new(LOCAL_HOST_V6, got, 0, 0));
        match listen_on(v6_addr) {
            Ok(v6) => {
                return Ok(LocalListeners {
                    v4,
                    v6: Some(v6),
                    port: got,
                });
            }
            Err(e) if ipv6_unavailable(&e) => {
                tracing::debug!(error = %e, "forward: no IPv6 loopback; 127.0.0.1 only");
                return Ok(LocalListeners {
                    v4,
                    v6: None,
                    port: got,
                });
            }
            Err(e) if port == 0 && e.kind() == ErrorKind::AddrInUse => {
                last = Some((v6_addr, e));
            }
            Err(e) => return Err(bind_error(v6_addr, e).await),
        }
    }
    let (addr, e) = last.expect("at least one attempt");
    Err(bind_error(addr, e).await)
}

/// A clear error for a failed bind. For "in use", probe the address: if
/// something answers, another program has it; if nothing does, the port is
/// most likely held by a recent connection still closing (TIME_WAIT).
async fn bind_error(addr: SocketAddr, e: std::io::Error) -> NestError {
    let msg = match e.kind() {
        ErrorKind::AddrInUse => {
            let answered = matches!(
                tokio::time::timeout(PROBE_TIMEOUT, TcpStream::connect(addr)).await,
                Ok(Ok(_))
            );
            if answered {
                format!(
                    "{addr} is already in use by another program; choose another local \
                     port with --local <port> (0 picks a free one)"
                )
            } else {
                format!(
                    "{addr} is already in use, but nothing answers there: a recent forward \
                     on this port may still be closing. Wait a minute, or choose another \
                     local port with --local <port> (0 picks a free one)"
                )
            }
        }
        ErrorKind::PermissionDenied => format!(
            "not allowed to listen on {addr} (ports below 1024 may need root); \
             choose another with --local <port>"
        ),
        _ => format!("cannot listen on {addr}: {e}"),
    };
    NestError::Io(std::io::Error::new(e.kind(), msg))
}

/// Forward `127.0.0.1:local_port` (and `[::1]`) here to
/// `127.0.0.1:remote_port` on the session's peer, with default options.
pub async fn local(
    session: Arc<SshSession>,
    remote_port: u16,
    local_port: u16,
) -> Result<LocalForward> {
    let listeners = bind_local(local_port).await?;
    local_with(session, remote_port, listeners, ForwardOptions::default())
}

/// [`local`] on listeners from [`bind_local`].
pub fn local_with(
    session: Arc<SshSession>,
    remote_port: u16,
    listeners: LocalListeners,
    opts: ForwardOptions,
) -> Result<LocalForward> {
    if remote_port == 0 {
        return Err(NestError::Usage("remote port must be 1 to 65535".into()));
    }
    let local_addrs = listeners.addrs();
    let stop = CancellationToken::new();
    let (tx, events) = mpsc::channel(EVENT_BUFFER);
    let task = tokio::spawn(accept_loop(
        session,
        remote_port,
        listeners,
        opts.max_connections.max(1),
        stop.clone(),
        tx,
    ));
    Ok(LocalForward {
        local_addrs,
        remote_port,
        stop,
        task: Some(task),
        events,
    })
}

fn emit(tx: &mpsc::Sender<ForwardEvent>, ev: ForwardEvent) {
    // A slow reader loses events, never stalls the forward.
    let _ = tx.try_send(ev);
}

async fn accept_loop(
    session: Arc<SshSession>,
    remote_port: u16,
    listeners: LocalListeners,
    max: usize,
    stop: CancellationToken,
    tx: mpsc::Sender<ForwardEvent>,
) -> ForwardEnd {
    let slots = Arc::new(Semaphore::new(max));
    let mut conns = JoinSet::new();
    let mut check = tokio::time::interval(SESSION_CHECK);
    let mut next_id = 0u64;
    let end = loop {
        tokio::select! {
            _ = stop.cancelled() => break ForwardEnd::Stopped,
            _ = check.tick() => {
                if session.is_closed() {
                    break ForwardEnd::SessionClosed;
                }
            }
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
            accepted = listeners.accept() => match accepted {
                Ok((tcp, _from)) => {
                    next_id += 1;
                    let id = next_id;
                    match slots.clone().try_acquire_owned() {
                        Ok(permit) => {
                            let session = session.clone();
                            let tx = tx.clone();
                            conns.spawn(async move {
                                serve(&session, remote_port, tcp, id, &tx).await;
                                drop(permit);
                            });
                        }
                        Err(_) => {
                            drop(tcp);
                            tracing::debug!(id, max, "forward: over the connection cap");
                            emit(&tx, ForwardEvent::Refused { id, max });
                        }
                    }
                }
                Err(e) => {
                    emit(&tx, ForwardEvent::AcceptError { error: e.to_string() });
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            },
        }
    };
    drop(listeners);
    conns.shutdown().await;
    tracing::debug!(?end, "forward: ended");
    end
}

/// One forwarded connection: open the channel (bounded by the session's op
/// timeout), then copy both ways until either side closes.
async fn serve(
    session: &SshSession,
    remote_port: u16,
    mut tcp: TcpStream,
    id: u64,
    tx: &mpsc::Sender<ForwardEvent>,
) {
    let channel = match session.open_direct_tcpip(REMOTE_HOST, remote_port).await {
        Ok(c) => c,
        Err(e) => {
            tracing::debug!(id, error = %e, "forward: channel open failed");
            emit(
                tx,
                ForwardEvent::Failed {
                    id,
                    error: e.to_string(),
                },
            );
            return;
        }
    };
    emit(tx, ForwardEvent::Opened { id });
    let mut stream = channel.into_stream();
    let (sent, received) = tokio::io::copy_bidirectional(&mut tcp, &mut stream)
        .await
        .unwrap_or((0, 0));
    tracing::debug!(id, sent, received, "forward: connection closed");
    emit(tx, ForwardEvent::Closed { id, sent, received });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_ipv6_sockets_map_like_eafnosupport_on_every_os() {
        let raw = std::io::Error::from_raw_os_error;
        assert!(ipv6_unavailable(&raw(EAFNOSUPPORT)));
        #[cfg(target_os = "linux")]
        assert!(ipv6_unavailable(&raw(97)));
        #[cfg(target_os = "macos")]
        assert!(ipv6_unavailable(&raw(47)));
        // Windows sockets: WSAEAFNOSUPPORT, and WSAEADDRNOTAVAIL (std maps
        // it to AddrNotAvailable).
        #[cfg(windows)]
        {
            assert!(ipv6_unavailable(&raw(10047)));
            assert!(ipv6_unavailable(&raw(10049)));
        }
        // A busy port or a refusal is a real error, not "no IPv6".
        assert!(!ipv6_unavailable(&ErrorKind::AddrInUse.into()));
        assert!(!ipv6_unavailable(&ErrorKind::PermissionDenied.into()));
        #[cfg(windows)]
        assert!(!ipv6_unavailable(&raw(10048))); // WSAEADDRINUSE
    }
}
