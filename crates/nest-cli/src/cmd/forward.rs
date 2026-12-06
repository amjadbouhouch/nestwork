//! `nestwork forward`. Slice S9.

use std::process::ExitCode;

/// Forward a peer's port to 127.0.0.1 on this machine
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("forward")
}
