//! `nestwork services`. Slice S9.

use std::process::ExitCode;

/// List listening services on this machine or a peer
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("services")
}
