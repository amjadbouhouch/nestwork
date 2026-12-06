//! `nestwork cat`. Slice S4.

use std::process::ExitCode;

/// Print a file from a peer (<peer>:<path>)
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("cat")
}
