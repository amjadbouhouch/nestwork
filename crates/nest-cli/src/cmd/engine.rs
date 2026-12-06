//! `nestwork engine`. Slice S6.

use std::process::ExitCode;

/// Show the state of the running engine
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("engine")
}
