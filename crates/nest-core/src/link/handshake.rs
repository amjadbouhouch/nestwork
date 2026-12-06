//! Mutual Ed25519 handshake over fresh nonces; 5 s timeout. Slice S5.
//!
//! Authentication only: the SSH channel underneath already encrypts, so there
//! is no key exchange and no home-made encryption here.
//!
//! Each side sends a fresh 32-byte nonce from the OS random source and its
//! public key, then signs the transcript below with its identity key. A
//! signature is only valid for one pair of nonces, so a recorded handshake
//! cannot be replayed (the other side's nonce is new every time).
//!
//! # Transcript encoding (what both sides sign)
//!
//! Fixed-length fields, then length-prefixed strings, in this exact order:
//!
//! ```text
//! "nestwork-link/1"           15 bytes, the protocol string (both hellos must carry it exactly)
//! role                        1 byte: 0x43 'C' when the client signs, 0x53 'S' when the server signs
//! client nonce                32 bytes
//! server nonce                32 bytes
//! client public key           32 bytes
//! server public key           32 bytes
//! client endpoint id          u16 big-endian length, then that many UTF-8 bytes (≤ 128)
//! server endpoint id          u16 BE length + bytes (≤ 128)
//! client name                 u16 BE length + bytes (≤ 64)
//! server name                 u16 BE length + bytes (≤ 64)
//! ```
//!
//! The role byte keeps a server signature from ever passing as a client one
//! (and the other way round). Names are signed too, so the name recorded with a
//! pending request is the one the key holder sent.

use crate::approvals::{MAX_ENDPOINT_ID_LEN, MAX_NAME_LEN, PeerClaim};
use crate::error::{NestError, Result};
use crate::identity::{Identity, PublicKey, SIGNATURE_LEN, os_random};
use crate::link::codec::FrameIo;
use crate::link::rpc::{ClientAuth, ClientHello, PROTOCOL, ServerHello};
use tokio::io::{AsyncRead, AsyncWrite};

/// Nonce length in bytes.
pub const NONCE_LEN: usize = 32;

const ROLE_CLIENT: u8 = b'C';
const ROLE_SERVER: u8 = b'S';

/// What this engine claims about itself in a handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalInfo {
    /// Machine name shown to the other side's user.
    pub name: String,
    /// This machine's Rayfish endpoint id.
    pub endpoint_id: String,
}

impl LocalInfo {
    fn check(&self) -> Result<()> {
        check_str(&self.name, MAX_NAME_LEN, "name")
            .and_then(|()| check_str(&self.endpoint_id, MAX_ENDPOINT_ID_LEN, "endpoint id"))
            .map_err(|_| {
                NestError::Config(format!(
                    "local name/endpoint id must be ≤ {MAX_NAME_LEN}/{MAX_ENDPOINT_ID_LEN} bytes \
                     without control characters"
                ))
            })
    }
}

/// Inputs of the transcript, from one handshake.
struct Transcript<'a> {
    client_nonce: &'a [u8; NONCE_LEN],
    server_nonce: &'a [u8; NONCE_LEN],
    client_key: &'a PublicKey,
    server_key: &'a PublicKey,
    client_endpoint: &'a str,
    server_endpoint: &'a str,
    client_name: &'a str,
    server_name: &'a str,
}

impl Transcript<'_> {
    /// The bytes signed by `role`. Strings were checked to be ≤ 128 bytes, so
    /// the u16 length cannot overflow.
    fn bytes(&self, role: u8) -> Vec<u8> {
        let mut t = Vec::with_capacity(PROTOCOL.len() + 1 + 4 * 32 + 4 * 2 + 384);
        t.extend_from_slice(PROTOCOL.as_bytes());
        t.push(role);
        t.extend_from_slice(self.client_nonce);
        t.extend_from_slice(self.server_nonce);
        t.extend_from_slice(&self.client_key.to_bytes());
        t.extend_from_slice(&self.server_key.to_bytes());
        for s in [
            self.client_endpoint,
            self.server_endpoint,
            self.client_name,
            self.server_name,
        ] {
            t.extend_from_slice(&(s.len() as u16).to_be_bytes());
            t.extend_from_slice(s.as_bytes());
        }
        t
    }
}

fn check_str(s: &str, max: usize, what: &str) -> Result<()> {
    if s.len() > max || s.chars().any(char::is_control) {
        return Err(NestError::Protocol(format!(
            "{what} too long or has control characters"
        )));
    }
    Ok(())
}

fn check_protocol(p: &str) -> Result<()> {
    if p != PROTOCOL {
        // Do not echo the peer's string (hostile input).
        return Err(NestError::Protocol(format!(
            "unsupported link protocol (want {PROTOCOL})"
        )));
    }
    Ok(())
}

fn nonce_from(v: &[u8]) -> Result<[u8; NONCE_LEN]> {
    v.try_into()
        .map_err(|_| NestError::Protocol("nonce must be 32 bytes".into()))
}

fn fresh_nonce() -> Result<[u8; NONCE_LEN]> {
    let mut n = [0u8; NONCE_LEN];
    os_random(&mut n)?;
    Ok(n)
}

/// Server side, steps 1–3. Returns the client's verified key and its claims.
/// The caller decides on approval and sends the `AuthResult` (step 4).
pub async fn server<S>(io: &mut FrameIo<S>, me: &Identity, local: &LocalInfo) -> Result<PeerClaim>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    local.check()?;
    let hello: ClientHello = io.recv_required().await?;
    check_protocol(&hello.protocol)?;
    let client_nonce = nonce_from(&hello.nonce)?;
    let client_key = PublicKey::from_bytes(&hello.key)?;
    check_str(&hello.endpoint_id, MAX_ENDPOINT_ID_LEN, "endpoint id")?;
    check_str(&hello.name, MAX_NAME_LEN, "name")?;
    let server_key = me.public_key();
    if client_key == server_key {
        return Err(NestError::Protocol("peer uses our own identity key".into()));
    }

    let server_nonce = fresh_nonce()?;
    if server_nonce == client_nonce {
        return Err(NestError::Protocol("nonce collision".into()));
    }
    let t = Transcript {
        client_nonce: &client_nonce,
        server_nonce: &server_nonce,
        client_key: &client_key,
        server_key: &server_key,
        client_endpoint: &hello.endpoint_id,
        server_endpoint: &local.endpoint_id,
        client_name: &hello.name,
        server_name: &local.name,
    };
    io.send(&ServerHello {
        protocol: PROTOCOL.into(),
        nonce: server_nonce.to_vec(),
        key: server_key.to_bytes().to_vec(),
        endpoint_id: local.endpoint_id.clone(),
        name: local.name.clone(),
        signature: me.sign(&t.bytes(ROLE_SERVER)).to_vec(),
    })
    .await?;

    let auth: ClientAuth = io.recv_required().await?;
    if !client_key.verify(&t.bytes(ROLE_CLIENT), &auth.signature) {
        return Err(NestError::Protocol(
            "client signature does not verify".into(),
        ));
    }
    Ok(PeerClaim {
        key: client_key,
        name: hello.name,
        endpoint_id: hello.endpoint_id,
    })
}

/// Client side after step 2: the server proved its key; we have not signed yet.
pub struct ClientPending {
    /// The server's verified key and its claims.
    pub server: PeerClaim,
    to_sign: Vec<u8>,
}

/// Client side, steps 1–2: send our hello, verify the server's signature.
/// Pin checks happen before [`client_finish`] so we never sign for a server
/// we refuse.
pub async fn client_start<S>(
    io: &mut FrameIo<S>,
    me: &Identity,
    local: &LocalInfo,
) -> Result<ClientPending>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    local.check()?;
    let client_nonce = fresh_nonce()?;
    let client_key = me.public_key();
    io.send(&ClientHello {
        protocol: PROTOCOL.into(),
        nonce: client_nonce.to_vec(),
        key: client_key.to_bytes().to_vec(),
        endpoint_id: local.endpoint_id.clone(),
        name: local.name.clone(),
    })
    .await?;

    let hello: ServerHello = io.recv_required().await?;
    check_protocol(&hello.protocol)?;
    let server_nonce = nonce_from(&hello.nonce)?;
    if server_nonce == client_nonce {
        return Err(NestError::Protocol("server echoed our nonce".into()));
    }
    let server_key = PublicKey::from_bytes(&hello.key)?;
    if server_key == client_key {
        return Err(NestError::Protocol(
            "server uses our own identity key".into(),
        ));
    }
    check_str(&hello.endpoint_id, MAX_ENDPOINT_ID_LEN, "endpoint id")?;
    check_str(&hello.name, MAX_NAME_LEN, "name")?;
    let t = Transcript {
        client_nonce: &client_nonce,
        server_nonce: &server_nonce,
        client_key: &client_key,
        server_key: &server_key,
        client_endpoint: &local.endpoint_id,
        server_endpoint: &hello.endpoint_id,
        client_name: &local.name,
        server_name: &hello.name,
    };
    if !server_key.verify(&t.bytes(ROLE_SERVER), &hello.signature) {
        return Err(NestError::Protocol(
            "server signature does not verify".into(),
        ));
    }
    let to_sign = t.bytes(ROLE_CLIENT);
    Ok(ClientPending {
        server: PeerClaim {
            key: server_key,
            name: hello.name,
            endpoint_id: hello.endpoint_id,
        },
        to_sign,
    })
}

/// Client side, step 3: sign and send. The caller reads the `AuthResult`.
pub async fn client_finish<S>(io: &mut FrameIo<S>, me: &Identity, p: &ClientPending) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let signature = me.sign(&p.to_sign);
    debug_assert_eq!(signature.len(), SIGNATURE_LEN);
    io.send(&ClientAuth {
        signature: signature.to_vec(),
    })
    .await
}

#[cfg(test)]
pub(crate) mod test_support {
    //! Lets adversarial tests build valid or forged transcripts by hand.
    use super::*;

    #[allow(clippy::too_many_arguments)]
    pub fn client_transcript(
        client_nonce: &[u8; NONCE_LEN],
        server_nonce: &[u8; NONCE_LEN],
        client_key: &PublicKey,
        server_key: &PublicKey,
        client_endpoint: &str,
        server_endpoint: &str,
        client_name: &str,
        server_name: &str,
    ) -> Vec<u8> {
        Transcript {
            client_nonce,
            server_nonce,
            client_key,
            server_key,
            client_endpoint,
            server_endpoint,
            client_name,
            server_name,
        }
        .bytes(ROLE_CLIENT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_layout_is_fixed_and_unambiguous() {
        let a = Identity::generate().unwrap().public_key();
        let b = Identity::generate().unwrap().public_key();
        let (n1, n2) = ([1u8; 32], [2u8; 32]);
        let t = Transcript {
            client_nonce: &n1,
            server_nonce: &n2,
            client_key: &a,
            server_key: &b,
            client_endpoint: "ab",
            server_endpoint: "c",
            client_name: "",
            server_name: "z",
        };
        let c = t.bytes(ROLE_CLIENT);
        assert_eq!(&c[..15], b"nestwork-link/1");
        assert_eq!(c[15], b'C');
        assert_eq!(&c[16..48], &n1);
        assert_eq!(&c[48..80], &n2);
        assert_eq!(&c[80..112], &a.to_bytes());
        assert_eq!(&c[112..144], &b.to_bytes());
        assert_eq!(&c[144..], &[0, 2, b'a', b'b', 0, 1, b'c', 0, 0, 0, 1, b'z']);
        assert_eq!(t.bytes(ROLE_SERVER)[15], b'S');

        // Moving a byte between adjacent strings changes the transcript.
        let t2 = Transcript {
            client_endpoint: "a",
            server_endpoint: "bc",
            ..t
        };
        assert_ne!(t2.bytes(ROLE_CLIENT), c);
    }
}
