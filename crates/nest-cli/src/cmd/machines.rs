//! `nestwork machines`. Slice S6.

use std::process::ExitCode;

use nest_core::engine::EngineEntry;

use super::engine::{ApprovalsBackend, clean};
use super::peers::table;
use super::pending::{unix_now, when};

/// List the engines you approved
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    let backend = ApprovalsBackend::from_env()?;
    let entries = backend.machines().await?;
    print!("{}", render(&entries, unix_now()));
    Ok(ExitCode::SUCCESS)
}

/// The `machines` text.
pub fn render(entries: &[EngineEntry], now: u64) -> String {
    if entries.is_empty() {
        return "No approved machines yet. `nestwork pending` lists requests.\n".to_owned();
    }
    let mut rows = vec![
        ["FINGERPRINT", "NAME", "APPROVED"]
            .map(String::from)
            .to_vec(),
    ];
    for e in entries {
        rows.push(vec![
            e.fingerprint.clone(),
            format!("{:?}", clean(&e.name)),
            when(e.approved_at, now),
        ]);
    }
    let mut out = table(&rows);
    out.push_str("\nRevoke one with `nestwork revoke <fingerprint>`.\n");
    out
}
