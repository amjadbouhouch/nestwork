//! Rayfish daemon client over `ray-proto`: one connection per request, always with a timeout.
//! Never call `set_socket_path` (process-global); `ray_proto::ipc::connect` only on Windows,
//! where it is the one way to Rayfish's pipe (see [`client`]).
//!
//! - [`client`]: socket path, [`RayClient`] (`status`, `overview`, `ping`, raw `request`).
//! - [`model`]: [`Machine`]/[`Overview`] built from `Status`, dedupe by endpoint id,
//!   online/unknown/offline, name lookup.
//! - `mutate`: invites, join, grants (slice S2).
//! - [`transfer`]: send files to a machine, list, accept and reject the files
//!   sent to this one, through Rayfish's own file sharing (slice F-1).
//! - [`receive`]: accept files on their own into Downloads unless "Require
//!   approval" is on, and mark received files as downloaded (slice F-2).

pub mod client;
pub mod model;
pub mod mutate;
pub mod receive;
pub mod transfer;

pub use client::RayClient;
pub use model::{Conn, Machine, MachineNetwork, NetworkInfo, Online, Overview, PingReport};
