//! `nestwork ping`. Slice S1.

use std::process::ExitCode;

/// Check whether a peer answers right now
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("ping")
}
