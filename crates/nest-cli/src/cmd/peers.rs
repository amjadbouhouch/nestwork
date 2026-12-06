//! `nestwork peers`. Slice S1.

use std::process::ExitCode;

/// List machines on your networks with online state
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("peers")
}
