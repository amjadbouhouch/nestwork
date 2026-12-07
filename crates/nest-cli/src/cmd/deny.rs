//! `nestwork deny`. Slice S6.

use std::process::ExitCode;

use super::engine::ApprovalsBackend;
use super::pending::claimed;

/// Refuse a pending engine (it stays refused until you approve it)
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Fingerprint of the engine: nest:XXXX-XXXX-…, or a unique prefix of at least 8 characters
    fingerprint: String,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let backend = ApprovalsBackend::from_env()?;
    let e = backend.deny(&args.fingerprint).await?;
    println!(
        "Denied {} (claimed name {}).",
        e.fingerprint,
        claimed(&e.name)
    );
    Ok(ExitCode::SUCCESS)
}
