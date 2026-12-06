//! u32 big-endian length, max 1 MiB, msgpack named maps. Slice S5.
//!
//! A frame is `len: u32 BE` followed by `len` bytes of msgpack
//! (`rmp_serde::to_vec_named`). Hostile input rules:
//! - `len > MAX_FRAME` → error before reading the body (connection is closed);
//! - EOF inside a frame → error (truncated);
//! - every read of a whole frame, and every write, has a timeout;
//! - the body buffer grows only as bytes arrive (a large `len` alone costs nothing);
//! - decode errors never carry the frame content (it may be clipboard text).

use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{NestError, Result};

/// Largest frame body, in bytes.
pub const MAX_FRAME: usize = 1024 * 1024;
/// msgpack nesting limit for decoding (our messages are 4 levels deep at most).
const MAX_DEPTH: usize = 32;

/// Encode a message as msgpack with named fields.
pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>> {
    let body = rmp_serde::to_vec_named(msg)
        .map_err(|_| NestError::Protocol("cannot encode message".into()))?;
    if body.len() > MAX_FRAME {
        return Err(NestError::Protocol(format!(
            "message too large ({} bytes, max {MAX_FRAME})",
            body.len()
        )));
    }
    Ok(body)
}

/// Decode a msgpack body. The error text never includes the input.
pub fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    let mut de = rmp_serde::Deserializer::from_read_ref(body);
    de.set_max_depth(MAX_DEPTH);
    T::deserialize(&mut de).map_err(|_| NestError::Protocol("malformed message".into()))
}

/// One framed connection with read and write timeouts.
pub struct FrameIo<S> {
    stream: S,
    read_timeout: Duration,
    write_timeout: Duration,
}

impl<S: AsyncRead + AsyncWrite + Unpin> FrameIo<S> {
    pub fn new(stream: S, read_timeout: Duration, write_timeout: Duration) -> Self {
        Self {
            stream,
            read_timeout,
            write_timeout,
        }
    }

    pub fn set_read_timeout(&mut self, d: Duration) {
        self.read_timeout = d;
    }

    /// Next frame body; `Ok(None)` on a clean EOF between frames.
    pub async fn recv_frame(&mut self) -> Result<Option<Vec<u8>>> {
        let after = self.read_timeout;
        tokio::time::timeout(after, read_frame(&mut self.stream))
            .await
            .map_err(|_| NestError::Timeout {
                op: "link read".into(),
                after,
            })?
    }

    /// Next message; EOF between frames is `Ok(None)`.
    pub async fn recv<T: DeserializeOwned>(&mut self) -> Result<Option<T>> {
        match self.recv_frame().await? {
            Some(body) => decode(&body).map(Some),
            None => Ok(None),
        }
    }

    /// Next message; EOF is an error (used where a reply is required).
    pub async fn recv_required<T: DeserializeOwned>(&mut self) -> Result<T> {
        self.recv()
            .await?
            .ok_or_else(|| NestError::Protocol("connection closed by peer".into()))
    }

    pub async fn send_frame(&mut self, body: &[u8]) -> Result<()> {
        if body.len() > MAX_FRAME {
            return Err(NestError::Protocol("frame too large".into()));
        }
        let len = (body.len() as u32).to_be_bytes();
        let after = self.write_timeout;
        let stream = &mut self.stream;
        tokio::time::timeout(after, async move {
            stream.write_all(&len).await?;
            stream.write_all(body).await?;
            stream.flush().await
        })
        .await
        .map_err(|_| NestError::Timeout {
            op: "link write".into(),
            after,
        })??;
        Ok(())
    }

    pub async fn send<T: Serialize>(&mut self, msg: &T) -> Result<()> {
        let body = encode(msg)?;
        self.send_frame(&body).await
    }

    /// Flush and shut down the write side (best effort).
    pub async fn close(mut self) {
        let _ = tokio::time::timeout(self.write_timeout, self.stream.shutdown()).await;
    }

    pub fn into_inner(self) -> S {
        self.stream
    }
}

async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Option<Vec<u8>>> {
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
    if len > MAX_FRAME {
        return Err(NestError::Protocol(format!(
            "frame of {len} bytes exceeds the {MAX_FRAME} byte limit"
        )));
    }
    let mut body = Vec::with_capacity(len.min(64 * 1024));
    let n = r.take(len as u64).read_to_end(&mut body).await?;
    if n < len {
        return Err(NestError::Protocol("truncated frame".into()));
    }
    Ok(Some(body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    const T: Duration = Duration::from_secs(2);

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Msg {
        a: u32,
        #[serde(default)]
        b: String,
    }

    #[tokio::test]
    async fn round_trip_and_clean_eof() {
        let (a, b) = tokio::io::duplex(64);
        let (mut a, mut b) = (FrameIo::new(a, T, T), FrameIo::new(b, T, T));
        let m = Msg {
            a: 7,
            b: "x".repeat(1000),
        };
        let send = async {
            a.send(&m).await.unwrap();
            a.close().await;
        };
        let (_, got) = tokio::join!(send, b.recv::<Msg>());
        assert_eq!(got.unwrap().unwrap(), m);
        assert!(b.recv::<Msg>().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn named_fields_on_the_wire_and_defaults_for_missing() {
        #[derive(Serialize)]
        struct Old {
            a: u32,
        }
        let body = encode(&Old { a: 1 }).unwrap();
        // fixmap with 1 entry, key "a".
        assert_eq!(&body[..3], &[0x81, 0xa1, b'a']);
        let m: Msg = decode(&body).unwrap();
        assert_eq!(m.b, "");
    }

    #[tokio::test]
    async fn exactly_max_frame_is_accepted() {
        let (a, b) = tokio::io::duplex(4096);
        let (mut a, mut b) = (FrameIo::new(a, T, T), FrameIo::new(b, T, T));
        let body = vec![0u8; MAX_FRAME];
        let (s, r) = tokio::join!(a.send_frame(&body), b.recv_frame());
        s.unwrap();
        assert_eq!(r.unwrap().unwrap().len(), MAX_FRAME);
    }

    #[tokio::test]
    async fn oversize_header_is_rejected_without_reading_body() {
        let (mut a, b) = tokio::io::duplex(64);
        let mut b = FrameIo::new(b, T, T);
        a.write_all(&((MAX_FRAME as u32) + 1).to_be_bytes())
            .await
            .unwrap();
        let err = b.recv_frame().await.unwrap_err();
        assert!(err.to_string().contains("limit"), "{err}");
    }

    #[tokio::test]
    async fn truncated_header_and_body_are_errors() {
        let (mut a, b) = tokio::io::duplex(64);
        let mut b = FrameIo::new(b, T, T);
        a.write_all(&[0, 0]).await.unwrap();
        drop(a);
        assert!(b.recv_frame().await.is_err());

        let (mut a, b) = tokio::io::duplex(64);
        let mut b = FrameIo::new(b, T, T);
        a.write_all(&10u32.to_be_bytes()).await.unwrap();
        a.write_all(b"abc").await.unwrap();
        drop(a);
        assert!(b.recv_frame().await.is_err());
    }

    #[tokio::test]
    async fn stalled_frame_times_out() {
        let (mut a, b) = tokio::io::duplex(64);
        let mut b = FrameIo::new(b, Duration::from_millis(100), T);
        a.write_all(&10u32.to_be_bytes()).await.unwrap();
        let err = b.recv_frame().await.unwrap_err();
        assert!(matches!(err, NestError::Timeout { .. }), "{err}");
    }

    #[test]
    fn decode_errors_do_not_echo_input() {
        #[derive(Serialize)]
        struct Wrong {
            a: String,
        }
        let body = encode(&Wrong {
            a: "SECRET-CLIPBOARD".into(),
        })
        .unwrap();
        let err = decode::<Msg>(&body).unwrap_err().to_string();
        assert!(!err.contains("SECRET"), "{err}");
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_crash() {
        // 100k nested 1-element arrays, then nil.
        let mut body = vec![0x91u8; 100_000];
        body.push(0xc0);
        assert!(decode::<Msg>(&body).is_err());
        assert!(decode::<serde::de::IgnoredAny>(&body).is_err());
    }
}
