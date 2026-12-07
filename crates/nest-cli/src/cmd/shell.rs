//! `nestwork shell`. Slice S7. High review: raw terminal mode and escape handling.
//!
//! The terminal is restored on every way out: the raw-mode scope ends before
//! `term::open_shell` returns (normal exit, error, peer drop, `~.`, SIGTERM /
//! SIGHUP / SIGINT, which end the session instead of killing us), the
//! `RawMode` guard restores on drop, and a panic hook restores on a panic in
//! any thread. Only SIGKILL can leave it raw (`reset` fixes that).

use std::io::IsTerminal;
use std::process::ExitCode;

use nest_core::term::{self, Controls, RawMode, SessionIo, TermSize, Terminal};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

use super::{exec, remote};

/// Open an interactive shell on a peer
///
/// Starts your login shell on PEER over Rayfish mesh SSH. When stdin is a
/// terminal, the peer gets a terminal (PTY) with your TERM and window size,
/// and resizes follow. Type `~.` at the start of a line to disconnect (`~~`
/// sends one `~`). When stdin is not a terminal, the shell runs without a
/// PTY and reads commands from stdin.
///
/// Exit status: the shell's; 128+n if it was killed by signal n; 255 if the
/// connection was lost or closed with `~.`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Machine name, short id, endpoint id or mesh IPv6
    pub peer: String,
    /// Login user on the peer (default: per-peer config, else your user name)
    #[arg(short, long)]
    pub user: Option<String>,
}

/// crossterm raw mode on the controlling terminal.
struct Crossterm;

impl Terminal for Crossterm {
    fn enter_raw(&self) -> std::io::Result<()> {
        crossterm::terminal::enable_raw_mode()
    }

    fn leave_raw(&self) -> std::io::Result<()> {
        crossterm::terminal::disable_raw_mode()
    }
}

fn terminal_size() -> Option<TermSize> {
    crossterm::terminal::size()
        .ok()
        .map(|(cols, rows)| TermSize { cols, rows })
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let (_machine, peer) = remote::resolve_peer(&args.peer).await?;
    let session = remote::connect(&peer, args.user.as_deref()).await?;
    let interactive = std::io::stdin().is_terminal();
    let pty = interactive.then(|| {
        let term_env = std::env::var("TERM").ok();
        term::pty_spec(term_env.as_deref(), terminal_size())
    });
    if !interactive {
        eprintln!(
            "nestwork: stdin is not a terminal; starting the shell on {:?} without a PTY",
            peer.label()
        );
    }
    let raw = interactive.then(|| RawMode::new(Crossterm));
    if let Some(raw) = &raw {
        term::install_panic_hook(raw.restorer());
    }
    let controls = Controls {
        resize: if interactive {
            Some(resize_events()?)
        } else {
            None
        },
        stop: Some(exec::stop_signals()?),
        deadline: None,
    };
    let io = SessionIo {
        stdin: term::detached_stdin()?,
        stdout: tokio::io::stdout(),
        stderr: tokio::io::stderr(),
    };
    let result = term::open_shell(&session, pty.as_ref(), raw.as_ref(), io, controls).await;
    // Already restored by open_shell; dropping makes sure before any message.
    drop(raw);
    exec::finish(session, result).await
}

/// SIGWINCH → the new terminal size.
fn resize_events() -> std::io::Result<mpsc::Receiver<TermSize>> {
    let mut winch = signal(SignalKind::window_change())?;
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        while winch.recv().await.is_some() {
            if let Some(size) = terminal_size()
                && tx.send(size).await.is_err()
            {
                break;
            }
        }
    });
    Ok(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs a real terminal on stdin (run with `cargo test -- --ignored` in a terminal)"]
    fn crossterm_raw_mode_round_trip() {
        let raw = RawMode::new(Crossterm);
        {
            let _scope = raw.enter().unwrap();
            assert!(crossterm::terminal::is_raw_mode_enabled().unwrap());
        }
        assert!(!crossterm::terminal::is_raw_mode_enabled().unwrap());
    }
}
