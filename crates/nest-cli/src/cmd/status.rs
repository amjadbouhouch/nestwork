//! `nestwork status`. Slice S1.

use std::process::ExitCode;

/// Show this machine, its Rayfish networks and peer counts
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("status")
}
