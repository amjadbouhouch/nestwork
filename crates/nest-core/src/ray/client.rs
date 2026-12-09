//! Rayfish daemon client: one connection per request, one timeout around
//! the whole exchange (connect, send, reply), frames capped at
//! [`MAX_FRAME_LEN`] by `ray_proto`'s codec, and daemon `Error{..}` replies
//! mapped to [`NestError`].
//!
//! Unix: a Unix socket whose path comes from `NEST_RAY_SOCKET`, else the
//! per-OS default. We never call `ray_proto::ipc::connect`/`set_socket_path`
//! on Unix: that path is a process-global set-once value.
//!
//! Windows: every request goes through `ray_proto::ipc::connect()`
//! (rf:ray-proto/src/ipc.rs:1941-1970), inside the same one timeout. It
//! opens Rayfish's fixed pipe `\\.\pipe\rayfish`, retries a busy pipe for
//! 5 s, and before a byte is sent refuses a pipe whose owner is not
//! LocalSystem (its `unsafe`, not ours). What that check proves: the pipe
//! object was created by LocalSystem, so a squatter that took the name
//! while the Rayfish service is not running is refused. What it does not
//! prove: which process serves the instance we reached. Rayfish's pipe ACL
//! grants Authenticated Users `GENERIC_WRITE` (rf:src/windows_security.rs:224-229),
//! which on a pipe includes `FILE_CREATE_PIPE_INSTANCE`, so while the
//! service runs another logged-in user may add an instance of the same
//! pipe; all instances share one security descriptor, so that instance
//! passes the owner check too (an upstream Rayfish matter; Rayfish's own
//! `ray` CLI has the same exposure).
//!
//! The pipe cannot be chosen: a shipped build ignores `NEST_RAY_SOCKET` and
//! the path given to [`RayClient::new`] (see `select_pipe`). Only the
//! `test-boundary` feature (nest-testkit) lets a client open another pipe,
//! the fake daemon's, and an optimized build with that feature does not
//! compile (the `compile_error!` below). If the timeout fires while the pipe
//! is still opening (e.g. busy), the Windows error says "opening"; a caller
//! whose timeout is longer than ray-proto's 5 s busy retry gets ray-proto's
//! own busy message instead.

// `test-boundary` lets tests weaken boundaries (control uid checks, the
// Windows Rayfish pipe). Cargo merges features across a whole-workspace
// build, and nest-testkit turns it on, so `cargo build --release` at the
// workspace root would link it into `nestwork`. Refuse that build.
#[cfg(all(feature = "test-boundary", not(debug_assertions)))]
compile_error!(
    "nest-core's `test-boundary` feature (tests only) is on in an optimized build. \
     A release build of the whole workspace merges in nest-testkit's features; \
     build the shipped binaries by package instead: \
     `cargo build --release -p nest-cli` or `cargo build --release -p nest-app`."
);

use std::error::Error as StdError;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ray_proto::ipc::{self, IpcMessage, NodeStatus};
use tokio_util::codec::{Framed, LengthDelimitedCodecError};

use super::model::{Conn, Machine, Overview, PingReport, clean_message, clean_text};
use crate::config::NEST_RAY_SOCKET_ENV;
use crate::error::{NestError, Result};

/// The stream a request travels on.
#[cfg(unix)]
pub(crate) type RayStream = tokio::net::UnixStream;
/// The stream a request travels on.
#[cfg(windows)]
pub(crate) type RayStream = tokio::net::windows::named_pipe::NamedPipeClient;

/// A connection with `ray_proto`'s codec (length prefix + msgpack, 1 MiB cap).
pub(crate) type RayFramed = Framed<RayStream, ipc::MsgpackCodec<IpcMessage>>;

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

/// How long ray-proto retries a busy Windows pipe before it gives up
/// (rf:ray-proto/src/ipc.rs:1943).
#[cfg(all(windows, feature = "test-boundary"))]
const PIPE_BUSY_WAIT: Duration = Duration::from_secs(5);

/// Where the Rayfish daemon listens on this OS. Windows: Rayfish's fixed
/// pipe (rf:ray-proto/src/ipc.rs:1909,1946), the only one a shipped build
/// opens.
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

/// `$NEST_RAY_SOCKET`, else [`default_socket_path`]. On Windows a shipped
/// build ignores the override ([`RayClient::new`]).
pub fn socket_path_from_env() -> PathBuf {
    socket_path_from(std::env::var_os(NEST_RAY_SOCKET_ENV))
}

/// Which Windows pipe a client opens.
#[cfg(windows)]
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pipe {
    /// Rayfish's service pipe, through `ray_proto::ipc::connect()` and its
    /// LocalSystem owner check. The only variant a shipped build has.
    Rayfish,
    /// A fake daemon's pipe (tests only): opened like `ipc::connect()` does,
    /// without the owner check (the fake runs as this user).
    #[cfg(feature = "test-boundary")]
    Test(PathBuf),
}

/// The pipe for a requested path and the path messages name. Without
/// `allow_test_pipe` (always false in a shipped build, which has no
/// [`Pipe::Test`] at all) every path means Rayfish's own pipe.
#[cfg(windows)]
fn select_pipe(requested: PathBuf, allow_test_pipe: bool) -> (PathBuf, Pipe) {
    let rayfish = default_socket_path();
    #[cfg(feature = "test-boundary")]
    if allow_test_pipe && !same_pipe_name(&requested, &rayfish) {
        return (requested.clone(), Pipe::Test(requested));
    }
    let _ = allow_test_pipe;
    if requested != rayfish {
        tracing::debug!("ignoring a Rayfish socket override on Windows");
    }
    (rayfish, Pipe::Rayfish)
}

/// Pipe names compare case-insensitively, with `/` read as `\`.
#[cfg(all(windows, feature = "test-boundary"))]
fn same_pipe_name(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    norm(a) == norm(b)
}

/// Handle to the daemon. Cheap to clone; holds no connection.
#[derive(Debug, Clone)]
pub struct RayClient {
    socket: PathBuf,
    timeout: Duration,
    #[cfg(windows)]
    pipe: Pipe,
}

impl RayClient {
    /// Client for the daemon at `socket`. Windows: a shipped build always
    /// talks to Rayfish's own pipe and [`RayClient::socket`] names it,
    /// whatever `socket` says (module docs).
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        #[cfg(windows)]
        let (socket, pipe) = select_pipe(socket.into(), cfg!(feature = "test-boundary"));
        Self {
            #[cfg(unix)]
            socket: socket.into(),
            #[cfg(windows)]
            socket,
            timeout: DEFAULT_TIMEOUT,
            #[cfg(windows)]
            pipe,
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
        verify: impl FnOnce(&RayStream) -> Result<()> + Send,
    ) -> Result<IpcMessage> {
        // Set once the connection is open, so a timeout can say which stage
        // it cut (Windows only; Unix messages stay as they were).
        let opened = AtomicBool::new(false);
        let whole = async {
            #[cfg(unix)]
            let framed = self.connect_socket().await?;
            #[cfg(windows)]
            let framed = self.connect_pipe().await?;
            opened.store(true, Ordering::Relaxed);
            verify(framed.get_ref())?;
            exchange(framed, msg).await
        };
        let reply = match tokio::time::timeout(timeout, whole).await {
            Ok(reply) => reply?,
            Err(_) => {
                tracing::debug!(op, ?timeout, "rayfish request timed out");
                let op = if cfg!(windows) && !opened.load(Ordering::Relaxed) {
                    format!("Rayfish {op} (opening {})", self.socket.display())
                } else {
                    format!("Rayfish {op}")
                };
                return Err(NestError::Timeout { op, after: timeout });
            }
        };
        match reply {
            IpcMessage::Error { message } => Err(daemon_error(&message)),
            other => Ok(other),
        }
    }

    #[cfg(unix)]
    async fn connect_socket(&self) -> Result<RayFramed> {
        self.connect_stream().await.map(ipc::framed)
    }

    /// The raw socket (Unix), for an exchange that is not one framed
    /// request and one reply (a file send passes a descriptor:
    /// [`super::transfer`]). The caller runs it under
    /// [`RayClient::within`].
    #[cfg(unix)]
    pub(crate) async fn connect_stream(&self) -> Result<RayStream> {
        tokio::net::UnixStream::connect(&self.socket)
            .await
            .map_err(|e| self.connect_error(e))
    }

    /// The framed pipe (Windows), for an exchange that is not one request
    /// and one reply (a file send streams chunks: [`super::transfer`]).
    /// The same open as every request ([`RayClient::request_verified`]);
    /// the caller runs it under [`RayClient::within`].
    #[cfg(windows)]
    pub(crate) async fn connect_framed(&self) -> Result<RayFramed> {
        self.connect_pipe().await
    }

    /// Run a whole exchange `fut` under one `timeout`, as
    /// [`RayClient::request_verified`] does (same timeout error), and map a
    /// daemon `Error{..}` reply like it.
    pub(crate) async fn within(
        &self,
        op: &str,
        timeout: Duration,
        fut: impl std::future::Future<Output = Result<IpcMessage>>,
    ) -> Result<IpcMessage> {
        match tokio::time::timeout(timeout, fut).await {
            Ok(Ok(IpcMessage::Error { message })) => Err(daemon_error(&message)),
            Ok(reply) => reply,
            Err(_) => {
                tracing::debug!(op, ?timeout, "rayfish request timed out");
                Err(NestError::Timeout {
                    op: format!("Rayfish {op}"),
                    after: timeout,
                })
            }
        }
    }

    /// Open the Windows pipe (under the caller's timeout). Shipped builds:
    /// only `ray_proto::ipc::connect()`, which returns no stream unless the
    /// pipe object's owner is LocalSystem: a squatter on the name while the
    /// Rayfish service is stopped gets nothing. It cannot tell an instance
    /// another logged-in user added while the service runs (module docs).
    #[cfg(windows)]
    async fn connect_pipe(&self) -> Result<RayFramed> {
        match &self.pipe {
            Pipe::Rayfish => ipc::connect()
                .await
                .map_err(|e| pipe_connect_error(&self.socket, e.chain())),
            #[cfg(feature = "test-boundary")]
            Pipe::Test(name) => test_pipe::open(name)
                .await
                .map(ipc::framed)
                .map_err(|e| pipe_connect_error(&self.socket, error_chain(&e))),
        }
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

/// Send `msg` and read one reply on an open connection.
async fn exchange(mut framed: RayFramed, msg: IpcMessage) -> Result<IpcMessage> {
    ipc::send(&mut framed, msg)
        .await
        .map_err(|e| transport_error(Stage::Send, e.chain()))?;
    ipc::recv(&mut framed)
        .await
        .map_err(|e| transport_error(Stage::Reply, e.chain()))
}

/// Windows error codes `ipc::connect()` reports from the pipe open
/// (rf:ray-proto/src/ipc.rs:1981-1988).
#[cfg(any(windows, test))]
mod win_code {
    pub const FILE_NOT_FOUND: i32 = 2;
    pub const PATH_NOT_FOUND: i32 = 3;
    pub const ACCESS_DENIED: i32 = 5;
}

/// Texts of ray-proto's owner check (rf:ray-proto/src/ipc.rs:2037-2048,
/// 2065-2068); none carries an OS error to match on. A reworded text after
/// a tag bump still sends nothing (`ipc::connect()` returned no stream); it
/// only changes which message the user sees.
#[cfg(any(windows, test))]
const OWNER_CHECK_TEXTS: [&str; 3] = [
    "rather than LocalSystem",
    "owner of the Rayfish service pipe",
    "service pipe owner",
];

/// Map a failed open of the Windows pipe (an `ipc::connect()` error chain,
/// or the test pipe's). The OS code decides when the chain has one;
/// ray-proto's owner check and its busy timeout have none, so their text
/// decides. Nothing was sent in any case.
#[cfg(any(windows, test))]
fn pipe_connect_error<'a>(
    socket: &Path,
    chain: impl Iterator<Item = &'a (dyn StdError + 'static)>,
) -> NestError {
    let mut top = None;
    let mut os_code = None;
    for err in chain {
        top.get_or_insert_with(|| err.to_string());
        if os_code.is_none() {
            os_code = err
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::raw_os_error);
        }
    }
    let top = clean_message(top.as_deref().unwrap_or("unknown error"));
    match os_code {
        Some(win_code::FILE_NOT_FOUND | win_code::PATH_NOT_FOUND) => NestError::RayUnavailable {
            socket: socket.to_owned(),
        },
        Some(win_code::ACCESS_DENIED) => NestError::RayPermission {
            hint: format!("cannot open the Rayfish pipe {}", socket.display()),
        },
        Some(_) => NestError::Io(std::io::Error::other(format!(
            "cannot connect to Rayfish at {}: {top}",
            socket.display()
        ))),
        None if OWNER_CHECK_TEXTS.iter().any(|t| top.contains(t)) => {
            NestError::RaySocketUntrusted {
                socket: socket.to_owned(),
                reason: format!("failed the owner check ({top})"),
            }
        }
        // E.g. "Rayfish service pipe remained busy for 5s; retry later".
        None => NestError::Ray { message: top },
    }
}

/// `err` and its sources, outermost first.
#[cfg(any(all(windows, feature = "test-boundary"), test))]
fn error_chain<'a>(
    err: &'a (dyn StdError + 'static),
) -> impl Iterator<Item = &'a (dyn StdError + 'static)> {
    std::iter::successors(Some(err), |&e| e.source())
}

/// The fake daemon's pipe (tests only; `test-boundary`).
#[cfg(all(windows, feature = "test-boundary"))]
mod test_pipe {
    use std::io;
    use std::path::Path;

    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
    use tokio::time::Instant;

    use super::{PIPE_BUSY_WAIT, win_code};

    const PIPE_PREFIX: &str = r"\\.\pipe\";
    /// `ERROR_PIPE_BUSY` (rf:ray-proto/src/ipc.rs:1983).
    const PIPE_BUSY: i32 = 231;

    /// `name` if it is `\\.\pipe\` plus one plain segment: no `\` or `/`
    /// after the prefix and not `.` or `..`, so Win32 path handling can
    /// never turn it into another pipe (e.g. `\\.\pipe\x\..\rayfish`, which
    /// would reach Rayfish's pipe without the owner check).
    pub(super) fn plain_name(name: &Path) -> Option<&str> {
        let name = name.to_str()?;
        let prefix = name.get(..PIPE_PREFIX.len())?;
        let rest = &name[PIPE_PREFIX.len()..];
        let plain = prefix.eq_ignore_ascii_case(PIPE_PREFIX)
            && !rest.is_empty()
            && rest != "."
            && rest != ".."
            && !rest.contains(['\\', '/']);
        plain.then_some(name)
    }

    /// Open `name` with `ipc::connect()`'s loop (rf:ray-proto/src/ipc.rs:1941-1965):
    /// retry a busy pipe every 50 ms for 5 s, then fail with its text. A
    /// name that is not a plain pipe name ([`plain_name`]) counts as missing
    /// (never opens a file or another pipe).
    pub(super) async fn open(name: &Path) -> io::Result<NamedPipeClient> {
        let Some(name) = plain_name(name) else {
            return Err(io::Error::from_raw_os_error(win_code::FILE_NOT_FOUND));
        };
        let deadline = Instant::now() + PIPE_BUSY_WAIT;
        loop {
            match ClientOptions::new().open(name) {
                Ok(client) => return Ok(client),
                Err(e) if e.raw_os_error() == Some(PIPE_BUSY) => {
                    if Instant::now() >= deadline {
                        return Err(io::Error::other(format!(
                            "Rayfish service pipe remained busy for {PIPE_BUSY_WAIT:?}; retry later"
                        )));
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Stage {
    Send,
    Reply,
}

/// Classify a failure of `ipc::send`/`ipc::recv` (an `anyhow` chain from
/// `ray_proto`). Never panics, never echoes raw bytes.
pub(crate) fn transport_error<'a>(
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

/// Fix for Rayfish's non-operator refusal on this OS ([`UNIX_OPERATOR_FIX`]
/// or [`WINDOWS_OPERATOR_FIX`]).
pub const OPERATOR_FIX: &str = if cfg!(windows) {
    WINDOWS_OPERATOR_FIX
} else {
    UNIX_OPERATOR_FIX
};

/// Fix for a standalone Unix daemon's refusal (rf:src/daemon/ipc_dispatch.rs:134-139).
pub const UNIX_OPERATOR_FIX: &str = "This user is not a Rayfish operator. Run `sudo ray set-operator $USER` \
     once on this machine, then try again.";

/// Fix for the Windows service's refusal (rf:src/daemon/ipc_dispatch.rs:140-145):
/// Windows has no sudo; `ray set-operator` runs in a terminal opened as
/// Administrator (rf:src/daemon/ipc_dispatch.rs:93-97, rf:src/main.rs:644-648)
/// and takes the account name of the user to allow. That terminal may run
/// as another account, so the hint names no variable like `%USERNAME%`.
pub const WINDOWS_OPERATOR_FIX: &str = "This user is not a Rayfish operator. In a terminal \
     opened as Administrator, run `ray set-operator <your Windows user name>` once on this \
     machine, then try again.";

/// Fix for the macOS app-mode refusal (rf:src/daemon/mesh/bootstrap.rs:990-992).
pub const APP_MODE_FIX: &str = "The Rayfish app runs the network on this Mac and only takes \
     changes from the macOS user who connected it. Connect the Rayfish app as this user, \
     then try again.";

/// Map a daemon `Error{message}`: permission problems get their own kind,
/// with one fix per daemon mode (see [`permission_fix`]).
pub(crate) fn daemon_error(message: &str) -> NestError {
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
                #[cfg(unix)]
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

    /// The Windows service's refusal of a non-operator
    /// (rf:src/daemon/ipc_dispatch.rs:140-145) and of `SetOperator`
    /// (rf:src/daemon/ipc_dispatch.rs:93-97) both get the operator fix,
    /// which on Windows names an Administrator terminal and no sudo.
    #[test]
    fn windows_refusals_get_the_windows_operator_fix() {
        for message in [
            "permission denied: this user is not authorized to control rayfish.\n\
             Grant access from an Administrator terminal with: ray set-operator <user>",
            "permission denied: set the operator from an Administrator terminal with: \
             ray set-operator <user>",
        ] {
            match daemon_error(message) {
                NestError::RayPermission { hint } => assert_eq!(hint, OPERATOR_FIX),
                other => panic!("{other:?}"),
            }
        }
        assert!(WINDOWS_OPERATOR_FIX.contains("as Administrator"));
        assert!(WINDOWS_OPERATOR_FIX.contains("`ray set-operator <your Windows user name>`"));
        assert!(!WINDOWS_OPERATOR_FIX.contains("sudo"));
        assert!(UNIX_OPERATOR_FIX.contains("`sudo ray set-operator $USER`"));
        #[cfg(windows)]
        assert_eq!(OPERATOR_FIX, WINDOWS_OPERATOR_FIX);
        #[cfg(unix)]
        assert_eq!(OPERATOR_FIX, UNIX_OPERATOR_FIX);
    }

    fn pipe_error(err: &(dyn StdError + 'static)) -> NestError {
        pipe_connect_error(Path::new(r"\\.\pipe\rayfish"), error_chain(err))
    }

    /// An `anyhow`-style chain: a context message over `source`.
    #[derive(Debug)]
    struct Context {
        message: &'static str,
        source: Option<std::io::Error>,
    }

    impl std::fmt::Display for Context {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.message)
        }
    }

    impl StdError for Context {
        fn source(&self) -> Option<&(dyn StdError + 'static)> {
            self.source.as_ref().map(|e| e as _)
        }
    }

    /// `ipc::connect()`'s errors (rf:ray-proto/src/ipc.rs:1941-1970), as
    /// chains of the same shape: pipe missing → not running (exit 3).
    #[test]
    fn missing_pipe_is_rayfish_not_running() {
        for code in [2, 3] {
            let err = Context {
                message: "daemon not running; start the Rayfish service",
                source: Some(std::io::Error::from_raw_os_error(code)),
            };
            match pipe_error(&err) {
                NestError::RayUnavailable { socket } => {
                    assert_eq!(socket, Path::new(r"\\.\pipe\rayfish"));
                }
                other => panic!("{code}: {other:?}"),
            }
        }
        let e = pipe_error(&Context {
            message: "daemon not running; start the Rayfish service",
            source: Some(std::io::Error::from_raw_os_error(2)),
        });
        assert_eq!(
            e.to_string(),
            r"Rayfish is not running (no daemon at \\.\pipe\rayfish)"
        );
    }

    /// The owner check fails with text only (rf:ray-proto/src/ipc.rs:2037-2048,
    /// 2065-2068): refused as untrusted, never as "not running".
    #[test]
    fn pipe_not_owned_by_local_system_is_refused() {
        for message in [
            "refusing IPC pipe owned by S-1-5-21-1-2-3-1001 rather than LocalSystem",
            "cannot read the owner of the Rayfish service pipe (Windows error 5)",
            "cannot format the Rayfish service pipe owner SID",
        ] {
            let err = Context {
                message,
                source: None,
            };
            match pipe_error(&err) {
                NestError::RaySocketUntrusted { socket, reason } => {
                    assert_eq!(socket, Path::new(r"\\.\pipe\rayfish"));
                    assert!(reason.starts_with("failed the owner check ("), "{reason}");
                    assert!(reason.contains(message), "{reason}");
                }
                other => panic!("{message}: {other:?}"),
            }
        }
    }

    /// Busy for 5 s: ray-proto's own text, passed on.
    #[test]
    fn busy_pipe_passes_ray_proto_text_on() {
        let err = Context {
            message: "Rayfish service pipe remained busy for 5s; retry later",
            source: None,
        };
        match pipe_error(&err) {
            NestError::Ray { message } => {
                assert_eq!(
                    message,
                    "Rayfish service pipe remained busy for 5s; retry later"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn other_pipe_open_errors_map_by_os_code() {
        let denied = Context {
            message: "cannot connect to Rayfish service pipe (Windows error 5)",
            source: Some(std::io::Error::from_raw_os_error(5)),
        };
        match pipe_error(&denied) {
            NestError::RayPermission { hint } => {
                assert_eq!(hint, r"cannot open the Rayfish pipe \\.\pipe\rayfish");
            }
            other => panic!("{other:?}"),
        }
        let other = Context {
            message: "cannot connect to Rayfish service pipe (Windows error 1450)",
            source: Some(std::io::Error::from_raw_os_error(1450)),
        };
        match pipe_error(&other) {
            NestError::Io(e) => {
                assert!(e.to_string().contains("Windows error 1450"), "{e}");
            }
            e => panic!("{e:?}"),
        }
        // Control characters in a message never reach the terminal.
        let hostile = Context {
            message: "refusing IPC pipe owned by \x1b[31mX rather than LocalSystem",
            source: None,
        };
        match pipe_error(&hostile) {
            NestError::RaySocketUntrusted { reason, .. } => assert!(!reason.contains('\x1b')),
            e => panic!("{e:?}"),
        }
    }

    /// A shipped build (no `test-boundary`) opens only Rayfish's pipe:
    /// `select_pipe` without test pipes maps every path to it, and
    /// messages name it.
    #[cfg(windows)]
    #[test]
    fn shipped_rule_selects_only_rayfish_pipe() {
        for requested in [
            r"\\.\pipe\nestwork-fake-ray",
            r"\\.\pipe\rayfish",
            r"C:\somewhere\ray.sock",
            "",
        ] {
            assert_eq!(
                select_pipe(PathBuf::from(requested), false),
                (default_socket_path(), Pipe::Rayfish),
                "{requested}"
            );
        }
    }

    /// Tests (`test-boundary`) may open a fake's pipe, but the name of
    /// Rayfish's own pipe, in any spelling, still goes through
    /// `ipc::connect()` and its owner check.
    #[cfg(all(windows, feature = "test-boundary"))]
    #[test]
    fn test_pipes_never_skip_the_owner_check_for_rayfish() {
        let fake = PathBuf::from(r"\\.\pipe\nestwork-fake-ray");
        assert_eq!(
            select_pipe(fake.clone(), true),
            (fake.clone(), Pipe::Test(fake))
        );
        for rayfish in [
            r"\\.\pipe\rayfish",
            r"\\.\PIPE\RayFish",
            r"//./pipe/rayfish",
        ] {
            assert_eq!(
                select_pipe(PathBuf::from(rayfish), true),
                (default_socket_path(), Pipe::Rayfish),
                "{rayfish}"
            );
        }
        let client = RayClient::new(r"\\.\pipe\nestwork-fake-ray");
        assert_eq!(client.socket(), Path::new(r"\\.\pipe\nestwork-fake-ray"));
    }

    /// A test pipe name is one plain segment after `\\.\pipe\`: names that
    /// Win32 could resolve to another pipe (Rayfish's among them) are never
    /// opened; they count as missing.
    #[cfg(all(windows, feature = "test-boundary"))]
    #[test]
    fn test_pipe_names_with_path_segments_are_refused() {
        for ok in [
            r"\\.\pipe\nestwork-fake-ray-1",
            r"\\.\PIPE\x.y",
            r"\\.\pipe\..x",
        ] {
            assert_eq!(test_pipe::plain_name(Path::new(ok)), Some(ok), "{ok}");
        }
        for bad in [
            r"\\.\pipe\x\..\rayfish",
            r"\\.\pipe\x/../rayfish",
            r"\\.\pipe\..\pipe\rayfish",
            r"\\.\pipe\.",
            r"\\.\pipe\..",
            r"\\.\pipe\",
            r"\\.\pipe",
            r"C:\somewhere\ray.sock",
            r"\\?\pipe\rayfish",
        ] {
            assert_eq!(test_pipe::plain_name(Path::new(bad)), None, "{bad}");
        }
        // The client takes such a name as a test pipe, and the open refuses
        // it as missing before anything is opened.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(RayClient::new(r"\\.\pipe\x\..\rayfish").status())
            .unwrap_err();
        assert!(matches!(err, NestError::RayUnavailable { .. }), "{err:?}");
    }
}
