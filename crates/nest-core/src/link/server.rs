//! Link server, generic over `AsyncRead + AsyncWrite` streams. Slice S5.
//!
//! [`LinkServer::serve`] runs one connection: handshake (bounded by
//! `handshake_timeout`), approval check, then request/response frames until the
//! peer closes, a read times out, or the peer sends something we cannot parse.
//! The accept loop (Unix socket `run/link.sock`) belongs to the engine (S6),
//! which spawns `serve` per connection; at most `max_connections` run at once,
//! and at most `max_handshakes` of those may still be in the handshake, so
//! stalled unauthenticated connections cannot take every slot. Extra
//! connections are closed right away. Approval is checked at the
//! handshake and again before every request, so a revoke also cuts off
//! connections that are already open.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Semaphore;

use crate::approvals::{Admission, ApprovalStore};
use crate::error::{NestError, Result};
use crate::identity::{Identity, PublicKey};
use crate::link::codec::{FrameIo, decode, encode};
use crate::link::handshake::{self, LocalInfo};
use crate::link::rpc::{
    AuthResult, ClipboardContent, ClipboardPush, ErrorCode, MAX_CLIPBOARD_TEXT, Request,
    RequestFrame, Response, ResponseFrame, RpcError, ServiceList,
};

/// `NotApproved::peer` when this server is the one refusing (logs only).
const REFUSED_HERE: &str = "this machine";

/// Timeouts and limits of one link endpoint (server or client).
#[derive(Debug, Clone)]
pub struct LinkConfig {
    /// Whole handshake, from first byte to `AuthResult`.
    pub handshake_timeout: Duration,
    /// One frame after the handshake (server: idle time between requests;
    /// client: wait for a reply).
    pub read_timeout: Duration,
    /// One frame write.
    pub write_timeout: Duration,
    /// Server: most connections served at once (handshaking or authenticated).
    pub max_connections: usize,
    /// Server: most connections still in the handshake (part of `max_connections`).
    pub max_handshakes: usize,
}

impl Default for LinkConfig {
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(10),
            max_connections: 32,
            max_handshakes: 8,
        }
    }
}

/// An approved engine on the other end of a server connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkPeer {
    pub key: PublicKey,
    /// Name from our approved list (chosen when approving).
    pub name: String,
    /// Endpoint id the peer claimed in this handshake (not verified).
    pub endpoint_id: String,
}

/// What the engine does with requests from approved peers. Slices S6/S8/S9
/// implement it; methods not overridden answer `Unsupported`. `Ping` is
/// answered by the server itself. Implementations must not log clipboard text.
pub trait LinkHandler: Send + Sync + 'static {
    fn clipboard_push(
        &self,
        peer: &LinkPeer,
        push: ClipboardPush,
    ) -> impl Future<Output = Result<(), RpcError>> + Send {
        let _ = (peer, push);
        async { Err(unsupported("ClipboardPush")) }
    }

    fn clipboard_get(
        &self,
        peer: &LinkPeer,
    ) -> impl Future<Output = Result<ClipboardContent, RpcError>> + Send {
        let _ = peer;
        async { Err(unsupported("ClipboardGet")) }
    }

    fn list_services(
        &self,
        peer: &LinkPeer,
    ) -> impl Future<Output = Result<ServiceList, RpcError>> + Send {
        let _ = peer;
        async { Err(unsupported("ListServices")) }
    }
}

fn unsupported(what: &str) -> RpcError {
    RpcError::new(
        ErrorCode::Unsupported,
        format!("{what} is not offered by this engine"),
    )
}

/// Serves nest-link connections. Cheap to clone (shared state behind `Arc`).
pub struct LinkServer<H> {
    identity: Arc<Identity>,
    local: LocalInfo,
    approvals: ApprovalStore,
    handler: Arc<H>,
    config: LinkConfig,
    slots: Arc<Semaphore>,
    handshake_slots: Arc<Semaphore>,
}

impl<H> Clone for LinkServer<H> {
    fn clone(&self) -> Self {
        Self {
            identity: self.identity.clone(),
            local: self.local.clone(),
            approvals: self.approvals.clone(),
            handler: self.handler.clone(),
            config: self.config.clone(),
            slots: self.slots.clone(),
            handshake_slots: self.handshake_slots.clone(),
        }
    }
}

/// Only the id of a request frame, to answer a malformed but framed request.
#[derive(Deserialize)]
struct IdOnly {
    id: u64,
}

impl<H: LinkHandler> LinkServer<H> {
    pub fn new(
        identity: Arc<Identity>,
        local: LocalInfo,
        approvals: ApprovalStore,
        handler: Arc<H>,
        config: LinkConfig,
    ) -> Self {
        let slots = Arc::new(Semaphore::new(config.max_connections));
        let handshake_slots = Arc::new(Semaphore::new(
            config.max_handshakes.min(config.max_connections),
        ));
        Self {
            identity,
            local,
            approvals,
            handler,
            config,
            slots,
            handshake_slots,
        }
    }

    /// Serve one connection to the end. `Ok(())` = the peer closed cleanly
    /// after the handshake; any `Err` means the connection was dropped for
    /// that reason (not approved, timeout, bad frame, …). The stream is
    /// dropped (closed) on return either way.
    pub async fn serve<S>(&self, stream: S) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let Ok(_permit) = self.slots.clone().try_acquire_owned() else {
            tracing::warn!(
                max = self.config.max_connections,
                "link: too many connections, closing a new one"
            );
            return Err(NestError::Protocol("too many link connections".into()));
        };
        let Ok(handshake_permit) = self.handshake_slots.clone().try_acquire_owned() else {
            tracing::warn!(
                max = self.config.max_handshakes,
                "link: too many handshakes in progress, closing a new connection"
            );
            return Err(NestError::Protocol("too many link handshakes".into()));
        };
        let cfg = &self.config;
        let mut io = FrameIo::new(stream, cfg.handshake_timeout, cfg.write_timeout);
        let peer = tokio::time::timeout(cfg.handshake_timeout, self.authenticate(&mut io))
            .await
            .map_err(|_| NestError::Timeout {
                op: "link handshake".into(),
                after: cfg.handshake_timeout,
            })??;
        drop(handshake_permit);
        io.set_read_timeout(cfg.read_timeout);

        while let Some(body) = io.recv_frame().await? {
            let (id, result) = match decode::<RequestFrame>(&body) {
                Ok(f) => {
                    // Re-check per request: a revoke takes effect on open
                    // connections too. Cheap (snapshot + lstat, no write lock);
                    // an unreadable file ends the connection (fail closed).
                    if self.approvals.approved(&peer.key).await?.is_none() {
                        let _ = io
                            .send(&ResponseFrame {
                                id: f.id,
                                result: Response::Error(RpcError::new(
                                    ErrorCode::Refused,
                                    "no longer approved",
                                )),
                            })
                            .await;
                        return Err(NestError::NotApproved {
                            peer: REFUSED_HERE.into(),
                            fingerprint: peer.key.fingerprint(),
                        });
                    }
                    (f.id, self.dispatch(&peer, f.call).await)
                }
                // Framed and has an id, but the call does not decode: answer, keep going.
                Err(_) => match decode::<IdOnly>(&body) {
                    Ok(f) => (
                        f.id,
                        Response::Error(RpcError::new(ErrorCode::BadRequest, "malformed request")),
                    ),
                    Err(e) => return Err(e),
                },
            };
            let reply = ResponseFrame { id, result };
            match encode(&reply) {
                Ok(body) => io.send_frame(&body).await?,
                Err(_) => {
                    io.send(&ResponseFrame {
                        id,
                        result: Response::Error(RpcError::new(
                            ErrorCode::Internal,
                            "response too large",
                        )),
                    })
                    .await?
                }
            }
        }
        Ok(())
    }

    /// Test hook: handshake slots not in use.
    #[cfg(test)]
    pub(crate) fn free_handshake_slots(&self) -> usize {
        self.handshake_slots.available_permits()
    }

    async fn authenticate<S>(&self, io: &mut FrameIo<S>) -> Result<LinkPeer>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let claim = handshake::server(io, &self.identity, &self.local).await?;
        let fingerprint = claim.key.fingerprint();
        let claimed_name = claim.name.clone();
        let endpoint_id = claim.endpoint_id.clone();
        match self.approvals.admit(claim).await? {
            Admission::Approved(entry) => {
                io.send(&AuthResult::Accepted).await?;
                tracing::debug!(peer = %entry.name, "link: approved engine connected");
                Ok(LinkPeer {
                    key: entry.key,
                    name: entry.name,
                    endpoint_id,
                })
            }
            other => {
                // Debug, not info: a key reconnecting in a loop must not fill logs.
                match other {
                    Admission::Pending => tracing::debug!(
                        %fingerprint, name = %claimed_name,
                        "link: unknown engine asked to connect; listed as pending"
                    ),
                    Admission::PendingFull => tracing::warn!(
                        %fingerprint,
                        "link: unknown engine refused; pending list is full"
                    ),
                    _ => tracing::debug!(%fingerprint, "link: denied engine refused"),
                }
                // Best effort: the client learns why before we close.
                let _ = io.send(&AuthResult::NotApproved).await;
                Err(NestError::NotApproved {
                    peer: REFUSED_HERE.into(),
                    fingerprint,
                })
            }
        }
    }

    async fn dispatch(&self, peer: &LinkPeer, call: Request) -> Response {
        let kind = call.kind();
        let res = match call {
            Request::Ping => Ok(Response::Pong),
            Request::ClipboardPush(p) if p.text.len() > MAX_CLIPBOARD_TEXT => Err(RpcError::new(
                ErrorCode::Refused,
                format!("clipboard text over {MAX_CLIPBOARD_TEXT} bytes"),
            )),
            Request::ClipboardPush(p) => self
                .handler
                .clipboard_push(peer, p)
                .await
                .map(|()| Response::Ok),
            Request::ClipboardGet => self
                .handler
                .clipboard_get(peer)
                .await
                .map(Response::Clipboard),
            Request::ListServices => self
                .handler
                .list_services(peer)
                .await
                .map(Response::Services),
            Request::Unknown => Err(RpcError::new(ErrorCode::UnknownRpc, "unknown request type")),
        };
        tracing::debug!(peer = %peer.name, rpc = kind, ok = res.is_ok(), "link: request");
        res.unwrap_or_else(Response::Error)
    }
}
