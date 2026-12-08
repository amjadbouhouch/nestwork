//! The local stream the control and link sockets use. Slices X-W0, X-W1.
//! High review (control boundary).
//!
//! Unix: Unix-domain sockets ([`tokio::net::UnixListener`]/`UnixStream`).
//!
//! Windows: the engine's control endpoint is a named pipe ([`pipe`], X-W1:
//! per-user DACL, first-instance flag, random name and the engine pid in
//! `run/control.pipe`). [`Listener`] and [`Stream`] are its server and
//! connection, with the methods the shared accept and serve code calls.
//! nest-link over loopback TCP comes with X-W3 (plan-xplat §2.3); until then
//! binding a link socket returns
//! [`NestError::Unsupported`](crate::error::NestError::Unsupported). The
//! Rayfish client has its own pipe (`ray::client`, X-W2).

#[cfg(windows)]
pub use self::pipe::{Listener, Stream};
#[cfg(unix)]
pub use tokio::net::{UnixListener as Listener, UnixStream as Stream};

#[cfg(windows)]
pub mod pipe;

/// [`NestError::Unsupported`](crate::error::NestError::Unsupported) text for
/// nest-link on Windows: the engine runs without its link socket (X-W3).
#[cfg(windows)]
pub(crate) const LINK_NOT_YET: &str =
    "nest-link (clipboard and services with other machines) is not yet on Windows";
