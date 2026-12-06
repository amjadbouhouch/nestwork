//! `nestwork pending`. Slice S6.

use std::process::ExitCode;

/// List engines waiting for your approval
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("pending")
}
