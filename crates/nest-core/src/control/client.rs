//! Control socket client used by the CLI. Slice S6.
//!
//! One connection per call, every step with a deadline. Before it sends
//! anything the client checks the other direction of the boundary too: `run/`
//! must be our private dir and the process serving the socket must run as our
//! uid, so a request (which may name a fingerprint to approve) never goes to
//! someone else's listener.
//!
//! Windows (X-W0): no control socket yet; [`ControlClient::connect`] returns
//! `Unsupported` (exit 2 in the CLI). X-W1 brings the pipe client.

use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
use std::path::PathBuf;
use std::time::Duration;

#[cfg(unix)]
use tokio::net::UnixStream;

use crate::clip::{ClipReport, ClipStatus};
use crate::config::Paths;
#[cfg(unix)]
use crate::control::ControlError;
use crate::control::transport::Stream;
use crate::control::{
    ControlErrorCode, ControlRequest, ControlResponse, MAX_REQUEST, MAX_RESPONSE, read_frame,
    write_frame,
};
use crate::engine::{EngineEntry, EngineStatus, EngineView};
use crate::error::{NestError, Result};
#[cfg(unix)]
use crate::identity::private_fs;
use crate::link::codec::decode;
use crate::services::RemoteService;

/// Connect timeout.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Wait for a reply. Covers a `Status` that refreshes Rayfish (5 s timeout)
/// and an approvals write that waits for the file lock (5 s).
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(15);
/// Wait for a `Watch` reply: the engine's cap
/// ([`WATCH_MAX_WAIT`](crate::engine::WATCH_MAX_WAIT), 25 s) plus margin.
pub const WATCH_REPLY_TIMEOUT: Duration = Duration::from_secs(30);

/// Handle on the engine's control socket. Cheap; holds no connection.
// Windows (X-W0): the paths are used only by the Unix connect until X-W1.
#[cfg_attr(windows, allow(dead_code))]
#[derive(Debug, Clone)]
pub struct ControlClient {
    run_dir: PathBuf,
    socket: PathBuf,
    reply_timeout: Duration,
}

impl ControlClient {
    pub fn new(paths: &Paths) -> Self {
        Self {
            run_dir: paths.run_dir(),
            socket: paths.control_socket(),
            reply_timeout: REPLY_TIMEOUT,
        }
    }

    #[cfg_attr(windows, allow(dead_code))]
    fn unavailable(&self) -> NestError {
        NestError::EngineUnavailable {
            socket: self.socket.clone(),
        }
    }

    /// Windows (X-W0): no control socket yet.
    #[cfg(windows)]
    pub async fn connect(&self) -> Result<Stream> {
        Err(NestError::Unsupported(
            crate::control::transport::ENGINE_NOT_YET,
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

fn closed_without_reply() -> NestError {
    NestError::Protocol("the engine closed the connection without a reply".into())
}

/// The engine closed the connection before we could check its uid (macOS
/// `getpeereid` → ENOTCONN). Read what it may have left, but show only fixed
/// local text: a `Busy` code becomes our own busy message, anything else
/// "closed without a reply". Text from an unverified peer is never printed.
#[cfg(unix)]
async fn closed_early(mut stream: UnixStream) -> NestError {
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
