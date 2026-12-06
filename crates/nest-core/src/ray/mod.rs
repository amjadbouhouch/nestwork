//! Rayfish daemon client over `ray-proto`: one connection per request, always with a timeout.
//! Never call `ray_proto::ipc::connect` or `set_socket_path` (process-global).

pub mod client;
pub mod model;
pub mod mutate;
