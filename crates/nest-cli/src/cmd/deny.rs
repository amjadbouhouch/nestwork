//! `nestwork deny`. Slice S6.

use std::process::ExitCode;

/// Deny a pending engine
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("deny")
}
