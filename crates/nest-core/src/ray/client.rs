//! Rayfish daemon client: one Unix-socket connection per request, one
//! timeout around the whole exchange (connect, send, reply), frames capped at
//! [`MAX_FRAME_LEN`] by `ray_proto`'s codec, and daemon `Error{..}` replies
//! mapped to [`NestError`].
//!
//! The socket path comes from `NEST_RAY_SOCKET`, else the per-OS default.
//! We never call `ray_proto::ipc::connect`/`set_socket_path`: that path is a
//! process-global set-once value.
//!
//! Windows (X-W0): no transport yet; every request returns `Unsupported`
//! (exit 2 in the CLI). X-W2 brings the named-pipe client.

use std::error::Error as StdError;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ray_proto::ipc::{self, IpcMessage, NodeStatus};
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio_util::codec::LengthDelimitedCodecError;

use super::model::{Conn, Machine, Overview, PingReport, clean_message, clean_text};
use crate::config::NEST_RAY_SOCKET_ENV;
use crate::control::transport::Stream;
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

/// Longest gap between probes a `ping` may ask for.
pub const MAX_PING_INTERVAL: Duration = Duration::from_secs(10);

/// Timeout for a whole `Ping` exchange: `base` + dial allowance (15 s) +
/// `count` × (`interval` + 1 s probe timeout). `count` and `interval` are
/// clamped like [`RayClient::ping`] does; the sum saturates instead of
/// overflowing (e.g. `base = Duration::MAX`).
pub fn ping_timeout(base: Duration, count: u32, interval: Duration) -> Duration {
    let count = count.clamp(1, MAX_PING_COUNT);
    let per_probe = interval
        .min(MAX_PING_INTERVAL)
        .saturating_add(PING_PROBE_TIMEOUT);
    base.saturating_add(PING_DIAL_ALLOWANCE)
        .saturating_add(per_probe.saturating_mul(count))
}

/// Where the Rayfish daemon listens on this OS. Windows: Rayfish's fixed
/// pipe (rf:ray-proto/src/ipc.rs:1909,1946), shown in messages only until
/// X-W2.
pub fn default_socket_path() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"\\.\pipe\rayfish")
    } else if cfg!(target_os = "macos") {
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
        self.request_verified(op, msg, timeout, |_| Ok(())).await
    }

    /// [`RayClient::request_with_timeout`], but `verify` sees the connected
    /// stream before anything is sent (e.g. a peer-credential check). An
    /// `Err` from `verify` closes the connection unsent.
    pub(crate) async fn request_verified(
        &self,
        op: &str,
        msg: IpcMessage,
        timeout: Duration,
        verify: impl FnOnce(&Stream) -> Result<()> + Send,
    ) -> Result<IpcMessage> {
        let reply = match tokio::time::timeout(timeout, self.exchange_with(msg, verify)).await {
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

    async fn exchange_with(
        &self,
        msg: IpcMessage,
        verify: impl FnOnce(&Stream) -> Result<()>,
    ) -> Result<IpcMessage> {
        let stream = self.connect_stream().await?;
        verify(&stream)?;
        let mut framed = ipc::framed(stream);
        ipc::send(&mut framed, msg)
            .await
            .map_err(|e| transport_error(Stage::Send, e.chain()))?;
        ipc::recv(&mut framed)
            .await
            .map_err(|e| transport_error(Stage::Reply, e.chain()))
    }

    #[cfg(unix)]
    async fn connect_stream(&self) -> Result<Stream> {
        UnixStream::connect(&self.socket)
            .await
            .map_err(|e| self.connect_error(e))
    }

    /// Windows (X-W0): no Rayfish transport yet (X-W2).
    #[cfg(windows)]
    async fn connect_stream(&self) -> Result<Stream> {
        Err(NestError::Unsupported(
            crate::control::transport::RAYFISH_NOT_YET,
        ))
    }

    #[cfg(unix)]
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

    /// Live probe of a machine found with [`Overview::find`]: sends its full
    /// endpoint id (see [`RayClient::ping`]).
    pub async fn ping_machine(
        &self,
        machine: &Machine,
        count: u32,
        interval: Duration,
    ) -> Result<PingReport> {
        self.ping(&machine.endpoint_id, count, interval).await
    }

    /// Live probe. `peer` goes to Rayfish's `resolve_peer_name`, which takes
    /// only a `.ray` name (via Magic DNS), `self`, or an endpoint-id prefix
    /// naming one peer; it does **not** take a mesh IPv6. Nestwork sends the
    /// full endpoint id: exact, and immune to the same hostname on two
    /// networks. (AGENTS.md "dial by ipv6" is about SSH/socket connections,
    /// not this IPC field.)
    ///
    /// `count` is clamped to `1..=MAX_PING_COUNT`; the timeout is
    /// [`ping_timeout`].
    pub async fn ping(&self, peer: &str, count: u32, interval: Duration) -> Result<PingReport> {
        let count = count.clamp(1, MAX_PING_COUNT);
        let interval = interval.min(MAX_PING_INTERVAL);
        let timeout = ping_timeout(self.timeout, count, interval);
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
    let mut oversize = false;
    let mut decode = false;
    for err in chain.by_ref() {
        top.get_or_insert_with(|| err.to_string());
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            io_kind.get_or_insert(io.kind());
            // The codec wraps this exact type in an InvalidData io::Error
            // when a length prefix exceeds the cap.
            oversize |= io
                .get_ref()
                .is_some_and(|inner| inner.is::<LengthDelimitedCodecError>());
        }
        if err.downcast_ref::<rmp_serde::decode::Error>().is_some() {
            decode = true;
        }
    }
    let msg = match (io_kind, decode) {
        _ if oversize => {
            format!("Rayfish sent a frame larger than the {MAX_FRAME_LEN}-byte limit")
        }
        (Some(ErrorKind::InvalidData), false) => format!("invalid data from Rayfish while {what}"),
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

pub(crate) fn unexpected(op: &str) -> NestError {
    NestError::Protocol(format!("Rayfish sent an unexpected reply to {op}"))
}

/// Fix for Rayfish's standalone-daemon refusal (rf:src/daemon/ipc_dispatch.rs:126-131).
pub const OPERATOR_FIX: &str = "This user is not a Rayfish operator. Run `sudo ray set-operator $USER` \
     once on this machine, then try again.";

/// Fix for the macOS app-mode refusal (rf:src/daemon/mesh/bootstrap.rs:990-992).
pub const APP_MODE_FIX: &str = "The Rayfish app runs the network on this Mac and only takes \
     changes from the macOS user who connected it. Connect the Rayfish app as this user, \
     then try again.";

/// Map a daemon `Error{message}`: permission problems get their own kind,
/// with one fix per daemon mode (see [`permission_fix`]).
fn daemon_error(message: &str) -> NestError {
    let message = clean_message(message);
    if message.to_ascii_lowercase().contains("permission denied") {
        NestError::RayPermission {
            hint: permission_fix(&message),
        }
    } else {
        NestError::Ray { message }
    }
}

/// The one fix to show for a Rayfish "permission denied" message. The daemon's
/// wording tells which mode it runs in: a standalone daemon names
/// `set-operator`, the macOS app's packet tunnel names "the macOS user who
/// connected the Rayfish app". Anything else keeps the daemon's text after
/// the first colon, on one line.
pub fn permission_fix(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    if lower.contains("not authorized to control rayfish") || lower.contains("set-operator") {
        return OPERATOR_FIX.to_owned();
    }
    if lower.contains("connected the rayfish app") {
        return APP_MODE_FIX.to_owned();
    }
    let rest = message
        .split_once(':')
        .map(|(_, r)| r.trim())
        .filter(|r| !r.is_empty())
        .unwrap_or(message);
    rest.replace(['\n', '\r'], " ")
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
        #[cfg(windows)]
        assert_eq!(default_socket_path(), PathBuf::from(r"\\.\pipe\rayfish"));
    }

    #[test]
    fn ping_timeout_typical_min_and_caps() {
        let s = Duration::from_secs;
        // 5 + 15 + 3 × (1 + 1)
        assert_eq!(ping_timeout(s(5), 3, s(1)), s(26));
        // count 0 counts as 1, zero interval still waits for the probe.
        assert_eq!(ping_timeout(s(5), 0, Duration::ZERO), s(21));
        // count and interval are capped: 5 + 15 + 20 × (10 + 1)
        assert_eq!(ping_timeout(s(5), u32::MAX, s(3600)), s(240));
        assert_eq!(ping_timeout(Duration::MAX, 3, s(1)), Duration::MAX);
        assert_eq!(ping_timeout(s(5), 20, Duration::MAX), s(240));
    }

    fn io_chain(err: &std::io::Error) -> NestError {
        transport_error(
            Stage::Reply,
            std::iter::once(err as &(dyn StdError + 'static)),
        )
    }

    #[test]
    fn only_codec_oversize_is_reported_as_oversize() {
        use tokio_util::codec::{Decoder, LengthDelimitedCodec};
        let mut codec = LengthDelimitedCodec::builder()
            .max_frame_length(8)
            .new_codec();
        let mut buf = bytes_with_len(1000);
        let err = codec.decode(&mut buf).unwrap_err();
        assert!(matches!(io_chain(&err), NestError::Protocol(m) if m.contains("larger than")));

        let other =
            std::io::Error::new(ErrorKind::InvalidData, "stream did not contain valid UTF-8");
        match io_chain(&other) {
            NestError::Protocol(m) => {
                assert!(m.starts_with("invalid data from Rayfish"), "{m}");
                assert!(!m.contains("larger"));
            }
            e => panic!("{e:?}"),
        }
    }

    fn bytes_with_len(len: u32) -> tokio_util::bytes::BytesMut {
        let mut b = tokio_util::bytes::BytesMut::new();
        b.extend_from_slice(&len.to_be_bytes());
        b
    }

    #[test]
    fn daemon_errors_map_by_kind() {
        let e = daemon_error(
            "permission denied: this user is not authorized to control rayfish.\nrun sudo ray set-operator",
        );
        match e {
            NestError::RayPermission { hint } => {
                assert_eq!(hint, OPERATOR_FIX);
                assert!(hint.contains("sudo ray set-operator $USER"));
            }
            other => panic!("{other:?}"),
        }
        // macOS app mode (rf:src/daemon/mesh/bootstrap.rs:991).
        match daemon_error(
            "permission denied: run ray as the macOS user who connected the Rayfish app",
        ) {
            NestError::RayPermission { hint } => assert_eq!(hint, APP_MODE_FIX),
            other => panic!("{other:?}"),
        }
        match daemon_error("permission denied: this rootless instance\nbelongs to another user") {
            NestError::RayPermission { hint } => {
                assert_eq!(hint, "this rootless instance?belongs to another user")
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
                assert!(message.chars().count() <= super::super::model::MAX_MESSAGE_CHARS + 1)
            }
            other => panic!("{other:?}"),
        }
    }
}
