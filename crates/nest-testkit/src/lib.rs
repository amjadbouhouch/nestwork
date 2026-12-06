//! Test-only helpers for Nestwork. Never a dependency of shipped code.
//!
//! The module list is fixed by slice S0; each slice fills its own file:
//! `fake_ray` (S1), `ssh_server` (S3), `two_engines` (S5/S6), `homes` (shared).

pub mod fake_ray;
pub mod homes;
pub mod ssh_server;
pub mod two_engines;
