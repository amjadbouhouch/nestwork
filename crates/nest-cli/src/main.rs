//! `nestwork`: command-line front-end over `nest-core`.
//!
//! Startup does no file writes and no network calls: clap parses first
//! (`--help`/`--version` exit there), then the chosen command runs.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod cmd;

/// Private mesh network for your machines, on top of Rayfish.
#[derive(Debug, Parser)]
#[command(name = "nestwork", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// The command list, fixed by slice S0 except by a decision recorded in the
/// CHANGELOG (`open`/`close`: orchestrator decision, L2; `send`/`files`:
/// orchestrator decision, F-1; `rename`: orchestrator decision, R-1;
/// `coordinator`: orchestrator decision, C-1). Help
/// text and arguments live in each `cmd/<name>.rs`, so slices never edit
/// this enum.
#[derive(Debug, Subcommand)]
enum Command {
    // Network (Rayfish)
    Status(cmd::status::Args),
    Peers(cmd::peers::Args),
    Ping(cmd::ping::Args),
    Invite(cmd::invite::Args),
    Join(cmd::join::Args),
    Requests(cmd::requests::Args),
    SshAccess(cmd::ssh_access::Args),
    Rename(cmd::rename::Args),
    Coordinator(cmd::coordinator::Args),
    // Send files (Rayfish file sharing)
    Send(cmd::send::Args),
    Files(cmd::files::Args),
    // Files and terminal (mesh SSH)
    Ls(cmd::ls::Args),
    Cat(cmd::cat::Args),
    Shell(cmd::shell::Args),
    Exec(cmd::exec::Args),
    TrustReset(cmd::trust_reset::Args),
    // Clipboard
    Clip(cmd::clip::Args),
    // Services and ports
    Services(cmd::services::Args),
    Share(cmd::share::Args),
    Unshare(cmd::unshare::Args),
    Open(cmd::open::Args),
    Close(cmd::close::Args),
    Forward(cmd::forward::Args),
    // Engine and approvals
    Daemon(cmd::daemon::Args),
    Engine(cmd::engine::Args),
    Pending(cmd::pending::Args),
    Approve(cmd::approve::Args),
    Deny(cmd::deny::Args),
    Revoke(cmd::revoke::Args),
    Machines(cmd::machines::Args),
}

async fn dispatch(command: Command) -> anyhow::Result<ExitCode> {
    match command {
        Command::Status(a) => cmd::status::run(a).await,
        Command::Peers(a) => cmd::peers::run(a).await,
        Command::Ping(a) => cmd::ping::run(a).await,
        Command::Invite(a) => cmd::invite::run(a).await,
        Command::Join(a) => cmd::join::run(a).await,
        Command::Requests(a) => cmd::requests::run(a).await,
        Command::SshAccess(a) => cmd::ssh_access::run(a).await,
        Command::Rename(a) => cmd::rename::run(a).await,
        Command::Coordinator(a) => cmd::coordinator::run(a).await,
        Command::Send(a) => cmd::send::run(a).await,
        Command::Files(a) => cmd::files::run(a).await,
        Command::Ls(a) => cmd::ls::run(a).await,
        Command::Cat(a) => cmd::cat::run(a).await,
        Command::Shell(a) => cmd::shell::run(a).await,
        Command::Exec(a) => cmd::exec::run(a).await,
        Command::TrustReset(a) => cmd::trust_reset::run(a).await,
        Command::Clip(a) => cmd::clip::run(a).await,
        Command::Services(a) => cmd::services::run(a).await,
        Command::Share(a) => cmd::share::run(a).await,
        Command::Unshare(a) => cmd::unshare::run(a).await,
        Command::Open(a) => cmd::open::run(a).await,
        Command::Close(a) => cmd::close::run(a).await,
        Command::Forward(a) => cmd::forward::run(a).await,
        Command::Daemon(a) => cmd::daemon::run(a).await,
        Command::Engine(a) => cmd::engine::run(a).await,
        Command::Pending(a) => cmd::pending::run(a).await,
        Command::Approve(a) => cmd::approve::run(a).await,
        Command::Deny(a) => cmd::deny::run(a).await,
        Command::Revoke(a) => cmd::revoke::run(a).await,
        Command::Machines(a) => cmd::machines::run(a).await,
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("nestwork: cannot start async runtime: {e}");
            return ExitCode::from(cmd::exit::FAILURE);
        }
    };
    match runtime.block_on(dispatch(cli.command)) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("nestwork: {err:#}");
            cmd::exit_code(&err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn clap_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
