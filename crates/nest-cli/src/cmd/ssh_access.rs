//! `nestwork ssh-access`. Slice S2.

use std::process::ExitCode;

/// Show or change which peers may open mesh SSH to this machine
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    super::not_implemented("ssh-access")
}
