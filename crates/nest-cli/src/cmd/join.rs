//! `nestwork join [CODE]`. Slice S2.
//!
//! The code is checked locally before anything is sent; it never appears in
//! output, errors or logs.

use std::io::{BufRead, IsTerminal, Read, Write};
use std::process::ExitCode;

use anyhow::Context;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{InviteCode, JoinOptions, JoinOutcome, RayAdmin};

/// Join a network with an invite code
///
/// Leave out CODE to paste it on standard input instead: that keeps it out of
/// your shell history and out of `ps`. Needs operator rights on the Rayfish
/// daemon (`sudo ray set-operator $USER` once per machine).
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Invite code from `nestwork invite create` (or `ray invite`)
    pub code: Option<String>,
    /// Local name for the network on this machine
    #[arg(long)]
    pub name: Option<String>,
    /// Hostname to ask for on the network
    #[arg(long)]
    pub hostname: Option<String>,
}

/// Longest line read from standard input.
const MAX_STDIN_BYTES: u64 = 1024;

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let raw = match args.code {
        Some(code) => code,
        None => tokio::task::spawn_blocking(read_code)
            .await
            .context("reading the invite code")??,
    };
    let code = InviteCode::parse(&raw)?;
    drop(raw);
    let admin = RayAdmin::from_env();
    let outcome = admin
        .join(
            &code,
            JoinOptions {
                name: args.name,
                hostname: args.hostname,
            },
        )
        .await?;
    print!("{}", render(&outcome));
    Ok(ExitCode::SUCCESS)
}

/// One line from standard input, bounded; prompts on a terminal.
fn read_code() -> anyhow::Result<String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprint!("Paste the invite code: ");
        let _ = std::io::stderr().flush();
    }
    let mut line = String::new();
    stdin
        .lock()
        .take(MAX_STDIN_BYTES)
        .read_line(&mut line)
        .context("reading the invite code from standard input")?;
    Ok(line)
}

pub fn render(outcome: &JoinOutcome) -> String {
    match outcome {
        JoinOutcome::Joined { network, my_ipv6 } => format!(
            "Joined {:?}. This machine's mesh address there is {my_ipv6}.\n\
             Run `nestwork peers` to see the other machines.\n",
            clean_name(network)
        ),
        JoinOutcome::Queued { message } => format!(
            "Join requested: {message}\n\
             A coordinator of the network must accept it (`nestwork requests list` there).\n"
        ),
    }
}
