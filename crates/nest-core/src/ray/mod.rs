//! Rayfish daemon client over `ray-proto`: one connection per request, always with a timeout.
//! Never call `set_socket_path` (process-global); `ray_proto::ipc::connect` only on Windows,
//! where it is the one way to Rayfish's pipe (see [`client`]).
//!
//! - [`client`]: socket path, [`RayClient`] (`status`, `overview`, `ping`, raw `request`).
//! - [`model`]: [`Machine`]/[`Overview`] built from `Status`, dedupe by endpoint id,
//!   online/unknown/offline, name lookup.
//! - `mutate`: invites, join, grants (slice S2).

pub mod client;
pub mod model;
pub mod mutate;

pub use client::RayClient;
pub use model::{Conn, Machine, MachineNetwork, NetworkInfo, Online, Overview, PingReport};
