//! `nestwork invite`. Slice S2.

use std::process::ExitCode;

/// Create, list or revoke invite codes
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("invite")
}
