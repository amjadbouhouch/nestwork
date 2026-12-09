//! Windows (X-WA1): what the tray app does instead of the two LaunchAgents.
//! Pure, built and tested on every OS; nest-app does the registry, file and
//! process work (`crates/nest-app/src/agents_windows.rs`, `engine_host.rs`).
//!
//! - "Open at login" is one value, [`RUN_VALUE`], under the user's
//!   [`RUN_KEY`] (`HKEY_CURRENT_USER`): `"<app exe>" --autostart`. Windows
//!   starts what that value names when the user signs in. A value of that
//!   name that Nestwork did not write is never changed or removed
//!   ([`RunState::Foreign`]); one that names another `nestwork-app.exe`
//!   (the app was moved or reinstalled elsewhere) is repaired on start.
//! - The engine: the tray app starts `<app exe> --engine` (what
//!   `nestwork daemon` runs) when the engine does not answer, and starts it
//!   again with a growing pause while it keeps not answering
//!   ([`EngineRestarts`]). The engine is its own process: quitting the app
//!   leaves it running, and the next app start finds it. Its output goes to
//!   [`engine_log`]; the app's own errors to [`app_log`].

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The user's Run key, under `HKEY_CURRENT_USER`.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Our value's name under [`RUN_KEY`].
pub const RUN_VALUE: &str = "Nestwork";

/// The argument the Run value passes: the app was started at sign-in (the
/// macOS app agent passes the same, `super::AUTOSTART_ARG`; install.ps1's
/// tests read this line).
pub const AUTOSTART_ARG: &str = "--autostart";

/// The argument that runs the engine headless.
pub const ENGINE_ARG: &str = "--engine";

/// The app's file name; a Run value naming another file is not ours.
pub const APP_EXE_NAME: &str = "nestwork-app.exe";

/// Longest Run command written, in UTF-16 units: Microsoft's guidance for
/// the Run keys is a command line of at most 260 characters ("Run and
/// RunOnce Registry Keys", learn.microsoft.com).
pub const MAX_RUN_COMMAND: usize = 260;

/// Largest Run value read back, in bytes (a value is UTF-16; ours is at
/// most [`MAX_RUN_COMMAND`] units).
pub const MAX_RUN_VALUE_BYTES: usize = 64 * 1024;

/// Why no Run command can be made for an exe path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// Not valid Unicode: the value could not name it.
    NotUnicode(PathBuf),
    /// Not an absolute path on a drive (`C:\…`): relative, or a share
    /// (`\\server\share\…`) or device path (`\\.\…`, `\\?\…`) the Run
    /// value never names (it would run from there at every sign-in).
    NotAbsolute(PathBuf),
    /// A quote or a control character (no Windows file name has either).
    BadChar(PathBuf),
    /// Longer than [`MAX_RUN_COMMAND`].
    TooLong(PathBuf),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::NotUnicode(p) => write!(f, "path is not valid Unicode: {}", p.display()),
            RunError::NotAbsolute(p) => write!(
                f,
                "path is not on a drive of this PC (C:\\…): {}",
                p.display()
            ),
            RunError::BadChar(p) => {
                write!(
                    f,
                    "path has a quote or control character: {:?}",
                    p.display()
                )
            }
            RunError::TooLong(p) => write!(
                f,
                "path is too long for Windows to start at sign-in (the command may have at most {MAX_RUN_COMMAND} characters): {}",
                p.display()
            ),
        }
    }
}

impl std::error::Error for RunError {}

/// `C:\…` (or `C:/…`), by text (pure: `Path::is_absolute` asks the host
/// OS, and these tests run on macOS and Linux too). Shares (`\\server\…`)
/// and device paths (`\\.\…`, `\\?\…`) are refused: [`plain_exe_path`]
/// turns `\\?\C:\…` into `C:\…` first.
fn is_windows_absolute(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

/// `\\?\C:\…` → `C:\…` (the form `std::env::current_exe` may give); any
/// other path as it is (a `\\?\UNC\…` share stays as it is and is refused
/// by [`run_command`]).
pub fn plain_exe_path(exe: &Path) -> PathBuf {
    match exe.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if is_windows_absolute(rest) => PathBuf::from(rest),
        _ => exe.to_path_buf(),
    }
}

/// The Run value's data for `exe`: `"<exe>" --autostart`.
pub fn run_command(exe: &Path) -> Result<String, RunError> {
    let s = exe
        .to_str()
        .ok_or_else(|| RunError::NotUnicode(exe.into()))?;
    if !is_windows_absolute(s) {
        return Err(RunError::NotAbsolute(exe.into()));
    }
    if s.chars().any(|c| c == '"' || c.is_control()) {
        return Err(RunError::BadChar(exe.into()));
    }
    let cmd = format!("\"{s}\" {AUTOSTART_ARG}");
    if cmd.encode_utf16().count() > MAX_RUN_COMMAND {
        return Err(RunError::TooLong(exe.into()));
    }
    Ok(cmd)
}

/// The exe a Run value of ours names: exactly `"<path>" --autostart`, the
/// path ending in [`APP_EXE_NAME`] (any case: Windows file names are not
/// case-sensitive). `None` for anything else.
pub fn parse_run_command(data: &str) -> Option<PathBuf> {
    let rest = data.strip_prefix('"')?;
    let (path, args) = rest.split_once('"')?;
    if args != format!(" {AUTOSTART_ARG}") || !is_windows_absolute(path) {
        return None;
    }
    let name = path.rsplit(['\\', '/']).next()?;
    name.eq_ignore_ascii_case(APP_EXE_NAME)
        .then(|| PathBuf::from(path))
}

/// The Run value on disk vs. the one for this exe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunState {
    /// No value named [`RUN_VALUE`].
    Missing,
    /// Ours, naming this exe.
    Current,
    /// Ours, naming another `nestwork-app.exe` (moved or reinstalled).
    Stale { exe: PathBuf },
    /// A value of that name we did not write (or one that is not a string):
    /// never changed or removed.
    Foreign,
}

impl RunState {
    /// "Open at login" is on.
    pub fn is_ours(&self) -> bool {
        matches!(self, RunState::Current | RunState::Stale { .. })
    }
}

/// Compare the value read back (`None`: no value; `Some(None)`: a value
/// that is not a string) with `expected` ([`run_command`]).
pub fn classify(existing: Option<Option<&str>>, expected: &str) -> RunState {
    match existing {
        None => RunState::Missing,
        Some(Some(data)) if data == expected => RunState::Current,
        Some(Some(data)) => match parse_run_command(data) {
            Some(exe) => RunState::Stale { exe },
            None => RunState::Foreign,
        },
        Some(None) => RunState::Foreign,
    }
}

/// What a start of the app does with the Run value: rewrite it only when it
/// is ours and names another exe.
pub fn needs_repair(state: &RunState) -> bool {
    matches!(state, RunState::Stale { .. })
}

// ---------------------------------------------------------------------------
// Logs

/// `%LOCALAPPDATA%\Nestwork\Logs`, from the value of `LOCALAPPDATA`.
pub fn log_dir(local_app_data: &Path) -> PathBuf {
    local_app_data.join("Nestwork").join("Logs")
}

/// The engine's log in [`log_dir`] (stdout and stderr both go there).
pub fn engine_log(log_dir: &Path) -> PathBuf {
    log_dir.join(super::Agent::Engine.log_name())
}

/// The tray app's own log in [`log_dir`]: the app is a GUI exe with no
/// console, so what it cannot do (start the engine, check Open at login)
/// is written here as well as to stderr.
pub fn app_log(log_dir: &Path) -> PathBuf {
    log_dir.join("app.log")
}

/// The log before the last [`rotate_log`]: `engine.log.1`, `app.log.1`.
pub fn previous_log(log: &Path) -> PathBuf {
    let mut name = log.file_name().unwrap_or_default().to_owned();
    name.push(".1");
    log.with_file_name(name)
}

/// A log is moved aside ([`previous_log`], replacing the one before) when it
/// has reached this size: the engine log when an engine starts, the app log
/// before a line is added.
pub const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// Move the log aside before writing to it again.
pub fn rotate_log(len: u64) -> bool {
    len >= MAX_LOG_BYTES
}

// ---------------------------------------------------------------------------
// Engine hosting

/// How often the app asks whether the engine answers.
pub const ENGINE_CHECK_EVERY: Duration = Duration::from_secs(5);

/// Pause after the first start that did not bring the engine up; doubled
/// after each further one, up to [`ENGINE_RESTART_MAX`].
pub const ENGINE_RESTART_FIRST: Duration = Duration::from_secs(5);

/// Longest pause between two starts.
pub const ENGINE_RESTART_MAX: Duration = Duration::from_secs(60);

/// How long "Restart engine" waits for a started engine to answer.
pub const ENGINE_START_WAIT: Duration = Duration::from_secs(15);

/// When the app starts the engine. A start right away when the engine stops
/// answering (it was killed or crashed: restarted within one
/// [`ENGINE_CHECK_EVERY`]); while it keeps not answering, starts at most
/// every [`ENGINE_RESTART_FIRST`], doubling up to [`ENGINE_RESTART_MAX`], so
/// an engine that cannot start (an unusable home) is not started in a loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineRestarts {
    /// No start before this.
    not_before: Option<Instant>,
    /// The pause after the next start.
    pause: Duration,
}

impl Default for EngineRestarts {
    fn default() -> Self {
        Self::new()
    }
}

impl EngineRestarts {
    pub fn new() -> Self {
        EngineRestarts {
            not_before: None,
            pause: ENGINE_RESTART_FIRST,
        }
    }

    /// The engine answered: the next time it does not, it is started at once.
    pub fn answered(&mut self) {
        *self = Self::new();
    }

    /// The engine did not answer at `now`: true when the app should start
    /// it now (the start is then counted).
    pub fn due(&mut self, now: Instant) -> bool {
        if self.not_before.is_some_and(|t| now < t) {
            return false;
        }
        self.not_before = Some(now + self.pause);
        self.pause = (self.pause * 2).min(ENGINE_RESTART_MAX);
        true
    }

    /// "Restart engine": start now, whatever the pause.
    pub fn start_now(&mut self, now: Instant) {
        self.not_before = None;
        let _ = self.due(now);
    }
}

/// How a started engine that never answered ended, for "Restart engine"
/// (one line; `log` is the engine log's path).
pub fn start_failure(exit_code: Option<i32>, log: &Path) -> String {
    match exit_code {
        // headless.rs: another engine holds this home's lock.
        // Short enough for the menu's cap (`view::MAX_ERROR_CHARS`).
        Some(0) => "another engine holds this home's lock but does not answer; \
             end it in Task Manager, then try again"
            .to_owned(),
        Some(code) => format!(
            "the engine stopped (exit {code}); its log is {}",
            log.display()
        ),
        None => format!(
            "the engine did not answer within {} s; its log is {}",
            ENGINE_START_WAIT.as_secs(),
            log.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Users\me\AppData\Local\Programs\Nestwork\nestwork-app.exe";

    #[test]
    fn run_command_quotes_the_exe_and_adds_autostart() {
        assert_eq!(
            run_command(Path::new(EXE)).unwrap(),
            format!("\"{EXE}\" --autostart")
        );
        // Spaces are fine inside the quotes.
        let spaced = r"C:\Program Files\Nest work\nestwork-app.exe";
        assert_eq!(
            run_command(Path::new(spaced)).unwrap(),
            format!("\"{spaced}\" --autostart")
        );
        assert_eq!(
            run_command(Path::new(r"D:/Apps/nestwork-app.exe")).unwrap(),
            r#""D:/Apps/nestwork-app.exe" --autostart"#
        );
    }

    #[test]
    fn shares_and_device_paths_are_never_run_at_sign_in() {
        for p in [
            r"\\server\share\nestwork-app.exe",
            r"//server/share/nestwork-app.exe",
            r"\\?\UNC\server\share\nestwork-app.exe",
            r"\\.\C:\Nestwork\nestwork-app.exe",
            r"\\?\C:\Nestwork\nestwork-app.exe",
            r"\\?\GLOBALROOT\Device\HarddiskVolume3\nestwork-app.exe",
            r"\\.\pipe\nestwork-app.exe",
            r"\nestwork-app.exe",
            r"C:nestwork-app.exe",
        ] {
            assert_eq!(
                run_command(Path::new(p)),
                Err(RunError::NotAbsolute(p.into())),
                "{p}"
            );
            assert_eq!(
                parse_run_command(&format!("\"{p}\" --autostart")),
                None,
                "{p}"
            );
        }
    }

    #[test]
    fn a_verbatim_drive_path_is_made_plain_first() {
        let verbatim = format!(r"\\?\{EXE}");
        assert_eq!(plain_exe_path(Path::new(&verbatim)), PathBuf::from(EXE));
        assert_eq!(
            run_command(&plain_exe_path(Path::new(&verbatim))).unwrap(),
            format!("\"{EXE}\" --autostart")
        );
        assert_eq!(plain_exe_path(Path::new(EXE)), PathBuf::from(EXE));
        for kept in [
            r"\\?\UNC\server\share\nestwork-app.exe",
            r"\\?\GLOBALROOT\Device\x\nestwork-app.exe",
            r"\\server\share\nestwork-app.exe",
            r"\\?\nestwork-app.exe",
        ] {
            assert_eq!(plain_exe_path(Path::new(kept)), PathBuf::from(kept));
            assert!(
                run_command(&plain_exe_path(Path::new(kept))).is_err(),
                "{kept}"
            );
        }
    }

    #[test]
    fn run_command_refuses_what_windows_could_not_start() {
        for p in [
            "nestwork-app.exe",
            r"Nestwork\nestwork-app.exe",
            "/usr/bin/x",
        ] {
            assert_eq!(
                run_command(Path::new(p)),
                Err(RunError::NotAbsolute(p.into())),
                "{p}"
            );
        }
        for p in [r#"C:\a"b\nestwork-app.exe"#, "C:\\a\nb\\nestwork-app.exe"] {
            assert_eq!(
                run_command(Path::new(p)),
                Err(RunError::BadChar(p.into())),
                "{p:?}"
            );
        }
        // 260 units in all: `"` + path + `" --autostart` (14 more).
        let fits = format!(r"C:\{}\nestwork-app.exe", "a".repeat(260 - 14 - 20));
        assert_eq!(
            run_command(Path::new(&fits))
                .unwrap()
                .encode_utf16()
                .count(),
            260
        );
        let long = format!(r"C:\{}\nestwork-app.exe", "a".repeat(260 - 14 - 19));
        assert_eq!(
            run_command(Path::new(&long)),
            Err(RunError::TooLong(long.clone().into()))
        );
        assert!(RunError::TooLong(long.into()).to_string().contains("260"));
    }

    #[test]
    fn parse_accepts_only_our_exact_form() {
        let ours = format!("\"{EXE}\" --autostart");
        assert_eq!(parse_run_command(&ours), Some(PathBuf::from(EXE)));
        let upper = r#""D:\Apps\NESTWORK-APP.EXE" --autostart"#;
        assert_eq!(
            parse_run_command(upper),
            Some(PathBuf::from(r"D:\Apps\NESTWORK-APP.EXE"))
        );
        for other in [
            String::new(),
            EXE.to_owned(),                               // no quotes, no arg
            format!("\"{EXE}\""),                         // no arg
            format!("\"{EXE}\" --autostart --engine"),    // more args
            format!("\"{EXE}\"  --autostart"),            // other spacing
            format!("{EXE} --autostart"),                 // unquoted
            r#""C:\x\other.exe" --autostart"#.to_owned(), // another program
            r#""C:\x\nestwork-app.exe.bak" --autostart"#.to_owned(),
            r#""nestwork-app.exe" --autostart"#.to_owned(), // relative
            r#""C:\x\nestwork-app.exe" --autostart"#.replace('"', "'"),
        ] {
            assert_eq!(parse_run_command(&other), None, "{other:?}");
        }
    }

    #[test]
    fn classify_tells_ours_from_foreign() {
        let expected = run_command(Path::new(EXE)).unwrap();
        assert_eq!(classify(None, &expected), RunState::Missing);
        assert_eq!(
            classify(Some(Some(&expected)), &expected),
            RunState::Current
        );
        let moved = r#""D:\Old\nestwork-app.exe" --autostart"#;
        let state = classify(Some(Some(moved)), &expected);
        assert_eq!(
            state,
            RunState::Stale {
                exe: r"D:\Old\nestwork-app.exe".into()
            }
        );
        assert!(state.is_ours() && needs_repair(&state));
        for foreign in [
            Some(Some(r"C:\Tools\nestwork-sync.exe /background")),
            Some(None),
        ] {
            let s = classify(foreign, &expected);
            assert_eq!(s, RunState::Foreign);
            assert!(!s.is_ours() && !needs_repair(&s));
        }
        assert!(RunState::Current.is_ours() && !needs_repair(&RunState::Current));
        assert!(!RunState::Missing.is_ours() && !needs_repair(&RunState::Missing));
    }

    #[test]
    fn logs_live_under_local_app_data() {
        let dir = log_dir(Path::new(r"C:\Users\me\AppData\Local"));
        assert_eq!(
            dir,
            Path::new(r"C:\Users\me\AppData\Local")
                .join("Nestwork")
                .join("Logs")
        );
        let log = engine_log(&dir);
        assert_eq!(log, dir.join("engine.log"));
        assert_eq!(previous_log(&log), dir.join("engine.log.1"));
        let app = app_log(&dir);
        assert_eq!(app, dir.join("app.log"));
        assert_eq!(previous_log(&app), dir.join("app.log.1"));
        assert!(!rotate_log(MAX_LOG_BYTES - 1));
        assert!(rotate_log(MAX_LOG_BYTES));
    }

    #[test]
    fn engine_restarts_at_once_then_backs_off_to_a_minute() {
        let t0 = Instant::now();
        let mut r = EngineRestarts::new();
        // Stops answering: started at once.
        assert!(r.due(t0));
        // Still down at the next checks: waits the pause, doubling.
        let mut t = t0;
        let mut pauses = Vec::new();
        let mut last_start = t0;
        while pauses.len() < 6 {
            t += ENGINE_CHECK_EVERY;
            if r.due(t) {
                pauses.push(t - last_start);
                last_start = t;
            }
        }
        let secs: Vec<u64> = pauses.iter().map(Duration::as_secs).collect();
        assert_eq!(secs, [5, 10, 20, 40, 60, 60]);
        // Answers again: the next failure starts it at once.
        r.answered();
        assert!(r.due(t + Duration::from_millis(1)));
        assert!(!r.due(t + Duration::from_millis(2)));
    }

    #[test]
    fn restart_engine_starts_now_whatever_the_pause() {
        let t0 = Instant::now();
        let mut r = EngineRestarts::new();
        for i in 0..5 {
            let _ = r.due(t0 + ENGINE_RESTART_MAX * i);
        }
        let t = t0 + ENGINE_RESTART_MAX * 4 + Duration::from_secs(1);
        assert!(!r.due(t), "in a pause");
        r.start_now(t);
        // That start counted: the next one waits again.
        assert!(!r.due(t + Duration::from_secs(1)));
    }

    #[test]
    fn start_failure_says_what_happened() {
        let log = Path::new(r"C:\L\engine.log");
        let held = start_failure(Some(0), log);
        assert!(held.contains("holds this home's lock"), "{held}");
        assert!(!held.contains('\n'));
        assert!(
            held.chars().count() <= crate::view::MAX_ERROR_CHARS,
            "{held}"
        );
        assert_eq!(
            start_failure(Some(1), log),
            format!("the engine stopped (exit 1); its log is {}", log.display())
        );
        let slow = start_failure(None, log);
        assert!(
            slow.contains("within 15 s") && slow.contains("engine.log"),
            "{slow}"
        );
    }
}
