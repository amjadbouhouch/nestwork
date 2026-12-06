//! `nestwork approve`. Slice S6.
//!
//! An 8-character prefix is only 40 bits, so before acting this shows what
//! the prefix matched: the full fingerprint, the name the other machine
//! *claimed* (a label, never used to decide anything) and when it first
//! asked. Then it asks y/N, unless `--yes`. The approval itself names the
//! full fingerprint, so it applies to exactly the engine shown.

use std::io::{BufRead, Write};
use std::process::ExitCode;

use nest_core::engine::{EngineEntry, EntryState};

use super::engine::{ApprovalsBackend, clean};
use super::pending::{claimed, unix_now, when};

/// Approve a pending engine by fingerprint, so it may use this machine's clipboard and services
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Fingerprint of the engine: nest:XXXX-XXXX-…, or a unique prefix of at least 8 characters
    fingerprint: String,
    /// Name to show for this machine (default: the name it claimed)
    #[arg(long)]
    name: Option<String>,
    /// Approve without asking
    #[arg(long, short = 'y')]
    yes: bool,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let backend = ApprovalsBackend::from_env()?;
    let entry = backend.lookup(&args.fingerprint).await?;
    if entry.state == EntryState::Approved {
        println!(
            "{} ({:?}) is already approved.",
            entry.fingerprint,
            clean(&entry.name)
        );
        return Ok(ExitCode::SUCCESS);
    }
    print!("{}", describe(&entry, unix_now()));
    if !args.yes && !confirm().await? {
        println!("Not approved; nothing changed.");
        return Ok(ExitCode::from(super::exit::FAILURE));
    }
    let done = backend
        .approve(&entry.fingerprint, args.name.as_deref())
        .await?;
    println!("Approved {} as {:?}.", done.fingerprint, clean(&done.name));
    Ok(ExitCode::SUCCESS)
}

/// What the user is about to approve.
pub fn describe(e: &EngineEntry, now: u64) -> String {
    let state = match e.state {
        EntryState::Denied => "denied earlier",
        _ => "asking to connect",
    };
    let mut out = format!("Engine {state}:\n");
    out.push_str(&format!("  fingerprint:  {}\n", e.fingerprint));
    out.push_str(&format!(
        "  claimed name: {} (what that machine says; not verified)\n",
        claimed(&e.name)
    ));
    if e.state == EntryState::Denied {
        out.push_str(&format!("  denied:       {}\n", when(e.denied_at, now)));
    } else {
        out.push_str(&format!("  first seen:   {}\n", when(e.first_seen, now)));
        out.push_str(&format!("  last seen:    {}\n", when(e.last_seen, now)));
    }
    out.push_str("Check that this fingerprint matches `nestwork engine status` on that machine.\n");
    out
}

/// Ask "Approve? [y/N]" and read one line from stdin. EOF or anything but
/// y/yes is "no".
async fn confirm() -> anyhow::Result<bool> {
    print!("Approve this engine? [y/N] ");
    std::io::stdout().flush()?;
    let line = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        let stdin = std::io::stdin();
        let mut lock = stdin.lock();
        // One short line; a huge paste is not an answer.
        let _ = std::io::Read::take(&mut lock, 256).read_line(&mut line);
        line
    })
    .await?;
    let answer = line.trim().to_ascii_lowercase();
    if line.is_empty() {
        println!();
    }
    Ok(answer == "y" || answer == "yes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn description_shows_full_fingerprint_claimed_name_and_first_seen() {
        let e = EngineEntry {
            fingerprint: "nest:AAAA-BBBB-CCCC-DDDD-EEEE".into(),
            state: EntryState::Pending,
            name: "laptop".into(),
            name_is_claimed: true,
            endpoint_id: "ep".into(),
            first_seen: 1_796_643_840,
            last_seen: 1_796_643_840,
            approved_at: 0,
            denied_at: 0,
        };
        let d = describe(&e, 1_796_643_840 + 120);
        assert!(d.contains("nest:AAAA-BBBB-CCCC-DDDD-EEEE"), "{d}");
        assert!(d.contains("claimed name: \"laptop\""), "{d}");
        assert!(d.contains("not verified"), "{d}");
        assert!(
            d.contains("first seen:   2026-12-07 11:44 UTC (2m ago)"),
            "{d}"
        );
    }
}
