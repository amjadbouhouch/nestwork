//! `nestwork clip`. Slice S8.

use std::process::ExitCode;

/// Push or pull clipboard text, or turn automatic sync on or off
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("clip")
}
