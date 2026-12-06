//! `nestwork join`. Slice S2.

use std::process::ExitCode;

/// Join a network with an invite code
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("join")
}
