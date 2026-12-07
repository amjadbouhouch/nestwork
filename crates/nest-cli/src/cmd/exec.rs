//! `nestwork exec`. Slice S7.
//!
//! Also holds the parts `shell` shares: local stop signals and turning a
//! session [`Outcome`] into a message and exit code.

use std::ffi::OsString;
use std::process::ExitCode;
use std::time::Duration;

use nest_core::NestError;
use nest_core::term::{self, Controls, LocalSignal, Outcome, SessionIo};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

use super::remote;

/// Run a command on a peer and return its exit code
///
/// Everything after PEER (or after `--`) is the command and its arguments.
/// Each argument reaches the remote program exactly as typed: nestwork
/// quotes it for the remote shell, so `$x`, `*`, `;` and quotes are not
/// interpreted there. For a pipeline, run a shell yourself:
/// `nestwork exec desktop -- sh -c 'ls | wc -l'`.
///
/// No terminal (PTY) is allocated; stdout and stderr stay separate; stdin is
/// forwarded and its end is passed on.
///
/// Exit status: the remote command's; 128+n if it was killed by signal n
/// (the signal is named on stderr); 255 if the connection was lost. Errors
/// before the command starts use nestwork's codes (1, 2 usage, 3 Rayfish
/// not running).
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Machine name, short id, endpoint id or mesh IPv6
    pub peer: String,
    /// Login user on the peer (default: per-peer config, else your user name)
    #[arg(short, long)]
    pub user: Option<String>,
    /// Stop the command and fail after this many seconds (default: no limit)
    #[arg(long, value_name = "SECS",
          value_parser = clap::value_parser!(u64).range(1..=7 * 24 * 3600))]
    pub timeout: Option<u64>,
    /// The command and its arguments
    #[arg(
        required = true,
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "COMMAND"
    )]
    pub command: Vec<OsString>,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let argv = utf8_argv(args.command)?;
    term::quote_command(&argv)?;
    let (_machine, peer) = remote::resolve_peer(&args.peer).await?;
    let session = remote::connect(&peer, args.user.as_deref()).await?;
    let controls = Controls {
        resize: None,
        stop: Some(stop_signals()?),
        deadline: args.timeout.map(Duration::from_secs),
    };
    let io = SessionIo {
        stdin: term::detached_stdin()?,
        stdout: tokio::io::stdout(),
        stderr: tokio::io::stderr(),
    };
    let result = term::exec(&session, &argv, io, controls).await;
    finish(session, result).await
}

/// The command line as UTF-8: Rayfish reads the exec string as UTF-8
/// (rf:src/ssh.rs:1292, lossy), so other bytes would arrive changed.
fn utf8_argv(command: Vec<OsString>) -> Result<Vec<String>, NestError> {
    command
        .into_iter()
        .map(|a| {
            a.into_string().map_err(|bad| {
                NestError::Usage(format!(
                    "command argument {:?} is not valid UTF-8",
                    bad.to_string_lossy()
                ))
            })
        })
        .collect()
}

/// SIGTERM, SIGHUP and SIGINT end the session (the channel is closed and the
/// peer hangs up the remote process) instead of killing nestwork mid-way.
pub(super) fn stop_signals() -> std::io::Result<mpsc::Receiver<LocalSignal>> {
    let mut term_sig = signal(SignalKind::terminate())?;
    let mut hup = signal(SignalKind::hangup())?;
    let mut int = signal(SignalKind::interrupt())?;
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        let sig = tokio::select! {
            Some(()) = term_sig.recv() => LocalSignal::Term,
            Some(()) = hup.recv() => LocalSignal::Hup,
            Some(()) = int.recv() => LocalSignal::Int,
            else => return,
        };
        let _ = tx.send(sig).await;
    });
    Ok(rx)
}

/// Close the session, report how it ended, and pick the exit code. The
/// terminal must already be restored. Messages name the peer by its
/// sanitized label only.
pub(super) async fn finish(
    session: nest_core::ssh::SshSession,
    result: nest_core::Result<Outcome>,
) -> anyhow::Result<ExitCode> {
    let label = session.peer().label();
    if !matches!(result, Ok(Outcome::ConnectionLost)) {
        let _ = session.close().await;
    }
    let outcome = result?;
    if let Some(msg) = outcome.message(&label) {
        eprintln!("nestwork: {msg}");
    }
    Ok(ExitCode::from(outcome.exit_code()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(flatten)]
        args: Args,
    }

    fn parse(v: &[&str]) -> Result<Args, clap::Error> {
        Cli::try_parse_from(std::iter::once("exec").chain(v.iter().copied())).map(|c| c.args)
    }

    #[test]
    fn command_after_peer_keeps_its_flags() {
        let a = parse(&["--user", "bob", "desk", "ls", "-la", "--user", "x"]).unwrap();
        assert_eq!(a.peer, "desk");
        assert_eq!(a.user.as_deref(), Some("bob"));
        assert_eq!(a.command, ["ls", "-la", "--user", "x"]);
        let a = parse(&["desk", "--", "echo", "--", "-n"]).unwrap();
        assert_eq!(a.command, ["echo", "--", "-n"]);
        let a = parse(&["desk", "-u", "bob", "--timeout", "5", "--", "true"]).unwrap();
        assert_eq!((a.user.as_deref(), a.timeout), (Some("bob"), Some(5)));
    }

    #[test]
    fn no_command_is_a_usage_error() {
        for v in [&["desk"][..], &["desk", "--"][..]] {
            let e = parse(v).unwrap_err();
            assert_eq!(e.exit_code(), 2, "{v:?}: {e}");
        }
    }

    #[test]
    fn non_utf8_argument_is_a_usage_error() {
        use std::os::unix::ffi::OsStringExt;
        let e = utf8_argv(vec![OsString::from_vec(vec![b'a', 0xff])]).unwrap_err();
        assert!(matches!(e, NestError::Usage(_)), "{e}");
    }
}
