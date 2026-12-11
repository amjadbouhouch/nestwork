//! Control socket client used by the CLI. Slice S6.
//!
//! One connection per call, every step with a deadline. Before it sends
//! anything the client checks the other direction of the boundary too: `run/`
//! must be our private dir and the process serving the socket must run as our
//! uid, so a request (which may name a fingerprint to approve) never goes to
//! someone else's listener.
//!
//! Windows (X-W1): the engine serves a named pipe whose name, pid and proof
//! are in `run/control.pipe` (`transport::pipe`). The client reads that record
//! (a private file: reparse points refused, read capped), opens only that
//! local pipe (identification level: the server cannot act as us), and sends
//! nothing unless the pipe's server process is the pid in the record and the
//! first 32 bytes the pipe sends are the record's proof: a pipe someone else
//! made under a dead engine's name is refused.

use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
use std::path::PathBuf;
use std::time::Duration;

#[cfg(unix)]
use tokio::net::UnixStream;

use crate::clip::{ClipReport, ClipStatus};
use crate::config::Paths;
use crate::control::ControlError;
use crate::control::transport::Stream;
#[cfg(windows)]
use crate::control::transport::pipe::PROOF_LEN;
use crate::control::{
    ControlErrorCode, ControlRequest, ControlResponse, MAX_REQUEST, MAX_RESPONSE, read_frame,
    write_frame,
};
use crate::engine::{EngineEntry, EngineStatus, EngineView};
use crate::error::{NestError, Result};
use crate::identity::private_fs;
use crate::link::codec::decode;
use crate::ray::receive::{ReceiveCanceled, ReceiveView};
use crate::ray::transfer::AcceptWatch;
use crate::services::RemoteService;
use crate::services::bridge::BridgeStatus;

/// Connect timeout.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Wait for a reply. Covers a `Status` that refreshes Rayfish (5 s timeout)
/// and an approvals write that waits for the file lock (5 s).
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(15);
/// Wait for a `Watch` reply: the engine's cap
/// ([`WATCH_MAX_WAIT`](crate::engine::WATCH_MAX_WAIT), 25 s) plus margin.
pub const WATCH_REPLY_TIMEOUT: Duration = Duration::from_secs(30);

/// Handle on the engine's control socket. Cheap; holds no connection.
#[derive(Debug, Clone)]
pub struct ControlClient {
    run_dir: PathBuf,
    /// `run/control.sock` (Unix) or the pipe record `run/control.pipe` (Windows).
    socket: PathBuf,
    reply_timeout: Duration,
}

impl ControlClient {
    pub fn new(paths: &Paths) -> Self {
        Self {
            run_dir: paths.run_dir(),
            socket: crate::control::server::control_path(paths),
            reply_timeout: REPLY_TIMEOUT,
        }
    }

    fn unavailable(&self) -> NestError {
        NestError::EngineUnavailable {
            socket: self.socket.clone(),
        }
    }

    /// The engine's process id as its pipe record states it (Windows), read
    /// without connecting: `nestwork services` leaves that process's
    /// mesh-address listeners (the IPv4 bridge's) out even when the engine
    /// cannot be asked. Not proof that the engine still runs. `None` when
    /// there is no readable record, and on Unix.
    pub async fn engine_pid(&self) -> Option<u32> {
        #[cfg(windows)]
        {
            use crate::control::transport::pipe::PipeRecord;
            let run_dir = self.run_dir.clone();
            let record = self.socket.clone();
            tokio::task::spawn_blocking(move || {
                private_fs::check_private_subdir(&run_dir).ok()?;
                PipeRecord::read(&record).ok().flatten().map(|r| r.pid)
            })
            .await
            .ok()
            .flatten()
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// Open a checked connection to the engine's pipe. `EngineUnavailable`
    /// when no engine runs (no `run/`, no record, or its pipe is gone).
    #[cfg(windows)]
    pub async fn connect(&self) -> Result<Stream> {
        use crate::control::transport::pipe::PipeRecord;

        let run_dir = self.run_dir.clone();
        let record = self.socket.clone();
        let record = tokio::task::spawn_blocking(move || -> Result<Option<PipeRecord>> {
            match private_fs::check_private_subdir(&run_dir) {
                Ok(_) => {}
                Err(NestError::NotFound { .. }) => return Ok(None),
                Err(e) => return Err(e),
            }
            PipeRecord::read(&record)
        })
        .await
        .map_err(|e| NestError::Io(std::io::Error::other(format!("control check: {e}"))))??;
        let Some(record) = record else {
            return Err(self.unavailable());
        };
        // One deadline for the open and the proof.
        let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        let timed_out = || NestError::Timeout {
            op: "connecting to the engine".into(),
            after: CONNECT_TIMEOUT,
        };
        // `Stream::connect` stops retrying a busy pipe at CONNECT_TIMEOUT;
        // the outer timeout is the second fence.
        let mut stream =
            match tokio::time::timeout_at(deadline, Stream::connect(&record.name, CONNECT_TIMEOUT))
                .await
            {
                Ok(Ok(s)) => s,
                // The engine that wrote the record is gone with its pipe.
                Ok(Err(e)) if e.kind() == ErrorKind::NotFound => return Err(self.unavailable()),
                Ok(Err(e)) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                    return Err(timed_out());
                }
                // A pipe under that name whose DACL shuts us out is not our engine's.
                Ok(Err(e)) if e.kind() == ErrorKind::PermissionDenied => {
                    return Err(self.not_our_engine(&record, NotOurs::Refused));
                }
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => return Err(timed_out()),
            };
        // Second fence: the pid. `None`: the engine already closed its end
        // (e.g. busy), so there is no server to ask; the proof decides.
        let server = stream.server_process_id().ok();
        if let Some(pid) = server
            && pid != record.pid
        {
            return Err(self.not_our_engine(&record, NotOurs::Pid(pid)));
        }
        // The proof, before we write anything. A short read, a timeout or
        // other bytes: not the engine that wrote the record.
        let mut got = [0u8; PROOF_LEN];
        let read = tokio::time::timeout_at(
            deadline,
            tokio::io::AsyncReadExt::read_exact(&mut stream, &mut got),
        )
        .await;
        if !matches!(read, Ok(Ok(_))) || !record.proof.matches(&got) {
            return Err(self.not_our_engine(&record, NotOurs::NoProof));
        }
        match server {
            Some(_) => Ok(stream),
            // The engine closed after its proof (busy). As on macOS, nothing
            // is sent and only fixed text is shown.
            None => Err(closed_early(stream).await),
        }
    }

    /// The pipe named in the record is not the engine that wrote it: served
    /// by another process, refusing us, or not sending the record's proof.
    /// The name is checked hex, the pids are numbers: nothing in the hint
    /// comes from that process.
    #[cfg(windows)]
    fn not_our_engine(
        &self,
        record: &crate::control::transport::pipe::PipeRecord,
        why: NotOurs,
    ) -> NestError {
        let who = match why {
            NotOurs::Pid(pid) => format!("is served by process {pid}, not by that engine"),
            NotOurs::Refused => "refuses you, so it is not that engine's".to_owned(),
            NotOurs::NoProof => "did not prove it is that engine's".to_owned(),
        };
        NestError::Config(format!(
            "{} names the engine's pipe {} (engine process {}), but that pipe {who}; \
             refusing to talk to it. If the engine stopped, start `nestwork daemon` again \
             (it picks a new pipe name)",
            self.socket.display(),
            record.name,
            record.pid
        ))
    }

    /// Open a checked connection. `EngineUnavailable` when no engine runs.
    #[cfg(unix)]
    pub async fn connect(&self) -> Result<Stream> {
        let run_dir = self.run_dir.clone();
        let socket = self.socket.clone();
        let checked = tokio::task::spawn_blocking(move || -> Result<bool> {
            match private_fs::check_private_subdir(&run_dir) {
                Ok(_) => {}
                Err(NestError::NotFound { .. }) => return Ok(false),
                Err(e) => return Err(e),
            }
            match std::fs::symlink_metadata(&socket) {
                Ok(m) if m.file_type().is_socket() => Ok(true),
                Ok(_) => Err(NestError::Config(format!(
                    "{} is not a socket; remove it and start `nestwork daemon`",
                    socket.display()
                ))),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e.into()),
            }
        })
        .await
        .map_err(|e| NestError::Io(std::io::Error::other(format!("control check: {e}"))))??;
        if !checked {
            return Err(self.unavailable());
        }
        let stream =
            match tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(&self.socket)).await {
                Ok(Ok(s)) => s,
                Ok(Err(e))
                    if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) =>
                {
                    return Err(self.unavailable());
                }
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => {
                    return Err(NestError::Timeout {
                        op: "connecting to the engine".into(),
                        after: CONNECT_TIMEOUT,
                    });
                }
            };
        let me = private_fs::current_uid();
        match stream.peer_cred().map(|c| c.uid()) {
            Ok(uid) if uid == me => Ok(stream),
            Ok(uid) => Err(NestError::Config(format!(
                "{} is served by uid {uid}, not by you (uid {me}); refusing to talk to it",
                self.socket.display()
            ))),
            // macOS: the engine already closed (e.g. busy), so there is no
            // peer to ask. Nothing is sent, and since the peer's uid was not
            // checked, none of its text is shown (see `closed_early`).
            Err(e) if e.kind() == ErrorKind::NotConnected => Err(closed_early(stream).await),
            Err(e) => Err(e.into()),
        }
    }

    /// Send one request on a fresh connection and return the reply. An
    /// engine error reply becomes `Err`.
    pub async fn call(&self, req: &ControlRequest) -> Result<ControlResponse> {
        match self.exchange(req).await? {
            ControlResponse::Error(e) => Err(e.into_nest()),
            other => Ok(other),
        }
    }

    /// [`ControlClient::call`] for a request added after the first engines
    /// shipped: an engine that does not know it gets a clear message.
    async fn call_newer(&self, req: &ControlRequest) -> Result<ControlResponse> {
        match self.exchange(req).await? {
            ControlResponse::Error(e) if e.code == ControlErrorCode::Unsupported => {
                Err(NestError::Engine(format!(
                    "the running engine is older than this nestwork and does not support {}; \
                     restart it (`nestwork daemon`)",
                    req.kind()
                )))
            }
            ControlResponse::Error(e) => Err(e.into_nest()),
            other => Ok(other),
        }
    }

    /// One request → one reply on a fresh connection; error replies are
    /// returned as replies.
    async fn exchange(&self, req: &ControlRequest) -> Result<ControlResponse> {
        let mut stream = self.connect().await?;
        let after = self.reply_timeout;
        let exchange = async {
            let sent = write_frame(&mut stream, req, MAX_REQUEST).await;
            // A busy engine answers and closes without reading, so our write
            // may fail; its answer can still be waiting to be read.
            match read_frame(&mut stream, MAX_RESPONSE).await {
                Ok(Some(body)) => Ok(Some(body)),
                other => sent.and(other),
            }
        };
        let body = match tokio::time::timeout(after, exchange).await {
            Ok(Ok(Some(body))) => body,
            Ok(Ok(None)) => return Err(closed_without_reply()),
            // The engine closing with our request unread shows up as EOF on
            // macOS, but as ECONNRESET (read) or EPIPE (write) on Linux.
            Ok(Err(NestError::Io(e)))
                if matches!(
                    e.kind(),
                    ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof
                ) =>
            {
                return Err(closed_without_reply());
            }
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                return Err(NestError::Timeout {
                    op: format!("engine {}", req.kind()),
                    after,
                });
            }
        };
        match decode::<ControlResponse>(&body)? {
            ControlResponse::Unknown => Err(NestError::Protocol(
                "the engine sent a reply this nestwork does not understand; \
                 are the engine and CLI the same version?"
                    .into(),
            )),
            other => Ok(other),
        }
    }

    pub async fn status(&self) -> Result<EngineStatus> {
        match self.call(&ControlRequest::Status).await? {
            ControlResponse::Status(s) => Ok(s),
            _ => Err(unexpected()),
        }
    }

    /// Wait up to `after` for each reply (clipboard push/pull and
    /// `services <peer>` dial a peer first, which takes longer than
    /// [`REPLY_TIMEOUT`]).
    pub fn with_reply_timeout(mut self, after: Duration) -> Self {
        self.reply_timeout = after;
        self
    }

    /// Send this machine's clipboard text to `peer` (engine dials it).
    pub async fn clip_push(&self, peer: &str) -> Result<ClipReport> {
        self.clip_done(ControlRequest::ClipPush {
            peer: peer.to_owned(),
        })
        .await
    }

    /// Set this machine's clipboard to `peer`'s text.
    pub async fn clip_pull(&self, peer: &str) -> Result<ClipReport> {
        self.clip_done(ControlRequest::ClipPull {
            peer: peer.to_owned(),
        })
        .await
    }

    pub async fn clip_auto(&self, on: bool) -> Result<ClipStatus> {
        self.clip_state(ControlRequest::ClipAuto { on }).await
    }

    pub async fn clip_status(&self) -> Result<ClipStatus> {
        self.clip_state(ControlRequest::ClipStatus).await
    }

    /// `peer`'s listening services, asked by the engine over nest-link.
    /// Returns the peer's label and list, cleaned for display (both are
    /// peer-supplied and crossed the socket).
    pub async fn list_services(&self, peer: &str) -> Result<(String, Vec<RemoteService>)> {
        match self
            .call(&ControlRequest::ListServices {
                peer: peer.to_owned(),
            })
            .await?
        {
            ControlResponse::Services(s) => Ok(s.cleaned()),
            _ => Err(unexpected()),
        }
    }

    /// What the engine's IPv4 bridge passes on now (NW-60). `None`: the
    /// engine is older than the bridge and has none.
    pub async fn bridge(&self) -> Result<Option<BridgeStatus>> {
        match self.exchange(&ControlRequest::Bridge).await? {
            ControlResponse::Bridge(s) => Ok(Some(s)),
            ControlResponse::Error(e) if e.code == ControlErrorCode::Unsupported => Ok(None),
            ControlResponse::Error(e) => Err(e.into_nest()),
            _ => Err(unexpected()),
        }
    }

    /// Save "Require approval" for received files through the engine (F-2),
    /// which checks again at once. `Ok(None)`: the engine is older and does
    /// not know the request (the caller saves the file itself).
    pub async fn files_approval(&self, on: bool) -> Result<Option<ReceiveView>> {
        match self.exchange(&ControlRequest::FilesApproval { on }).await? {
            ControlResponse::Receive(v) => Ok(Some(v.cleaned())),
            ControlResponse::Error(e) if e.code == ControlErrorCode::Unsupported => Ok(None),
            ControlResponse::Error(e) => Err(e.into_nest()),
            _ => Err(unexpected()),
        }
    }

    /// Ask the engine to mark the file of a receive this accept left
    /// running (F-2). `Ok(false)`: the engine does not follow receives
    /// (older, or without auto-accept).
    pub async fn files_watch(&self, watch: AcceptWatch) -> Result<bool> {
        match self.exchange(&ControlRequest::FilesWatch { watch }).await? {
            ControlResponse::Receive(_) => Ok(true),
            ControlResponse::Error(e) if e.code == ControlErrorCode::Unsupported => Ok(false),
            ControlResponse::Error(e) => Err(e.into_nest()),
            _ => Err(unexpected()),
        }
    }

    /// Stop the receive `id` and reject its offer through the engine
    /// (F-3), which holds the offer from auto-accept meanwhile. `Ok(None)`:
    /// the engine does not know the request (older) or does not accept on
    /// its own (the caller cancels itself). Give this client a reply
    /// timeout of
    /// [`CANCEL_REPLY_TIMEOUT`](crate::ray::receive::CANCEL_REPLY_TIMEOUT).
    pub async fn files_cancel(&self, id: u64) -> Result<Option<ReceiveCanceled>> {
        self.canceled(ControlRequest::FilesCancel { id }).await
    }

    /// Reject the waiting offer `id` through the engine (F-3, a queued
    /// offer's Cancel), which first marks it never to be accepted on its
    /// own. `Ok(None)`: as [`ControlClient::files_cancel`].
    pub async fn files_cancel_offer(&self, id: u64) -> Result<Option<ReceiveCanceled>> {
        self.canceled(ControlRequest::FilesCancelOffer { id }).await
    }

    async fn canceled(&self, req: ControlRequest) -> Result<Option<ReceiveCanceled>> {
        match self.exchange(&req).await? {
            ControlResponse::Canceled(c) => Ok(Some(c.cleaned())),
            ControlResponse::Error(e) if e.code == ControlErrorCode::Unsupported => Ok(None),
            ControlResponse::Error(e) => Err(e.into_nest()),
            _ => Err(unexpected()),
        }
    }

    async fn clip_done(&self, req: ControlRequest) -> Result<ClipReport> {
        match self.call(&req).await? {
            ControlResponse::ClipDone(r) => Ok(r),
            _ => Err(unexpected()),
        }
    }

    async fn clip_state(&self, req: ControlRequest) -> Result<ClipStatus> {
        match self.call(&req).await? {
            ControlResponse::Clip(s) => Ok(s),
            _ => Err(unexpected()),
        }
    }

    /// The engine's view for a menu (Rayfish overview, engine approvals,
    /// state version), cleaned for display.
    pub async fn overview(&self) -> Result<EngineView> {
        match self.call_newer(&ControlRequest::Overview).await? {
            ControlResponse::View(v) => Ok(v.cleaned()),
            _ => Err(unexpected()),
        }
    }

    /// Long-poll: the engine's view once its version differs from `since`,
    /// or the same version after the engine's cap (25 s). Waits up to
    /// [`WATCH_REPLY_TIMEOUT`] for the reply (or this client's reply
    /// timeout, if longer).
    pub async fn watch(&self, since: u64) -> Result<EngineView> {
        self.watch_for(since, Duration::ZERO).await
    }

    /// [`ControlClient::watch`] waiting at most `wait` (the engine clamps it
    /// to its cap; zero = the cap).
    pub async fn watch_for(&self, since: u64, wait: Duration) -> Result<EngineView> {
        let req = ControlRequest::Watch {
            since,
            wait_ms: u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
        };
        let client = self
            .clone()
            .with_reply_timeout(self.reply_timeout.max(WATCH_REPLY_TIMEOUT));
        match client.call_newer(&req).await? {
            ControlResponse::View(v) => Ok(v.cleaned()),
            _ => Err(unexpected()),
        }
    }

    pub async fn pending(&self) -> Result<Vec<EngineEntry>> {
        self.entries(ControlRequest::Pending).await
    }

    pub async fn machines(&self) -> Result<Vec<EngineEntry>> {
        self.entries(ControlRequest::Machines).await
    }

    pub async fn lookup(&self, fingerprint: &str) -> Result<EngineEntry> {
        self.entry(ControlRequest::Lookup {
            fingerprint: fingerprint.to_owned(),
        })
        .await
    }

    pub async fn approve(&self, fingerprint: &str, name: Option<&str>) -> Result<EngineEntry> {
        self.entry(ControlRequest::Approve {
            fingerprint: fingerprint.to_owned(),
            name: name.map(str::to_owned),
        })
        .await
    }

    pub async fn deny(&self, fingerprint: &str) -> Result<EngineEntry> {
        self.entry(ControlRequest::Deny {
            fingerprint: fingerprint.to_owned(),
        })
        .await
    }

    pub async fn revoke(&self, fingerprint: &str) -> Result<EngineEntry> {
        self.entry(ControlRequest::Revoke {
            fingerprint: fingerprint.to_owned(),
        })
        .await
    }

    async fn entries(&self, req: ControlRequest) -> Result<Vec<EngineEntry>> {
        match self.call(&req).await? {
            ControlResponse::Entries { entries } => Ok(entries),
            _ => Err(unexpected()),
        }
    }

    async fn entry(&self, req: ControlRequest) -> Result<EngineEntry> {
        match self.call(&req).await? {
            ControlResponse::Entry { entry } => Ok(entry),
            _ => Err(unexpected()),
        }
    }
}

/// Why a recorded pipe is not the engine's ([`ControlClient::not_our_engine`]).
#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
enum NotOurs {
    /// Served by this other process.
    Pid(u32),
    /// Its DACL shuts us out.
    Refused,
    /// Its first 32 bytes were not the record's proof (or did not come in time).
    NoProof,
}

fn closed_without_reply() -> NestError {
    NestError::Protocol("the engine closed the connection without a reply".into())
}

/// The engine closed the connection before we could check its uid (macOS
/// `getpeereid` → ENOTCONN; Windows: no server pid any more). Read what it may
/// have left, but show only fixed local text: a `Busy` code becomes our own
/// busy message, anything else "closed without a reply". Text from an
/// unverified peer is never printed.
async fn closed_early(mut stream: Stream) -> NestError {
    match tokio::time::timeout(
        Duration::from_secs(1),
        read_frame(&mut stream, MAX_RESPONSE),
    )
    .await
    {
        Ok(Ok(Some(body))) => match decode::<ControlResponse>(&body) {
            Ok(ControlResponse::Error(e)) if e.code == ControlErrorCode::Busy => {
                ControlError::busy().into_nest()
            }
            _ => closed_without_reply(),
        },
        _ => closed_without_reply(),
    }
}

fn unexpected() -> NestError {
    NestError::Protocol("unexpected reply from the engine".into())
}

/// Windows: what the client does before it sends anything (X-W1). The
/// engine-level tests are in `tests/engine_pipe.rs`.
#[cfg(all(test, windows))]
mod windows_tests {
    use std::process::{Command, Stdio};

    use tokio::io::AsyncReadExt;

    use super::*;
    use crate::control::transport::pipe::{Listener, PipeRecord, Proof, random_name};

    /// A home with a private `run/` (inside the profile: the temp dir is).
    fn home() -> (tempfile::TempDir, Paths) {
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let paths = Paths::at(t.path().join("home")).unwrap();
        private_fs::ensure_private_dir(paths.home()).unwrap();
        private_fs::ensure_private_dir(&paths.run_dir()).unwrap();
        (t, paths)
    }

    /// Another pid than ours: what a dead engine's record names.
    fn other_pid() -> u32 {
        std::process::id() + 4
    }

    #[tokio::test]
    async fn no_run_dir_or_no_record_is_engine_unavailable() {
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let paths = Paths::at(t.path().join("home")).unwrap();
        let err = ControlClient::new(&paths).status().await.unwrap_err();
        assert!(matches!(err, NestError::EngineUnavailable { .. }), "{err}");
        let (_t, paths) = home();
        let err = ControlClient::new(&paths).status().await.unwrap_err();
        assert!(matches!(err, NestError::EngineUnavailable { .. }), "{err}");
        assert!(err.to_string().contains("control.pipe"), "{err}");
    }

    /// A killed engine leaves its record; its pipe is gone with it.
    #[tokio::test]
    async fn stale_record_whose_pipe_is_gone_is_engine_unavailable() {
        let (_t, paths) = home();
        PipeRecord {
            name: random_name().unwrap(),
            pid: other_pid(),
            proof: Proof::random().unwrap(),
        }
        .write(&paths.control_pipe())
        .unwrap();
        let t = std::time::Instant::now();
        let err = ControlClient::new(&paths).status().await.unwrap_err();
        assert!(matches!(err, NestError::EngineUnavailable { .. }), "{err}");
        assert!(t.elapsed() < CONNECT_TIMEOUT, "{:?}", t.elapsed());
    }

    /// Someone took a dead engine's pipe name: its pid is not the engine's,
    /// so the client sends nothing and says why.
    #[tokio::test]
    async fn impostor_on_the_recorded_pipe_name_gets_nothing() {
        let (_t, paths) = home();
        let name = random_name().unwrap();
        let dead = other_pid();
        PipeRecord {
            name: name.clone(),
            pid: dead,
            proof: Proof::random().unwrap(),
        }
        .write(&paths.control_pipe())
        .unwrap();
        let impostor = Listener::bind(&name).await.unwrap();
        let heard = tokio::spawn(async move {
            let (mut s, ()) = impostor.accept().await.unwrap();
            let mut got = Vec::new();
            let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut got)).await;
            got
        });
        let err = ControlClient::new(&paths)
            .approve("nest:AAAA-BBBB-CCCC-DDDD-EEEE", None)
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, NestError::Config(_)), "{msg}");
        assert!(
            msg.contains(&format!("served by process {}", std::process::id())),
            "{msg}"
        );
        assert!(msg.contains(&format!("engine process {dead}")), "{msg}");
        assert!(msg.contains("start `nestwork daemon` again"), "{msg}");
        assert!(heard.await.unwrap().is_empty(), "the impostor got bytes");
    }

    /// A record naming pipe `name`, served by this process (what an impostor
    /// that got a dead engine's pid looks like), with a fresh proof.
    fn record_for_us(paths: &Paths, name: &str) -> Proof {
        let proof = Proof::random().unwrap();
        PipeRecord {
            name: name.to_owned(),
            pid: std::process::id(),
            proof,
        }
        .write(&paths.control_pipe())
        .unwrap();
        proof
    }

    /// An impostor on `name` that first writes `opening`, then records every
    /// byte the client sends until it closes (or 10 s).
    fn impostor(name: &str, opening: Vec<u8>) -> tokio::task::JoinHandle<Vec<u8>> {
        let name = name.to_owned();
        let (bound_tx, bound_rx) = std::sync::mpsc::channel();
        let task = tokio::spawn(async move {
            let l = Listener::bind(&name).await.unwrap();
            bound_tx.send(()).unwrap();
            let (mut s, ()) = l.accept().await.unwrap();
            tokio::io::AsyncWriteExt::write_all(&mut s, &opening)
                .await
                .unwrap();
            let mut got = Vec::new();
            let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut got)).await;
            got
        });
        bound_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        task
    }

    /// I2 (a): the right name and pid (Windows reuses pids) but not the
    /// proof: refused with fixed text, and the impostor gets no byte.
    #[tokio::test(flavor = "multi_thread")]
    async fn impostor_with_the_right_pid_but_a_wrong_proof_gets_nothing() {
        let (_t, paths) = home();
        let name = random_name().unwrap();
        let proof = record_for_us(&paths, &name);
        let mut guess = *proof.as_bytes();
        guess[31] ^= 0x80;
        let heard = impostor(&name, guess.to_vec());
        let err = ControlClient::new(&paths)
            .approve("nest:AAAA-BBBB-CCCC-DDDD-EEEE", None)
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, NestError::Config(_)), "{msg}");
        assert!(msg.contains("did not prove it is that engine's"), "{msg}");
        assert!(msg.contains("start `nestwork daemon` again"), "{msg}");
        assert!(heard.await.unwrap().is_empty(), "the impostor got bytes");
    }

    /// I2 (b): an impostor that sends nothing: the client waits only until
    /// its connect deadline, then refuses, having sent nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn impostor_that_sends_nothing_is_refused_at_the_deadline() {
        let (_t, paths) = home();
        let name = random_name().unwrap();
        record_for_us(&paths, &name);
        let heard = impostor(&name, Vec::new());
        let t = std::time::Instant::now();
        let msg = ControlClient::new(&paths)
            .status()
            .await
            .unwrap_err()
            .to_string();
        let took = t.elapsed();
        assert!(msg.contains("did not prove it is that engine's"), "{msg}");
        assert!(
            took >= CONNECT_TIMEOUT - Duration::from_millis(100),
            "{took:?}"
        );
        assert!(took < CONNECT_TIMEOUT + Duration::from_secs(2), "{took:?}");
        assert!(heard.await.unwrap().is_empty(), "the client sent bytes");
    }

    /// Also refused: a proof cut short (the impostor knows a prefix).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_proof_cut_short_is_refused() {
        let (_t, paths) = home();
        let name = random_name().unwrap();
        let proof = record_for_us(&paths, &name);
        let heard = impostor(&name, proof.as_bytes()[..31].to_vec());
        let msg = ControlClient::new(&paths)
            .status()
            .await
            .unwrap_err()
            .to_string();
        assert!(msg.contains("did not prove it is that engine's"), "{msg}");
        assert!(heard.await.unwrap().is_empty(), "the client sent bytes");
    }

    /// I2 (c): a busy engine sends its proof, then the busy answer, and
    /// closes: the client checks the proof and shows our own busy text.
    #[tokio::test(flavor = "multi_thread")]
    async fn busy_answer_after_the_proof_reaches_the_client() {
        let (_t, paths) = home();
        let name = random_name().unwrap();
        let proof = record_for_us(&paths, &name);
        let l = Listener::bind(&name).await.unwrap();
        let engine = tokio::spawn(async move {
            let (mut s, ()) = l.accept().await.unwrap();
            let reply = crate::control::server::busy_reply(&proof);
            tokio::io::AsyncWriteExt::write_all(&mut s, &reply)
                .await
                .unwrap();
            // Dropped: closed without reading, as `accept_loop` does.
        });
        let err = ControlClient::new(&paths).status().await.unwrap_err();
        engine.await.unwrap();
        let want = ControlError::busy().into_nest().to_string();
        assert_eq!(err.to_string(), want);

        // The control: the same answer without the proof is refused.
        let name = random_name().unwrap();
        record_for_us(&paths, &name);
        let l = Listener::bind(&name).await.unwrap();
        let engine = tokio::spawn(async move {
            let (mut s, ()) = l.accept().await.unwrap();
            let reply = crate::control::server::busy_frame();
            tokio::io::AsyncWriteExt::write_all(&mut s, &reply)
                .await
                .unwrap();
        });
        let msg = ControlClient::new(&paths)
            .status()
            .await
            .unwrap_err()
            .to_string();
        engine.await.unwrap();
        assert!(msg.contains("did not prove it is that engine's"), "{msg}");
    }

    /// The record is the only source of the pipe name: a name that is not a
    /// local engine pipe (e.g. an SMB path) is never opened.
    #[tokio::test]
    async fn record_naming_another_kind_of_pipe_is_refused_unopened() {
        let (_t, paths) = home();
        for name in [
            r"\server\pipe\nestwork-0123456789abcdef0123456789abcdef",
            r"\.\pipe\x",
        ] {
            let bytes = rmp_serde::to_vec_named(&PipeRecord {
                name: name.into(),
                pid: 1,
                proof: Proof::random().unwrap(),
            })
            .unwrap();
            crate::identity::private_fs::write_private_file_atomic(&paths.control_pipe(), &bytes)
                .unwrap();
            let msg = ControlClient::new(&paths)
                .status()
                .await
                .unwrap_err()
                .to_string();
            assert!(msg.contains("damaged"), "{msg}");
            assert!(msg.contains("nestwork daemon"), "{msg}");
        }
    }

    #[tokio::test]
    async fn garbage_or_oversized_record_is_refused_without_panic() {
        let (_t, paths) = home();
        for (body, want) in [
            (b"\xff\x00garbage".to_vec(), "damaged"),
            (vec![b'x'; 1024 * 1024], "too large"),
        ] {
            crate::identity::private_fs::write_private_file_atomic(&paths.control_pipe(), &body)
                .unwrap();
            let msg = ControlClient::new(&paths)
                .status()
                .await
                .unwrap_err()
                .to_string();
            assert!(msg.contains(want), "{msg}");
        }
    }

    /// A junction is a reparse point that needs no privilege to make; a file
    /// symlink is checked too when this account may make one.
    #[tokio::test]
    async fn record_that_is_a_reparse_point_is_refused() {
        let (t, paths) = home();
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(paths.control_pipe())
            .arg(&real)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed: {status}");
        let msg = ControlClient::new(&paths)
            .status()
            .await
            .unwrap_err()
            .to_string();
        assert!(msg.contains("junction"), "{msg}");
        std::fs::remove_dir(paths.control_pipe()).unwrap();

        let target = t.path().join("record");
        PipeRecord {
            name: random_name().unwrap(),
            pid: 1,
            proof: Proof::random().unwrap(),
        }
        .write(&paths.run_dir().join("elsewhere"))
        .unwrap();
        std::fs::rename(paths.run_dir().join("elsewhere"), &target).unwrap();
        match std::os::windows::fs::symlink_file(&target, paths.control_pipe()) {
            Ok(()) => {}
            // ERROR_PRIVILEGE_NOT_HELD: no symlinks for this account.
            Err(e) if e.raw_os_error() == Some(1314) => {
                assert!(
                    std::env::var_os("NW_REQUIRE_SYMLINKS").is_none(),
                    "NW_REQUIRE_SYMLINKS is set but this account may not make symlinks: {e}"
                );
                eprintln!("skipped the symlink part: {e}");
                return;
            }
            Err(e) => panic!("symlink: {e}"),
        }
        let msg = ControlClient::new(&paths)
            .status()
            .await
            .unwrap_err()
            .to_string();
        assert!(msg.contains("symlink"), "{msg}");
    }
}
