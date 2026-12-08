//! `nestwork exec`. Slice S7.

use std::ffi::OsString;
use std::process::ExitCode;
use std::time::Duration;

use nest_core::NestError;
use nest_core::term::{self, Controls, LocalSignal, RemoteShell, SessionIo};

use super::{remote, session};

/// Run a command on a peer and return its exit code
///
/// Everything after PEER (or after `--`) is the command and its arguments.
/// Each argument reaches the remote program exactly as typed: nestwork
/// quotes it for the remote login shell (sh, bash, zsh, fish, csh/tcsh), so
/// `$x`, `*`, `;`, `!`, quotes and backslashes are not interpreted there.
/// Arguments with a newline or carriage return are refused (exit 2): not
/// every login shell can take one safely; put multi-line commands in a
/// script on the peer, or join them with `;`. For a pipeline, run a shell
/// yourself:
/// `nestwork exec desktop -- sh -c 'ls | wc -l'`.
///
/// Windows peers run the command with Windows PowerShell, found from the
/// peer's SFTP home folder (`/C:/Users/…`). The first word is run with `&`
/// (a program, script, cmdlet or alias) and every argument is a literal
/// string. Windows PowerShell 5.1 cannot pass some arguments to programs
/// unchanged, so for a Windows peer an empty argument, one with `"`, or one
/// with a space that ends in `\` is refused (exit 255). For a pipeline:
/// `nestwork exec win1 -- powershell -NoProfile -Command 'Get-Process | Select -First 3'`.
/// If SFTP does not answer, the peer is taken for Unix (a note says so).
///
/// No terminal (PTY) is allocated; stdout and stderr stay separate; stdin is
/// forwarded and its end is passed on. Ctrl-C (SIGINT), SIGTERM, SIGHUP and
/// SIGQUIT end the command; a second one exits at once.
///
/// Exit status: the remote command's; 128+n if it was killed by signal n
/// (the signal is named on stderr) or if a local signal n ended it; 255 for
/// any nestwork failure after the arguments were read (Rayfish not running,
/// unknown peer, connect, login refused, --timeout, connection lost); 2 for
/// bad arguments.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Machine name, short id, endpoint id or mesh IPv6
    pub peer: String,
    /// Login user on the peer (default: per-peer config, else your user name)
    #[arg(short, long)]
    pub user: Option<String>,
    /// Stop the command and exit 255 after this many seconds (default: no limit)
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

/// Local signals that end an exec session.
const STOP: &[LocalSignal] = &[
    LocalSignal::Int,
    LocalSignal::Term,
    LocalSignal::Hup,
    LocalSignal::Quit,
];

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    // Bad arguments: usage error, exit 2, nothing sent. These checks hold
    // for every peer; the Windows-only ones need the peer's shell, known
    // after connecting (`term::quote_powershell`, exit 255 like any error there).
    let argv = utf8_argv(args.command)?;
    term::quote_command(&argv)?;
    session::run(async {
        let (_machine, peer) = remote::resolve_peer(&args.peer).await?;
        let ssh = remote::connect(&peer, args.user.as_deref()).await?;
        let shell = match term::detect_shell(&ssh).await {
            Some(shell) => shell,
            None => {
                session::say(&format!(
                    "could not tell whether {:?} runs Windows (no SFTP answer); quoting \
                     the command for a Unix shell",
                    ssh.peer().label()
                ));
                RemoteShell::Posix
            }
        };
        let controls = Controls {
            resize: None,
            stop: Some(session::stop_signals(STOP, None)?),
            deadline: args.timeout.map(Duration::from_secs),
        };
        #[cfg(unix)]
        let io = SessionIo {
            stdin: term::detached_stdin()?,
            stdout: tokio::io::stdout(),
            stderr: tokio::io::stderr(),
        };
        // Windows: a console refuses output that is not UTF-8 (X-W4).
        #[cfg(windows)]
        let io = {
            use super::shell::windows_output;
            use std::io::IsTerminal;
            SessionIo {
                stdin: term::detached_stdin()?,
                stdout: windows_output(tokio::io::stdout(), std::io::stdout().is_terminal()),
                stderr: windows_output(tokio::io::stderr(), std::io::stderr().is_terminal()),
            }
        };
        let result = term::exec(&ssh, shell, &argv, io, controls).await;
        session::finish(ssh, result).await
    })
    .await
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

    #[cfg(unix)]
    #[test]
    fn non_utf8_argument_is_a_usage_error() {
        use std::os::unix::ffi::OsStringExt;
        let e = utf8_argv(vec![OsString::from_vec(vec![b'a', 0xff])]).unwrap_err();
        assert!(matches!(e, NestError::Usage(_)), "{e}");
    }

    /// Windows twin: an unpaired surrogate is the argument that is not UTF-8.
    #[cfg(windows)]
    #[test]
    fn non_utf8_argument_is_a_usage_error() {
        use std::os::windows::ffi::OsStringExt;
        let e = utf8_argv(vec![OsString::from_wide(&[u16::from(b'a'), 0xD800])]).unwrap_err();
        assert!(matches!(e, NestError::Usage(_)), "{e}");
    }
}
