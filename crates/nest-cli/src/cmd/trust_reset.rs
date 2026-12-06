//! `nestwork trust-reset`. Slice S3.

use std::process::ExitCode;

/// Forget the pinned SSH host key of a peer
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("trust-reset")
}
