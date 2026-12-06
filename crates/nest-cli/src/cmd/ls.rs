//! `nestwork ls`. Slice S4.

use std::process::ExitCode;

/// List a directory on a peer (<peer>:<path>)
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("ls")
}
