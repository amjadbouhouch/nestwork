//! Control socket server: 0700 dir, 0600 socket, uid check per connection, lock, caps. Slice S6.
//!
//! The same accept loop serves `run/control.sock` and `run/link.sock`:
//! - `run/` is created 0700; startup is refused if it is a symlink, not a
//!   directory, group/other accessible, or owned by another uid ([`prepare_run_dir`]);
//! - one engine per home: an exclusive lock on `run/engine.lock` ([`InstanceLock`]);
//! - a socket path already there is removed only if it is a socket and
//!   connecting to it gets `ConnectionRefused` (a dead engine's leftover),
//!   like Rayfish's `bind_ipc_socket` (rf `src/daemon/mesh/bootstrap.rs:1116-1150`);
//!   then the new socket is set to 0600 ([`BoundSocket`]);
//! - every accepted connection: the peer's uid (`SO_PEERCRED`/`getpeereid`,
//!   via [`Boundary`]) must equal ours, else it is closed before a byte is
//!   read or written. For the link socket this holds too: Rayfish opens
//!   `direct-streamlocal` connections from a child that has become the login
//!   account (rf `src/ssh.rs:40-44`), so the peer uid is the user's;
//! - at most [`Limits::max_connections`] connections per socket; one more is
//!   told "busy" (control) or just closed (link) without being read;
//! - every request frame has a size cap and a read timeout; garbage or an
//!   oversize frame closes that connection only. The read timeout covers the
//!   wait for a request, not the engine's work on it: a `Watch` long-poll
//!   (≤ [`WATCH_MAX_WAIT`](crate::engine::WATCH_MAX_WAIT)) runs between two
//!   reads and is ended early if the client goes away meanwhile.
//!
//! Windows (X-W1): the control endpoint is a named pipe ([`bind_pipe`],
//! `transport::pipe`): random name, first-instance flag, a DACL for the
//! current user and SYSTEM, remote clients rejected, and `{ name, pid, proof }`
//! in `run/control.pipe`. The DACL replaces the per-connection uid check. Every
//! accepted connection is first sent the engine's proof ([`serve_control`],
//! busy notices too), so a client knows it reached this engine before it
//! sends anything (`transport::pipe::Proof`). The same
//! [`accept_loop`], connection cap, frame caps and timeouts serve it. No link
//! socket yet (X-W3): [`bind_socket`] returns `Unsupported`. The locks and
//! `run/` checks work as on Unix, with Windows' private-dir rules
//! (`identity::private_fs`).

use std::fs::File;
use std::future::Future;
#[cfg(unix)]
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::config::Paths;
#[cfg(windows)]
use crate::control::transport::pipe::Proof;
use crate::control::transport::{Listener, Stream};
use crate::control::{
    ControlError, ControlRequest, ControlResponse, MAX_REQUEST, MAX_RESPONSE, frame_bytes,
    read_frame, write_frame,
};
use crate::engine::Engine;
use crate::error::{NestError, Result};
#[cfg(unix)]
use crate::identity::private_fs::FileId;
use crate::identity::private_fs::{self, Owner};
use crate::link::codec::decode;

/// Longest socket path we bind (macOS `sun_path` is 104 bytes with the NUL).
pub const MAX_SOCKET_PATH: usize = 103;

/// Returns the uid of the process on the other end of a Unix stream.
#[cfg(unix)]
pub type PeerUidFn = Arc<dyn Fn(&Stream) -> std::io::Result<u32> + Send + Sync>;

/// Who may use our sockets and own our runtime dir.
///
/// The only constructor is [`Boundary::default`]: our real uid and the
/// kernel's peer credentials. Tests simulate another uid (they cannot change
/// uid) with the setters behind the `test-boundary` cargo feature, which only
/// `nest-testkit` turns on; shipped builds (CLI, later the UI) cannot weaken
/// the check.
///
/// A peer engine whose mesh SSH login is root reaches `run/link.sock` as
/// uid 0 (Rayfish connects as the login account) and is refused like any
/// other uid that is not ours.
///
/// Windows (X-W1): the pipe's DACL admits only our user and SYSTEM when a
/// client opens it, so [`Boundary::allows`] has nothing left to check;
/// `owner_uid` stands for the profile rule of `identity::private_fs`. Tests
/// may fix the control pipe's name ([`Boundary::set_pipe_name`]) to take it
/// first; shipped builds always pick a random one.
#[derive(Clone)]
pub struct Boundary {
    /// The only uid allowed to connect, and the required owner of `run/`.
    pub(crate) owner_uid: Owner,
    /// How the peer's uid is read from an accepted connection.
    #[cfg(unix)]
    pub(crate) peer_uid: PeerUidFn,
    /// Tests only: the control pipe's name instead of a random one.
    #[cfg(windows)]
    pub(crate) pipe_name: Option<String>,
}

impl Default for Boundary {
    fn default() -> Self {
        Self {
            owner_uid: private_fs::current_owner(),
            #[cfg(unix)]
            peer_uid: Arc::new(|s: &Stream| s.peer_cred().map(|c| c.uid())),
            #[cfg(windows)]
            pipe_name: None,
        }
    }
}

impl std::fmt::Debug for Boundary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Boundary")
            .field("owner_uid", &self.owner_uid)
            .finish_non_exhaustive()
    }
}

impl Boundary {
    /// The only uid allowed to connect.
    #[cfg(unix)]
    pub fn owner_uid(&self) -> u32 {
        self.owner_uid
    }

    /// Tests only: expect `uid` as the owner of `run/` and of peers.
    #[cfg(all(unix, feature = "test-boundary"))]
    pub fn set_owner_uid(&mut self, uid: u32) {
        self.owner_uid = uid;
    }

    /// Tests only: read the peer's uid with `f` instead of the kernel.
    #[cfg(all(unix, feature = "test-boundary"))]
    pub fn set_peer_uid(&mut self, f: PeerUidFn) {
        self.peer_uid = f;
    }

    /// Is the peer of `stream` our own uid? An error reading the credentials
    /// counts as "no".
    #[cfg(unix)]
    pub fn allows(&self, stream: &Stream) -> std::result::Result<(), Option<u32>> {
        match (self.peer_uid)(stream) {
            Ok(uid) if uid == self.owner_uid => Ok(()),
            Ok(uid) => Err(Some(uid)),
            Err(_) => Err(None),
        }
    }

    /// Windows: everyone who could open the pipe. Its DACL (our user and
    /// SYSTEM) was checked by Windows at open time, and remote clients are
    /// rejected; a pipe has no peer uid to compare.
    #[cfg(windows)]
    pub fn allows(&self, _stream: &Stream) -> std::result::Result<(), Option<u32>> {
        Ok(())
    }

    /// Tests only: serve the control pipe under `name` (an engine pipe name,
    /// `transport::pipe::is_valid_name`) instead of a random one.
    #[cfg(all(windows, feature = "test-boundary"))]
    pub fn set_pipe_name(&mut self, name: impl Into<String>) {
        self.pipe_name = Some(name.into());
    }

    /// The name the engine's control pipe gets: random per start (tests:
    /// the one set).
    #[cfg(windows)]
    pub(crate) fn control_pipe_name(&self) -> Result<String> {
        match &self.pipe_name {
            Some(n) => Ok(n.clone()),
            None => crate::control::transport::pipe::random_name(),
        }
    }
}

/// Where clients find the engine: `run/control.sock` (Unix) or the pipe
/// record `run/control.pipe` (Windows). Named in "not running" errors.
pub(crate) fn control_path(paths: &Paths) -> PathBuf {
    #[cfg(unix)]
    {
        paths.control_socket()
    }
    #[cfg(windows)]
    {
        paths.control_pipe()
    }
}

/// Caps and timeouts of one socket server.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Most connections served at once.
    pub max_connections: usize,
    /// Wait for each request frame (the first one too).
    pub read_timeout: Duration,
    /// Write of each response frame.
    pub write_timeout: Duration,
    /// Largest request frame body.
    pub max_request: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_connections: 32,
            read_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(5),
            max_request: MAX_REQUEST,
        }
    }
}

/// Counters of one accept loop (diagnostics and tests).
#[derive(Debug, Default)]
pub struct ServerStats {
    /// Connections being served now.
    pub active: AtomicUsize,
    /// Connections closed because the peer uid was not ours.
    pub refused_uid: AtomicU64,
    /// Connections closed because `max_connections` were busy.
    pub refused_busy: AtomicU64,
    /// Request frames read (control socket only).
    pub requests: AtomicU64,
}

/// Create `run/` 0700 if missing; refuse it if it is a symlink, not a dir,
/// open to group/other, or not owned by `owner_uid`. Blocking.
#[cfg(unix)]
pub fn prepare_run_dir(dir: &Path, owner_uid: u32) -> Result<()> {
    prepare_run_dir_owned(dir, owner_uid)
}

/// [`prepare_run_dir`] for any OS (Windows: no uid; the private-dir rules of
/// `identity::private_fs` apply).
pub(crate) fn prepare_run_dir_owned(dir: &Path, owner: Owner) -> Result<()> {
    private_fs::ensure_private_subdir_owned(dir, owner)
}

/// The single-instance lock of one home. Released when dropped (or when the
/// process dies); the file itself stays.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    /// Take the lock on [`Paths::engine_lock`] without waiting.
    /// `run/` must already be prepared. Blocking.
    pub fn acquire(paths: &Paths) -> Result<Self> {
        let file = private_fs::open_lock_file(&paths.engine_lock())?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(NestError::EngineAlreadyRunning {
                lock: paths.engine_lock(),
                socket: control_path(paths),
            }),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

/// The single-instance lock of the menu bar app ([`Paths::app_lock`]), same
/// pattern as [`InstanceLock`]. Released when dropped or when the process dies.
///
/// Open requests (M-R3): a second start of the app by hand asks the running
/// one to open its main window ([`AppLock::request_open`]) by creating the
/// empty file [`Paths::app_open_request`]; the holder of the lock polls for
/// it ([`AppLock::take_open_request`]) and removes it. The file carries no
/// data; only the user can create it (it lives in the private `run/`, checked
/// by [`AppLock::try_acquire`] before any request is made). A request left
/// over from an app that is gone is removed when the lock is taken, so a
/// login start never opens a window because of it.
#[derive(Debug)]
pub struct AppLock {
    _file: File,
    open_request: PathBuf,
}

impl AppLock {
    /// Create home and `run/` (0700, refused if a symlink, not private or
    /// not ours), then take the lock without waiting. `Ok(None)`: another
    /// app instance holds it. Blocking; call only when the app really starts.
    pub fn try_acquire(paths: &Paths) -> Result<Option<Self>> {
        private_fs::ensure_private_dir(paths.home())?;
        prepare_run_dir_owned(&paths.run_dir(), private_fs::current_owner())?;
        let file = private_fs::open_lock_file(&paths.app_lock())?;
        match file.try_lock() {
            Ok(()) => {
                let lock = Self {
                    _file: file,
                    open_request: paths.app_open_request(),
                };
                // A leftover request (its app quit before it was seen).
                lock.take_open_request()?;
                Ok(Some(lock))
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// A second start (by hand) while another app holds the lock: ask it to
    /// open its main window. Creates the empty request file (0600; Windows:
    /// the private DACL), refusing a symlink or anything but a regular file
    /// at its path. A request already waiting is left as it is. Call only
    /// after [`AppLock::try_acquire`] returned `Ok(None)` (it prepared and
    /// checked `run/`). Blocking.
    pub fn request_open(paths: &Paths) -> Result<()> {
        private_fs::open_lock_file(&paths.app_open_request()).map(drop)
    }

    /// The running app: was a window asked for since the last call? A regular
    /// file at [`Paths::app_open_request`] counts once (it is removed). A
    /// symlink or other link there does not count; removing the link is tried
    /// with `remove_file` and its error ignored (only the user can put one in
    /// `run/`; a Windows directory junction or directory symlink stays). Anything
    /// else is left alone and does not count. Blocking (one metadata read; a remove when there is a request).
    pub fn take_open_request(&self) -> Result<bool> {
        let path = &self.open_request;
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        if private_fs::is_link(&meta) {
            // The link itself goes, never what it names.
            let _ = std::fs::remove_file(path);
            return Ok(false);
        }
        if !meta.is_file() {
            return Ok(false);
        }
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            // Taken already (two polls racing): not a second request.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            // Windows: the second start still holds the file open for the
            // moment it takes to create it; the next poll removes it.
            #[cfg(windows)]
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

/// Longest wait for a connect probe of a socket path.
#[cfg(unix)]
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// A socket we bound, and the file identity of its path, so we only ever
/// remove our own socket file.
#[derive(Debug)]
pub struct BoundSocket {
    pub listener: Listener,
    pub file: SocketFile,
}

impl BoundSocket {
    /// Close the listener, then remove the socket file if it is still ours
    /// ([`SocketFile::remove`]).
    pub async fn close(self) {
        // The listener closes at the end of this block, before the file goes.
        let file = {
            let Self {
                listener: _closed,
                file,
            } = self;
            file
        };
        file.remove().await;
    }
}

/// Path and identity of a socket file we created.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct SocketFile {
    pub path: PathBuf,
    id: FileId,
}

/// Windows: the pipe record (`run/control.pipe`) of the pipe we serve. The
/// pipe itself goes away with its last handle.
#[cfg(windows)]
#[derive(Debug, Clone)]
pub struct SocketFile {
    pub path: PathBuf,
    pipe: String,
}

#[cfg(windows)]
impl SocketFile {
    /// Remove the record if it still names our pipe (a record that names
    /// another pipe is not ours). Call it after the listener is closed.
    pub async fn remove(&self) {
        let (path, pipe) = (self.path.clone(), self.pipe.clone());
        let _ = tokio::task::spawn_blocking(move || {
            crate::control::transport::pipe::PipeRecord::remove_if_named(&path, &pipe);
        })
        .await;
    }
}

#[cfg(unix)]
impl SocketFile {
    /// Remove the socket file if it is still the one we bound. Call it only
    /// after our listener is closed.
    ///
    /// `(dev, ino)` alone cannot tell: once our socket is unlinked, Linux may
    /// give its inode to the next socket bound there (NW-30). So the path is
    /// also probed like [`bind_socket`] probes a leftover: it is removed only
    /// if connecting is refused, i.e. nobody listens on it. A live socket is
    /// never removed, whoever bound it; a dead one with our identity is a
    /// leftover either way. If our own listener were still open, the probe
    /// connects and the file stays (the next start removes it as stale).
    /// Limit: macOS also refuses a connect when the listener's backlog is
    /// full, so a live socket that busy looks dead (as in `bind_socket`).
    pub async fn remove(&self) {
        if !self.is_ours() {
            return;
        }
        match tokio::time::timeout(PROBE_TIMEOUT, UnixStream::connect(&self.path)).await {
            Ok(Err(e)) if e.kind() == ErrorKind::ConnectionRefused => {
                // Checked again right before the unlink.
                if self.is_ours() {
                    let _ = std::fs::remove_file(&self.path);
                }
            }
            Ok(Ok(_)) => {
                tracing::debug!(path = %self.path.display(), "socket path is live; not removing it");
            }
            // Gone, timed out or unreadable: leave it.
            _ => {}
        }
    }

    /// The path is a socket (not a symlink) with the `(dev, ino)` we bound.
    fn is_ours(&self) -> bool {
        std::fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.file_type().is_socket() && FileId::of(&m) == self.id)
    }
}

/// Bind a Unix socket at `path` (its dir already prepared), mode 0600.
///
/// Something already at `path`: a symlink or non-socket is refused; a socket
/// that accepts a connection means another engine listens (refused); a socket
/// that refuses (`ConnectionRefused`) is a dead engine's leftover and is
/// removed. Any other connect error is returned and nothing is removed.
#[cfg(unix)]
pub async fn bind_socket(path: &Path) -> Result<BoundSocket> {
    if path.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(NestError::Config(format!(
            "socket path {} is {} bytes; Unix sockets allow {MAX_SOCKET_PATH}. \
             Set NEST_HOME to a shorter directory",
            path.display(),
            path.as_os_str().len()
        )));
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if !meta.file_type().is_socket() {
            return Err(NestError::Config(format!(
                "{} exists and is not a socket; Nestwork will not replace it. Remove it",
                path.display()
            )));
        }
        match tokio::time::timeout(PROBE_TIMEOUT, UnixStream::connect(path)).await {
            Ok(Ok(_)) => {
                return Err(NestError::Config(format!(
                    "another process is listening on {}",
                    path.display()
                )));
            }
            Ok(Err(e)) if e.kind() == ErrorKind::ConnectionRefused => {
                tracing::info!(path = %path.display(), "removing stale socket");
                std::fs::remove_file(path)?;
            }
            Ok(Err(e)) if e.kind() == ErrorKind::NotFound => {}
            Ok(Err(e)) => return Err(e.into()),
            Err(_) => {
                return Err(NestError::Timeout {
                    op: format!("probing {}", path.display()),
                    after: PROBE_TIMEOUT,
                });
            }
        }
    }
    let listener = UnixListener::bind(path)?;
    // The dir is 0700 already; 0600 on the socket is the second fence.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let meta = std::fs::symlink_metadata(path)?;
    Ok(BoundSocket {
        listener,
        file: SocketFile {
            path: path.to_owned(),
            id: FileId::of(&meta),
        },
    })
}

/// Windows: no Unix sockets, and the link socket's Windows form comes with
/// X-W3; `Unsupported`, nothing is touched. The control endpoint is
/// [`bind_pipe`].
#[cfg(windows)]
pub async fn bind_socket(path: &Path) -> Result<BoundSocket> {
    let _ = path;
    Err(NestError::Unsupported(super::transport::LINK_NOT_YET))
}

/// Windows: create the control pipe `name` (first instance, our DACL,
/// `transport::pipe`), then write `{ name, our pid, proof }` to
/// [`Paths::control_pipe`] (`run/` already prepared). Refused when the pipe
/// exists already. The record is written only once the pipe exists, so a
/// client that reads it finds the pipe.
#[cfg(windows)]
pub async fn bind_pipe(paths: &Paths, name: &str, proof: Proof) -> Result<BoundSocket> {
    use crate::control::transport::pipe::PipeRecord;

    let listener = Listener::bind(name).await?;
    let path = paths.control_pipe();
    let record = PipeRecord {
        name: name.to_owned(),
        pid: std::process::id(),
        proof,
    };
    let at = path.clone();
    tokio::task::spawn_blocking(move || record.write(&at))
        .await
        .map_err(|e| NestError::Io(std::io::Error::other(format!("control pipe record: {e}"))))??;
    Ok(BoundSocket {
        listener,
        file: SocketFile {
            path,
            pipe: name.to_owned(),
        },
    })
}

/// Settings of one [`accept_loop`].
pub(crate) struct AcceptConfig {
    /// Socket name for logs.
    pub what: &'static str,
    pub boundary: Boundary,
    pub max_connections: usize,
    /// Bytes written (non-blocking, best effort; Windows: [`send_busy_later`])
    /// to a connection refused for being over the cap, before it is closed.
    pub busy_reply: Option<Vec<u8>>,
    pub stats: Arc<ServerStats>,
}

/// Accept connections until `cancel`; check each peer's uid before anything
/// else, cap concurrent connections, and run `serve` per connection. On
/// return, every connection task is aborted.
pub(crate) async fn accept_loop<F, Fut>(
    listener: Listener,
    cfg: AcceptConfig,
    cancel: CancellationToken,
    serve: F,
) where
    F: Fn(Stream) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let AcceptConfig {
        what,
        boundary,
        max_connections,
        busy_reply,
        stats,
    } = cfg;
    let slots = Arc::new(Semaphore::new(max_connections));
    #[cfg(windows)]
    let busy_writers = Arc::new(Semaphore::new(BUSY_WRITERS));
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            accepted = listener.accept() => {
                let stream = match accepted {
                    Ok((s, _)) => s,
                    Err(e) => {
                        // EMFILE and the like: back off instead of spinning.
                        tracing::warn!(socket = what, error = %e, "accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                // The uid check comes first: nothing is read from or written
                // to a connection of another user.
                if let Err(uid) = boundary.allows(&stream) {
                    stats.refused_uid.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(socket = what, peer_uid = ?uid, "refused a connection from another uid");
                    // `continue` drops `stream`: the connection closes here.
                    continue;
                }
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    stats.refused_busy.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(socket = what, max = max_connections, "too many connections; refusing one");
                    if let Some(bytes) = &busy_reply {
                        // Non-blocking: a full socket buffer just loses the notice.
                        #[cfg(unix)]
                        let _ = stream.try_write(bytes);
                        #[cfg(windows)]
                        send_busy_later(stream, bytes, &busy_writers, &mut tasks);
                    }
                    // `continue` drops `stream`: the connection closes here.
                    continue;
                };
                stats.active.fetch_add(1, Ordering::SeqCst);
                let fut = serve(stream);
                let stats = stats.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    fut.await;
                    stats.active.fetch_sub(1, Ordering::SeqCst);
                });
            }
        }
    }
    tasks.shutdown().await;
}

/// Windows: most "busy" notices being written at once ([`send_busy_later`]).
#[cfg(windows)]
const BUSY_WRITERS: usize = 4;
/// Windows: longest a "busy" notice may take to write.
#[cfg(windows)]
const BUSY_WRITE_TIMEOUT: Duration = Duration::from_secs(1);

/// Windows: write the "busy" notice to `stream` from a short task, then close
/// it. A pipe connection just accepted has no write readiness yet, so a
/// synchronous `try_write` (as on Unix) always gets `WouldBlock`. At most
/// [`BUSY_WRITERS`] notices at once, each for at most [`BUSY_WRITE_TIMEOUT`];
/// beyond that the connection is just closed. The task is in the accept
/// loop's set, so a shutdown aborts it. (Generic so a test can hand it a
/// writer that never finishes; tokio copies a pipe write and completes it
/// at once.)
#[cfg(windows)]
fn send_busy_later<S>(stream: S, bytes: &[u8], writers: &Arc<Semaphore>, tasks: &mut JoinSet<()>)
where
    S: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let Ok(writer) = writers.clone().try_acquire_owned() else {
        return;
    };
    let bytes = bytes.to_vec();
    tasks.spawn(async move {
        let _writer = writer;
        let mut stream = stream;
        let write = tokio::io::AsyncWriteExt::write_all(&mut stream, &bytes);
        let _ = tokio::time::timeout(BUSY_WRITE_TIMEOUT, write).await;
    });
}

/// The control socket's "busy" answer, pre-encoded.
pub(crate) fn busy_frame() -> Vec<u8> {
    frame_bytes(&ControlResponse::Error(ControlError::busy()), MAX_RESPONSE).unwrap_or_default()
}

/// Windows: what a refused control connection is sent: the proof (as on
/// every connection), then the "busy" answer.
#[cfg(windows)]
pub(crate) fn busy_reply(proof: &Proof) -> Vec<u8> {
    [proof.as_bytes().as_slice(), &busy_frame()].concat()
}

/// Windows: send the engine's proof, first thing on a control connection.
/// `false`: not sent within `timeout` (the connection is then closed).
#[cfg(windows)]
async fn send_proof(stream: &mut Stream, proof: &Proof, timeout: Duration) -> bool {
    let write = tokio::io::AsyncWriteExt::write_all(stream, proof.as_bytes());
    matches!(tokio::time::timeout(timeout, write).await, Ok(Ok(())))
}

/// Serve one control connection: request → [`Engine::handle`] → response,
/// until EOF, a read timeout, or a frame that is oversize or does not decode
/// (then the connection is closed without a reply). Windows: the engine's
/// proof goes out first.
pub(crate) async fn serve_control(
    mut stream: Stream,
    engine: Engine,
    limits: Limits,
    stats: Arc<ServerStats>,
) {
    let _active = engine.activity();
    #[cfg(windows)]
    if !send_proof(&mut stream, engine.control_proof(), limits.write_timeout).await {
        tracing::debug!("control: proof not sent in time; closing");
        return;
    }
    loop {
        let body = match tokio::time::timeout(
            limits.read_timeout,
            read_frame(&mut stream, limits.max_request),
        )
        .await
        {
            Ok(Ok(Some(body))) => body,
            Ok(Ok(None)) => return,
            Ok(Err(e)) => {
                tracing::debug!(error = %e, "control: bad frame; closing");
                return;
            }
            Err(_) => {
                tracing::debug!("control: read timeout; closing");
                return;
            }
        };
        stats.requests.fetch_add(1, Ordering::Relaxed);
        let Ok(req) = decode::<ControlRequest>(&body) else {
            tracing::debug!(len = body.len(), "control: undecodable request; closing");
            return;
        };
        tracing::debug!(request = req.kind(), "control: request");
        let resp = if matches!(req, ControlRequest::Watch { .. }) {
            // A long-poll must not hold a connection slot for a client that
            // left: stop waiting when it closes (or sends before the reply).
            tokio::select! {
                resp = engine.handle(req) => resp,
                () = client_gone(&stream) => {
                    tracing::debug!("control: client left during a watch; closing");
                    return;
                }
            }
        } else {
            engine.handle(req).await
        };
        match tokio::time::timeout(
            limits.write_timeout,
            write_frame(&mut stream, &resp, MAX_RESPONSE),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(NestError::Protocol(_))) => {
                // Response over the cap: say so instead of dropping the line.
                let err = ControlResponse::Error(ControlError::new(
                    crate::control::ControlErrorCode::Failed,
                    "response too large",
                ));
                let _ = tokio::time::timeout(
                    limits.write_timeout,
                    write_frame(&mut stream, &err, MAX_RESPONSE),
                )
                .await;
                return;
            }
            _ => return,
        }
    }
}

/// Resolves when the client closes its end or sends anything (one request
/// at a time: a byte before our reply is a protocol error, and the
/// connection is closed). Reads at most one byte.
#[cfg(windows)]
async fn client_gone(stream: &Stream) {
    stream.closed_or_sent().await;
}

/// Resolves when the client closes its end or sends anything (one request
/// at a time: a byte before our reply is a protocol error, and the
/// connection is closed). Reads at most one byte.
#[cfg(unix)]
async fn client_gone(stream: &Stream) {
    loop {
        if stream.readable().await.is_err() {
            return;
        }
        let mut b = [0u8; 1];
        match stream.try_read(&mut b) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            _ => return,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use super::*;

    fn tmp_run() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let run = t.path().join("run");
        (t, run)
    }

    fn mode(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().mode() & 0o777
    }

    #[test]
    fn run_dir_is_created_0700() {
        let (_t, run) = tmp_run();
        prepare_run_dir(&run, private_fs::current_uid()).unwrap();
        assert_eq!(mode(&run), 0o700);
        // Idempotent.
        prepare_run_dir(&run, private_fs::current_uid()).unwrap();
    }

    #[test]
    fn run_dir_symlink_is_refused() {
        let (t, run) = tmp_run();
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&real, &run).unwrap();
        let msg = prepare_run_dir(&run, private_fs::current_uid())
            .unwrap_err()
            .to_string();
        assert!(msg.contains("symlink"), "{msg}");
        // NEST_HOME does not move run/; removing the link fixes it (NW-17e).
        assert!(!msg.contains("NEST_HOME"), "{msg}");
        assert!(msg.contains("Remove the link"), "{msg}");
    }

    /// Tests cannot chown to another uid, so the expected owner is changed
    /// instead: the dir (owned by us) is then "owned by another uid".
    #[test]
    fn run_dir_owned_by_another_uid_is_refused() {
        let (_t, run) = tmp_run();
        let me = private_fs::current_uid();
        prepare_run_dir(&run, me).unwrap();
        let other = me.wrapping_add(1);
        let msg = prepare_run_dir(&run, other).unwrap_err().to_string();
        assert!(msg.contains("owned by uid"), "{msg}");
        assert!(msg.contains(&format!("uid {other}")), "{msg}");
    }

    #[test]
    fn run_dir_open_to_others_is_refused() {
        let (_t, run) = tmp_run();
        std::fs::create_dir(&run).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755)).unwrap();
        let msg = prepare_run_dir(&run, private_fs::current_uid())
            .unwrap_err()
            .to_string();
        assert!(msg.contains("chmod 700"), "{msg}");
    }

    #[tokio::test]
    async fn socket_is_0600_and_removed_only_if_ours() {
        let (_t, run) = tmp_run();
        prepare_run_dir(&run, private_fs::current_uid()).unwrap();
        let path = run.join("s.sock");
        let b = bind_socket(&path).await.unwrap();
        assert_eq!(mode(&path), 0o600);
        // Replaced by someone else's socket with another (dev, ino): not
        // ours, not removed, even once nobody listens on it. Ours is moved
        // aside, so its inode stays in use (the unlink case is the next test).
        drop(b.listener);
        std::fs::rename(&path, run.join("old.sock")).unwrap();
        let other = std::os::unix::net::UnixListener::bind(&path).unwrap();
        b.file.remove().await;
        assert!(path.exists());
        drop(other);
        b.file.remove().await;
        assert!(path.exists(), "a dead socket that is not ours stays");
    }

    /// NW-30: after an unlink, Linux may give our freed inode to the next
    /// socket bound at the path, so (dev, ino) matches someone else's socket.
    /// APFS does not reuse inodes that fast, so the test forces the match
    /// where the file system did not.
    #[tokio::test]
    async fn rebound_socket_with_our_inode_is_not_removed_while_live() {
        let (_t, run) = tmp_run();
        prepare_run_dir(&run, private_fs::current_uid()).unwrap();
        let path = run.join("s.sock");
        let b = bind_socket(&path).await.unwrap();
        drop(b.listener);
        std::fs::remove_file(&path).unwrap();
        let other = UnixListener::bind(&path).unwrap();
        let mut ours = b.file.clone();
        ours.id = FileId::of(&std::fs::symlink_metadata(&path).unwrap());

        ours.remove().await;
        assert!(path.exists(), "a live socket was removed");
        let _c = UnixStream::connect(&path).await.unwrap();
        let _ = other.accept().await.unwrap();

        // Once its listener is gone it is a leftover like ours: removed.
        drop(other);
        ours.remove().await;
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn closed_socket_is_removed_but_not_while_our_listener_is_open() {
        let (_t, run) = tmp_run();
        prepare_run_dir(&run, private_fs::current_uid()).unwrap();
        let path = run.join("s.sock");
        let b = bind_socket(&path).await.unwrap();
        // Still listening: the probe connects, so the file stays.
        b.file.remove().await;
        assert!(path.exists());
        b.close().await;
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn symlink_at_our_socket_path_is_not_followed_or_removed() {
        let (_t, run) = tmp_run();
        prepare_run_dir(&run, private_fs::current_uid()).unwrap();
        let path = run.join("s.sock");
        let aside = run.join("old.sock");
        let b = bind_socket(&path).await.unwrap();
        drop(b.listener);
        std::fs::rename(&path, &aside).unwrap();
        std::os::unix::fs::symlink(&aside, &path).unwrap();
        b.file.remove().await;
        assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
        assert!(aside.exists(), "the link target was not touched");
    }

    #[tokio::test]
    async fn stale_socket_is_removed_and_rebound() {
        let (_t, run) = tmp_run();
        prepare_run_dir(&run, private_fs::current_uid()).unwrap();
        let path = run.join("s.sock");
        // A dead engine's socket: bound, then the listener is gone.
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        let b = bind_socket(&path).await.unwrap();
        // The new socket works.
        let _c = UnixStream::connect(&path).await.unwrap();
        let _ = b.listener.accept().await.unwrap();
    }

    #[tokio::test]
    async fn live_socket_is_not_removed() {
        let (_t, run) = tmp_run();
        prepare_run_dir(&run, private_fs::current_uid()).unwrap();
        let path = run.join("s.sock");
        let live = UnixListener::bind(&path).unwrap();
        let msg = bind_socket(&path).await.unwrap_err().to_string();
        assert!(msg.contains("another process is listening"), "{msg}");
        // Still the live one.
        let _c = UnixStream::connect(&path).await.unwrap();
        let _ = live.accept().await.unwrap();
    }

    #[tokio::test]
    async fn non_socket_or_symlink_at_socket_path_is_refused() {
        let (t, run) = tmp_run();
        prepare_run_dir(&run, private_fs::current_uid()).unwrap();
        let path = run.join("s.sock");
        std::fs::write(&path, "x").unwrap();
        assert!(bind_socket(&path).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"x");
        std::fs::remove_file(&path).unwrap();
        let target = t.path().join("elsewhere.sock");
        drop(std::os::unix::net::UnixListener::bind(&target).unwrap());
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let msg = bind_socket(&path).await.unwrap_err().to_string();
        assert!(msg.contains("not a socket"), "{msg}");
        assert!(target.exists(), "the link target was not touched");
    }

    #[tokio::test]
    async fn too_long_socket_path_is_a_clear_error() {
        let (t, _) = tmp_run();
        let long = t.path().join("x".repeat(120));
        let msg = bind_socket(&long.join("c.sock"))
            .await
            .unwrap_err()
            .to_string();
        assert!(msg.contains("NEST_HOME"), "{msg}");
    }

    #[test]
    fn second_instance_lock_is_refused() {
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let paths = Paths::at(t.path().join("home")).unwrap();
        private_fs::ensure_private_dir(paths.home()).unwrap();
        prepare_run_dir(&paths.run_dir(), private_fs::current_uid()).unwrap();
        let first = InstanceLock::acquire(&paths).unwrap();
        let err = InstanceLock::acquire(&paths).unwrap_err();
        assert!(
            matches!(err, NestError::EngineAlreadyRunning { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("already running"));
        drop(first);
        InstanceLock::acquire(&paths).unwrap();
        assert_eq!(mode(&paths.engine_lock()), 0o600);
    }

    #[test]
    fn second_app_instance_gets_none_until_the_first_drops() {
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let paths = Paths::at(t.path().join("home")).unwrap();
        // Creates home and run/ itself (the app has no other startup step).
        let first = AppLock::try_acquire(&paths).unwrap().expect("first lock");
        assert!(AppLock::try_acquire(&paths).unwrap().is_none());
        assert_eq!(mode(paths.home()), 0o700);
        assert_eq!(mode(&paths.run_dir()), 0o700);
        assert_eq!(mode(&paths.app_lock()), 0o600);
        drop(first);
        assert!(AppLock::try_acquire(&paths).unwrap().is_some());
    }

    #[test]
    fn app_lock_and_engine_lock_are_independent() {
        // The engine (LaunchAgent or `nestwork daemon`) runs next to the app.
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let paths = Paths::at(t.path().join("home")).unwrap();
        let _app = AppLock::try_acquire(&paths).unwrap().expect("app lock");
        let _engine = InstanceLock::acquire(&paths).unwrap();
        assert_ne!(paths.app_lock(), paths.engine_lock());
    }

    #[test]
    fn app_lock_refuses_a_symlink() {
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let paths = Paths::at(t.path().join("home")).unwrap();
        private_fs::ensure_private_dir(paths.home()).unwrap();
        prepare_run_dir(&paths.run_dir(), private_fs::current_uid()).unwrap();
        let target = t.path().join("elsewhere");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, paths.app_lock()).unwrap();
        let err = AppLock::try_acquire(&paths).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    }

    #[test]
    fn app_lock_refuses_an_open_run_dir() {
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let paths = Paths::at(t.path().join("home")).unwrap();
        private_fs::ensure_private_dir(paths.home()).unwrap();
        std::fs::create_dir(paths.run_dir()).unwrap();
        std::fs::set_permissions(paths.run_dir(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = AppLock::try_acquire(&paths).unwrap_err();
        assert!(err.to_string().contains("private"), "{err}");
        assert!(!paths.app_lock().exists());
    }

    #[test]
    fn open_request_counts_once_and_only_for_the_holder() {
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let paths = Paths::at(t.path().join("home")).unwrap();
        let app = AppLock::try_acquire(&paths).unwrap().expect("app lock");
        assert!(!app.take_open_request().unwrap(), "nothing asked yet");
        // A second start finds the lock held and asks.
        assert!(AppLock::try_acquire(&paths).unwrap().is_none());
        AppLock::request_open(&paths).unwrap();
        assert_eq!(mode(&paths.app_open_request()), 0o600);
        assert_eq!(std::fs::read(paths.app_open_request()).unwrap(), b"");
        // Two starts before a poll: one request.
        AppLock::request_open(&paths).unwrap();
        assert!(app.take_open_request().unwrap());
        assert!(!paths.app_open_request().exists());
        assert!(!app.take_open_request().unwrap(), "counted once");
    }

    #[test]
    fn a_leftover_open_request_is_dropped_when_the_lock_is_taken() {
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let paths = Paths::at(t.path().join("home")).unwrap();
        let first = AppLock::try_acquire(&paths).unwrap().expect("app lock");
        AppLock::request_open(&paths).unwrap();
        drop(first); // quit before it polled
        let next = AppLock::try_acquire(&paths).unwrap().expect("app lock");
        assert!(!paths.app_open_request().exists());
        assert!(
            !next.take_open_request().unwrap(),
            "a login start opens nothing"
        );
    }

    #[test]
    fn open_request_never_follows_a_symlink() {
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let paths = Paths::at(t.path().join("home")).unwrap();
        let app = AppLock::try_acquire(&paths).unwrap().expect("app lock");
        let target = t.path().join("elsewhere");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, paths.app_open_request()).unwrap();
        // The second start refuses to write through it.
        let err = AppLock::request_open(&paths).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        // The holder removes the link only; it is no request.
        assert!(!app.take_open_request().unwrap());
        assert!(std::fs::symlink_metadata(paths.app_open_request()).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        // A directory there is left alone and is no request.
        std::fs::create_dir(paths.app_open_request()).unwrap();
        assert!(!app.take_open_request().unwrap());
        assert!(paths.app_open_request().is_dir());
        assert!(AppLock::request_open(&paths).is_err());
    }
}

/// Windows twins of the lock and `run/` tests above, and the control pipe's
/// bind (the Unix socket file tests have no Windows path: a pipe is no file).
/// Engine-level pipe tests: `tests/engine_pipe.rs`.
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Paths) {
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let paths = Paths::at(t.path().join("home")).unwrap();
        (t, paths)
    }

    #[test]
    fn run_dir_is_created_and_rechecked() {
        let (_t, paths) = home();
        private_fs::ensure_private_dir(paths.home()).unwrap();
        prepare_run_dir_owned(&paths.run_dir(), private_fs::current_owner()).unwrap();
        prepare_run_dir_owned(&paths.run_dir(), private_fs::current_owner()).unwrap();
        assert!(paths.run_dir().is_dir());
    }

    #[test]
    fn second_instance_lock_is_refused() {
        let (_t, paths) = home();
        private_fs::ensure_private_dir(paths.home()).unwrap();
        prepare_run_dir_owned(&paths.run_dir(), private_fs::current_owner()).unwrap();
        let first = InstanceLock::acquire(&paths).unwrap();
        let err = InstanceLock::acquire(&paths).unwrap_err();
        assert!(
            matches!(err, NestError::EngineAlreadyRunning { .. }),
            "{err}"
        );
        drop(first);
        InstanceLock::acquire(&paths).unwrap();
    }

    #[test]
    fn second_app_instance_gets_none_until_the_first_drops() {
        let (_t, paths) = home();
        let first = AppLock::try_acquire(&paths).unwrap().expect("first lock");
        assert!(AppLock::try_acquire(&paths).unwrap().is_none());
        let _engine = InstanceLock::acquire(&paths).unwrap();
        drop(first);
        assert!(AppLock::try_acquire(&paths).unwrap().is_some());
    }

    #[test]
    fn open_request_counts_once_and_only_for_the_holder() {
        let (_t, paths) = home();
        let app = AppLock::try_acquire(&paths).unwrap().expect("app lock");
        assert!(!app.take_open_request().unwrap(), "nothing asked yet");
        assert!(AppLock::try_acquire(&paths).unwrap().is_none());
        AppLock::request_open(&paths).unwrap();
        assert_eq!(std::fs::read(paths.app_open_request()).unwrap(), b"");
        AppLock::request_open(&paths).unwrap();
        assert!(app.take_open_request().unwrap());
        assert!(!paths.app_open_request().exists());
        assert!(!app.take_open_request().unwrap(), "counted once");
    }

    #[test]
    fn a_leftover_open_request_is_dropped_when_the_lock_is_taken() {
        let (_t, paths) = home();
        let first = AppLock::try_acquire(&paths).unwrap().expect("app lock");
        AppLock::request_open(&paths).unwrap();
        drop(first);
        let next = AppLock::try_acquire(&paths).unwrap().expect("app lock");
        assert!(!paths.app_open_request().exists());
        assert!(
            !next.take_open_request().unwrap(),
            "a login start opens nothing"
        );
    }

    #[test]
    fn a_directory_at_the_open_request_path_is_no_request() {
        let (_t, paths) = home();
        let app = AppLock::try_acquire(&paths).unwrap().expect("app lock");
        std::fs::create_dir(paths.app_open_request()).unwrap();
        assert!(!app.take_open_request().unwrap());
        assert!(paths.app_open_request().is_dir());
        assert!(AppLock::request_open(&paths).is_err());
    }

    #[test]
    fn open_request_never_follows_a_symlink() {
        let (t, paths) = home();
        let app = AppLock::try_acquire(&paths).unwrap().expect("app lock");
        let target = t.path().join("elsewhere");
        std::fs::write(&target, b"keep").unwrap();
        match std::os::windows::fs::symlink_file(&target, paths.app_open_request()) {
            Ok(()) => {}
            // ERROR_PRIVILEGE_NOT_HELD: no symlinks for this account.
            Err(e) if e.raw_os_error() == Some(1314) => {
                assert!(
                    std::env::var_os("NW_REQUIRE_SYMLINKS").is_none(),
                    "NW_REQUIRE_SYMLINKS is set but this account may not make symlinks: {e}"
                );
                eprintln!("skipped: {e}");
                return;
            }
            Err(e) => panic!("symlink: {e}"),
        }
        let err = AppLock::request_open(&paths).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert!(!app.take_open_request().unwrap());
        assert!(std::fs::symlink_metadata(paths.app_open_request()).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    }

    #[tokio::test]
    async fn binding_a_link_socket_is_not_yet_supported() {
        let (_t, paths) = home();
        let err = bind_socket(&paths.link_socket()).await.unwrap_err();
        assert!(matches!(err, NestError::Unsupported(_)), "{err}");
        assert!(err.to_string().contains("not yet on Windows"), "{err}");
        assert!(!paths.home().exists(), "nothing is created");
    }

    #[tokio::test]
    async fn bound_pipe_is_recorded_and_its_record_removed_only_while_ours() {
        use crate::control::transport::pipe::{PipeRecord, random_name};

        let (_t, paths) = home();
        private_fs::ensure_private_dir(paths.home()).unwrap();
        prepare_run_dir_owned(&paths.run_dir(), private_fs::current_owner()).unwrap();
        let name = random_name().unwrap();
        let proof = Proof::random().unwrap();
        let b = bind_pipe(&paths, &name, proof).await.unwrap();
        let rec = PipeRecord::read(&paths.control_pipe()).unwrap().unwrap();
        assert_eq!(rec.name, name);
        assert_eq!(rec.pid, std::process::id());
        assert!(rec.proof.matches(proof.as_bytes()));

        // The same name again: refused, and the record is not touched.
        let err = bind_pipe(&paths, &name, Proof::random().unwrap())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("another process already has a pipe"), "{err}");
        assert_eq!(
            PipeRecord::read(&paths.control_pipe()).unwrap(),
            Some(rec.clone())
        );

        // A newer engine's record stays; ours goes.
        let file = b.file.clone();
        let newer = PipeRecord {
            name: random_name().unwrap(),
            pid: rec.pid,
            proof: Proof::random().unwrap(),
        };
        newer.write(&paths.control_pipe()).unwrap();
        file.remove().await;
        assert!(paths.control_pipe().exists());
        rec.write(&paths.control_pipe()).unwrap();
        b.close().await;
        assert!(!paths.control_pipe().exists());
    }
    /// S1: at most `BUSY_WRITERS` "busy" notices are written at once, each
    /// cut at `BUSY_WRITE_TIMEOUT`; extra connections are closed at once.
    /// The writers here never finish (a 1-byte buffer nobody reads), which a
    /// pipe write does not show: tokio completes it at once.
    #[tokio::test]
    async fn busy_writers_are_capped_and_cut_at_their_timeout() {
        use tokio::io::AsyncReadExt;

        let writers = Arc::new(Semaphore::new(BUSY_WRITERS));
        let mut tasks = JoinSet::new();
        let notice = vec![0x42u8; 64];
        let mut clients = Vec::new();
        let t = std::time::Instant::now();
        for _ in 0..BUSY_WRITERS + 4 {
            let (server_end, client_end) = tokio::io::duplex(1);
            send_busy_later(server_end, &notice, &writers, &mut tasks);
            clients.push(client_end);
        }
        assert_eq!(tasks.len(), BUSY_WRITERS, "one writer per allowed notice");
        assert_eq!(writers.available_permits(), 0);

        // The extras were closed without a byte.
        for c in &mut clients[BUSY_WRITERS..] {
            let mut b = [0u8; 1];
            let n = tokio::time::timeout(Duration::from_millis(500), c.read(&mut b))
                .await
                .expect("an extra connection was kept open")
                .unwrap();
            assert_eq!(n, 0, "an extra connection got a notice");
        }
        // The writers are still at it (well before their timeout).
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            t.elapsed() < BUSY_WRITE_TIMEOUT,
            "slow machine: {:?}",
            t.elapsed()
        );
        assert_eq!(tasks.len(), BUSY_WRITERS);
        assert!(tasks.try_join_next().is_none(), "a writer ended early");

        // Each is cut at its timeout, and the slots are free again.
        tokio::time::timeout(Duration::from_secs(5), async {
            while tasks.join_next().await.is_some() {}
        })
        .await
        .expect("a busy writer outlived its timeout");
        assert!(t.elapsed() >= BUSY_WRITE_TIMEOUT, "{:?}", t.elapsed());
        assert!(t.elapsed() < BUSY_WRITE_TIMEOUT * 3, "{:?}", t.elapsed());
        assert_eq!(writers.available_permits(), BUSY_WRITERS);
        for c in &mut clients[..BUSY_WRITERS] {
            let mut got = Vec::new();
            tokio::time::timeout(Duration::from_secs(1), c.read_to_end(&mut got))
                .await
                .expect("a cut writer kept its connection")
                .unwrap();
            assert!(got.len() < notice.len(), "the write was not cut");
        }
    }
}
