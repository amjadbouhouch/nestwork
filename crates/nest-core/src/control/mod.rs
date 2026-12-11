//! Local control boundary: CLI ↔ engine over `run/control.sock`. Slice S6. High review.
//!
//! The protocol is the [`Engine`](crate::engine::Engine) API, serialized: each
//! [`ControlRequest`] names one `Engine` method, each [`ControlResponse`]
//! carries its result. A UI linking `nest-core` calls the same methods
//! in-process instead.
//!
//! Wire: a frame is `len: u32 BE` + msgpack named map (as nest-link), with a
//! smaller cap for requests ([`MAX_REQUEST`]) than for responses
//! ([`MAX_RESPONSE`]). New fields carry `#[serde(default)]`; enums are tagged
//! with `type` and have an `Unknown` catch-all, so a newer CLI talking to an
//! older engine gets an "unsupported request" error, not a dropped connection.
//!
//! Who may connect (see [`server`]): only our own uid, checked with
//! `SO_PEERCRED`/`getpeereid` on every connection before a byte is read. Other
//! programs of the same user can connect too; that is the accepted v1 limit
//! (plan §11 item 6).
//!
//! Windows: no control socket yet (X-W1 brings a named pipe); see
//! [`transport`].

pub mod client;
pub mod server;
pub mod transport;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::clip::{ClipReport, ClipStatus};
use crate::engine::{EngineEntry, EngineStatus, EngineView};
use crate::error::{NestError, Result};
use crate::ray::receive::{ReceiveCanceled, ReceiveView};
use crate::ray::transfer::AcceptWatch;
use crate::services::PeerServices;
use crate::services::bridge::BridgeStatus;

pub use client::ControlClient;

/// Largest request frame the engine reads. Requests are a few hundred bytes.
pub const MAX_REQUEST: usize = 64 * 1024;
/// Largest response frame the client reads (lists of up to a few hundred entries).
pub const MAX_RESPONSE: usize = crate::link::codec::MAX_FRAME;

/// One call of the [`Engine`](crate::engine::Engine) API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ControlRequest {
    /// [`Engine::status`](crate::engine::Engine::status).
    Status,
    /// [`Engine::pending`](crate::engine::Engine::pending).
    Pending,
    /// [`Engine::machines`](crate::engine::Engine::machines).
    Machines,
    /// [`Engine::lookup`](crate::engine::Engine::lookup).
    Lookup { fingerprint: String },
    /// [`Engine::approve`](crate::engine::Engine::approve).
    Approve {
        fingerprint: String,
        #[serde(default)]
        name: Option<String>,
    },
    /// [`Engine::deny`](crate::engine::Engine::deny).
    Deny { fingerprint: String },
    /// [`Engine::revoke`](crate::engine::Engine::revoke).
    Revoke { fingerprint: String },
    /// [`Engine::clip_push`](crate::engine::Engine::clip_push) (S8).
    ClipPush {
        #[serde(default)]
        peer: String,
    },
    /// [`Engine::clip_pull`](crate::engine::Engine::clip_pull) (S8).
    ClipPull {
        #[serde(default)]
        peer: String,
    },
    /// [`Engine::clip_auto`](crate::engine::Engine::clip_auto) (S8).
    ClipAuto {
        #[serde(default)]
        on: bool,
    },
    /// [`Engine::clip_status`](crate::engine::Engine::clip_status) (S8).
    ClipStatus,
    /// [`Engine::list_services`](crate::engine::Engine::list_services) (S9):
    /// `nestwork services <peer>`.
    ListServices {
        #[serde(default)]
        peer: String,
    },
    /// [`Engine::view`](crate::engine::Engine::view) (menu bar, S-M2):
    /// the cached Rayfish overview, engine approvals and the state version.
    Overview,
    /// [`Engine::watch`](crate::engine::Engine::watch) (S-M2): long-poll.
    /// Answered with [`ControlResponse::View`] as soon as the state version
    /// differs from `since`, or with the same version after `wait_ms` (0 or
    /// more than the engine's cap: the cap,
    /// [`WATCH_MAX_WAIT`](crate::engine::WATCH_MAX_WAIT)).
    Watch {
        #[serde(default)]
        since: u64,
        #[serde(default)]
        wait_ms: u64,
    },
    /// [`Engine::bridge`](crate::engine::Engine::bridge) (NW-60): what the
    /// IPv4 bridge passes on now (`nestwork services` on Windows).
    Bridge,
    /// [`Engine::files_approval`](crate::engine::Engine::files_approval)
    /// (F-2): `nestwork files approval on|off`, the Files page's switch.
    FilesApproval {
        #[serde(default)]
        on: bool,
    },
    /// [`Engine::files_watch`](crate::engine::Engine::files_watch) (F-2):
    /// follow a receive an app or CLI accept left running, and mark its
    /// file as downloaded when Rayfish lists it done.
    FilesWatch {
        #[serde(default)]
        watch: AcceptWatch,
    },
    /// [`Engine::files_cancel`](crate::engine::Engine::files_cancel)
    /// (F-3): stop the receive `id` (a Rayfish transfer id) and reject its
    /// offer, holding the offer from auto-accept meanwhile.
    FilesCancel {
        #[serde(default)]
        id: u64,
    },
    /// [`Engine::files_cancel_offer`](crate::engine::Engine::files_cancel_offer)
    /// (F-3): reject the waiting offer `id` (a Rayfish offer id; the window's
    /// Cancel on a queued offer), marking it never to be accepted on its
    /// own first. A request of its own: an older engine would read an
    /// offer id in `FilesCancel` as a transfer id.
    FilesCancelOffer {
        #[serde(default)]
        id: u64,
    },
    /// A request type this build does not know.
    #[serde(other)]
    Unknown,
}

impl ControlRequest {
    /// Name for logs (never the fingerprint argument).
    pub fn kind(&self) -> &'static str {
        match self {
            ControlRequest::Status => "Status",
            ControlRequest::Pending => "Pending",
            ControlRequest::Machines => "Machines",
            ControlRequest::Lookup { .. } => "Lookup",
            ControlRequest::Approve { .. } => "Approve",
            ControlRequest::Deny { .. } => "Deny",
            ControlRequest::Revoke { .. } => "Revoke",
            ControlRequest::ClipPush { .. } => "ClipPush",
            ControlRequest::ClipPull { .. } => "ClipPull",
            ControlRequest::ClipAuto { .. } => "ClipAuto",
            ControlRequest::ClipStatus => "ClipStatus",
            ControlRequest::ListServices { .. } => "ListServices",
            ControlRequest::Overview => "Overview",
            ControlRequest::Watch { .. } => "Watch",
            ControlRequest::Bridge => "Bridge",
            ControlRequest::FilesApproval { .. } => "FilesApproval",
            ControlRequest::FilesWatch { .. } => "FilesWatch",
            ControlRequest::FilesCancel { .. } => "FilesCancel",
            ControlRequest::FilesCancelOffer { .. } => "FilesCancelOffer",
            ControlRequest::Unknown => "Unknown",
        }
    }
}

// Not `Eq`: `View` carries RTTs (`f64`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ControlResponse {
    Status(EngineStatus),
    Entries {
        #[serde(default)]
        entries: Vec<EngineEntry>,
    },
    Entry {
        entry: EngineEntry,
    },
    /// Clipboard state (`ClipAuto`, `ClipStatus`).
    Clip(ClipStatus),
    /// A finished `ClipPush` / `ClipPull`.
    ClipDone(ClipReport),
    /// A peer's services (`ListServices`).
    Services(PeerServices),
    /// Engine state for a menu (`Overview`, `Watch`).
    View(EngineView),
    /// The IPv4 bridge (`Bridge`).
    Bridge(BridgeStatus),
    /// The engine's receiving after `FilesApproval` or `FilesWatch` (F-2).
    Receive(ReceiveView),
    /// What `FilesCancel` or `FilesCancelOffer` did (F-3).
    Canceled(ReceiveCanceled),
    Error(ControlError),
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlErrorCode {
    /// No stored engine matches the fingerprint (`fingerprint` set).
    UnknownEngine,
    /// The prefix matches several engines (`fingerprint` = prefix, `candidates` set).
    AmbiguousEngine,
    /// The engine does not know this request type.
    Unsupported,
    /// Too many control connections; try again.
    Busy,
    /// Any other failure; `message` says what.
    Failed,
    /// The engine could not reach Rayfish (`path` = its socket). The CLI
    /// exits 3 for it, as when it cannot reach Rayfish itself.
    RayUnavailable,
    /// The engine could not reach an engine it needed (`path` = its socket).
    EngineUnavailable,
    #[serde(other)]
    Unknown,
}

/// An error answer. Carries only engine-made text and fingerprints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlError {
    pub code: ControlErrorCode,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub candidates: Vec<String>,
    /// Socket path for `RayUnavailable` / `EngineUnavailable`.
    #[serde(default)]
    pub path: String,
}

impl ControlError {
    pub fn new(code: ControlErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            fingerprint: String::new(),
            candidates: Vec::new(),
            path: String::new(),
        }
    }

    pub fn busy() -> Self {
        Self::new(
            ControlErrorCode::Busy,
            "the engine is busy (too many control connections); try again",
        )
    }

    /// The wire form of an engine error.
    pub fn from_nest(e: &NestError) -> Self {
        match e {
            NestError::UnknownEngine { fingerprint } => Self {
                fingerprint: fingerprint.clone(),
                ..Self::new(ControlErrorCode::UnknownEngine, e.to_string())
            },
            NestError::AmbiguousEngine { prefix, candidates } => Self {
                fingerprint: prefix.clone(),
                candidates: candidates.clone(),
                ..Self::new(ControlErrorCode::AmbiguousEngine, e.to_string())
            },
            NestError::RayUnavailable { socket } => Self {
                path: socket.display().to_string(),
                ..Self::new(ControlErrorCode::RayUnavailable, e.to_string())
            },
            NestError::EngineUnavailable { socket } => Self {
                path: socket.display().to_string(),
                ..Self::new(ControlErrorCode::EngineUnavailable, e.to_string())
            },
            other => Self::new(ControlErrorCode::Failed, other.to_string()),
        }
    }

    /// Back to a [`NestError`] on the client. Text from the socket has its
    /// control characters removed before it can reach a terminal.
    pub fn into_nest(self) -> NestError {
        let clean = |s: &str| crate::approvals::clean(s, 2000);
        match self.code {
            ControlErrorCode::UnknownEngine => NestError::UnknownEngine {
                fingerprint: clean(&self.fingerprint),
            },
            ControlErrorCode::AmbiguousEngine => NestError::AmbiguousEngine {
                prefix: clean(&self.fingerprint),
                candidates: self.candidates.iter().take(64).map(|c| clean(c)).collect(),
            },
            ControlErrorCode::RayUnavailable => NestError::RayUnavailable {
                socket: clean(&self.path).into(),
            },
            ControlErrorCode::EngineUnavailable => NestError::EngineUnavailable {
                socket: clean(&self.path).into(),
            },
            _ => NestError::Engine(clean(&self.message)),
        }
    }
}

/// Read one frame of at most `max` bytes; `Ok(None)` on EOF between frames.
/// The body buffer grows only as bytes arrive. No timeout here: callers wrap it.
pub(crate) async fn read_frame<R: AsyncRead + Unpin>(
    r: &mut R,
    max: usize,
) -> Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < len.len() {
        let n = r.read(&mut len[got..]).await?;
        if n == 0 {
            return if got == 0 {
                Ok(None)
            } else {
                Err(NestError::Protocol("truncated frame header".into()))
            };
        }
        got += n;
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > max {
        return Err(NestError::Protocol(format!(
            "frame of {len} bytes exceeds the {max} byte limit"
        )));
    }
    let mut body = Vec::with_capacity(len.min(16 * 1024));
    let n = r.take(len as u64).read_to_end(&mut body).await?;
    if n < len {
        return Err(NestError::Protocol("truncated frame".into()));
    }
    Ok(Some(body))
}

/// The bytes of one frame: length prefix + msgpack named map.
pub(crate) fn frame_bytes<T: Serialize>(msg: &T, max: usize) -> Result<Vec<u8>> {
    let body = crate::link::codec::encode(msg)?;
    if body.len() > max {
        return Err(NestError::Protocol(format!(
            "message too large ({} bytes, max {max})",
            body.len()
        )));
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Write one frame. No timeout here: callers wrap it.
pub(crate) async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(
    w: &mut W,
    msg: &T,
    max: usize,
) -> Result<()> {
    let bytes = frame_bytes(msg, max)?;
    w.write_all(&bytes).await?;
    w.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::codec::{decode, encode};

    #[test]
    fn unavailable_errors_keep_their_kind_across_the_socket() {
        for e in [
            NestError::RayUnavailable {
                socket: "/var/run/rayfish.sock".into(),
            },
            NestError::EngineUnavailable {
                socket: "/h/.nestwork/run/control.sock".into(),
            },
        ] {
            let wire = encode(&ControlResponse::Error(ControlError::from_nest(&e))).unwrap();
            let ControlResponse::Error(back) = decode(&wire).unwrap() else {
                panic!("not an error");
            };
            let back = back.into_nest();
            assert_eq!(back.to_string(), e.to_string());
            assert_eq!(std::mem::discriminant(&back), std::mem::discriminant(&e));
        }
        // An older engine (no `path`, unknown code) still decodes.
        #[derive(Serialize)]
        struct Old {
            code: &'static str,
            message: &'static str,
        }
        let old: ControlError = decode(
            &encode(&Old {
                code: "SomethingNew",
                message: "m",
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            (old.code, old.path.as_str()),
            (ControlErrorCode::Unknown, "")
        );
    }

    #[test]
    fn requests_round_trip_as_named_maps() {
        let reqs = [
            ControlRequest::Status,
            ControlRequest::Pending,
            ControlRequest::Machines,
            ControlRequest::Lookup {
                fingerprint: "nest:AAAA-BBBB".into(),
            },
            ControlRequest::Approve {
                fingerprint: "nest:AAAA-BBBB".into(),
                name: Some("desk".into()),
            },
            ControlRequest::Deny {
                fingerprint: "x".into(),
            },
            ControlRequest::Revoke {
                fingerprint: "x".into(),
            },
            ControlRequest::ClipPush {
                peer: "desktop".into(),
            },
            ControlRequest::ClipPull {
                peer: "desktop".into(),
            },
            ControlRequest::ClipAuto { on: true },
            ControlRequest::ClipStatus,
            ControlRequest::ListServices {
                peer: "desktop".into(),
            },
            ControlRequest::Overview,
            ControlRequest::Watch {
                since: u64::MAX,
                wait_ms: 25_000,
            },
        ];
        for r in reqs {
            let body = encode(&r).unwrap();
            assert_eq!(decode::<ControlRequest>(&body).unwrap(), r);
        }
        // Field names are on the wire (named map), not positions.
        let body = encode(&ControlRequest::Lookup {
            fingerprint: "nest:X".into(),
        })
        .unwrap();
        assert!(body.windows(11).any(|w| w == b"fingerprint"));
    }

    #[test]
    fn unknown_request_type_and_missing_optional_fields_decode() {
        #[derive(Serialize)]
        struct Future {
            r#type: &'static str,
            extra: u32,
        }
        let body = encode(&Future {
            r#type: "SomethingNew",
            extra: 1,
        })
        .unwrap();
        assert_eq!(
            decode::<ControlRequest>(&body).unwrap(),
            ControlRequest::Unknown
        );
        #[derive(Serialize)]
        struct OldApprove {
            r#type: &'static str,
            fingerprint: &'static str,
        }
        let body = encode(&OldApprove {
            r#type: "Approve",
            fingerprint: "nest:A",
        })
        .unwrap();
        assert_eq!(
            decode::<ControlRequest>(&body).unwrap(),
            ControlRequest::Approve {
                fingerprint: "nest:A".into(),
                name: None
            }
        );
    }

    #[test]
    fn ambiguous_error_keeps_its_candidates_over_the_wire() {
        let e = NestError::AmbiguousEngine {
            prefix: "nest:ABCD-EFGH".into(),
            candidates: vec![
                "nest:ABCD-EFGH-AAAA-AAAA-AAAA".into(),
                "nest:ABCD-EFGH-BBBB-BBBB-BBBB".into(),
            ],
        };
        let wire = encode(&ControlResponse::Error(ControlError::from_nest(&e))).unwrap();
        let ControlResponse::Error(back) = decode(&wire).unwrap() else {
            panic!("not an error")
        };
        let back = back.into_nest();
        assert_eq!(back.to_string(), e.to_string());
        assert!(back.to_string().contains("nest:ABCD-EFGH-BBBB-BBBB-BBBB"));
    }

    #[test]
    fn engine_error_text_loses_control_characters() {
        let e = ControlError::new(ControlErrorCode::Failed, "bad\u{1b}[2Jthing\n");
        assert_eq!(e.into_nest().to_string(), "engine: bad[2Jthing");
    }

    #[tokio::test]
    async fn frame_cap_is_checked_before_reading_the_body() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&(MAX_REQUEST as u32 + 1).to_be_bytes())
            .await
            .unwrap();
        let err = read_frame(&mut b, MAX_REQUEST).await.unwrap_err();
        assert!(err.to_string().contains("exceeds"), "{err}");
        // Exactly the cap is fine.
        let (mut a, mut b) = tokio::io::duplex(MAX_REQUEST + 16);
        let body = vec![0xc0u8; MAX_REQUEST];
        a.write_all(&(MAX_REQUEST as u32).to_be_bytes())
            .await
            .unwrap();
        a.write_all(&body).await.unwrap();
        assert_eq!(
            read_frame(&mut b, MAX_REQUEST)
                .await
                .unwrap()
                .unwrap()
                .len(),
            MAX_REQUEST
        );
        // EOF inside a frame is an error; EOF between frames is not.
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&[0, 0, 0, 9, 1, 2]).await.unwrap();
        drop(a);
        assert!(read_frame(&mut b, MAX_REQUEST).await.is_err());
        let (a, mut b) = tokio::io::duplex(64);
        drop(a);
        assert!(read_frame(&mut b, MAX_REQUEST).await.unwrap().is_none());
    }
}
