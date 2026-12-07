//! `nestwork shell`. Slice S7. High review: raw terminal mode and escape handling.
//!
//! The terminal is restored on every way out: the raw-mode scope ends before
//! `term::open_shell` returns (normal exit, error, peer drop, `~.`, and
//! SIGTERM / SIGHUP / SIGINT / SIGQUIT / SIGTSTP, which end the session
//! instead of killing or stopping us), the `RawMode` guard restores on drop,
//! a second signal restores and exits at once, and a panic hook restores on a
//! panic in any thread. Only SIGKILL and SIGSTOP can leave it raw (`reset`
//! fixes that). With a terminal, SIGTSTP from another process ends the
//! session (restore, exit 128+n) rather than suspending it with the terminal
//! raw; Ctrl-Z itself is sent to the peer. Without a terminal (no raw mode)
//! SIGTSTP keeps its default and stops nestwork like any other program.

use std::io::IsTerminal;
use std::process::ExitCode;

use nest_core::term::{self, Controls, LocalSignal, RawMode, SessionIo, TermSize, Terminal};
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};
#[cfg(unix)]
use tokio::sync::mpsc;

use super::{remote, session};

/// Open an interactive shell on a peer
///
/// Starts your login shell on PEER over Rayfish mesh SSH. When stdin is a
/// terminal, the peer gets a terminal (PTY) with your TERM and window size,
/// and resizes follow. Type `~.` at the start of a line to disconnect (`~~`
/// sends one `~`). When stdin is not a terminal, the shell runs without a
/// PTY and reads commands from stdin.
///
/// Exit status: the shell's; 128+n if it was killed by signal n or a local
/// signal n ended the session; 255 if the connection was lost or closed with
/// `~.`, and for any nestwork failure after the arguments were read (Rayfish
/// not running, unknown peer, connect, login refused); 2 for bad arguments.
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

/// Local signals that end a shell session (raw mode turns Ctrl-C, Ctrl-\ and
/// Ctrl-Z into bytes for the peer; these come from other processes).
const STOP: &[LocalSignal] = &[
    LocalSignal::Term,
    LocalSignal::Hup,
    LocalSignal::Int,
    LocalSignal::Quit,
];

/// [`STOP`], plus SIGTSTP with a terminal: suspending with the terminal in raw
/// mode would leave it unusable, so it ends the session instead.
fn stop_signals_for(interactive: bool) -> Vec<LocalSignal> {
    let mut which = STOP.to_vec();
    if interactive {
        which.push(LocalSignal::Tstp);
    }
    which
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    session::run(async {
        let (_machine, peer) = remote::resolve_peer(&args.peer).await?;
        let ssh = remote::connect(&peer, args.user.as_deref()).await?;
        let interactive = std::io::stdin().is_terminal();
        let pty = interactive.then(|| {
            let term_env = std::env::var("TERM").ok();
            term::pty_spec(term_env.as_deref(), terminal_size())
        });
        if !interactive {
            session::say(&format!(
                "stdin is not a terminal; starting the shell on {:?} without a PTY",
                peer.label()
            ));
        }
        let raw = interactive.then(|| RawMode::new(Crossterm));
        if let Some(raw) = &raw {
            term::install_panic_hook(raw.restorer());
        }
        // Windows: no SIGWINCH; resizes come with X-W4 (crossterm events).
        #[cfg(unix)]
        let resize = if interactive {
            Some(resize_events()?)
        } else {
            None
        };
        #[cfg(windows)]
        let resize = None;
        let controls = Controls {
            resize,
            stop: Some(session::stop_signals(
                &stop_signals_for(interactive),
                raw.as_ref().map(RawMode::restorer),
            )?),
            deadline: None,
        };
        let io = SessionIo {
            stdin: term::detached_stdin()?,
            stdout: tokio::io::stdout(),
            stderr: tokio::io::stderr(),
        };
        let result = term::open_shell(&ssh, pty.as_ref(), raw.as_ref(), io, controls).await;
        // Already restored by open_shell; dropping makes sure before any message.
        drop(raw);
        session::finish(ssh, result).await
    })
    .await
}

/// SIGWINCH → the new terminal size.
#[cfg(unix)]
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
    fn tstp_is_caught_only_with_a_terminal() {
        assert!(stop_signals_for(true).contains(&LocalSignal::Tstp));
        assert!(!stop_signals_for(false).contains(&LocalSignal::Tstp));
        assert!(stop_signals_for(false).contains(&LocalSignal::Quit));
    }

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
