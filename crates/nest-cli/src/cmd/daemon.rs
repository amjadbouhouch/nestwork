//! `nestwork daemon`. Slice S6.

use std::process::ExitCode;

/// Run the Nestwork engine in the foreground
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("daemon")
}
