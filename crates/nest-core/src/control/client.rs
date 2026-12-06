//! Control socket client used by the CLI. Slice S6.
//!
//! One connection per call, every step with a deadline. Before it sends
//! anything the client checks the other direction of the boundary too: `run/`
//! must be our private dir and the process serving the socket must run as our
//! uid, so a request (which may name a fingerprint to approve) never goes to
//! someone else's listener.

use std::io::ErrorKind;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::net::UnixStream;

use crate::config::Paths;
use crate::control::{
    ControlRequest, ControlResponse, MAX_REQUEST, MAX_RESPONSE, read_frame, write_frame,
};
use crate::engine::{EngineEntry, EngineStatus};
use crate::error::{NestError, Result};
use crate::identity::private_fs;
use crate::link::codec::decode;

/// Connect timeout.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Wait for a reply. Covers a `Status` that refreshes Rayfish (5 s timeout)
/// and an approvals write that waits for the file lock (5 s).
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(15);

/// Handle on the engine's control socket. Cheap; holds no connection.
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

    pub fn with_reply_timeout(mut self, d: Duration) -> Self {
        self.reply_timeout = d;
        self
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    fn unavailable(&self) -> NestError {
        NestError::EngineUnavailable {
            socket: self.socket.clone(),
        }
    }

    /// Open a checked connection. `EngineUnavailable` when no engine runs.
    pub async fn connect(&self) -> Result<UnixStream> {
        let run_dir = self.run_dir.clone();
        let socket = self.socket.clone();
        let checked = tokio::task::spawn_blocking(move || -> Result<bool> {
            match private_fs::check_private_dir(&run_dir) {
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
            // peer to ask. Nothing is sent; only an error it left is read.
            Err(e) if e.kind() == ErrorKind::NotConnected => Err(closed_early(stream).await),
            Err(e) => Err(e.into()),
        }
    }

    /// Send one request on a fresh connection and return the reply. An
    /// engine error reply becomes `Err`.
    pub async fn call(&self, req: &ControlRequest) -> Result<ControlResponse> {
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
            Ok(Ok(None)) => {
                return Err(NestError::Protocol(
                    "the engine closed the connection without a reply".into(),
                ));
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
            ControlResponse::Error(e) => Err(e.into_nest()),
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

/// The engine closed the connection before we sent anything: read the error
/// it may have left (e.g. "busy"), and only an error.
async fn closed_early(mut stream: UnixStream) -> NestError {
    let closed = || NestError::Protocol("the engine closed the connection without a reply".into());
    match tokio::time::timeout(
        Duration::from_secs(1),
        read_frame(&mut stream, MAX_RESPONSE),
    )
    .await
    {
        Ok(Ok(Some(body))) => match decode::<ControlResponse>(&body) {
            Ok(ControlResponse::Error(e)) => e.into_nest(),
            _ => closed(),
        },
        _ => closed(),
    }
}

fn unexpected() -> NestError {
    NestError::Protocol("unexpected reply from the engine".into())
}
