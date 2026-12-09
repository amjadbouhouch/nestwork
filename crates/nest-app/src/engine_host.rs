//! Windows (X-WA1): the tray app hosts the engine. When the engine does not
//! answer on its control pipe, the app starts `<this exe> --engine`
//! (`headless.rs`, what `nestwork daemon` runs) as its own process, and
//! keeps starting it with a growing pause while it does not answer
//! (`nest_ui::agents::windows::EngineRestarts`: at once after it stops
//! answering, then 5 s, 10 s, … up to 60 s).
//!
//! - The engine outlives the app: quitting the app leaves it running (plan
//!   §10 Q8), and the next app start finds it answering. It is started
//!   without a console window, in a new process group and, when the app's
//!   job allows it, outside the app's job object, so closing what started
//!   the app does not end it.
//! - Two engines never run for one home: the engine's own instance lock
//!   refuses the second (it exits 0 with "already running").
//! - Its stdout and stderr go to `%LOCALAPPDATA%\Nestwork\Logs\engine.log`
//!   (moved to `engine.log.1` at 1 MiB when an engine starts); ids and paths
//!   only (`headless.rs`).
//! - "Restart engine" ([`restart`]) starts one at once and waits up to
//!   15 s for it to answer; an engine that answers is never stopped (the
//!   row shows only while the engine does not answer).

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use nest_core::Paths;
use nest_core::control::client::ControlClient;
use nest_ui::agents::windows::{
    self as pure, ENGINE_ARG, ENGINE_CHECK_EVERY, ENGINE_START_WAIT, EngineRestarts,
};
use tauri::{AppHandle, Runtime};

/// Process creation flags (Win32 `CreateProcess`): no console window, a
/// process group of its own (Ctrl-C in a console that started the app does
/// not reach it), and outside the app's job when the job allows it.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// One `Status` call on the control pipe may take this long.
const STATUS_WAIT: Duration = Duration::from_secs(3);

/// What the host needs, set once by [`start`].
struct Host {
    paths: Paths,
    exe: PathBuf,
    /// `None` without `LOCALAPPDATA`: the engine's output is dropped.
    log: Option<PathBuf>,
    restarts: Mutex<EngineRestarts>,
}

static HOST: OnceLock<Host> = OnceLock::new();

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The engine log's path: `%LOCALAPPDATA%\Nestwork\Logs\engine.log`.
pub fn engine_log() -> Option<PathBuf> {
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    base.is_absolute()
        .then(|| pure::engine_log(&pure::log_dir(&base)))
}

/// Start hosting: check the engine now and every [`ENGINE_CHECK_EVERY`],
/// starting it when it does not answer. Called once, from the setup hook.
pub fn start<R: Runtime>(_app: &AppHandle<R>, paths: &Paths) {
    let exe = match crate::agents::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("Nestwork: cannot find this app to start the engine: {e}");
            return;
        }
    };
    let host = Host {
        paths: paths.clone(),
        exe,
        log: engine_log(),
        restarts: Mutex::new(EngineRestarts::new()),
    };
    if HOST.set(host).is_err() {
        return;
    }
    tauri::async_runtime::spawn(async {
        let Some(host) = HOST.get() else { return };
        let client = ControlClient::new(&host.paths);
        loop {
            let up = answers(&client).await;
            let start = {
                let mut r = lock(&host.restarts);
                if up {
                    r.answered();
                    false
                } else {
                    r.due(Instant::now())
                }
            };
            if start {
                match tokio::task::spawn_blocking(|| spawn_engine(HOST.get()?).ok()).await {
                    // Not waited for: the engine runs on its own.
                    Ok(Some(child)) => drop(child),
                    _ => eprintln!("Nestwork: cannot start the engine"),
                }
            }
            tokio::time::sleep(ENGINE_CHECK_EVERY).await;
        }
    });
}

/// The engine answers a `Status` on its control pipe within [`STATUS_WAIT`]
/// (the client checks that the pipe is our engine's: AGENTS.md).
async fn answers(client: &ControlClient) -> bool {
    matches!(
        tokio::time::timeout(STATUS_WAIT, client.status()).await,
        Ok(Ok(_))
    )
}

/// Open the engine log for appending, moving a full one aside first.
fn open_log(log: &Path) -> io::Result<File> {
    if let Some(dir) = log.parent() {
        fs::create_dir_all(dir)?;
    }
    if fs::metadata(log).is_ok_and(|m| pure::rotate_log(m.len())) {
        // Best effort: a failed move only means the log keeps growing.
        let _ = fs::rename(log, pure::previous_log(log));
    }
    OpenOptions::new().create(true).append(true).open(log)
}

/// The child's stdout and stderr: the log (appended), or nothing.
fn log_stdio(log: Option<&Path>) -> (Stdio, Stdio) {
    let Some(log) = log else {
        return (Stdio::null(), Stdio::null());
    };
    match open_log(log).and_then(|f| Ok((f.try_clone()?, f))) {
        Ok((out, err)) => (out.into(), err.into()),
        Err(e) => {
            eprintln!("Nestwork: cannot open {}: {e}", log.display());
            (Stdio::null(), Stdio::null())
        }
    }
}

/// Start `exe args` on its own (module docs), output to `log`. Blocking
/// (file opens).
fn spawn_detached(exe: &Path, args: &[&str], log: Option<&Path>) -> io::Result<Child> {
    let command = |flags: u32| {
        let (out, err) = log_stdio(log);
        let mut c = Command::new(exe);
        c.args(args)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .creation_flags(flags);
        c
    };
    let base = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    // A job that does not allow breakaway refuses the flag (access denied):
    // start inside it then (the engine then ends with that job).
    match command(base | CREATE_BREAKAWAY_FROM_JOB).spawn() {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => command(base).spawn(),
        other => other,
    }
}

/// Start `<exe> --engine` on its own.
fn spawn_engine(host: &Host) -> io::Result<Child> {
    spawn_detached(&host.exe, &[ENGINE_ARG], host.log.as_deref())
}

/// "Restart engine" and the setup flow's engine step: when the engine does
/// not answer, start one now (whatever the pause) and wait up to
/// [`ENGINE_START_WAIT`] for it to answer. Blocking: call it on a blocking
/// thread of the app's runtime.
pub fn restart() -> Result<(), String> {
    let host = HOST
        .get()
        .ok_or_else(|| "the app is not hosting the engine".to_owned())?;
    let runtime = tokio::runtime::Handle::try_current()
        .map_err(|_| "the restart could not run".to_owned())?;
    let client = ControlClient::new(&host.paths);
    if runtime.block_on(answers(&client)) {
        lock(&host.restarts).answered();
        return Ok(());
    }
    lock(&host.restarts).start_now(Instant::now());
    let mut child = spawn_engine(host).map_err(|e| format!("cannot start the engine: {e}"))?;
    let log = host.log.clone().unwrap_or_else(|| PathBuf::from("(none)"));
    let deadline = Instant::now() + ENGINE_START_WAIT;
    loop {
        if runtime.block_on(answers(&client)) {
            lock(&host.restarts).answered();
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            // Another start may have won the lock meanwhile: ask once more.
            if runtime.block_on(answers(&client)) {
                return Ok(());
            }
            return Err(pure::start_failure(status.code(), &log));
        }
        if Instant::now() >= deadline {
            return Err(pure::start_failure(None, &log));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd_exe() -> PathBuf {
        std::env::var_os("ComSpec")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"))
    }

    fn wait(mut child: Child) -> std::process::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(st) = child.try_wait().unwrap() {
                return st;
            }
            assert!(Instant::now() < deadline, "child did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A started process writes to the log (dir created, appended), and a
    /// full log is moved aside first.
    #[test]
    fn detached_child_appends_to_the_log_and_rotates_a_full_one() {
        let t = tempfile::tempdir().unwrap();
        let log = pure::engine_log(&pure::log_dir(t.path()));
        let run = |word: &str| {
            let child =
                spawn_detached(&cmd_exe(), &["/d", "/c", "echo", word], Some(&log)).unwrap();
            assert!(wait(child).success());
        };
        run("first");
        run("second");
        let text = fs::read_to_string(&log).unwrap();
        assert!(
            text.contains("first") && text.contains("second"),
            "{text:?}"
        );

        fs::write(&log, vec![b'x'; pure::MAX_LOG_BYTES as usize]).unwrap();
        run("third");
        let old = fs::read(pure::previous_log(&log)).unwrap();
        assert_eq!(old.len() as u64, pure::MAX_LOG_BYTES);
        let text = fs::read_to_string(&log).unwrap();
        assert!(text.contains("third") && !text.contains('x'), "{text:?}");
    }

    #[test]
    fn without_a_log_the_output_is_dropped() {
        let child = spawn_detached(&cmd_exe(), &["/d", "/c", "exit", "3"], None).unwrap();
        assert_eq!(wait(child).code(), Some(3));
    }

    #[test]
    fn engine_log_is_under_local_app_data() {
        // The test process's own LOCALAPPDATA (read only).
        if let Some(base) = std::env::var_os("LOCALAPPDATA") {
            let log = engine_log().unwrap();
            assert!(log.starts_with(base), "{}", log.display());
            assert!(
                log.ends_with(r"Nestwork\Logs\engine.log"),
                "{}",
                log.display()
            );
        }
    }
}
