//! Where Nestwork keeps its files.
//!
//! Default home: `~/.nestwork`. Tests and side-by-side engines set `NEST_HOME`
//! to an absolute directory; then every path lives under it.
//!
//! Resolving paths touches nothing on disk. Creating the directories (0700,
//! refuse symlinks) is the job of the code that writes into them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::error::{NestError, Result};

/// Env var that overrides the Nestwork home directory.
pub const NEST_HOME_ENV: &str = "NEST_HOME";

/// Env var that overrides the Rayfish daemon socket path (tests, unusual installs).
/// Read by the Rayfish client (slice S1), never at startup.
pub const NEST_RAY_SOCKET_ENV: &str = "NEST_RAY_SOCKET";

/// Name of the home directory under the user's home when `NEST_HOME` is unset.
pub const DEFAULT_DIR_NAME: &str = ".nestwork";

/// All on-disk locations of one engine, derived from one absolute home directory.
/// Every constructor checks that the home is absolute, so every path is too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    home: PathBuf,
}

impl Paths {
    /// Paths from the process environment: `NEST_HOME`, else `$HOME/.nestwork`.
    pub fn from_env() -> Result<Self> {
        Self::resolve(std::env::var_os(NEST_HOME_ENV), std::env::home_dir())
    }

    /// Pure resolution rule behind [`Paths::from_env`].
    ///
    /// - `nest_home` set and non-empty: used as is; must be absolute.
    /// - otherwise: `<user_home>/.nestwork`; `user_home` must be known and absolute.
    pub fn resolve(nest_home: Option<OsString>, user_home: Option<PathBuf>) -> Result<Self> {
        if let Some(dir) = nest_home.filter(|v| !v.is_empty()) {
            let dir = PathBuf::from(dir);
            if !dir.is_absolute() {
                return Err(NestError::Config(format!(
                    "{NEST_HOME_ENV} must be an absolute path, got {}",
                    dir.display()
                )));
            }
            return Self::at(dir);
        }
        match user_home {
            Some(home) if home.is_absolute() => Self::at(home.join(DEFAULT_DIR_NAME)),
            _ => Err(NestError::Config(format!(
                "cannot find your home directory; set HOME or {NEST_HOME_ENV}"
            ))),
        }
    }

    /// Paths rooted at an explicit home directory, which must be absolute.
    pub fn at(home: impl Into<PathBuf>) -> Result<Self> {
        let home = home.into();
        if !home.is_absolute() {
            return Err(NestError::Config(format!(
                "Nestwork home must be an absolute path, got {}",
                home.display()
            )));
        }
        Ok(Self { home })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// User settings (per-peer login user, ray socket override, …).
    pub fn config_file(&self) -> PathBuf {
        self.home.join("config.toml")
    }

    /// This machine's Ed25519 identity. Secret: 0600.
    pub fn identity_key(&self) -> PathBuf {
        self.home.join("identity.key")
    }

    /// Approved and pending engines. 0600.
    pub fn approvals(&self) -> PathBuf {
        self.home.join("approvals.toml")
    }

    /// Cross-process lock taken around every read-modify-write of
    /// [`Paths::approvals`] (engine and CLI). Holds no data. 0600.
    pub fn approvals_lock(&self) -> PathBuf {
        self.home.join("approvals.lock")
    }

    /// Pinned SSH host keys per Rayfish endpoint id. 0600.
    pub fn known_peers(&self) -> PathBuf {
        self.home.join("known_peers.toml")
    }

    /// Clipboard settings the engine keeps across restarts (`clip auto on|off`). 0600.
    pub fn clip_settings(&self) -> PathBuf {
        self.home.join("clip.toml")
    }

    /// File settings the engine reads at every check (`nestwork files
    /// approval on|off`, the Files page's "Require approval" switch; F-2).
    /// 0600.
    pub fn files_settings(&self) -> PathBuf {
        self.home.join("files.toml")
    }

    /// Offers of receives the user canceled (F-3): the engine never saves
    /// one on its own and rejects it again until Rayfish drops it. 0600.
    pub fn files_canceled(&self) -> PathBuf {
        self.home.join("files-canceled.toml")
    }

    /// Runtime directory for sockets and the lock file. 0700.
    pub fn run_dir(&self) -> PathBuf {
        self.home.join("run")
    }

    /// Local control socket (CLI ↔ engine). 0600.
    pub fn control_socket(&self) -> PathBuf {
        self.run_dir().join("control.sock")
    }

    /// Windows: which named pipe the engine serves and its pid (`{ name, pid }`,
    /// msgpack; private file). The control pipe itself has a random name per
    /// engine start (`control::transport::pipe`).
    #[cfg(windows)]
    pub fn control_pipe(&self) -> PathBuf {
        self.run_dir().join("control.pipe")
    }

    /// nest-link socket reached by peers over mesh SSH streamlocal. 0600.
    pub fn link_socket(&self) -> PathBuf {
        self.run_dir().join("link.sock")
    }

    /// Single-instance lock of `nestwork daemon`.
    pub fn engine_lock(&self) -> PathBuf {
        self.run_dir().join("engine.lock")
    }

    /// Single-instance lock of the menu bar app (`Nestwork.app`). Holds no data. 0600.
    pub fn app_lock(&self) -> PathBuf {
        self.run_dir().join("app.lock")
    }

    /// An empty file a second start of the app creates to ask the running app
    /// to open its main window (M-R3, `control::server::AppLock`). Holds no
    /// data. Owner-only: 0600 on Unix, the private DACL on Windows.
    pub fn app_open_request(&self) -> PathBuf {
        self.run_dir().join("app.open")
    }

    /// Every path above, for checks that must cover all of them.
    pub fn all(&self) -> Vec<PathBuf> {
        #[cfg_attr(unix, allow(unused_mut))]
        let mut all = vec![
            self.config_file(),
            self.identity_key(),
            self.approvals(),
            self.approvals_lock(),
            self.known_peers(),
            self.clip_settings(),
            self.files_settings(),
            self.files_canceled(),
            self.run_dir(),
            self.control_socket(),
            self.link_socket(),
            self.engine_lock(),
            self.app_lock(),
            self.app_open_request(),
        ];
        #[cfg(windows)]
        all.push(self.control_pipe());
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `p` (written Unix style) as an absolute path on this OS: Windows
    /// needs a drive for a path to be absolute.
    fn abs(p: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!("C:{p}"))
        } else {
            PathBuf::from(p)
        }
    }

    #[test]
    fn nest_home_unset_uses_dot_nestwork_in_user_home() {
        let p = Paths::resolve(None, Some(abs("/Users/alice"))).unwrap();
        assert_eq!(p.home(), abs("/Users/alice/.nestwork"));
        assert_eq!(p.identity_key(), abs("/Users/alice/.nestwork/identity.key"));
        assert_eq!(
            p.control_socket(),
            abs("/Users/alice/.nestwork/run/control.sock")
        );
    }

    #[test]
    fn nest_home_empty_counts_as_unset() {
        let p = Paths::resolve(Some("".into()), Some(abs("/home/bob"))).unwrap();
        assert_eq!(p.home(), abs("/home/bob/.nestwork"));
    }

    #[test]
    fn nest_home_set_puts_every_path_under_it() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Paths::resolve(Some(tmp.path().into()), Some(abs("/home/bob"))).unwrap();
        assert_eq!(p.home(), tmp.path());
        for path in p.all() {
            assert!(path.starts_with(tmp.path()), "{} escapes", path.display());
        }
        // Resolving creates nothing.
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn nest_home_with_spaces_is_kept_verbatim() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("my nest home");
        let p = Paths::resolve(Some(dir.clone().into()), None).unwrap();
        assert_eq!(p.home(), dir);
        assert_eq!(p.approvals(), dir.join("approvals.toml"));
        assert_eq!(
            p.link_socket(),
            tmp.path().join("my nest home/run/link.sock")
        );
    }

    #[test]
    fn relative_nest_home_is_rejected() {
        let err = Paths::resolve(Some("rel/dir".into()), Some(abs("/h"))).unwrap_err();
        assert!(matches!(err, NestError::Config(m) if m.contains("absolute")));
    }

    #[test]
    fn at_rejects_relative_home() {
        assert!(matches!(
            Paths::at("relative/home"),
            Err(NestError::Config(m)) if m.contains("absolute")
        ));
        assert!(Paths::at(abs("/abs/home")).is_ok());
    }

    #[test]
    fn missing_user_home_is_an_error() {
        assert!(matches!(
            Paths::resolve(None, None),
            Err(NestError::Config(_))
        ));
        assert!(matches!(
            Paths::resolve(None, Some("relative".into())),
            Err(NestError::Config(_))
        ));
    }

    /// Checks `from_env` against the real process environment. Changing env
    /// vars in-process needs `unsafe` (edition 2024), so the test re-runs
    /// itself as a child process with the env it wants.
    #[test]
    fn from_env_reads_nest_home_and_home() {
        const CHILD: &str = "NEST_CONFIG_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            println!("HOME_IS={}", Paths::from_env().unwrap().home().display());
            return;
        }
        let run = |nest_home: Option<&Path>, home: &Path| {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "config::tests::from_env_reads_nest_home_and_home",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env("HOME", home)
            // Windows: `home_dir` reads USERPROFILE.
            .env("USERPROFILE", home)
            .env_remove(NEST_HOME_ENV);
            if let Some(dir) = nest_home {
                cmd.env(NEST_HOME_ENV, dir);
            }
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "{out:?}");
            let stdout = String::from_utf8(out.stdout).unwrap();
            let line = stdout
                .lines()
                .find_map(|l| l.split_once("HOME_IS=").map(|(_, home)| home))
                .unwrap_or_else(|| panic!("no HOME_IS line in {stdout}"))
                .to_owned();
            PathBuf::from(line)
        };

        let tmp = tempfile::tempdir().unwrap();
        let user_home = tmp.path().join("user home");
        let nest_home = tmp.path().join("nest home");

        assert_eq!(run(None, &user_home), user_home.join(".nestwork"));
        assert_eq!(run(Some(&nest_home), &user_home), nest_home);
        // Nothing was created by resolving.
        assert!(!user_home.exists());
        assert!(!nest_home.exists());
    }
}
