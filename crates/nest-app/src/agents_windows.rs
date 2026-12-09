//! "Open at login" on Windows (X-WA1): one value, `Nestwork`, under the
//! user's Run key (`HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run`),
//! whose data is `"<this exe>" --autostart`. The text and every decision
//! come from `nest_ui::agents::windows` (pure, tested on every OS); this file
//! does the registry work only, through `windows-registry`'s safe API.
//!
//! - A value of that name that Nestwork did not write is never changed or
//!   removed (`RunState::Foreign`); "Open at login" then reads as off and
//!   turning it on fails with a clear line.
//! - A value of ours naming another `nestwork-app.exe` (the app was moved
//!   or reinstalled elsewhere) is rewritten when the app starts
//!   ([`repair_in_background`]).
//! - Only `HKEY_CURRENT_USER`: nothing here needs administrator rights.
//!   Tests use a key of their own under `HKEY_CURRENT_USER\Software`
//!   (removed after), never the Run key.
//!
//! Same API as the macOS `agents.rs` for what `actions.rs` calls. All
//! functions block (registry calls); call them off the UI thread.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use nest_ui::agents::windows::{
    self as pure, MAX_RUN_VALUE_BYTES, RUN_KEY, RUN_VALUE, RunError, RunState,
};
use windows_registry::{CURRENT_USER, Key, Type};

use crate::logs;

/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)`: no such key or value.
const NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

#[derive(Debug)]
pub enum AgentError {
    /// A `Nestwork` Run value we did not write.
    NotOurs,
    Run(RunError),
    /// A registry call failed (`what`: the step; the system's message).
    Registry {
        what: &'static str,
        message: String,
    },
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // At most `nest_ui::view::MAX_ERROR_CHARS` (the menu's cap).
            AgentError::NotOurs => write!(
                f,
                "the Run key has a {RUN_VALUE} entry that Nestwork did not write; remove it, then try again"
            ),
            AgentError::Run(e) => write!(f, "{e}"),
            AgentError::Registry { what, message } => {
                write!(f, "cannot {what} the sign-in entry: {message}")
            }
        }
    }
}

impl std::error::Error for AgentError {}

impl From<RunError> for AgentError {
    fn from(e: RunError) -> Self {
        AgentError::Run(e)
    }
}

pub type Result<T, E = AgentError> = std::result::Result<T, E>;

fn registry(what: &'static str) -> impl FnOnce(windows_registry::Result<()>) -> Result<()> {
    move |r| {
        r.map_err(|e| AgentError::Registry {
            what,
            message: e.message(),
        })
    }
}

/// This executable, without a `\\?\` prefix (`\\?\C:\…` becomes `C:\…`):
/// what the Run value names must be a plain path on a drive. A share or
/// device path stays as it is, and `run_command` refuses it.
pub fn current_exe() -> io::Result<PathBuf> {
    std::env::current_exe().map(|exe| pure::plain_exe_path(&exe))
}

/// The user's Run value.
#[derive(Debug, Clone)]
pub struct Agents {
    /// Under `HKEY_CURRENT_USER`: [`RUN_KEY`]; a test key in tests.
    key: String,
}

impl Agents {
    /// The real Run key of this user.
    pub fn for_user() -> Result<Self> {
        Ok(Self::at(RUN_KEY))
    }

    /// Another key under `HKEY_CURRENT_USER` (tests).
    fn at(key: &str) -> Self {
        Agents {
            key: key.to_owned(),
        }
    }

    /// The value now: `None` when there is none (or no key), `Some(None)`
    /// when it is not a plain string or is too large to be ours.
    fn read(&self) -> Result<Option<Option<String>>> {
        let key = match CURRENT_USER.open(&self.key) {
            Ok(k) => k,
            Err(e) if e.code().0 == NOT_FOUND => return Ok(None),
            Err(e) => {
                return Err(AgentError::Registry {
                    what: "read",
                    message: e.message(),
                });
            }
        };
        let value = match key.get_value(RUN_VALUE) {
            Ok(v) => v,
            Err(e) if e.code().0 == NOT_FOUND => return Ok(None),
            Err(e) => {
                return Err(AgentError::Registry {
                    what: "read",
                    message: e.message(),
                });
            }
        };
        if value.ty() != Type::String || value.len() > MAX_RUN_VALUE_BYTES {
            return Ok(Some(None));
        }
        Ok(Some(String::try_from(value).ok()))
    }

    fn write_key(&self) -> Result<Key> {
        CURRENT_USER
            .options()
            .read()
            .write()
            .create()
            .open(&self.key)
            .map_err(|e| AgentError::Registry {
                what: "write",
                message: e.message(),
            })
    }

    /// The value on disk vs. the one for `exe`.
    pub fn state(&self, exe: &Path) -> Result<RunState> {
        let expected = pure::run_command(exe)?;
        let existing = self.read()?;
        Ok(pure::classify(
            existing.as_ref().map(|v| v.as_deref()),
            &expected,
        ))
    }

    /// "Open at login" is on: a value of ours (whatever exe it names;
    /// [`Agents::repair`] fixes that on start).
    pub fn open_at_login(&self) -> Result<bool> {
        Ok(self
            .read()?
            .flatten()
            .is_some_and(|data| pure::parse_run_command(&data).is_some()))
    }

    /// Write (on) or remove (off) the value for `exe`; a value we did not
    /// write is refused either way.
    pub fn set_open_at_login(&self, on: bool, exe: &Path) -> Result<()> {
        let command = pure::run_command(exe)?;
        let state = self.state(exe)?;
        match (on, state) {
            (_, RunState::Foreign) => Err(AgentError::NotOurs),
            (true, RunState::Current) | (false, RunState::Missing) => Ok(()),
            (true, RunState::Missing | RunState::Stale { .. }) => {
                registry("write")(self.write_key()?.set_string(RUN_VALUE, &command))
            }
            (false, RunState::Current | RunState::Stale { .. }) => {
                registry("remove")(self.write_key()?.remove_value(RUN_VALUE))
            }
        }
    }

    /// On start: point a value of ours that names another exe at `exe`.
    /// Returns whether it was rewritten.
    pub fn repair(&self, exe: &Path) -> Result<bool> {
        let state = self.state(exe)?;
        if !pure::needs_repair(&state) {
            return Ok(false);
        }
        let command = pure::run_command(exe)?;
        registry("write")(self.write_key()?.set_string(RUN_VALUE, &command))?;
        Ok(true)
    }
}

/// Repair the Run value on a background thread (registry calls must not
/// block the UI). Errors go to the app log (`logs.rs`).
pub fn repair_in_background() {
    std::thread::spawn(|| {
        let exe = match current_exe() {
            Ok(exe) => exe,
            Err(e) => {
                logs::error(format_args!(
                    "cannot find this app to check Open at login: {e}"
                ));
                return;
            }
        };
        match Agents::for_user().and_then(|a| a.repair(&exe)) {
            Ok(true) => logs::error(format_args!("Open at login now starts {}", exe.display())),
            Ok(false) => {}
            Err(e) => logs::error(format_args!("cannot check Open at login: {e}")),
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const EXE: &str = r"C:\Users\me\AppData\Local\Programs\Nestwork\nestwork-app.exe";

    /// A key of its own under `HKEY_CURRENT_USER\Software`, removed on drop.
    /// Never the Run key.
    struct TestKey {
        path: String,
    }

    impl TestKey {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let path = format!(
                r"Software\NestworkTest-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            );
            assert_ne!(path, RUN_KEY);
            let _ = CURRENT_USER.remove_tree(&path);
            TestKey { path }
        }

        fn agents(&self) -> Agents {
            Agents::at(&self.path)
        }

        fn key(&self) -> Key {
            CURRENT_USER.create(&self.path).unwrap()
        }

        fn value(&self) -> Option<String> {
            CURRENT_USER
                .open(&self.path)
                .ok()?
                .get_string(RUN_VALUE)
                .ok()
        }
    }

    impl Drop for TestKey {
        fn drop(&mut self) {
            let _ = CURRENT_USER.remove_tree(&self.path);
        }
    }

    #[test]
    fn for_user_is_the_run_key() {
        assert_eq!(Agents::for_user().unwrap().key, RUN_KEY);
    }

    /// The test binary's own path, as the app's would be: a plain drive
    /// path the Run value can name.
    #[test]
    fn current_exe_is_a_path_the_run_value_can_name() {
        let exe = current_exe().unwrap();
        assert!(
            !exe.to_string_lossy().starts_with(r"\\"),
            "{}",
            exe.display()
        );
        pure::run_command(&exe).unwrap();
    }

    #[test]
    fn on_writes_our_value_and_off_removes_it() {
        let t = TestKey::new();
        let a = t.agents();
        let exe = Path::new(EXE);
        // No key at all yet.
        assert!(!a.open_at_login().unwrap());
        assert_eq!(a.state(exe).unwrap(), RunState::Missing);
        a.set_open_at_login(false, exe).unwrap();

        a.set_open_at_login(true, exe).unwrap();
        assert_eq!(t.value().unwrap(), format!("\"{EXE}\" --autostart"));
        assert!(a.open_at_login().unwrap());
        assert_eq!(a.state(exe).unwrap(), RunState::Current);
        a.set_open_at_login(true, exe).unwrap();

        a.set_open_at_login(false, exe).unwrap();
        assert_eq!(t.value(), None);
        assert!(!a.open_at_login().unwrap());
    }

    #[test]
    fn a_value_of_ours_for_a_moved_exe_is_repaired_on_start() {
        let t = TestKey::new();
        let a = t.agents();
        let old = r#""D:\Old\nestwork-app.exe" --autostart"#;
        t.key().set_string(RUN_VALUE, old).unwrap();
        assert!(a.open_at_login().unwrap(), "ours, whatever exe");
        assert!(a.repair(Path::new(EXE)).unwrap());
        assert_eq!(t.value().unwrap(), format!("\"{EXE}\" --autostart"));
        assert!(!a.repair(Path::new(EXE)).unwrap(), "already current");
        // Off removes a stale value of ours too.
        t.key().set_string(RUN_VALUE, old).unwrap();
        a.set_open_at_login(false, Path::new(EXE)).unwrap();
        assert_eq!(t.value(), None);
    }

    #[test]
    fn a_foreign_value_is_never_changed_or_removed() {
        let t = TestKey::new();
        let a = t.agents();
        let exe = Path::new(EXE);
        let foreign = r"C:\Tools\other.exe /tray";
        t.key().set_string(RUN_VALUE, foreign).unwrap();
        assert!(!a.open_at_login().unwrap());
        for on in [true, false] {
            let err = a.set_open_at_login(on, exe).unwrap_err();
            assert!(matches!(err, AgentError::NotOurs), "{err}");
            assert!(err.to_string().contains("did not write"), "{err}");
            assert!(
                err.to_string().chars().count() <= nest_ui::view::MAX_ERROR_CHARS,
                "the menu would cut it: {err}"
            );
        }
        assert!(!a.repair(exe).unwrap());
        assert_eq!(t.value().unwrap(), foreign);

        // Not a plain string (REG_EXPAND_SZ): foreign as well.
        let t = TestKey::new();
        t.key()
            .set_expand_string(RUN_VALUE, format!("\"{EXE}\" --autostart"))
            .unwrap();
        let a = t.agents();
        assert!(!a.open_at_login().unwrap());
        assert!(matches!(
            a.set_open_at_login(false, exe),
            Err(AgentError::NotOurs)
        ));
        assert_eq!(a.state(exe).unwrap(), RunState::Foreign);
    }

    #[test]
    fn an_exe_windows_could_not_start_is_refused_before_any_write() {
        let t = TestKey::new();
        let a = t.agents();
        let err = a
            .set_open_at_login(true, Path::new("nestwork-app.exe"))
            .unwrap_err();
        assert!(
            matches!(err, AgentError::Run(RunError::NotAbsolute(_))),
            "{err}"
        );
        assert!(CURRENT_USER.open(&t.path).is_err(), "no key created");
    }
}
