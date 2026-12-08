//! `nestwork join`: the invite code comes from standard input only. Slice S2.
//!
//! The code is checked locally before anything is sent; it never appears in
//! output, errors or logs.
//!
//! Once joined, the network is opened to its machines (slice L2,
//! plan-lan-access §2.3): `RayAdmin::open_network`, as `nestwork open`
//! does, with the same texts. A join that worked but could not open prints
//! "Joined …", the reason and the command to retry, and exits 1. A queued
//! join has no network name yet: nothing is opened, the output says how.

use std::io::{BufRead, IsTerminal, Read, Write};
use std::process::ExitCode;

use anyhow::Context;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{InviteCode, JoinOptions, JoinOutcome, OpenOutcome, RayAdmin};

use super::open::{blocked_text, render_open};

/// Join a network with an invite code
///
/// The code is read from standard input (paste it when asked, or pipe it in),
/// never from the command line: there every local user could see it in `ps`,
/// and it would stay in your shell history.
///
/// Then the network is opened to its machines: they can reach every service
/// on this machine that listens on the network, as on a home Wi-Fi
/// (`nestwork close` undoes it). Services that listen only on 127.0.0.1
/// (localhost) stay private. Needs operator rights on the Rayfish daemon
/// (`sudo ray set-operator $USER` once per machine).
#[derive(Debug, clap::Args)]
pub struct Args {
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
    let raw = tokio::task::spawn_blocking(read_code)
        .await
        .context("reading the invite code")??;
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
    let JoinOutcome::Joined { network, .. } = &outcome else {
        return Ok(ExitCode::SUCCESS);
    };
    let opened = admin.open_network(network, false).await;
    let (stdout, error) = render_open_after_join(network, &opened);
    print!("{stdout}");
    match error {
        None => Ok(ExitCode::SUCCESS),
        // Joined, not opened: a half-done command never exits 0.
        Some(e) => {
            eprintln!("nestwork: {e}");
            Ok(ExitCode::from(super::exit::FAILURE))
        }
    }
}

/// The open that follows a join: text for standard output, and the error
/// (exit 1) when the network was joined but not opened, with the command to
/// retry. The network name is a quoted label, never inside the command.
pub fn render_open_after_join(
    network: &str,
    opened: &nest_core::Result<OpenOutcome>,
) -> (String, Option<String>) {
    let net = clean_name(network);
    match opened {
        Ok(OpenOutcome::BlockedByDeny(rules)) => (
            String::new(),
            Some(format!(
                "joined {net:?}, but did not open it to its machines. {}",
                blocked_text(network, rules)
            )),
        ),
        Ok(outcome) => (format!("\n{}", render_open(network, outcome)), None),
        Err(e) => (
            String::new(),
            Some(format!(
                "joined {net:?}, but could not open it to its machines: {e}\n\
                 Try again with `nestwork open <network>` (network {net:?})."
            )),
        ),
    }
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
             A coordinator of the network must accept it (`nestwork requests list` there).\n\
             Then, to let the machines on it reach every service here, run \
             `nestwork open <network>` (`nestwork status` shows its name).\n"
        ),
    }
}
