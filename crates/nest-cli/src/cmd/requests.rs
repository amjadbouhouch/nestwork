//! `nestwork requests`. Slice S2.

use std::process::ExitCode;

/// List, accept or deny join requests
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("requests")
}
