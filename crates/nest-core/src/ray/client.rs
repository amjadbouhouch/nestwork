//! Rayfish daemon client: one Unix-socket connection per request, one
//! timeout around the whole exchange (connect, send, reply), frames capped at
//! [`MAX_FRAME_LEN`] by `ray_proto`'s codec, and daemon `Error{..}` replies
//! mapped to [`NestError`].
//!
//! The socket path comes from `NEST_RAY_SOCKET`, else the per-OS default.
//! We never call `ray_proto::ipc::connect`/`set_socket_path`: that path is a
//! process-global set-once value.

use std::error::Error as StdError;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ray_proto::ipc::{self, IpcMessage, NodeStatus};
use tokio::net::UnixStream;

use super::model::{Conn, Overview, PingReport, clean_text, clean_text_max};
use crate::config::NEST_RAY_SOCKET_ENV;
use crate::error::{NestError, Result};

/// Default per-request timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Largest frame body either side accepts (Rayfish's own limit, 1 MiB).
pub const MAX_FRAME_LEN: usize = ipc::MAX_FRAME_LEN;

/// Most probes one `ping` may ask for.
pub const MAX_PING_COUNT: u32 = 20;

/// Rayfish answers each probe within 1 s and may first dial an idle peer;
/// this covers the dial on top of [`RayClient::timeout`].
const PING_DIAL_ALLOWANCE: Duration = Duration::from_secs(15);
const PING_PROBE_TIMEOUT: Duration = Duration::from_secs(1);

/// Longest daemon error text we pass on.
const MAX_DAEMON_MESSAGE_CHARS: usize = 300;

/// Where the Rayfish daemon listens on this OS.
pub fn default_socket_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from("/var/run/rayfish.sock")
    } else {
        PathBuf::from("/var/run/rayfish/rayfish.sock")
    }
}

/// Pure rule behind [`socket_path_from_env`]: a non-empty override wins.
pub fn socket_path_from(override_path: Option<OsString>) -> PathBuf {
    match override_path {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => default_socket_path(),
    }
}

/// `$NEST_RAY_SOCKET`, else [`default_socket_path`].
pub fn socket_path_from_env() -> PathBuf {
    socket_path_from(std::env::var_os(NEST_RAY_SOCKET_ENV))
}

/// Handle to the daemon. Cheap to clone; holds no connection.
#[derive(Debug, Clone)]
pub struct RayClient {
    socket: PathBuf,
    timeout: Duration,
}

impl RayClient {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Client for the socket named by the environment (see [`socket_path_from_env`]).
    pub fn from_env() -> Self {
        Self::new(socket_path_from_env())
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Send one request on a fresh connection and return the reply, with the
    /// default timeout. A daemon `Error{..}` reply becomes `Err`.
    /// `op` names the request in timeout messages ("status").
    pub async fn request(&self, op: &str, msg: IpcMessage) -> Result<IpcMessage> {
        self.request_with_timeout(op, msg, self.timeout).await
    }

    /// [`RayClient::request`] with an explicit timeout for the whole exchange.
    pub async fn request_with_timeout(
        &self,
        op: &str,
        msg: IpcMessage,
        timeout: Duration,
    ) -> Result<IpcMessage> {
        let reply = match tokio::time::timeout(timeout, self.exchange(msg)).await {
            Ok(reply) => reply?,
            Err(_) => {
                tracing::debug!(op, ?timeout, "rayfish request timed out");
                return Err(NestError::Timeout {
                    op: format!("Rayfish {op}"),
                    after: timeout,
                });
            }
        };
        match reply {
            IpcMessage::Error { message } => Err(daemon_error(&message)),
            other => Ok(other),
        }
    }

    async fn exchange(&self, msg: IpcMessage) -> Result<IpcMessage> {
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|e| self.connect_error(e))?;
        let mut framed = ipc::framed(stream);
        ipc::send(&mut framed, msg)
            .await
            .map_err(|e| transport_error(Stage::Send, e.chain()))?;
        ipc::recv(&mut framed)
            .await
            .map_err(|e| transport_error(Stage::Reply, e.chain()))
    }

    fn connect_error(&self, e: std::io::Error) -> NestError {
        match e.kind() {
            // No socket file, or a stale one nobody listens on.
            ErrorKind::NotFound | ErrorKind::ConnectionRefused => NestError::RayUnavailable {
                socket: self.socket.clone(),
            },
            ErrorKind::PermissionDenied => NestError::RayPermission {
                hint: format!("cannot open the Rayfish socket {}", self.socket.display()),
            },
            kind => NestError::Io(std::io::Error::new(
                kind,
                format!(
                    "cannot connect to Rayfish at {}: {e}",
                    self.socket.display()
                ),
            )),
        }
    }

    /// `Status` → the raw `NodeStatus`.
    pub async fn status(&self) -> Result<NodeStatus> {
        match self.request("status", IpcMessage::Status).await? {
            IpcMessage::StatusResponse(s) => Ok(s),
            _ => Err(unexpected("status")),
        }
    }

    /// `Status` → Nestwork's [`Overview`] (deduped machines).
    pub async fn overview(&self) -> Result<Overview> {
        Ok(Overview::from_status(&self.status().await?))
    }

    /// Live probe. `peer` is what Rayfish resolves (Nestwork passes the mesh
    /// IPv6 of a machine found with [`Overview::find`]). `count` is clamped to
    /// `1..=MAX_PING_COUNT`. The timeout grows with `count` and `interval`.
    pub async fn ping(&self, peer: &str, count: u32, interval: Duration) -> Result<PingReport> {
        let count = count.clamp(1, MAX_PING_COUNT);
        let interval = interval.min(Duration::from_secs(10));
        let timeout = self.timeout + PING_DIAL_ALLOWANCE + (interval + PING_PROBE_TIMEOUT) * count;
        let msg = IpcMessage::Ping {
            peer: peer.to_owned(),
            count,
            interval_ms: interval.as_millis() as u64,
        };
        match self.request_with_timeout("ping", msg, timeout).await? {
            IpcMessage::PingResponse {
                peer_name,
                conn_type,
                network,
                probes,
                ..
            } => {
                // A hostile daemon could send millions of probes; we asked for `count`.
                let probes = probes
                    .into_iter()
                    .take(count as usize)
                    .map(|p| p.filter(|r| r.is_finite() && *r >= 0.0))
                    .collect();
                Ok(PingReport {
                    peer_name: clean_text(&peer_name),
                    network: clean_text(&network),
                    conn: Conn::from(&conn_type),
                    probes,
                })
            }
            _ => Err(unexpected("ping")),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Stage {
    Send,
    Reply,
}

/// Classify a failure of `ipc::send`/`ipc::recv` (an `anyhow` chain from
/// `ray_proto`). Never panics, never echoes raw bytes.
fn transport_error<'a>(
    stage: Stage,
    mut chain: impl Iterator<Item = &'a (dyn StdError + 'static)>,
) -> NestError {
    let what = match stage {
        Stage::Send => "sending the request",
        Stage::Reply => "reading the reply",
    };
    let mut top = None;
    let mut io_kind = None;
    let mut decode = false;
    for err in chain.by_ref() {
        top.get_or_insert_with(|| err.to_string());
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            io_kind.get_or_insert(io.kind());
        }
        if err.downcast_ref::<rmp_serde::decode::Error>().is_some() {
            decode = true;
        }
    }
    let msg = match (io_kind, decode) {
        // LengthDelimitedCodec reports an oversize length prefix as InvalidData.
        (Some(ErrorKind::InvalidData), _) => {
            format!("Rayfish sent a frame larger than the {MAX_FRAME_LEN}-byte limit")
        }
        (_, true) => "Rayfish sent a reply this Nestwork cannot decode \
                      (garbage, or a Rayfish version Nestwork does not support)"
            .to_owned(),
        (Some(kind), _) => format!("connection to Rayfish failed while {what}: {kind}"),
        (None, false) if top.as_deref() == Some("connection closed") => {
            "Rayfish closed the connection without replying".to_owned()
        }
        (None, false) => format!("Rayfish connection failed while {what}"),
    };
    tracing::debug!(?stage, "rayfish transport error");
    NestError::Protocol(msg)
}

fn unexpected(op: &str) -> NestError {
    NestError::Protocol(format!("Rayfish sent an unexpected reply to {op}"))
}

/// Map a daemon `Error{message}`: permission problems get their own kind.
fn daemon_error(message: &str) -> NestError {
    let message = clean_text_max(message, MAX_DAEMON_MESSAGE_CHARS);
    if message.to_ascii_lowercase().contains("permission denied") {
        let rest = message
            .split_once(':')
            .map(|(_, r)| r.trim())
            .filter(|r| !r.is_empty())
            .unwrap_or(&message);
        NestError::RayPermission {
            hint: rest.to_owned(),
        }
    } else {
        NestError::Ray { message }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_override_wins_unless_empty() {
        assert_eq!(
            socket_path_from(Some("/tmp/x.sock".into())),
            PathBuf::from("/tmp/x.sock")
        );
        assert_eq!(socket_path_from(Some("".into())), default_socket_path());
        assert_eq!(socket_path_from(None), default_socket_path());
        #[cfg(target_os = "macos")]
        assert_eq!(
            default_socket_path(),
            PathBuf::from("/var/run/rayfish.sock")
        );
        #[cfg(target_os = "linux")]
        assert_eq!(
            default_socket_path(),
            PathBuf::from("/var/run/rayfish/rayfish.sock")
        );
    }

    #[test]
    fn daemon_errors_map_by_kind() {
        let e = daemon_error(
            "permission denied: this user is not authorized to control rayfish.\nrun sudo ray set-operator",
        );
        match e {
            NestError::RayPermission { hint } => {
                assert!(hint.starts_with("this user is not authorized"), "{hint}");
                assert!(!hint.contains('\n'));
            }
            other => panic!("{other:?}"),
        }
        match daemon_error("unknown peer 'x\x1b[31m'") {
            NestError::Ray { message } => assert_eq!(message, "unknown peer 'x?[31m'"),
            other => panic!("{other:?}"),
        }
        let long = "e".repeat(10_000);
        match daemon_error(&long) {
            NestError::Ray { message } => {
                assert!(message.chars().count() <= MAX_DAEMON_MESSAGE_CHARS + 1)
            }
            other => panic!("{other:?}"),
        }
    }
}
