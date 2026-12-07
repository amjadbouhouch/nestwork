//! Remote shell with PTY and exec over mesh SSH. Slice S7. High review.
//!
//! A remote shell is full control of a machine. Two rules shape this module:
//! the user's own terminal is never left in raw mode ([`RawMode`]), and
//! nothing the peer sends lands in our own messages unescaped
//! ([`Outcome::message`] uses the sanitized peer label and signal name only).
//! Session bytes themselves pass through unchanged, `0x00` and invalid UTF-8
//! included.
//!
//! - [`open_shell`]: login shell on the peer; the **remote** allocates the PTY
//!   (`pty-req` with `TERM` and the size); the caller supplies raw mode.
//! - [`exec`]: one command, no PTY; each argv element is quoted for the remote
//!   login shell ([`quote_command`]), so nothing is expanded there.
//! - Input, output and resizes each run in their own task. The session loop
//!   only routes: a stalled peer (no window) or a stalled local stdout never
//!   stops `~.`, a stop signal or the deadline from being seen. The session
//!   end never waits on stdin (see [`detached_stdin`]).
//! - `~.` at the start of a line disconnects (PTY sessions only, like OpenSSH;
//!   [`EscapeParser`]). The parser sees every byte read, even while earlier
//!   input still waits for the peer to accept it.
//!
//! Deadlines: channel opens and `pty-req`/`shell`/`exec` answers are bounded
//! by the session's op timeout (S3). Each `window-change` we send is bounded
//! by it too. After the exit status arrives, the channel must close within
//! the op timeout. The command itself may run as long as it likes unless the
//! caller sets [`Controls::deadline`]; a dead connection is caught by the
//! session keepalive.

use std::future::Future;
use std::io::{self, Read};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use russh::client::Msg;
use russh::{Channel, ChannelMsg, ChannelWriteHalf};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::error::{NestError, Result};
use crate::ssh::{PtySpec, SshSession};

/// Exit code when the connection was lost or closed with `~.` (as OpenSSH).
pub const EXIT_CONNECTION: u8 = 255;

/// `TERM` sent when ours is unset or not a plain terminal name.
pub const FALLBACK_TERM: &str = "dumb";

/// Size used when the local terminal size is unknown.
pub const FALLBACK_SIZE: TermSize = TermSize { cols: 80, rows: 24 };

/// Read size for stdin.
const INPUT_CHUNK: usize = 16 * 1024;

/// Typed input held while the peer accepts none (window 0). Past this, with
/// the escape on, further input is read only to watch for `~.` and dropped;
/// without the escape, reading pauses.
const MAX_QUEUED_INPUT: usize = 4 << 20;

/// Output messages queued for the local stdout/stderr writer.
const OUTPUT_QUEUE: usize = 32;

/// On `~.`, how long input typed before it may take to reach the peer before
/// we disconnect anyway (capped by the op timeout). Short: a user types `~.`
/// mostly when the peer is stuck, and then nothing would be accepted.
const ESCAPE_FLUSH: Duration = Duration::from_secs(1);

// ---------------------------------------------------------------------------
// Raw mode guard
// ---------------------------------------------------------------------------

/// The local terminal: switch raw mode on and off. The CLI implements it with
/// crossterm; tests use a fake. Both calls must be safe to repeat.
pub trait Terminal: Send + Sync {
    fn enter_raw(&self) -> io::Result<()>;
    fn leave_raw(&self) -> io::Result<()>;
}

struct RawState {
    term: Box<dyn Terminal>,
    raw: AtomicBool,
}

impl RawState {
    fn restore(&self) {
        if self.raw.swap(false, Ordering::SeqCst) {
            let _ = self.term.leave_raw();
        }
    }
}

/// Owner of the local terminal's raw mode. Raw mode is left when the
/// [`RawScope`] from [`RawMode::enter`] drops, when this drops, from a panic
/// hook ([`install_panic_hook`]), or on [`Restorer::restore`]; leaving twice
/// is a no-op.
pub struct RawMode {
    state: Arc<RawState>,
}

impl RawMode {
    pub fn new(term: impl Terminal + 'static) -> Self {
        Self {
            state: Arc::new(RawState {
                term: Box::new(term),
                raw: AtomicBool::new(false),
            }),
        }
    }

    /// Switch raw mode on until the returned scope drops.
    pub fn enter(&self) -> io::Result<RawScope<'_>> {
        // Flag first: a panic hook racing with this call restores rather than
        // missing a terminal that just went raw.
        self.state.raw.store(true, Ordering::SeqCst);
        if let Err(e) = self.state.term.enter_raw() {
            self.state.restore();
            return Err(e);
        }
        Ok(RawScope(self))
    }

    /// Leave raw mode now (no-op if not raw).
    pub fn restore(&self) {
        self.state.restore();
    }

    pub fn is_raw(&self) -> bool {
        self.state.raw.load(Ordering::SeqCst)
    }

    /// A handle that can leave raw mode from anywhere (panic hook, signal task).
    pub fn restorer(&self) -> Restorer {
        Restorer(self.state.clone())
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        self.state.restore();
    }
}

/// Raw mode is on while this lives.
pub struct RawScope<'a>(&'a RawMode);

impl Drop for RawScope<'_> {
    fn drop(&mut self) {
        self.0.restore();
    }
}

/// Clonable handle to leave raw mode (see [`RawMode::restorer`]).
#[derive(Clone)]
pub struct Restorer(Arc<RawState>);

impl Restorer {
    pub fn restore(&self) {
        self.0.restore();
    }
}

/// Chain a panic hook that leaves raw mode before the panic message prints.
/// A panic on any thread (a tokio task does not unwind the main one) restores
/// the terminal.
pub fn install_panic_hook(restorer: Restorer) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restorer.restore();
        previous(info);
    }));
}

// ---------------------------------------------------------------------------
// `~.` escape
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscState {
    /// Session start, or the last byte was `\r` or `\n`.
    LineStart,
    Mid,
    /// A `~` at line start, held back.
    Tilde,
}

/// OpenSSH-style escape on typed input: `~.` at the start of a line (after
/// Enter, or at session start) disconnects; `~~` sends one `~`; `~` followed
/// by anything else sends both bytes. State carries across reads.
#[derive(Debug, Clone)]
pub struct EscapeParser {
    state: EscState,
}

/// Result of [`EscapeParser::feed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fed {
    /// Bytes to send to the peer (everything before a `~.`).
    pub send: Vec<u8>,
    /// `~.` seen: send `send` (if the peer takes it within a short grace),
    /// then disconnect; ignore the rest of the input.
    pub disconnect: bool,
}

impl Default for EscapeParser {
    fn default() -> Self {
        Self::new()
    }
}

impl EscapeParser {
    pub fn new() -> Self {
        Self {
            state: EscState::LineStart,
        }
    }

    pub fn feed(&mut self, input: &[u8]) -> Fed {
        let mut send = Vec::with_capacity(input.len() + 1);
        for &b in input {
            match self.state {
                EscState::Tilde => match b {
                    b'.' => {
                        self.state = EscState::Mid;
                        return Fed {
                            send,
                            disconnect: true,
                        };
                    }
                    b'~' => {
                        send.push(b'~');
                        self.state = EscState::Mid;
                    }
                    _ => {
                        send.extend_from_slice(&[b'~', b]);
                        self.state = state_after(b);
                    }
                },
                EscState::LineStart if b == b'~' => self.state = EscState::Tilde,
                _ => {
                    send.push(b);
                    self.state = state_after(b);
                }
            }
        }
        Fed {
            send,
            disconnect: false,
        }
    }
}

fn state_after(b: u8) -> EscState {
    if b == b'\r' || b == b'\n' {
        EscState::LineStart
    } else {
        EscState::Mid
    }
}

// ---------------------------------------------------------------------------
// exec quoting
// ---------------------------------------------------------------------------

/// One string for the SSH `exec` request. Rayfish runs it as
/// `<login shell from passwd> -c <string>` (rf:src/ssh/session_env.rs:100-103,
/// rf:src/ssh/login.rs:33), so the quoting must hold in every common login
/// shell, not only POSIX `sh`. Each argument is single-quoted; `'`, `\` and
/// `!` are written *outside* the quotes as `\'`, `\\` and `\!` (close quote,
/// escaped character, reopen):
/// - fish treats `\'` and `\\` as escapes inside single quotes, so a bare `\`
///   there could end the quote early;
/// - csh/tcsh expand `!` history (`!#` is "the line so far") even inside
///   single quotes, which can flip the quoting.
///
/// Outside quotes a backslash makes the next character literal in sh, dash,
/// bash, zsh, mksh, fish, csh and tcsh alike. The remote program gets exactly
/// these arguments, nothing expanded.
///
/// An argument with a newline or carriage return is refused (usage error,
/// before anything is dialed): csh/tcsh run `-c` text line by line and go on
/// after an "Unmatched '" error, so a later line could run as a command, and
/// no quoting keeps a newline inside one argument there.
pub fn quote_command(argv: &[String]) -> Result<String> {
    if argv.is_empty() {
        return Err(NestError::Usage(
            "no command given; put it after `--`, e.g. `nestwork exec <peer> -- uptime`".into(),
        ));
    }
    if argv.iter().any(|a| a.contains('\0')) {
        return Err(NestError::Usage(
            "a command argument contains a NUL byte".into(),
        ));
    }
    if argv.iter().any(|a| a.contains(['\n', '\r'])) {
        return Err(NestError::Usage(
            "a command argument contains a newline or carriage return, which cannot be \
             passed safely to every login shell (csh/tcsh would run the next line as a \
             command); put the commands in a script on the remote machine and run that, \
             or join them with `;`"
                .into(),
        ));
    }
    Ok(argv
        .iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" "))
}

/// `arg` quoted for the remote login shell (see [`quote_command`]). Private:
/// it does not refuse newlines or NUL; only `quote_command` may build a command.
fn quote_arg(arg: &str) -> String {
    let mut q = String::with_capacity(arg.len() + 2);
    q.push('\'');
    for c in arg.chars() {
        if matches!(c, '\'' | '\\' | '!') {
            q.push('\'');
            q.push('\\');
            q.push(c);
            q.push('\'');
        } else {
            q.push(c);
        }
    }
    q.push('\'');
    q
}

// ---------------------------------------------------------------------------
// PTY parameters
// ---------------------------------------------------------------------------

/// Terminal size in character cells. `u16`: Rayfish keeps only 16 bits of
/// the `pty-req` and `window-change` sizes (rf:src/ssh.rs:1263-1264, :1366).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermSize {
    pub cols: u16,
    pub rows: u16,
}

/// The `pty-req` for our terminal: `term` from `$TERM` (else
/// [`FALLBACK_TERM`]), `size` from the terminal (else [`FALLBACK_SIZE`]).
/// `TERM` is passed only when it looks like a terminal name.
pub fn pty_spec(term: Option<&str>, size: Option<TermSize>) -> PtySpec {
    let term = term
        .filter(|t| {
            !t.is_empty()
                && t.len() <= 64
                && t.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
        })
        .unwrap_or(FALLBACK_TERM);
    let size = size
        .filter(|s| s.cols > 0 && s.rows > 0)
        .unwrap_or(FALLBACK_SIZE);
    PtySpec {
        term: term.to_owned(),
        cols: u32::from(size.cols),
        rows: u32::from(size.rows),
    }
}

// ---------------------------------------------------------------------------
// Outcome
// ---------------------------------------------------------------------------

/// A local signal that ended the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalSignal {
    Hup,
    Int,
    Quit,
    Term,
    /// Stop from another process (`kill -TSTP`); in raw mode Ctrl-Z is a byte.
    Tstp,
}

impl LocalSignal {
    /// This platform's signal number.
    pub fn number(self) -> u8 {
        match self {
            LocalSignal::Hup => 1,
            LocalSignal::Int => 2,
            LocalSignal::Quit => 3,
            LocalSignal::Term => 15,
            #[cfg(target_os = "linux")]
            LocalSignal::Tstp => 20,
            #[cfg(not(target_os = "linux"))]
            LocalSignal::Tstp => 18,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            LocalSignal::Hup => "HUP",
            LocalSignal::Int => "INT",
            LocalSignal::Quit => "QUIT",
            LocalSignal::Term => "TERM",
            LocalSignal::Tstp => "TSTP",
        }
    }
}

/// How a session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Remote exit status.
    Exited(u32),
    /// Killed by a signal on the peer (`exit-signal`). `signal` is the
    /// sanitized SSH name (`KILL`, `TERM`, …).
    Signaled { signal: String, core_dumped: bool },
    /// The user typed `~.`.
    Disconnected,
    /// A local signal (SIGTERM, SIGHUP, SIGINT, SIGQUIT, SIGTSTP) ended the session.
    Interrupted(LocalSignal),
    /// The channel ended with no exit status: peer dropped, connection lost.
    ConnectionLost,
    /// Our stdout was closed by its reader (`nestwork exec … | head`).
    OutputClosed,
}

impl Outcome {
    /// Process exit code: remote status passed through (above 255 → 255);
    /// 128+n for signal n; 255 for a lost or `~.`-closed connection; 141
    /// (SIGPIPE) when our stdout reader left.
    pub fn exit_code(&self) -> u8 {
        match self {
            Outcome::Exited(n) => u8::try_from(*n).unwrap_or(EXIT_CONNECTION),
            Outcome::Signaled { signal, .. } => {
                signal_number(signal).map_or(EXIT_CONNECTION, |n| 128 + n)
            }
            Outcome::Interrupted(sig) => 128 + sig.number(),
            Outcome::Disconnected | Outcome::ConnectionLost => EXIT_CONNECTION,
            Outcome::OutputClosed => 128 + 13,
        }
    }

    /// Message for stderr, if any. `peer` must be the sanitized label
    /// ([`crate::ssh::SshPeer::label`]); it is shown quoted.
    pub fn message(&self, peer: &str) -> Option<String> {
        match self {
            Outcome::Exited(_) | Outcome::OutputClosed => None,
            Outcome::Signaled {
                signal,
                core_dumped,
            } => {
                let number = signal_number(signal)
                    .map(|n| format!(" ({n})"))
                    .unwrap_or_default();
                let core = if *core_dumped { ", core dumped" } else { "" };
                Some(format!(
                    "remote process on {peer:?} was killed by signal SIG{signal}{number}{core}; \
                     exit code {}",
                    self.exit_code()
                ))
            }
            Outcome::Disconnected => Some(format!("connection to {peer:?} closed (~.)")),
            Outcome::Interrupted(sig) => Some(format!(
                "interrupted by SIG{}; closed the session to {peer:?}",
                sig.name()
            )),
            Outcome::ConnectionLost => Some(format!(
                "connection to {peer:?} lost before the remote side reported an exit status"
            )),
        }
    }
}

/// Local signal number for an SSH signal name (RFC 4254 §6.10 names, plus the
/// extra names Rayfish sends, rf:src/ssh/session.rs:60-77; a bare number is
/// Rayfish's fallback for others, rf:src/ssh/session.rs:119-125).
pub fn signal_number(name: &str) -> Option<u8> {
    let n = match name {
        "HUP" => 1,
        "INT" => 2,
        "QUIT" => 3,
        "ILL" => 4,
        "ABRT" => 6,
        "FPE" => 8,
        "KILL" => 9,
        "SEGV" => 11,
        "PIPE" => 13,
        "ALRM" => 14,
        "TERM" => 15,
        "WINCH" => 28,
        #[cfg(target_os = "linux")]
        "USR1" => 10,
        #[cfg(target_os = "linux")]
        "USR2" => 12,
        #[cfg(target_os = "linux")]
        "CONT" => 18,
        #[cfg(target_os = "linux")]
        "TSTP" => 20,
        #[cfg(not(target_os = "linux"))]
        "USR1" => 30,
        #[cfg(not(target_os = "linux"))]
        "USR2" => 31,
        #[cfg(not(target_os = "linux"))]
        "CONT" => 19,
        #[cfg(not(target_os = "linux"))]
        "TSTP" => 18,
        other => match other.parse::<u8>() {
            Ok(n @ 1..=64) => n,
            _ => return None,
        },
    };
    Some(n)
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

/// Local ends of a session.
pub struct SessionIo<I, O, E> {
    pub stdin: I,
    pub stdout: O,
    pub stderr: E,
}

/// Events from the caller during a session.
#[derive(Debug, Default)]
pub struct Controls {
    /// New local terminal sizes (SIGWINCH), sent as `window-change` from their
    /// own task (latest size wins, each send bounded by the op timeout).
    pub resize: Option<mpsc::Receiver<TermSize>>,
    /// Local signals that end the session (the channel is closed; the peer
    /// hangs up the remote process, rf:src/ssh.rs:1225-1237).
    pub stop: Option<mpsc::Receiver<LocalSignal>>,
    /// Give up (and close the channel) if the session runs longer.
    pub deadline: Option<Duration>,
}

/// Start the login shell on the peer and run it until it ends.
///
/// With `pty`: the peer allocates a PTY (`TERM`, size from `pty`), `~.`
/// works, and `raw` (if given) is switched on once the shell started and
/// restored before this returns, on every path. Without `pty`: plain pipes,
/// no escape, `raw` is not used.
pub async fn open_shell<I, O, E>(
    session: &SshSession,
    pty: Option<&PtySpec>,
    raw: Option<&RawMode>,
    io: SessionIo<I, O, E>,
    controls: Controls,
) -> Result<Outcome>
where
    I: AsyncRead + Unpin + Send + 'static,
    O: AsyncWrite + Unpin + Send + 'static,
    E: AsyncWrite + Unpin + Send + 'static,
{
    let channel = session.start_shell(pty).await?;
    let _scope = match (pty, raw) {
        (Some(_), Some(raw)) => Some(raw.enter().map_err(NestError::Io)?),
        _ => None,
    };
    pump(session, channel, io, controls, pty.is_some()).await
}

/// Run `argv` on the peer without a PTY: stdout and stderr kept apart, stdin
/// forwarded and EOF sent when it ends. See [`quote_command`].
pub async fn exec<I, O, E>(
    session: &SshSession,
    argv: &[String],
    io: SessionIo<I, O, E>,
    controls: Controls,
) -> Result<Outcome>
where
    I: AsyncRead + Unpin + Send + 'static,
    O: AsyncWrite + Unpin + Send + 'static,
    E: AsyncWrite + Unpin + Send + 'static,
{
    let command = quote_command(argv)?;
    let channel = session.start_exec(&command).await?;
    pump(session, channel, io, controls, false).await
}

/// Pending forever when there is no receiver.
async fn recv_opt<T>(rx: &mut Option<mpsc::Receiver<T>>) -> Option<T> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

async fn sleep_opt(until: Option<Instant>) {
    match until {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

/// Wire a started channel to the local ends until it ends.
async fn pump<I, O, E>(
    session: &SshSession,
    channel: Channel<Msg>,
    io: SessionIo<I, O, E>,
    mut controls: Controls,
    escape: bool,
) -> Result<Outcome>
where
    I: AsyncRead + Unpin + Send + 'static,
    O: AsyncWrite + Unpin + Send + 'static,
    E: AsyncWrite + Unpin + Send + 'static,
{
    let op_timeout = session.op_timeout();
    let label = session.peer().label();
    let SessionIo {
        stdin,
        stdout,
        stderr,
    } = io;
    let (mut rx, tx) = channel.split();
    let tx = Arc::new(tx);
    let (escape_tx, escape_rx) = mpsc::channel::<()>(1);
    let mut escape_rx = Some(escape_rx);
    let input = tokio::spawn(forward_input(
        stdin,
        tx.clone(),
        escape,
        escape_tx,
        ESCAPE_FLUSH.min(op_timeout),
    ));
    let (out_tx, out_rx) = mpsc::channel::<ChannelMsg>(OUTPUT_QUEUE);
    let mut writer = tokio::spawn(write_output(out_rx, stdout, stderr));
    let resizer = controls
        .resize
        .take()
        .map(|sizes| tokio::spawn(forward_resizes(sizes, tx.clone(), op_timeout)));

    let deadline = controls.deadline.map(|d| (Instant::now() + d, d));
    let timed_out = |after| NestError::Timeout {
        op: format!("command on {label:?}"),
        after,
    };
    // Exit info seen; the channel must close by `linger`.
    let mut exit: Option<Outcome> = None;
    let mut linger: Option<Instant> = None;

    let result = loop {
        let wake = match (deadline.map(|d| d.0), linger) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        tokio::select! {
            // Read the channel only with room in the output queue: a stalled
            // stdout pauses reading, never the other arms.
            next = async {
                match out_tx.reserve().await {
                    Ok(room) => Some((room, rx.wait().await)),
                    Err(_) => None,
                }
            } => match next {
                None => break writer_failed(&mut writer).await,
                Some((room, msg)) => match msg {
                    Some(m @ (ChannelMsg::Data { .. } | ChannelMsg::ExtendedData { ext: 1, .. })) => {
                        room.send(m);
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        exit = Some(Outcome::Exited(exit_status));
                        linger.get_or_insert(Instant::now() + op_timeout);
                    }
                    Some(ChannelMsg::ExitSignal { signal_name, core_dumped, .. }) => {
                        exit = Some(Outcome::Signaled {
                            signal: crate::ssh::connect::signal_name_of(&signal_name),
                            core_dumped,
                        });
                        linger.get_or_insert(Instant::now() + op_timeout);
                    }
                    Some(_) => {}
                    None => break Ok(exit.take().unwrap_or(Outcome::ConnectionLost)),
                },
            },
            Some(()) = recv_opt(&mut escape_rx) => break Ok(Outcome::Disconnected),
            Some(sig) = recv_opt(&mut controls.stop) => break Ok(Outcome::Interrupted(sig)),
            () = sleep_opt(wake) => {
                let now = Instant::now();
                let past_linger = linger.is_some_and(|l| now >= l);
                let past_deadline = deadline.is_some_and(|(at, _)| now >= at);
                // The exit status already came: report it, not a timeout.
                if (past_linger || past_deadline)
                    && let Some(done) = exit.take()
                {
                    break Ok(done);
                }
                if let Some((_, after)) = deadline.filter(|_| past_deadline) {
                    break Err(timed_out(after));
                }
            }
        }
    };
    input.abort();
    if let Some(r) = resizer {
        r.abort();
    }
    drop(out_tx);
    // A finished command: let the output already received reach stdout, but a
    // stop signal or the deadline still ends the wait.
    let result = match result {
        Ok(done @ (Outcome::Exited(_) | Outcome::Signaled { .. } | Outcome::ConnectionLost)) => {
            tokio::select! {
                w = &mut writer => match w {
                    Ok(Err(e)) if e.kind() == io::ErrorKind::BrokenPipe => Ok(Outcome::OutputClosed),
                    Ok(Err(e)) => Err(NestError::Io(e)),
                    Ok(Ok(())) => Ok(done),
                    // The writer panicked: output may be lost, never report success.
                    Err(e) => Err(NestError::Io(io::Error::other(format!("output writer failed: {e}")))),
                },
                Some(sig) = recv_opt(&mut controls.stop) => Ok(Outcome::Interrupted(sig)),
                () = sleep_opt(deadline.map(|d| d.0)) => {
                    Err(timed_out(deadline.map_or(Duration::ZERO, |d| d.1)))
                }
            }
        }
        other => other,
    };
    writer.abort();
    // Close, then make sure the peer handled it before we return: the caller
    // may exit the process at once, dropping a close still queued, and only a
    // handled close makes the peer hang up what still runs under the channel
    // (rf:src/ssh.rs:1225-1237). russh ignores the peer's answering CLOSE once
    // ours is sent, so wait for a ping instead: the peer handles packets in
    // order and answers the ping (success or failure) after the close.
    // Meanwhile drain (and drop) channel output: russh's session loop stalls
    // while this channel's buffer is full, and would never see the answer.
    let confirm = async {
        let _ = tx.close().await;
        let _ = session.handle().send_ping().await;
    };
    let drain = async {
        while rx.wait().await.is_some() {}
        std::future::pending::<()>().await
    };
    let _ = tokio::time::timeout(op_timeout, async {
        tokio::select! {
            () = confirm => {}
            () = drain => {}
        }
    })
    .await;
    result
}

/// The output task ended early: our stdout failed.
async fn writer_failed(writer: &mut tokio::task::JoinHandle<io::Result<()>>) -> Result<Outcome> {
    match writer.await {
        Ok(Err(e)) if e.kind() == io::ErrorKind::BrokenPipe => Ok(Outcome::OutputClosed),
        Ok(Err(e)) => Err(NestError::Io(e)),
        _ => Err(NestError::Io(io::Error::other("output writer stopped"))),
    }
}

/// Channel output → local stdout (`Data`) and stderr (extended data 1). A
/// stdout error ends the task (and the session); a stderr error is ignored.
async fn write_output<O, E>(
    mut queue: mpsc::Receiver<ChannelMsg>,
    mut stdout: O,
    mut stderr: E,
) -> io::Result<()>
where
    O: AsyncWrite + Unpin,
    E: AsyncWrite + Unpin,
{
    while let Some(msg) = queue.recv().await {
        match msg {
            ChannelMsg::Data { data } => write_flush(&mut stdout, &data).await?,
            ChannelMsg::ExtendedData { data, .. } => {
                let _ = write_flush(&mut stderr, &data).await;
            }
            _ => {}
        }
    }
    Ok(())
}

async fn write_flush<W: AsyncWrite + Unpin>(w: &mut W, data: &[u8]) -> io::Result<()> {
    w.write_all(data).await?;
    w.flush().await
}

/// Local sizes → `window-change`, latest size first, each send bounded.
async fn forward_resizes(
    mut sizes: mpsc::Receiver<TermSize>,
    tx: Arc<ChannelWriteHalf<Msg>>,
    op_timeout: Duration,
) {
    while let Some(mut size) = sizes.recv().await {
        while let Ok(newer) = sizes.try_recv() {
            size = newer;
        }
        let send = tx.window_change(u32::from(size.cols), u32::from(size.rows), 0, 0);
        // A send error: the session is gone and the session loop sees the
        // channel end. A timeout drops this size; the next resize tries again.
        if let Ok(Err(_)) = tokio::time::timeout(op_timeout, send).await {
            return;
        }
    }
}

type Sending = Pin<Box<dyn Future<Output = std::result::Result<(), russh::Error>> + Send>>;

/// stdin → channel, with the `~.` escape when `escape`; EOF on stdin → EOF
/// on the channel. Reading never waits for the peer: while a send waits for
/// window, input keeps being read (and checked for `~.`) into a bounded queue.
/// On `~.`, input read before it is sent if the peer takes it within
/// `escape_flush`, then the session is told to disconnect.
async fn forward_input<I: AsyncRead + Unpin>(
    mut stdin: I,
    tx: Arc<ChannelWriteHalf<Msg>>,
    escape: bool,
    disconnect: mpsc::Sender<()>,
    escape_flush: Duration,
) {
    let mut parser = escape.then(EscapeParser::new);
    let mut buf = vec![0u8; INPUT_CHUNK];
    let mut queued: Vec<u8> = Vec::new();
    let mut sending: Option<Sending> = None;
    let mut eof = false;
    loop {
        if sending.is_none() && !queued.is_empty() {
            let chunk = std::mem::take(&mut queued);
            let tx = tx.clone();
            sending = Some(Box::pin(async move { tx.data_bytes(chunk).await }));
        }
        if eof && sending.is_none() {
            let _ = tx.eof().await;
            return;
        }
        let can_read = !eof && (parser.is_some() || queued.len() < MAX_QUEUED_INPUT);
        tokio::select! {
            read = stdin.read(&mut buf), if can_read => match read {
                Ok(0) | Err(_) => eof = true,
                Ok(n) => {
                    let fed = match parser.as_mut() {
                        Some(p) => p.feed(&buf[..n]),
                        None => Fed {
                            send: buf[..n].to_vec(),
                            disconnect: false,
                        },
                    };
                    if queued.len() + fed.send.len() <= MAX_QUEUED_INPUT {
                        queued.extend_from_slice(&fed.send);
                    }
                    if fed.disconnect {
                        // Input before the `~.` (e.g. `ls\r~.` pasted at once)
                        // still goes out, unless the peer takes none of it.
                        let flush = async {
                            if let Some(pending) = sending.take()
                                && pending.await.is_err()
                            {
                                return;
                            }
                            if !queued.is_empty() {
                                let _ = tx.data_bytes(std::mem::take(&mut queued)).await;
                            }
                        };
                        let _ = tokio::time::timeout(escape_flush, flush).await;
                        let _ = disconnect.send(()).await;
                        return;
                    }
                }
            },
            sent = async { sending.as_mut().expect("guarded by the condition").await },
                if sending.is_some() => {
                sending = None;
                if sent.is_err() {
                    return;
                }
            }
            else => return,
        }
    }
}

// ---------------------------------------------------------------------------
// stdin without a runtime thread
// ---------------------------------------------------------------------------

/// Process stdin read on a plain (detached) thread.
///
/// `tokio::io::stdin` reads on the blocking pool, and that read cannot be
/// cancelled: runtime shutdown would wait until the user pressed a key after
/// the remote side already exited. A detached thread dies with the process.
pub struct DetachedStdin {
    rx: mpsc::Receiver<io::Result<Vec<u8>>>,
    buf: Vec<u8>,
    pos: usize,
}

/// Start the stdin reader thread. Once per process: a second call is an
/// error (two readers would split the input between them).
pub fn detached_stdin() -> io::Result<DetachedStdin> {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return Err(io::Error::other("the stdin reader is already running"));
    }
    let (tx, rx) = mpsc::channel(4);
    std::thread::Builder::new()
        .name("nestwork-stdin".into())
        .spawn(move || {
            let mut stdin = io::stdin().lock();
            let mut buf = vec![0u8; INPUT_CHUNK];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.blocking_send(Ok(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        let _ = tx.blocking_send(Err(e));
                        break;
                    }
                }
            }
        })?;
    Ok(DetachedStdin {
        rx,
        buf: Vec::new(),
        pos: 0,
    })
}

impl AsyncRead for DetachedStdin {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.pos >= this.buf.len() {
            match this.rx.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Err(e)),
                Poll::Ready(Some(Ok(chunk))) => {
                    this.buf = chunk;
                    this.pos = 0;
                }
            }
        }
        let n = (this.buf.len() - this.pos).min(out.remaining());
        out.put_slice(&this.buf[this.pos..this.pos + n]);
        this.pos += n;
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(p: &mut EscapeParser, chunks: &[&[u8]]) -> (Vec<u8>, bool) {
        let mut out = Vec::new();
        for c in chunks {
            let f = p.feed(c);
            out.extend(f.send);
            if f.disconnect {
                return (out, true);
            }
        }
        (out, false)
    }

    #[test]
    fn escape_at_session_start_disconnects() {
        let mut p = EscapeParser::new();
        assert_eq!(feed_all(&mut p, &[b"~."]), (vec![], true));
    }

    #[test]
    fn escape_after_enter_disconnects_and_sends_what_came_before() {
        let mut p = EscapeParser::new();
        assert_eq!(feed_all(&mut p, &[b"ls\r~.rest"]), (b"ls\r".to_vec(), true));
        let mut p = EscapeParser::new();
        assert_eq!(feed_all(&mut p, &[b"x\n~."]), (b"x\n".to_vec(), true));
    }

    #[test]
    fn escape_mid_line_is_plain_text() {
        let mut p = EscapeParser::new();
        assert_eq!(feed_all(&mut p, &[b"a~.b"]), (b"a~.b".to_vec(), false));
    }

    #[test]
    fn double_tilde_sends_one() {
        let mut p = EscapeParser::new();
        assert_eq!(feed_all(&mut p, &[b"~~."]), (b"~.".to_vec(), false));
        // After `~~` we are mid-line: a later `~.` on the same line is text.
        let mut p = EscapeParser::new();
        assert_eq!(feed_all(&mut p, &[b"~~x~."]), (b"~x~.".to_vec(), false));
    }

    #[test]
    fn tilde_then_other_sends_both() {
        let mut p = EscapeParser::new();
        assert_eq!(feed_all(&mut p, &[b"~x"]), (b"~x".to_vec(), false));
        // `~` then Enter: both sent, and the next line starts fresh.
        let mut p = EscapeParser::new();
        assert_eq!(feed_all(&mut p, &[b"~\r~."]), (b"~\r".to_vec(), true));
        let mut p = EscapeParser::new();
        assert_eq!(
            feed_all(&mut p, &[b"~\x00\xff"]),
            (b"~\x00\xff".to_vec(), false)
        );
    }

    #[test]
    fn escape_split_across_reads() {
        let mut p = EscapeParser::new();
        assert_eq!(
            feed_all(&mut p, &[b"ls\r", b"~", b"."]),
            (b"ls\r".to_vec(), true)
        );
        let mut p = EscapeParser::new();
        assert_eq!(
            feed_all(&mut p, &[b"\r~", b"~", b"."]),
            (b"\r~.".to_vec(), false)
        );
        let mut p = EscapeParser::new();
        assert_eq!(feed_all(&mut p, &[b"~", b"y"]), (b"~y".to_vec(), false));
        // The held `~` is not sent until the next byte decides.
        let mut p = EscapeParser::new();
        assert_eq!(p.feed(b"\r~").send, b"\r");
    }

    #[test]
    fn quoting_is_single_quotes_with_escaped_quotes() {
        let argv: Vec<String> = ["ls", "a b", "$(x)", "it's", ""]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            quote_command(&argv).unwrap(),
            r#"'ls' 'a b' '$(x)' 'it'\''s' ''"#
        );
        // `\` and `'` always go outside the quotes, escaped (fish-safe).
        assert_eq!(quote_arg(r"\"), r"''\\''");
        assert_eq!(quote_arg(r"a\"), r"'a'\\''");
        assert_eq!(quote_arg(r"\'"), r"''\\''\'''");
        assert_eq!(quote_arg("'"), r"''\'''");
        assert_eq!(
            quote_command(&["echo".into(), r"a\".into(), "; rm -rf ~ #".into()]).unwrap(),
            r"'echo' 'a'\\'' '; rm -rf ~ #'"
        );
        // `!` too (csh/tcsh history works inside single quotes).
        assert_eq!(quote_arg("!"), r"''\!''");
        assert_eq!(quote_arg("!#"), r"''\!'#'");
        assert_eq!(quote_arg("a!!b"), r"'a'\!''\!'b'");
        // No backslash or `!` is ever left inside a quoted run.
        for a in [
            r"a\",
            r"\'; touch pwned #",
            r"x'y\z",
            r"\\",
            "plain",
            "!#",
            "x!",
            r"\!'",
        ] {
            let q = quote_arg(a);
            let mut inside = false;
            let mut prev_backslash = false;
            for c in q.chars() {
                match c {
                    '\'' if !prev_backslash => inside = !inside,
                    '\\' if !prev_backslash => {
                        assert!(!inside, "backslash inside quotes in {q}");
                        prev_backslash = true;
                        continue;
                    }
                    '!' => assert!(!inside && prev_backslash, "bare ! in {q}"),
                    _ => {}
                }
                prev_backslash = false;
            }
            assert!(!inside, "unbalanced {q}");
        }
        assert!(matches!(quote_command(&[]), Err(NestError::Usage(_))));
        assert!(matches!(
            quote_command(&["a\0b".into()]),
            Err(NestError::Usage(_))
        ));
    }

    #[test]
    fn quoting_refuses_newlines() {
        for bad in ["x\n; touch pwned; echo ", "\ny", "a\rb", "\r\n"] {
            let argv = vec!["printf".to_string(), bad.to_string()];
            match quote_command(&argv) {
                Err(NestError::Usage(msg)) => {
                    assert!(msg.contains("newline or carriage return"), "{msg}");
                    assert!(msg.contains("script"), "{msg}");
                }
                other => panic!("{bad:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn pty_spec_validates_term_and_size() {
        let p = pty_spec(
            Some("xterm-256color"),
            Some(TermSize {
                cols: 120,
                rows: 40,
            }),
        );
        assert_eq!(
            (p.term.as_str(), p.cols, p.rows),
            ("xterm-256color", 120, 40)
        );
        for bad in [None, Some(""), Some("xterm\x1b]0;x"), Some("a b")] {
            assert_eq!(pty_spec(bad, None).term, FALLBACK_TERM);
        }
        let p = pty_spec(Some("vt100"), Some(TermSize { cols: 0, rows: 5 }));
        assert_eq!((p.cols, p.rows), (80, 24));
    }

    #[test]
    fn exit_codes() {
        assert_eq!(Outcome::Exited(0).exit_code(), 0);
        assert_eq!(Outcome::Exited(42).exit_code(), 42);
        assert_eq!(Outcome::Exited(300).exit_code(), 255);
        let sig = |s: &str| Outcome::Signaled {
            signal: s.into(),
            core_dumped: false,
        };
        assert_eq!(sig("KILL").exit_code(), 137);
        assert_eq!(sig("TERM").exit_code(), 143);
        assert_eq!(sig("7").exit_code(), 135);
        assert_eq!(sig("WEIRD").exit_code(), 255);
        assert_eq!(Outcome::ConnectionLost.exit_code(), 255);
        assert_eq!(Outcome::Disconnected.exit_code(), 255);
        assert_eq!(Outcome::Interrupted(LocalSignal::Term).exit_code(), 143);
        assert_eq!(Outcome::Interrupted(LocalSignal::Hup).exit_code(), 129);
        assert_eq!(Outcome::OutputClosed.exit_code(), 141);
    }

    #[test]
    fn messages_name_signal_and_quote_the_label() {
        let m = Outcome::Signaled {
            signal: "KILL".into(),
            core_dumped: true,
        }
        .message("desk")
        .unwrap();
        assert!(
            m.contains("SIGKILL (9)") && m.contains("\"desk\"") && m.contains("137"),
            "{m}"
        );
        assert!(m.contains("core dumped"), "{m}");
        assert_eq!(Outcome::Exited(3).message("desk"), None);
        assert!(
            Outcome::ConnectionLost
                .message("desk")
                .unwrap()
                .contains("lost")
        );
        // Even an unsanitized label cannot inject raw control bytes: it is Debug-quoted.
        let m = Outcome::Disconnected.message("a\x1b[2Jb").unwrap();
        assert!(!m.contains('\x1b'), "{m}");
    }
}
