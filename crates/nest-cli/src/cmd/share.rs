//! `nestwork share`. Slice S9.

use std::process::ExitCode;

/// Open a local port to your networks (firewall allow rule)
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("share")
}
