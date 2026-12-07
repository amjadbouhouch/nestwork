//! What `shell` and `exec` share (S7): the 255 rule for failures, local stop
//! signals, and turning a session [`Outcome`] into a message and exit code.
//! Not a subcommand.
//!
//! Both commands end the process here with [`end`] (`std::process::exit`)
//! instead of returning to `main`: tokio's stdout writes run on its blocking
//! pool, and a write stuck on a stalled pipe (`nestwork exec … | sleep 3600`)
//! would keep the runtime, and so the process, from shutting down after the
//! session already ended. The terminal is restored before any call to `end`.

use std::future::Future;
use std::io::{self, Write};

use nest_core::ssh::SshSession;
use nest_core::term::{EXIT_CONNECTION, LocalSignal, Outcome, Restorer};
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

/// Run what follows argument checks. Any error in it (Rayfish not running,
/// unknown peer, connect, auth, host key, timeout, lost connection) prints
/// the message and exits 255, like OpenSSH, so it cannot be mistaken for a
/// remote exit status. Ends the process.
pub async fn run<F>(body: F) -> !
where
    F: Future<Output = anyhow::Result<u8>>,
{
    let code = match body.await {
        Ok(code) => code,
        Err(e) => {
            say(&format!("{e:#}"));
            EXIT_CONNECTION
        }
    };
    end(code)
}

/// End the process with `code` (see the module doc).
pub fn end(code: u8) -> ! {
    std::process::exit(i32::from(code))
}

/// `nestwork: <msg>` on stderr. Write errors are ignored: a closed or broken
/// stderr (EPIPE, EIO after a hangup) must not turn the exit code into a panic.
pub fn say(msg: &str) {
    let _ = writeln!(io::stderr().lock(), "nestwork: {msg}");
}

#[cfg(unix)]
fn kind(sig: LocalSignal) -> SignalKind {
    match sig {
        LocalSignal::Hup => SignalKind::hangup(),
        LocalSignal::Int => SignalKind::interrupt(),
        LocalSignal::Quit => SignalKind::quit(),
        LocalSignal::Term => SignalKind::terminate(),
        LocalSignal::Tstp => SignalKind::from_raw(i32::from(sig.number())),
    }
}

/// Spawn a task that sends `sig` to `tx` each time it arrives.
#[cfg(unix)]
fn listen(sig: LocalSignal, tx: mpsc::Sender<LocalSignal>) -> io::Result<()> {
    let mut stream = signal(kind(sig))?;
    tokio::spawn(async move {
        while stream.recv().await.is_some() {
            if tx.send(sig).await.is_err() {
                break;
            }
        }
    });
    Ok(())
}

/// Windows console events standing in for the signals (X-W4 refines this):
/// Ctrl-C → INT, Ctrl-Break → QUIT, console closed → HUP, logoff or
/// shutdown → TERM. TSTP has no counterpart and is not caught.
#[cfg(windows)]
fn listen(sig: LocalSignal, tx: mpsc::Sender<LocalSignal>) -> io::Result<()> {
    use tokio::signal::windows;
    macro_rules! forward {
        ($stream:expr) => {{
            let mut stream = $stream?;
            tokio::spawn(async move {
                while stream.recv().await.is_some() {
                    if tx.send(sig).await.is_err() {
                        break;
                    }
                }
            });
        }};
    }
    match sig {
        LocalSignal::Int => forward!(windows::ctrl_c()),
        LocalSignal::Quit => forward!(windows::ctrl_break()),
        LocalSignal::Hup => forward!(windows::ctrl_close()),
        LocalSignal::Term => forward!(windows::ctrl_shutdown()),
        LocalSignal::Tstp => {}
    }
    Ok(())
}

/// Catch `which`. The first one goes to the session, which closes the channel
/// (the peer hangs up the remote process). A second one, while the session is
/// still closing, restores the terminal and exits 128+n at once.
pub fn stop_signals(
    which: &[LocalSignal],
    restorer: Option<Restorer>,
) -> io::Result<mpsc::Receiver<LocalSignal>> {
    let (any_tx, mut any_rx) = mpsc::channel::<LocalSignal>(4);
    for &sig in which {
        listen(sig, any_tx.clone())?;
    }
    drop(any_tx);
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        let Some(first) = any_rx.recv().await else {
            return;
        };
        let _ = tx.send(first).await;
        if let Some(again) = any_rx.recv().await {
            if let Some(r) = &restorer {
                r.restore();
            }
            say(&format!(
                "SIG{} again; not waiting for the session to close",
                again.name()
            ));
            end(128 + again.number());
        }
    });
    Ok(rx)
}

/// Close the session, report how it ended, and pick the exit code. The
/// terminal must already be restored. Messages name the peer by its
/// sanitized label only. An error is the caller's (→ 255).
pub async fn finish(session: SshSession, result: nest_core::Result<Outcome>) -> anyhow::Result<u8> {
    let label = session.peer().label();
    if !matches!(result, Ok(Outcome::ConnectionLost)) {
        let _ = session.close().await;
    }
    let outcome = result?;
    if let Some(msg) = outcome.message(&label) {
        say(&msg);
    }
    Ok(outcome.exit_code())
}
