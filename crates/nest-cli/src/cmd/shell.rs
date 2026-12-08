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
//!
//! Windows (X-W4): the console gives key events, not bytes, so input comes
//! from [`console::ConsoleInput`], which encodes each key as xterm sends it
//! ([`keys::encode_key`]); the `~.` escape and the rest of the session see
//! the same bytes as on Unix. Raw mode makes Ctrl-C a key (0x03 to the
//! peer). Ctrl-Break and closing the console window end the session
//! (`session::console_events_for`; logoff and shutdown are not delivered to
//! nestwork, see there); a panic, an error, `~.` and a lost connection
//! restore the console as on Unix. Resizes are read from the window
//! ([`console::watch_sizes`]). Unix keeps reading raw stdin bytes.

use std::io::IsTerminal;
use std::process::ExitCode;

use nest_core::term::{self, Controls, LocalSignal, RawMode, SessionIo, TermSize, Terminal};
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

use super::{remote, session};

#[cfg(any(windows, test))]
pub(crate) mod console;
#[cfg(any(windows, test))]
mod keys;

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

/// [`session::STOP`] (raw mode turns Ctrl-C, Ctrl-\ and Ctrl-Z into bytes
/// for the peer, so these come from other processes), plus SIGTSTP with a
/// terminal: suspending with the terminal in raw mode would leave it
/// unusable, so it ends the session instead.
fn stop_signals_for(interactive: bool) -> Vec<LocalSignal> {
    let mut which = session::STOP.to_vec();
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
        #[cfg(unix)]
        let pty = interactive.then(|| {
            let term_env = std::env::var("TERM").ok();
            term::pty_spec(term_env.as_deref(), terminal_size())
        });
        // Windows: the size is kept for the resize watcher's start.
        #[cfg(windows)]
        let size = interactive.then(terminal_size).flatten();
        #[cfg(windows)]
        let pty = interactive.then(|| {
            let term_env = windows_term(
                std::env::var("TERM").ok(),
                crossterm::ansi_support::supports_ansi(),
                peer.label(),
            );
            term::pty_spec(term_env.as_deref(), size)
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
        #[cfg(unix)]
        let resize = if interactive {
            Some(resize_events()?)
        } else {
            None
        };
        #[cfg(windows)]
        let (io, resize) = windows_io(interactive, size)?;
        let controls = Controls {
            resize,
            stop: Some(session::stop_signals(
                &stop_signals_for(interactive),
                raw.as_ref().map(RawMode::restorer),
            )?),
            deadline: None,
        };
        #[cfg(unix)]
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

/// `TERM` on Windows, where consoles set none (an explicit `TERM` wins).
#[cfg(any(windows, test))]
const WINDOWS_TERM: &str = "xterm-256color";

/// The `TERM` for the peer's PTY on Windows: `$TERM` if set; else, with VT
/// output (Windows Terminal, the console of Windows 10 and later),
/// [`WINDOWS_TERM`], which is what they emulate and what [`keys`] encodes;
/// else none, so the peer gets `dumb` and its programs send plain text an
/// old console can show (`vt_output` false: VT processing could not be
/// switched on, e.g. Windows before 10 or the "legacy console" option).
#[cfg(any(windows, test))]
fn windows_term(
    env: Option<String>,
    vt_output: bool,
    peer: impl std::fmt::Debug,
) -> Option<String> {
    if let Some(t) = env.filter(|t| !t.is_empty()) {
        return Some(t);
    }
    if vt_output {
        return Some(WINDOWS_TERM.to_owned());
    }
    session::say(&format!(
        "this console cannot show colors or cursor movement; the shell on {peer:?} \
         gets TERM=dumb (Windows Terminal shows everything)"
    ));
    None
}

/// Windows session ends and resizes. With a console: input from console
/// key events ([`console::ConsoleInput`]), resizes from
/// [`console::watch_sizes`], output through [`console::ConsoleOut`], which
/// follows the peer's cursor-key mode. Without (stdin redirected): what
/// `exec` uses ([`session::windows_io`]).
#[cfg(windows)]
fn windows_io(
    interactive: bool,
    size: Option<TermSize>,
) -> std::io::Result<(session::WindowsIo, Option<mpsc::Receiver<TermSize>>)> {
    if !interactive {
        return Ok((session::windows_io()?, None));
    }
    let cursor = console::CursorMode::default();
    let stdout: session::Output = if std::io::stdout().is_terminal() {
        Box::new(console::ConsoleOut::tracking(
            tokio::io::stdout(),
            cursor.clone(),
        ))
    } else {
        Box::new(tokio::io::stdout())
    };
    let (nudge, nudges) = console::resize_nudges();
    let stdin = console::ConsoleInput::new(console::console_events()?, cursor, nudge);
    let resize = console::watch_sizes(size, terminal_size, nudges, console::RESIZE_POLL)?;
    let io = SessionIo {
        stdin: Box::new(stdin) as session::Input,
        stdout,
        stderr: session::console_safe(tokio::io::stderr(), std::io::stderr().is_terminal()),
    };
    Ok((io, Some(resize)))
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
    fn windows_term_is_xterm_with_vt_output_and_dumb_without() {
        assert_eq!(
            windows_term(None, true, "desk").as_deref(),
            Some(WINDOWS_TERM)
        );
        // No VT output (old console): no TERM, so the PTY gets `dumb`.
        let none = windows_term(None, false, "desk");
        assert_eq!(none, None);
        assert_eq!(
            term::pty_spec(none.as_deref(), None).term,
            term::FALLBACK_TERM
        );
        // An explicit TERM wins either way.
        for vt in [true, false] {
            let t = windows_term(Some("screen-256color".into()), vt, "desk");
            assert_eq!(t.as_deref(), Some("screen-256color"));
        }
        assert_eq!(
            windows_term(Some(String::new()), true, "desk").as_deref(),
            Some(WINDOWS_TERM)
        );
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
