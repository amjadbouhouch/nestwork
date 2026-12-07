//! `nestwork revoke`. Slice S6.

use std::process::ExitCode;

use super::engine::{ApprovalsBackend, clean};

/// Withdraw an approval; that engine is refused from now on
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Fingerprint of the engine: nest:XXXX-XXXX-…, or a unique prefix of at least 8 characters
    fingerprint: String,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let backend = ApprovalsBackend::from_env()?;
    let e = backend.revoke(&args.fingerprint).await?;
    println!(
        "Revoked {} ({:?}). Its open connections end at their next request.",
        e.fingerprint,
        clean(&e.name)
    );
    Ok(ExitCode::SUCCESS)
}
