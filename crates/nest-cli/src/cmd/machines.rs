//! `nestwork machines`. Slice S6.

use std::process::ExitCode;

/// List approved engines
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("machines")
}
