//! Link client: handshake, server key pinning, RPC calls. Slice S5.
//!
//! [`LinkClient::connect`] runs the handshake over any stream (S8 passes an SSH
//! `direct-streamlocal` channel to the peer's `run/link.sock`):
//! 1. the server proves its key (signature over both nonces);
//! 2. the server must claim the endpoint id we dialed;
//! 3. its key is pinned per endpoint id on first use and must match after
//!    that (like SSH `known_hosts`; `trust-reset` clears it via `ApprovalStore::unpin_peer`);
//! 4. only then do we sign, and the server tells us if we are approved.

use tokio::io::{AsyncRead, AsyncWrite};

use crate::approvals::{ApprovalStore, PeerClaim};
use crate::error::{NestError, Result};
use crate::identity::Identity;
use crate::link::codec::FrameIo;
use crate::link::handshake::{self, LocalInfo};
use crate::link::rpc::{
    AuthResult, ClipFault, ClipboardContent, ClipboardPush, ErrorCode, Request, RequestFrame,
    Response, ResponseFrame, ServiceList,
};
use crate::link::server::LinkConfig;

/// The peer we dial, as Rayfish knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialTarget {
    /// Rayfish endpoint id; the server must claim exactly this. Pins are keyed by it.
    pub endpoint_id: String,
    /// Peer name for messages.
    pub name: String,
}

/// An authenticated connection to another engine's link server.
pub struct LinkClient<S> {
    io: FrameIo<S>,
    server: PeerClaim,
    peer_label: String,
    next_id: u64,
}

/// Our text for [`ErrorCode::SharingOff`]. `peer` is quoted, outside the
/// command.
pub fn sharing_off_hint(peer: &str) -> String {
    format!(
        "clipboard sharing is off on {peer:?}: that machine cannot tell password-manager \
         copies apart, so it shares its clipboard only while automatic sync is on there. \
         To share it, run `nestwork clip auto on` on that machine"
    )
}

/// Our sentence for a clipboard fault `peer` reported (NW-63), from the
/// code only: `set` for a push, else a get. `None` for
/// [`ClipFault::Other`], which keeps the generic refusal text.
pub fn clip_fault_text(peer: &str, fault: ClipFault, set: bool) -> Option<String> {
    let what = if set { "set" } else { "read" };
    let why = match fault {
        ClipFault::NoGraphicalSession => {
            "it reports that its Nestwork engine has no graphical session (DISPLAY and \
             WAYLAND_DISPLAY are both unset or empty there). Run the engine on that machine \
             inside its desktop session; see docs/install.md §10 for a systemd user service"
        }
        ClipFault::Busy => "it reports that another program there holds the clipboard; try again",
        ClipFault::NotAnswering => "it reports that its clipboard did not answer in time",
        ClipFault::Other => return None,
    };
    Some(format!("{peer:?} could not {what} its clipboard: {why}"))
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> LinkClient<S> {
    /// Handshake over `stream`, bounded by `config.handshake_timeout`.
    ///
    /// Errors: `EngineKeyMismatch` (pinned key changed: nothing was signed),
    /// `NotApproved` (its hint: `nestwork approve <our fingerprint>` on the peer), `Timeout`, `Protocol`.
    pub async fn connect(
        stream: S,
        identity: &Identity,
        local: &LocalInfo,
        target: &DialTarget,
        pins: &ApprovalStore,
        config: &LinkConfig,
    ) -> Result<Self> {
        let peer_label = if target.name.is_empty() {
            target.endpoint_id.clone()
        } else {
            target.name.clone()
        };
        let mut io = FrameIo::new(stream, config.handshake_timeout, config.write_timeout);
        let hs = async {
            let pending = handshake::client_start(&mut io, identity, local).await?;
            if pending.server.endpoint_id != target.endpoint_id {
                return Err(NestError::Protocol(format!(
                    "{peer_label}: the engine answering is not the one dialed (endpoint id differs)"
                )));
            }
            pins.pin_server(
                target.endpoint_id.clone(),
                pending.server.key,
                target.name.clone(),
            )
            .await?;
            handshake::client_finish(&mut io, identity, &pending).await?;
            match io.recv_required::<AuthResult>().await? {
                AuthResult::Accepted => Ok(pending.server),
                AuthResult::NotApproved => Err(NestError::NotApproved {
                    peer: peer_label.clone(),
                    fingerprint: identity.fingerprint(),
                }),
                AuthResult::Unknown => {
                    Err(NestError::Protocol("unexpected handshake reply".into()))
                }
            }
        };
        let server = tokio::time::timeout(config.handshake_timeout, hs)
            .await
            .map_err(|_| NestError::Timeout {
                op: "link handshake".into(),
                after: config.handshake_timeout,
            })??;
        io.set_read_timeout(config.read_timeout);
        Ok(Self {
            io,
            server,
            peer_label,
            next_id: 1,
        })
    }

    /// The server's verified key and claimed name/endpoint id.
    pub fn server(&self) -> &PeerClaim {
        &self.server
    }

    /// One request, one response. `Response::Error` is returned as is.
    pub async fn call(&mut self, call: Request) -> Result<Response> {
        let id = self.next_id;
        self.next_id += 1;
        self.io.send(&RequestFrame { id, call }).await?;
        let reply: ResponseFrame = self.io.recv_required().await?;
        if reply.id != id {
            return Err(NestError::Protocol(
                "reply id does not match request".into(),
            ));
        }
        Ok(reply.result)
    }

    pub async fn ping(&mut self) -> Result<()> {
        match self.call(Request::Ping).await? {
            Response::Pong => Ok(()),
            other => Err(self.unexpected(other)),
        }
    }

    pub async fn clipboard_push(&mut self, push: ClipboardPush) -> Result<()> {
        match self.call(Request::ClipboardPush(push)).await? {
            Response::Ok => Ok(()),
            other => Err(self.clip_fault(other, true)),
        }
    }

    pub async fn clipboard_get(&mut self) -> Result<ClipboardContent> {
        match self.call(Request::ClipboardGet).await? {
            Response::Clipboard(c) => Ok(c),
            // Our hint, from the code only. Here alone: the code is about
            // serving the clipboard; on any other call it is a plain refusal.
            Response::Error(e) if e.code == ErrorCode::SharingOff => {
                Err(NestError::Clipboard(sharing_off_hint(&self.peer_label)))
            }
            other => Err(self.clip_fault(other, false)),
        }
    }

    pub async fn list_services(&mut self) -> Result<ServiceList> {
        match self.call(Request::ListServices).await? {
            Response::Services(s) => Ok(s),
            other => Err(self.unexpected(other)),
        }
    }

    /// Close the write side so the server sees a clean EOF.
    pub async fn close(self) {
        self.io.close().await;
    }

    /// A failed clipboard call: our sentence for the reason the peer gave
    /// with an `Internal` error ([`clip_fault_text`]), else
    /// [`LinkClient::unexpected`].
    fn clip_fault(&self, r: Response, set: bool) -> NestError {
        if let Response::Error(e) = &r
            && e.code == ErrorCode::Internal
            && let Some(text) = e
                .reason
                .and_then(|f| clip_fault_text(&self.peer_label, f, set))
        {
            return NestError::Clipboard(text);
        }
        self.unexpected(r)
    }

    /// An error reply as our error. The peer's message is its own text: it
    /// is shown cleaned and quoted, never as a hint of ours. Hints with a
    /// command in them are written by the call they belong to, from the
    /// error code only ([`LinkClient::clipboard_get`]).
    fn unexpected(&self, r: Response) -> NestError {
        match r {
            Response::Error(e) => NestError::Protocol(format!(
                "{:?} refused the request ({:?}); its message: {:?}",
                self.peer_label,
                e.code,
                crate::approvals::clean(&e.message, 200)
            )),
            _ => NestError::Protocol(format!("{:?}: unexpected reply", self.peer_label)),
        }
    }

    /// Test hook: send a raw frame body and read the raw reply.
    #[cfg(test)]
    pub(crate) async fn raw_call(&mut self, body: &[u8]) -> Result<Option<Vec<u8>>> {
        self.io.send_frame(body).await?;
        self.io.recv_frame().await
    }

    /// Test hook: the raw stream, to write hostile bytes after the handshake.
    #[cfg(test)]
    pub(crate) fn into_stream(self) -> S {
        self.io.into_inner()
    }
}
