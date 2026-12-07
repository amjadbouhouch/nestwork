//! Local `127.0.0.1` listener forwarded to a peer port via SSH `direct-tcpip`. Slice S9. High review.
//!
//! [`local`] binds `127.0.0.1:<local port>` (never a wildcard or another
//! address: there is no parameter for it) and, for each accepted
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
//! Events never carry data: ids, sizes and error text only.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::error::{NestError, Result};
use crate::ssh::SshSession;

/// The only local address a forward listens on.
pub const LOCAL_HOST: Ipv4Addr = Ipv4Addr::LOCALHOST;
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
    local_addr: SocketAddr,
    remote_port: u16,
    stop: CancellationToken,
    task: Option<JoinHandle<ForwardEnd>>,
    events: mpsc::Receiver<ForwardEvent>,
}

impl LocalForward {
    /// The bound local address (always `127.0.0.1:<port>`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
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

/// Bind `127.0.0.1:port` (0 = any free port) for a forward. Without
/// `SO_REUSEADDR`, so a port another program already listens on, even on a
/// wildcard address, is refused instead of shared.
pub fn bind_local(port: u16) -> Result<TcpListener> {
    let addr = SocketAddr::V4(SocketAddrV4::new(LOCAL_HOST, port));
    let bind = || -> std::io::Result<TcpListener> {
        let socket = TcpSocket::new_v4()?;
        socket.set_reuseaddr(false)?;
        socket.bind(addr)?;
        socket.listen(128)
    };
    bind().map_err(|e| match e.kind() {
        std::io::ErrorKind::AddrInUse => NestError::Io(std::io::Error::new(
            e.kind(),
            format!(
                "local port {port} on 127.0.0.1 is already in use; choose another with \
                 --local <port> (0 picks a free one)"
            ),
        )),
        std::io::ErrorKind::PermissionDenied => NestError::Io(std::io::Error::new(
            e.kind(),
            format!(
                "not allowed to listen on 127.0.0.1:{port} (ports below 1024 may need root); \
                 choose another with --local <port>"
            ),
        )),
        _ => NestError::Io(std::io::Error::new(
            e.kind(),
            format!("cannot listen on 127.0.0.1:{port}: {e}"),
        )),
    })
}

/// Forward `127.0.0.1:local_port` here to `127.0.0.1:remote_port` on the
/// session's peer, with default options.
pub async fn local(
    session: Arc<SshSession>,
    remote_port: u16,
    local_port: u16,
) -> Result<LocalForward> {
    let listener = bind_local(local_port)?;
    local_with(session, remote_port, listener, ForwardOptions::default())
}

/// [`local`] on a listener from [`bind_local`]. Refuses a listener on any
/// address other than `127.0.0.1`.
pub fn local_with(
    session: Arc<SshSession>,
    remote_port: u16,
    listener: TcpListener,
    opts: ForwardOptions,
) -> Result<LocalForward> {
    if remote_port == 0 {
        return Err(NestError::Usage("remote port must be 1 to 65535".into()));
    }
    let local_addr = listener.local_addr()?;
    if local_addr.ip() != LOCAL_HOST {
        return Err(NestError::Usage(
            "a forward listens on 127.0.0.1 only".into(),
        ));
    }
    let stop = CancellationToken::new();
    let (tx, events) = mpsc::channel(EVENT_BUFFER);
    let task = tokio::spawn(accept_loop(
        session,
        remote_port,
        listener,
        opts.max_connections.max(1),
        stop.clone(),
        tx,
    ));
    Ok(LocalForward {
        local_addr,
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
    listener: TcpListener,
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
            accepted = listener.accept() => match accepted {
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
    drop(listener);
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
