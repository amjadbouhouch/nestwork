//! `nestwork approve`. Slice S6.

use std::process::ExitCode;

/// Approve a pending engine by fingerprint or name
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("approve")
}
