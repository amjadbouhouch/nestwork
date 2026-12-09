//! What the app reports when something fails in the background (it cannot
//! start the engine, check Open at login, update the menu, …).
//!
//! - Always to stderr (macOS: the LaunchAgent's log; a terminal for
//!   `cargo run`).
//! - Windows (X-WA1): the app is a GUI exe with no console, so stderr is
//!   lost unless redirected; each line is also appended to
//!   `%LOCALAPPDATA%\Nestwork\Logs\app.log`, next to the engine log, moved to
//!   `app.log.1` at 1 MiB (`nest_ui::agents::windows`). Ids and paths only,
//!   like every log (AGENTS.md).

use std::fmt::Display;

/// Report one line: `Nestwork: <msg>`.
pub fn error(msg: impl Display) {
    let line = format!("Nestwork: {msg}");
    eprintln!("{line}");
    // Unit tests never write the user's log (startup_windows.rs runs the
    // binary with its own LOCALAPPDATA).
    #[cfg(all(windows, not(test)))]
    if let Some(log) = windows::app_log() {
        // Best effort: nowhere else to report a log that cannot be written.
        let _ = windows::append(&log, &line);
    }
}

#[cfg(windows)]
pub use windows::{engine_log, open_log};

#[cfg(windows)]
mod windows {
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};

    use nest_ui::agents::windows as pure;

    /// `%LOCALAPPDATA%\Nestwork\Logs`, when `LOCALAPPDATA` is an absolute path.
    fn log_dir() -> Option<PathBuf> {
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        base.is_absolute().then(|| pure::log_dir(&base))
    }

    /// `%LOCALAPPDATA%\Nestwork\Logs\engine.log`.
    pub fn engine_log() -> Option<PathBuf> {
        log_dir().map(|d| pure::engine_log(&d))
    }

    /// `%LOCALAPPDATA%\Nestwork\Logs\app.log`.
    pub fn app_log() -> Option<PathBuf> {
        log_dir().map(|d| pure::app_log(&d))
    }

    /// Open a log for appending (its folder created), moving a full one
    /// aside first.
    pub fn open_log(log: &Path) -> io::Result<File> {
        if let Some(dir) = log.parent() {
            fs::create_dir_all(dir)?;
        }
        if fs::metadata(log).is_ok_and(|m| pure::rotate_log(m.len())) {
            // Best effort: a failed move only means the log keeps growing.
            let _ = fs::rename(log, pure::previous_log(log));
        }
        OpenOptions::new().create(true).append(true).open(log)
    }

    /// Append `line` and a newline to `log`.
    pub fn append(log: &Path, line: &str) -> io::Result<()> {
        let mut f = open_log(log)?;
        f.write_all(format!("{line}\r\n").as_bytes())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn lines_are_appended_and_a_full_log_is_moved_aside() {
            let t = tempfile::tempdir().unwrap();
            let log = pure::app_log(&pure::log_dir(t.path()));
            append(&log, "Nestwork: one").unwrap();
            append(&log, "Nestwork: two").unwrap();
            assert_eq!(
                fs::read_to_string(&log).unwrap(),
                "Nestwork: one\r\nNestwork: two\r\n"
            );
            fs::write(&log, vec![b'x'; pure::MAX_LOG_BYTES as usize]).unwrap();
            append(&log, "Nestwork: three").unwrap();
            assert_eq!(
                fs::read(pure::previous_log(&log)).unwrap().len() as u64,
                pure::MAX_LOG_BYTES
            );
            assert_eq!(fs::read_to_string(&log).unwrap(), "Nestwork: three\r\n");
        }

        #[test]
        fn logs_are_under_local_app_data() {
            // The test process's own LOCALAPPDATA (read only).
            if let Some(base) = std::env::var_os("LOCALAPPDATA") {
                for (log, name) in [(engine_log(), "engine.log"), (app_log(), "app.log")] {
                    let log = log.unwrap();
                    assert!(log.starts_with(&base), "{}", log.display());
                    assert!(
                        log.ends_with(Path::new(r"Nestwork\Logs").join(name)),
                        "{}",
                        log.display()
                    );
                }
            }
        }
    }
}
