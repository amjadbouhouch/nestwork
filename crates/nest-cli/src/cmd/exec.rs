//! `nestwork exec`. Slice S7.

use std::process::ExitCode;

/// Run a command on a peer and return its exit code
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("exec")
}
