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
//!   POSIX shell ([`quote_command`]), so nothing is expanded there.
//! - Input and output run in separate tasks: output never waits on stdin and
//!   the session end never waits on it either (see [`detached_stdin`]).
//! - `~.` at the start of a line disconnects (PTY sessions only, like OpenSSH;
//!   [`EscapeParser`]).
//!
//! Deadlines: channel opens and `pty-req`/`shell`/`exec` answers are bounded
//! by the session's op timeout (S3). Each `window-change` we send is bounded
//! by it too. After the exit status arrives, the channel must close within
//! the op timeout. The command itself may run as long as it likes unless the
//! caller sets [`Controls::deadline`]; a dead connection is caught by the
//! session keepalive.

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
    /// `~.` seen: disconnect after sending `send`; ignore the rest of the input.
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
/// `<login shell> -c <string>` (rf:src/ssh/session_env.rs:100-103), so every
/// argument is single-quoted for a POSIX shell, `'` written as `'\''`: the
/// remote program gets exactly these arguments, nothing expanded.
/// (fish and csh treat a backslash or newline inside quotes differently.)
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
    Ok(argv
        .iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" "))
}

/// `arg` in single quotes for a POSIX shell.
pub fn quote_arg(arg: &str) -> String {
    let mut q = String::with_capacity(arg.len() + 2);
    q.push('\'');
    for c in arg.chars() {
        if c == '\'' {
            q.push_str("'\\''");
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
    Term,
}

impl LocalSignal {
    /// Same number on macOS and Linux.
    pub fn number(self) -> u8 {
        match self {
            LocalSignal::Hup => 1,
            LocalSignal::Int => 2,
            LocalSignal::Term => 15,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            LocalSignal::Hup => "HUP",
            LocalSignal::Int => "INT",
            LocalSignal::Term => "TERM",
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
    /// A local signal (SIGTERM, SIGHUP, SIGINT) ended the session.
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
    /// New local terminal sizes (SIGWINCH), sent as `window-change`.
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
    O: AsyncWrite + Unpin,
    E: AsyncWrite + Unpin,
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
    O: AsyncWrite + Unpin,
    E: AsyncWrite + Unpin,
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
    O: AsyncWrite + Unpin,
    E: AsyncWrite + Unpin,
{
    let op_timeout = session.op_timeout();
    let label = session.peer().label();
    let SessionIo {
        stdin,
        mut stdout,
        mut stderr,
    } = io;
    let (mut rx, tx) = channel.split();
    let tx = Arc::new(tx);
    let (escape_tx, escape_rx) = mpsc::channel::<()>(1);
    let mut escape_rx = Some(escape_rx);
    let input = tokio::spawn(forward_input(stdin, tx.clone(), escape, escape_tx));

    let deadline = controls.deadline.map(|d| (Instant::now() + d, d));
    // Exit info seen; the channel must close by `linger`.
    let mut exit: Option<Outcome> = None;
    let mut linger: Option<Instant> = None;

    let result = loop {
        let wake = match (deadline.map(|d| d.0), linger) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        tokio::select! {
            msg = rx.wait() => match msg {
                Some(ChannelMsg::Data { data }) => {
                    if let Err(e) = write_flush(&mut stdout, &data).await {
                        break match e.kind() {
                            io::ErrorKind::BrokenPipe => Ok(Outcome::OutputClosed),
                            _ => Err(NestError::Io(e)),
                        };
                    }
                }
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                    // A closed stderr must not end the session.
                    let _ = write_flush(&mut stderr, &data).await;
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
            Some(size) = recv_opt(&mut controls.resize) => {
                let sent = tokio::time::timeout(
                    op_timeout,
                    tx.window_change(u32::from(size.cols), u32::from(size.rows), 0, 0),
                )
                .await;
                if sent.is_err() {
                    break Err(NestError::Timeout {
                        op: format!("sending the window size to {label:?}"),
                        after: op_timeout,
                    });
                }
                // A send error means the session is gone; `rx` ends next.
            }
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
                    break Err(NestError::Timeout {
                        op: format!("command on {label:?}"),
                        after,
                    });
                }
            }
        }
    };
    input.abort();
    let _ = stdout.flush().await;
    let _ = stderr.flush().await;
    // Best effort; the peer hangs up whatever still runs under the channel.
    let _ = tokio::time::timeout(op_timeout, tx.close()).await;
    result
}

async fn write_flush<W: AsyncWrite + Unpin>(w: &mut W, data: &[u8]) -> io::Result<()> {
    w.write_all(data).await?;
    w.flush().await
}

/// stdin → channel, with the `~.` escape when `escape`; EOF on stdin → EOF
/// on the channel. Runs in its own task: a slow peer never blocks output.
async fn forward_input<I: AsyncRead + Unpin>(
    mut stdin: I,
    tx: Arc<ChannelWriteHalf<Msg>>,
    escape: bool,
    disconnect: mpsc::Sender<()>,
) {
    let mut parser = escape.then(EscapeParser::new);
    let mut buf = vec![0u8; INPUT_CHUNK];
    loop {
        let n = match stdin.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let fed = match parser.as_mut() {
            Some(p) => p.feed(&buf[..n]),
            None => Fed {
                send: buf[..n].to_vec(),
                disconnect: false,
            },
        };
        if !fed.send.is_empty() && tx.data_bytes(fed.send).await.is_err() {
            return;
        }
        if fed.disconnect {
            let _ = disconnect.send(()).await;
            return;
        }
    }
    let _ = tx.eof().await;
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

/// Start the stdin reader thread. Call once per process.
pub fn detached_stdin() -> io::Result<DetachedStdin> {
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
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct FakeTerm(Arc<Mutex<Vec<&'static str>>>);

    impl Terminal for FakeTerm {
        fn enter_raw(&self) -> io::Result<()> {
            self.0.lock().unwrap().push("enter");
            Ok(())
        }
        fn leave_raw(&self) -> io::Result<()> {
            self.0.lock().unwrap().push("leave");
            Ok(())
        }
    }

    struct FailingTerm;
    impl Terminal for FailingTerm {
        fn enter_raw(&self) -> io::Result<()> {
            Err(io::Error::other("not a tty"))
        }
        fn leave_raw(&self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn raw_scope_restores_on_drop_and_once() {
        let t = FakeTerm::default();
        let raw = RawMode::new(t.clone());
        {
            let _s = raw.enter().unwrap();
            assert!(raw.is_raw());
        }
        assert!(!raw.is_raw());
        raw.restore();
        drop(raw);
        assert_eq!(*t.0.lock().unwrap(), ["enter", "leave"]);
    }

    #[test]
    fn raw_mode_restores_on_drop_without_scope_and_via_restorer() {
        let t = FakeTerm::default();
        let raw = RawMode::new(t.clone());
        let scope = raw.enter().unwrap();
        std::mem::forget(scope);
        let r = raw.restorer();
        r.restore();
        r.restore();
        assert!(!raw.is_raw());
        let _again = raw.enter().unwrap();
        std::mem::forget(_again);
        drop(raw);
        assert_eq!(*t.0.lock().unwrap(), ["enter", "leave", "enter", "leave"]);
    }

    #[test]
    fn raw_scope_restores_when_the_thread_panics() {
        let t = FakeTerm::default();
        let t2 = t.clone();
        let res = std::thread::spawn(move || {
            let raw = RawMode::new(t2);
            let _s = raw.enter().unwrap();
            panic!("boom");
        })
        .join();
        assert!(res.is_err());
        assert_eq!(*t.0.lock().unwrap(), ["enter", "leave"]);
    }

    #[test]
    fn failed_enter_is_not_raw() {
        let raw = RawMode::new(FailingTerm);
        assert!(raw.enter().is_err());
        assert!(!raw.is_raw());
    }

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
        assert!(matches!(quote_command(&[]), Err(NestError::Usage(_))));
        assert!(matches!(
            quote_command(&["a\0b".into()]),
            Err(NestError::Usage(_))
        ));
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
