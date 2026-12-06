//! `nestwork shell`. Slice S7.

use std::process::ExitCode;

/// Open an interactive shell on a peer
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("shell")
}
