//! RPC types: Hello/Auth, ClipboardPush, ClipboardGet, ListServices, Ping. Slice S5.
//!
//! Every struct goes on the wire as a msgpack named map. New fields must carry
//! `#[serde(default)]`; unknown fields are ignored, so old and new engines talk.
//! Enums are tagged with a `type` field and have an `Unknown` catch-all, so a new
//! request type reaches an old server as "unknown RPC", not a decode failure.
//!
//! Handshake, in order (see `handshake.rs` for the signed transcript):
//! 1. client → server [`ClientHello`]
//! 2. server → client [`ServerHello`] (with the server's signature)
//! 3. client → server [`ClientAuth`] (the client's signature)
//! 4. server → client [`AuthResult`]
//!
//! Then any number of [`RequestFrame`] → [`ResponseFrame`] pairs.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Protocol string sent in both hellos and first in the signed transcript.
pub const PROTOCOL: &str = "nestwork-link/1";

/// Largest clipboard text (UTF-8 bytes) a `ClipboardPush` may carry. The link
/// server refuses bigger pushes before the handler runs; S8 uses the same cap
/// on the sending side.
pub const MAX_CLIPBOARD_TEXT: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientHello {
    pub protocol: String,
    #[serde(with = "bin")]
    pub nonce: Vec<u8>,
    #[serde(with = "bin")]
    pub key: Vec<u8>,
    /// Claimed Rayfish endpoint id of the client.
    pub endpoint_id: String,
    /// Claimed machine name of the client.
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerHello {
    pub protocol: String,
    #[serde(with = "bin")]
    pub nonce: Vec<u8>,
    #[serde(with = "bin")]
    pub key: Vec<u8>,
    pub endpoint_id: String,
    #[serde(default)]
    pub name: String,
    /// Server's signature over the transcript (role byte = server).
    #[serde(with = "bin")]
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientAuth {
    /// Client's signature over the transcript (role byte = client).
    #[serde(with = "bin")]
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum AuthResult {
    Accepted,
    /// The client's key is not on the server's approved list (it may now be pending).
    NotApproved,
    #[serde(other)]
    Unknown,
}

/// A request with an id the response echoes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestFrame {
    pub id: u64,
    pub call: Request,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseFrame {
    pub id: u64,
    pub result: Response,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Request {
    Ping,
    ClipboardPush(ClipboardPush),
    ClipboardGet,
    ListServices,
    /// Any request type this build does not know.
    #[serde(other)]
    Unknown,
}

impl Request {
    pub fn kind(&self) -> &'static str {
        match self {
            Request::Ping => "Ping",
            Request::ClipboardPush(_) => "ClipboardPush",
            Request::ClipboardGet => "ClipboardGet",
            Request::ListServices => "ListServices",
            Request::Unknown => "Unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Response {
    Ok,
    Pong,
    Clipboard(ClipboardContent),
    Services(ServiceList),
    Error(RpcError),
    #[serde(other)]
    Unknown,
}

/// Text copied on the sending machine. `Debug` shows the size only.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardPush {
    pub text: String,
    /// Fingerprint or name of the machine where the copy happened.
    #[serde(default)]
    pub origin: String,
    /// Sender's copy counter; lets the receiver refuse stale auto pushes.
    #[serde(default)]
    pub seq: u64,
    /// The user asked for this push (`nestwork clip push`): the receiver
    /// applies it whatever its `seq`. Auto pushes older than the last one
    /// applied are refused.
    #[serde(default)]
    pub manual: bool,
}

impl fmt::Debug for ClipboardPush {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipboardPush")
            .field("text_len", &self.text.len())
            .field("origin", &self.origin)
            .field("seq", &self.seq)
            .field("manual", &self.manual)
            .finish()
    }
}

/// Reply to `ClipboardGet`. `text: None` = empty or non-text clipboard.
/// `Debug` shows the size only.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardContent {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub seq: u64,
}

impl fmt::Debug for ClipboardContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipboardContent")
            .field("text_len", &self.text.as_ref().map(String::len))
            .field("origin", &self.origin)
            .field("seq", &self.seq)
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceList {
    #[serde(default)]
    pub services: Vec<ServiceInfo>,
}

/// One listening port on the answering machine (slice S9 fills it).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceInfo {
    pub port: u16,
    /// `wildcard`, `loopback` or `specific-ip`.
    #[serde(default)]
    pub bind: String,
    #[serde(default)]
    pub process: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: ErrorCode,
    #[serde(default)]
    pub message: String,
}

impl RpcError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    /// Request type not known by this server.
    UnknownRpc,
    /// Known type, but fields missing or of the wrong type.
    BadRequest,
    /// Known, but this engine does not offer it (e.g. clipboard off).
    Unsupported,
    /// Refused by policy (size cap, concealed, …).
    Refused,
    Internal,
    /// `ClipboardGet` refused: that machine cannot tell password-manager
    /// copies apart and its auto mode is off (S8). The dialing side writes
    /// its own hint for it; the message is not shown as one.
    SharingOff,
    #[serde(other)]
    Unknown,
}

/// Bytes as msgpack `bin` (compact), accepting `bin` or an array of ints.
/// Length is checked by the caller.
pub(crate) mod bin {
    use serde::de::{self, SeqAccess, Visitor};
    use serde::{Deserializer, Serializer};
    use std::fmt;

    /// Our binary fields are keys, nonces and signatures (≤ 64 bytes).
    const MAX: usize = 64;

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(v)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Vec<u8>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "at most {MAX} bytes")
            }
            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Vec<u8>, E> {
                if v.len() > MAX {
                    return Err(E::invalid_length(v.len(), &self));
                }
                Ok(v.to_vec())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
                let mut out = Vec::new();
                while let Some(b) = seq.next_element::<u8>()? {
                    if out.len() == MAX {
                        return Err(de::Error::invalid_length(MAX + 1, &self));
                    }
                    out.push(b);
                }
                Ok(out)
            }
        }
        d.deserialize_bytes(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::codec::{decode, encode};

    #[test]
    fn requests_round_trip() {
        let reqs = [
            Request::Ping,
            Request::ClipboardGet,
            Request::ListServices,
            Request::ClipboardPush(ClipboardPush {
                text: "hi".into(),
                origin: "nest:AAAA".into(),
                seq: 9,
                manual: true,
            }),
        ];
        for call in reqs {
            let f = RequestFrame { id: 3, call };
            assert_eq!(decode::<RequestFrame>(&encode(&f).unwrap()).unwrap(), f);
        }
    }

    #[test]
    fn responses_round_trip() {
        let rs = [
            Response::Ok,
            Response::Pong,
            Response::Clipboard(ClipboardContent {
                text: Some("x".into()),
                origin: "o".into(),
                seq: 1,
            }),
            Response::Services(ServiceList {
                services: vec![ServiceInfo {
                    port: 22,
                    bind: "wildcard".into(),
                    process: None,
                }],
            }),
            Response::Error(RpcError::new(ErrorCode::UnknownRpc, "nope")),
        ];
        for result in rs {
            let f = ResponseFrame { id: 1, result };
            assert_eq!(decode::<ResponseFrame>(&encode(&f).unwrap()).unwrap(), f);
        }
    }

    #[test]
    fn unknown_request_type_decodes_as_unknown() {
        #[derive(Serialize)]
        struct Future {
            #[serde(rename = "type")]
            ty: &'static str,
            extra: u32,
        }
        #[derive(Serialize)]
        struct Frame {
            id: u64,
            call: Future,
        }
        let body = encode(&Frame {
            id: 5,
            call: Future {
                ty: "OpenPortal",
                extra: 1,
            },
        })
        .unwrap();
        let f: RequestFrame = decode(&body).unwrap();
        assert_eq!((f.id, f.call), (5, Request::Unknown));
    }

    #[test]
    fn unknown_error_code_decodes_as_unknown() {
        #[derive(Serialize)]
        struct Future {
            code: &'static str,
            message: &'static str,
        }
        let e: RpcError = decode(
            &encode(&Future {
                code: "QuotaExceeded",
                message: "m",
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(e, RpcError::new(ErrorCode::Unknown, "m"));
        // Inside a whole reply too.
        #[derive(Serialize)]
        struct ErrorReply {
            #[serde(rename = "type")]
            ty: &'static str,
            code: &'static str,
        }
        #[derive(Serialize)]
        struct Frame {
            id: u64,
            result: ErrorReply,
        }
        let f: ResponseFrame = decode(
            &encode(&Frame {
                id: 2,
                result: ErrorReply {
                    ty: "Error",
                    code: "QuotaExceeded",
                },
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            f.result,
            Response::Error(RpcError::new(ErrorCode::Unknown, ""))
        );
    }

    #[test]
    fn hello_rejects_oversized_binary() {
        let h = ClientHello {
            protocol: PROTOCOL.into(),
            nonce: vec![0; 65],
            key: vec![0; 32],
            endpoint_id: "e".into(),
            name: "n".into(),
        };
        assert!(decode::<ClientHello>(&encode(&h).unwrap()).is_err());
    }

    #[test]
    fn push_from_an_older_engine_is_not_manual() {
        #[derive(Serialize)]
        struct OldPush {
            text: &'static str,
            seq: u64,
        }
        let p: ClipboardPush = decode(&encode(&OldPush { text: "t", seq: 4 }).unwrap()).unwrap();
        assert_eq!((p.seq, p.manual), (4, false));
    }

    #[test]
    fn debug_hides_clipboard_text() {
        let p = ClipboardPush {
            text: "hunter2".into(),
            origin: String::new(),
            seq: 0,
            manual: false,
        };
        let c = ClipboardContent {
            text: Some("hunter2".into()),
            ..Default::default()
        };
        assert!(!format!("{p:?}{c:?}").contains("hunter2"));
        let r = Request::ClipboardPush(p);
        assert!(!format!("{r:?}").contains("hunter2"));
    }
}
