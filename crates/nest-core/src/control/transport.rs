//! The local stream the control and link sockets use, and the Rayfish client.
//! Slice X-W0. High review (control boundary).
//!
//! Unix: Unix-domain sockets ([`tokio::net::UnixListener`]/`UnixStream`).
//!
//! Windows has none of these transports yet: the control pipe comes with
//! X-W1, the Rayfish pipe client with X-W2, nest-link over loopback TCP with
//! X-W3 (plan-xplat §2.3). Until then [`Listener`] and [`Stream`] are
//! placeholders with no constructor: no value of them is ever made, so the
//! shared accept and serve code compiles unchanged and never runs, and every
//! way in (binding, connecting) returns
//! [`NestError::Unsupported`](crate::error::NestError::Unsupported). Their
//! methods mirror the tokio ones the shared code calls and only fail.

#[cfg(windows)]
pub use self::unsupported::{Listener, Stream};
#[cfg(unix)]
pub use tokio::net::{UnixListener as Listener, UnixStream as Stream};

#[cfg(windows)]
pub(crate) use self::unsupported::RAYFISH_NOT_YET;

/// [`NestError::Unsupported`](crate::error::NestError::Unsupported) text for
/// the engine's own sockets (used on every OS: `Engine::start` checks with
/// `cfg!`).
pub(crate) const ENGINE_NOT_YET: &str = "the Nestwork engine (`nestwork daemon` and the commands \
     that talk to it) is not yet on Windows";

#[cfg(windows)]
mod unsupported {
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

    use super::ENGINE_NOT_YET;

    /// [`NestError::Unsupported`](crate::error::NestError::Unsupported) text
    /// for the Rayfish client.
    pub(crate) const RAYFISH_NOT_YET: &str =
        "talking to Rayfish (status, peers, networks, invites) is not yet on Windows";

    fn not_yet() -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, ENGINE_NOT_YET)
    }

    /// A listener nothing can make (module docs).
    #[derive(Debug)]
    pub struct Listener {
        _none: (),
    }

    /// A connection nothing can make (module docs).
    #[derive(Debug)]
    pub struct Stream {
        _none: (),
    }

    impl Listener {
        pub async fn accept(&self) -> io::Result<(Stream, ())> {
            Err(not_yet())
        }
    }

    impl Stream {
        pub fn try_write(&self, _buf: &[u8]) -> io::Result<usize> {
            Err(not_yet())
        }

        pub fn try_read(&self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(not_yet())
        }

        pub async fn readable(&self) -> io::Result<()> {
            Err(not_yet())
        }
    }

    impl AsyncRead for Stream {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(Err(not_yet()))
        }
    }

    impl AsyncWrite for Stream {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Err(not_yet()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Err(not_yet()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Err(not_yet()))
        }
    }
}
