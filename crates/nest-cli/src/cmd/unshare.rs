//! `nestwork unshare`. Slice S9.

use std::process::ExitCode;

/// Remove a port share
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("unshare")
}
