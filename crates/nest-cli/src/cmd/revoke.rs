//! `nestwork revoke`. Slice S6.

use std::process::ExitCode;

/// Revoke an approved engine
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("revoke")
}
