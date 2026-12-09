//! Install, repair and remove the two LaunchAgents (S-M4). Texts, argv and
//! every decision come from `nest_ui::agents`; this file does the file and
//! process work only.
//!
//! - Files: `~/Library/LaunchAgents` created if missing (refused if a
//!   symlink, not a dir, or not ours); a plist path that is a symlink is
//!   refused; writes are atomic (temp file in the same dir + rename); a file
//!   whose `Label` is not ours is never overwritten or removed.
//! - `launchctl`: `/bin/launchctl` with an argv (no shell), stdin closed,
//!   stderr capped, killed at a deadline.
//! - The app agent is never bootstrapped or booted out: bootstrapping it
//!   would start a second app now (RunAtLoad), and booting it out would stop
//!   this app if launchd started it. The file alone takes effect at the next
//!   login, which is what "Open at login" means.
//!
//! All functions block (file I/O, `launchctl`); call them off the UI thread.
//! Setup (S-M6) and the "Open at login" toggle (S-M5) are the callers of
//! the install/remove/toggle functions; until then only tests use them.
#![cfg_attr(
    not(test),
    allow(dead_code, reason = "install/remove/toggle are called from S-M5/S-M6")
)]

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nest_ui::agents::{self as pure, Agent, BootstrapNext, PlistError, PlistState};

/// `O_NOFOLLOW` on macOS (std has no constant without libc).
const O_NOFOLLOW: i32 = 0x0100;

/// Longest a `launchctl` call may take (they return in milliseconds).
const LAUNCHCTL_DEADLINE: Duration = Duration::from_secs(10);

/// Most of `launchctl`'s stderr kept for an error message.
const MAX_STDERR: u64 = 1024;
/// How long `launchctl` gets to hand over its stderr after it exited or was
/// killed (the pipe may outlive it in a leftover child process).
const STDERR_GRACE: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub enum AgentError {
    /// Running from an App Translocation path.
    Translocated,
    /// No home directory (HOME unset).
    NoHome,
    /// A path we must write or read is a symlink.
    Symlink(PathBuf),
    /// A file at our path that we did not write (another label), or a
    /// directory we may not use (not a dir, owned by someone else).
    NotOurs(PathBuf),
    Plist(PlistError),
    Io {
        path: PathBuf,
        err: io::Error,
    },
    /// `launchctl <args>` failed: exit code (None: signal or deadline) and
    /// the start of its stderr (labels and paths only; no secrets).
    Launchctl {
        args: String,
        code: Option<i32>,
        stderr: String,
    },
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgentError::Translocated => f.write_str(pure::TRANSLOCATED_MESSAGE),
            AgentError::NoHome => f.write_str("cannot find your home directory; set HOME"),
            AgentError::Symlink(p) => write!(f, "refusing {}: it is a symlink", p.display()),
            AgentError::NotOurs(p) => {
                write!(
                    f,
                    "refusing {}: it was not written by Nestwork",
                    p.display()
                )
            }
            AgentError::Plist(e) => write!(f, "cannot write a LaunchAgent: {e}"),
            AgentError::Io { path, err } => write!(f, "{}: {err}", path.display()),
            AgentError::Launchctl { args, code, stderr } => {
                match code {
                    Some(c) => write!(f, "launchctl {args} failed (exit {c})")?,
                    None => write!(f, "launchctl {args} did not finish")?,
                }
                if !stderr.trim().is_empty() {
                    write!(f, ": {}", stderr.trim())?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for AgentError {}

impl From<PlistError> for AgentError {
    fn from(e: PlistError) -> Self {
        AgentError::Plist(e)
    }
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> AgentError + '_ {
    move |err| AgentError::Io {
        path: path.to_owned(),
        err,
    }
}

pub type Result<T, E = AgentError> = std::result::Result<T, E>;

/// The current user's LaunchAgents.
#[derive(Debug, Clone)]
pub struct Agents {
    dir: PathBuf,
    logs: PathBuf,
    uid: u32,
    launchctl: PathBuf,
    deadline: Duration,
}

/// This executable, symlinks resolved (what the plists must point at).
pub fn current_exe() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(fs::canonicalize(&exe).unwrap_or(exe))
}

impl Agents {
    /// For this user: home as `nest_core::Paths` finds it (`$HOME`), real uid.
    pub fn for_user() -> Result<Self> {
        let home = std::env::home_dir()
            .filter(|h| h.is_absolute())
            .ok_or(AgentError::NoHome)?;
        Ok(Self {
            dir: pure::launch_agents_dir(&home),
            logs: pure::log_dir(&home),
            uid: rustix::process::getuid().as_raw(),
            launchctl: pure::LAUNCHCTL.into(),
            deadline: LAUNCHCTL_DEADLINE,
        })
    }

    pub fn plist_path(&self, agent: Agent) -> PathBuf {
        self.dir.join(agent.file_name())
    }

    /// The plist on disk vs. the one for `exe`.
    pub fn state(&self, agent: Agent, exe: &Path) -> Result<PlistState> {
        let expected = pure::plist(agent, exe, &self.logs)?;
        let path = self.plist_path(agent);
        let existing = read_plist(&path)?;
        Ok(pure::classify(agent, existing.as_deref(), &expected))
    }

    /// Setup (S-M6): write the engine agent for `exe` and load it. Already
    /// loaded with this plist → success.
    pub fn install_engine(&self, exe: &Path) -> Result<()> {
        if pure::is_translocated(exe) {
            return Err(AgentError::Translocated);
        }
        let text = pure::plist(Agent::Engine, exe, &self.logs)?;
        self.prepare_dirs()?;
        let path = self.plist_path(Agent::Engine);
        match pure::classify(Agent::Engine, read_plist(&path)?.as_deref(), &text) {
            PlistState::Foreign => Err(AgentError::NotOurs(path)),
            PlistState::Current => self.bootstrap(Agent::Engine),
            PlistState::Missing => {
                write_atomic(&path, &text)?;
                self.bootstrap(Agent::Engine)
            }
            PlistState::Stale { .. } => self.replace_engine(&path, &text),
        }
    }

    /// Stop the engine agent and delete its plist (only if ours).
    pub fn remove_engine(&self) -> Result<()> {
        let path = self.plist_path(Agent::Engine);
        if let Some(bytes) = read_plist(&path)? {
            if !label_is_ours(Agent::Engine, &bytes) {
                return Err(AgentError::NotOurs(path));
            }
            self.bootout(Agent::Engine)?;
            return fs::remove_file(&path).map_err(io_err(&path));
        }
        // No file: still unload a job of our label left loaded.
        self.bootout(Agent::Engine)
    }

    /// "Open at login" is on: our app plist exists (whatever exe it names;
    /// [`Agents::repair`] fixes that on start).
    pub fn open_at_login(&self) -> Result<bool> {
        let path = self.plist_path(Agent::App);
        Ok(read_plist(&path)?.is_some_and(|b| label_is_ours(Agent::App, &b)))
    }

    /// Turn "Open at login" on (write the app plist for `exe`) or off
    /// (delete it). No `launchctl`: see the module docs.
    pub fn set_open_at_login(&self, on: bool, exe: &Path) -> Result<()> {
        let path = self.plist_path(Agent::App);
        if on {
            if pure::is_translocated(exe) {
                return Err(AgentError::Translocated);
            }
            let text = pure::plist(Agent::App, exe, &self.logs)?;
            self.prepare_dirs()?;
            match pure::classify(Agent::App, read_plist(&path)?.as_deref(), &text) {
                PlistState::Foreign => Err(AgentError::NotOurs(path)),
                PlistState::Current => Ok(()),
                PlistState::Missing | PlistState::Stale { .. } => write_atomic(&path, &text),
            }
        } else {
            match read_plist(&path)? {
                None => Ok(()),
                Some(b) if label_is_ours(Agent::App, &b) => {
                    fs::remove_file(&path).map_err(io_err(&path))
                }
                Some(_) => Err(AgentError::NotOurs(path)),
            }
        }
    }

    /// On every app start: an agent plist of ours that differs from what
    /// this version writes (the app moved, or an older version wrote it,
    /// e.g. an app agent without `--autostart`, M-R3) is rewritten for `exe`; the engine agent is then
    /// booted out and bootstrapped again so launchd runs the new path.
    /// Missing plists stay missing (setup's job). Skipped for a translocated
    /// exe and for an exe outside an app bundle (`cargo run` must not repoint
    /// the installed app's agents). Returns the agents it rewrote.
    pub fn repair(&self, exe: &Path) -> Result<Vec<Agent>> {
        if pure::is_translocated(exe) || !pure::is_bundle_exe(exe) {
            return Ok(Vec::new());
        }
        let mut fixed = Vec::new();
        for agent in Agent::ALL {
            let text = pure::plist(agent, exe, &self.logs)?;
            let path = self.plist_path(agent);
            let state = pure::classify(agent, read_plist(&path)?.as_deref(), &text);
            if !matches!(state, PlistState::Stale { .. }) {
                continue;
            }
            self.prepare_dirs()?;
            match agent {
                Agent::Engine => self.replace_engine(&path, &text)?,
                Agent::App => write_atomic(&path, &text)?,
            }
            fixed.push(agent);
        }
        Ok(fixed)
    }

    fn replace_engine(&self, path: &Path, text: &str) -> Result<()> {
        write_atomic(path, text)?;
        self.bootout(Agent::Engine)?;
        self.bootstrap(Agent::Engine)
    }

    /// `~/Library/LaunchAgents` (0755, launchd reads it) and the log dir
    /// (0700), created if missing.
    fn prepare_dirs(&self) -> Result<()> {
        ensure_dir(&self.dir, 0o755, self.uid)?;
        ensure_dir(&self.logs, 0o700, self.uid)
    }

    fn bootstrap(&self, agent: Agent) -> Result<()> {
        let args = pure::bootstrap_argv(self.uid, &self.plist_path(agent));
        let (code, stderr) = self.launchctl(&args)?;
        match pure::after_bootstrap(code) {
            BootstrapNext::Done => return Ok(()),
            // 5 is "already loaded" or a bad plist: loaded means success.
            BootstrapNext::CheckLoaded => {
                let (print, _) = self.launchctl(&pure::print_argv(self.uid, agent))?;
                if pure::print_loaded(print) == Some(true) {
                    return Ok(());
                }
            }
            BootstrapNext::Failed => {}
        }
        Err(launchctl_failed(&args, code, stderr))
    }

    fn bootout(&self, agent: Agent) -> Result<()> {
        let args = pure::bootout_argv(self.uid, agent);
        let (code, stderr) = self.launchctl(&args)?;
        if pure::bootout_ok(code) {
            Ok(())
        } else {
            Err(launchctl_failed(&args, code, stderr))
        }
    }

    /// Run `launchctl` with `args`: exit code (None: signal or deadline) and
    /// up to [`MAX_STDERR`] bytes of stderr.
    fn launchctl(&self, args: &[OsString]) -> Result<(Option<i32>, String)> {
        let mut child = Command::new(&self.launchctl)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(io_err(&self.launchctl))?;
        // The reader reports over a channel, never joined: a process the
        // child left behind can hold the pipe open long after the deadline.
        let (stderr_tx, stderr_rx) = std::sync::mpsc::channel();
        if let Some(mut pipe) = child.stderr.take() {
            std::thread::spawn(move || {
                let mut kept = Vec::new();
                let _ = (&mut pipe).take(MAX_STDERR).read_to_end(&mut kept);
                let _ = stderr_tx.send(String::from_utf8_lossy(&kept).into_owned());
                // Drain the rest so the child never blocks on a full pipe.
                let _ = io::copy(&mut pipe, &mut io::sink());
            });
        }
        let end = Instant::now() + self.deadline;
        let status = loop {
            match child.try_wait().map_err(io_err(&self.launchctl))? {
                Some(st) => break Some(st),
                None if Instant::now() >= end => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        // Short wait for the text: the pipe closes with the child, unless a
        // leftover grandchild keeps it open (then report without its text).
        let text = stderr_rx.recv_timeout(STDERR_GRACE).unwrap_or_default();
        Ok((status.and_then(|s| s.code()), text))
    }
}

fn launchctl_failed(args: &[OsString], code: Option<i32>, stderr: String) -> AgentError {
    let args = args
        .iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    AgentError::Launchctl { args, code, stderr }
}

fn label_is_ours(agent: Agent, bytes: &[u8]) -> bool {
    // Empty `expected` never matches byte-for-byte, so this is Stale (our
    // label) or Foreign.
    pure::classify(agent, Some(bytes), "").is_ours()
}

/// Create `dir` (and parents) with `mode` if missing. Refused: a symlink,
/// not a directory, or owned by another uid.
fn ensure_dir(dir: &Path, mode: u32, uid: u32) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(mode)
                .create(dir)
                .map_err(io_err(dir))?;
        }
        Err(e) => return Err(io_err(dir)(e)),
    }
    let meta = fs::symlink_metadata(dir).map_err(io_err(dir))?;
    if meta.file_type().is_symlink() {
        return Err(AgentError::Symlink(dir.to_owned()));
    }
    if !meta.is_dir() || meta.uid() != uid {
        return Err(AgentError::NotOurs(dir.to_owned()));
    }
    Ok(())
}

/// The plist's bytes, `None` if there is no file. Refused: a symlink
/// (checked, then opened `O_NOFOLLOW`), anything but a regular file, a file
/// larger than `MAX_PLIST_BYTES` (not one we wrote).
fn read_plist(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => return Err(AgentError::Symlink(path.to_owned())),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err(path)(e)),
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
        .map_err(io_err(path))?;
    let meta = file.metadata().map_err(io_err(path))?;
    if !meta.is_file() || meta.len() > pure::MAX_PLIST_BYTES {
        return Err(AgentError::NotOurs(path.to_owned()));
    }
    let mut bytes = Vec::new();
    file.take(pure::MAX_PLIST_BYTES)
        .read_to_end(&mut bytes)
        .map_err(io_err(path))?;
    Ok(Some(bytes))
}

/// Write `text` to `path` through a new temp file in the same directory and
/// a rename (never a partial plist; rename replaces the name itself and
/// never follows a link). Mode 0644: launchd refuses group/world-writable
/// plists. Refused if `path` is a symlink.
fn write_atomic(path: &Path, text: &str) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(AgentError::Symlink(path.to_owned()));
    }
    let dir = path
        .parent()
        .ok_or_else(|| AgentError::NotOurs(path.into()))?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(".{name}.{}.{nanos}.tmp", std::process::id()));
    let result = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .custom_flags(O_NOFOLLOW)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(io_err(path)(e));
    }
    Ok(())
}

/// App start: repair moved agents in the background (never delays the
/// menu). Logs one line per change or failure.
pub fn repair_in_background() {
    std::thread::spawn(|| {
        let result = current_exe().map_err(|e| e.to_string()).and_then(|exe| {
            Agents::for_user()
                .and_then(|a| a.repair(&exe))
                .map_err(|e| e.to_string())
        });
        match result {
            Ok(fixed) => {
                for agent in fixed {
                    eprintln!(
                        "Nestwork: updated LaunchAgent {} (app moved or older agent)",
                        agent.label()
                    );
                }
            }
            Err(e) => eprintln!("Nestwork: cannot check LaunchAgents: {e}"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fake `/bin/launchctl`, as strict as the real one for what we use
    /// (behaviour observed on macOS 26.5.1; see `nest_ui::agents` docs):
    /// - `bootstrap gui/<uid> <plist>`: the plist must parse and carry a
    ///   Label (read with `plutil`, as launchd reads the file); already
    ///   loaded or unreadable → "Bootstrap failed: 5: Input/output error",
    ///   exit 5; else loaded, exit 0.
    /// - `bootout gui/<uid>/<label>`: loaded → unloaded, exit 0; else
    ///   "Boot-out failed: 3: No such process", exit 3.
    /// - `print gui/<uid>/<label>`: 0 if loaded, else 113.
    /// - a wrong domain or argument count: exit 64 (usage).
    ///
    /// Every argv is appended to `calls`, one line, args joined by `|`.
    struct Fake {
        _dir: tempfile::TempDir,
        home: PathBuf,
        agents: Agents,
        calls: PathBuf,
        loaded: PathBuf,
    }

    fn fake() -> Fake {
        fake_with("")
    }

    /// `prelude`: shell run first (e.g. `sleep 5` for the deadline test).
    fn fake_with(prelude: &str) -> Fake {
        let uid = rustix::process::getuid().as_raw();
        let dir = tempfile::Builder::new().prefix("nwag").tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        let calls = root.join("calls");
        let loaded = root.join("loaded");
        fs::create_dir(&loaded).unwrap();
        let script = root.join("launchctl");
        fs::write(
            &script,
            format!(
                r#"#!/bin/sh
{prelude}
IFS='|'; printf '%s\n' "$*" >> '{calls}'; unset IFS
D=gui/{uid}
case "$1" in
bootstrap)
  [ $# -eq 3 ] && [ "$2" = "$D" ] || exit 64
  # Exit status, not output: some plutil versions print the parse error to
  # stdout, which must not count as a label.
  L=$(/usr/bin/plutil -extract Label raw -o - "$3" 2>/dev/null) || L=
  if [ -z "$L" ] || [ -e '{loaded}'/"$L" ]; then
    echo "Bootstrap failed: 5: Input/output error" >&2; exit 5
  fi
  touch '{loaded}'/"$L"; exit 0 ;;
bootout)
  [ $# -eq 2 ] || exit 64
  L=${{2#$D/}}; [ "$L" != "$2" ] || exit 64
  if [ -e '{loaded}'/"$L" ]; then rm '{loaded}'/"$L"; exit 0; fi
  echo "Boot-out failed: 3: No such process" >&2; exit 3 ;;
print)
  [ $# -eq 2 ] || exit 64
  L=${{2#$D/}}; [ "$L" != "$2" ] || exit 64
  [ -e '{loaded}'/"$L" ] && exit 0
  echo "Could not find service \"$L\" in domain for user gui: {uid}" >&2; exit 113 ;;
*) exit 64 ;;
esac
"#,
                calls = root.join("calls").display(),
                loaded = loaded.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let agents = Agents {
            dir: pure::launch_agents_dir(&home),
            logs: pure::log_dir(&home),
            uid,
            launchctl: script,
            deadline: Duration::from_secs(10),
        };
        Fake {
            _dir: dir,
            home,
            agents,
            calls,
            loaded,
        }
    }

    impl Fake {
        fn calls(&self) -> Vec<String> {
            fs::read_to_string(&self.calls)
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }
        fn clear_calls(&self) {
            let _ = fs::remove_file(&self.calls);
        }
        fn is_loaded(&self, agent: Agent) -> bool {
            self.loaded.join(agent.label()).exists()
        }
        fn set_loaded(&self, agent: Agent) {
            fs::write(self.loaded.join(agent.label()), "").unwrap();
        }
        fn plist(&self, agent: Agent) -> PathBuf {
            self.agents.plist_path(agent)
        }
        fn exe(&self, place: &str) -> PathBuf {
            self.home
                .join(place)
                .join("Nestwork.app/Contents/MacOS/Nestwork")
        }
    }

    fn real_uid() -> u32 {
        rustix::process::getuid().as_raw()
    }

    #[test]
    fn plutil_lint_accepts_both_plists_with_a_hostile_exe_path() {
        let f = fake();
        let a = f.agents.clone();
        let exe = f.exe(r#"A & B <x> "q" 'y' z"#);
        a.set_open_at_login(true, &exe).unwrap();
        a.install_engine(&exe).unwrap();
        for agent in Agent::ALL {
            let out = Command::new("/usr/bin/plutil")
                .arg("-lint")
                .arg(f.plist(agent))
                .output()
                .unwrap();
            assert!(out.status.success(), "{agent:?}: {out:?}");
            // launchd reads back the same exe.
            let out = Command::new("/usr/bin/plutil")
                .args(["-extract", "ProgramArguments.0", "raw", "-o", "-"])
                .arg(f.plist(agent))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim_end(),
                exe.to_str().unwrap()
            );
        }
    }

    #[test]
    fn install_creates_missing_dirs_writes_0644_and_loads() {
        let f = fake();
        let a = f.agents.clone();
        assert!(!f.home.join("Library").exists());
        let exe = f.exe("Applications");
        a.install_engine(&exe).unwrap();
        let meta = fs::metadata(f.plist(Agent::Engine)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o644);
        assert_eq!(
            fs::metadata(pure::log_dir(&f.home))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::read_to_string(f.plist(Agent::Engine)).unwrap(),
            pure::plist(Agent::Engine, &exe, &pure::log_dir(&f.home)).unwrap()
        );
        assert!(f.is_loaded(Agent::Engine));
        let uid = real_uid();
        assert_eq!(
            f.calls(),
            vec![format!(
                "bootstrap|gui/{uid}|{}",
                f.plist(Agent::Engine).display()
            )]
        );
        // No temp files left behind.
        let names: Vec<_> = fs::read_dir(pure::launch_agents_dir(&f.home))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![OsString::from(Agent::Engine.file_name())]);
    }

    #[test]
    fn install_when_already_loaded_is_success() {
        let f = fake();
        let a = f.agents.clone();
        let exe = f.exe("Applications");
        a.install_engine(&exe).unwrap();
        f.clear_calls();
        // Current plist, already loaded: bootstrap says 5, print says loaded.
        a.install_engine(&exe).unwrap();
        let uid = real_uid();
        assert_eq!(
            f.calls(),
            vec![
                format!("bootstrap|gui/{uid}|{}", f.plist(Agent::Engine).display()),
                format!("print|gui/{uid}/{}", Agent::Engine.label()),
            ]
        );
    }

    #[test]
    fn bootstrap_5_for_a_bad_plist_is_a_failure() {
        // Same exit 5 as "already loaded"; print says not loaded → error.
        let f = fake();
        let a = f.agents.clone();
        a.prepare_dirs().unwrap();
        fs::write(f.plist(Agent::Engine), "not a plist").unwrap();
        let err = a.bootstrap(Agent::Engine).unwrap_err();
        assert!(
            matches!(err, AgentError::Launchctl { code: Some(5), .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains("Input/output error"), "{err}");
    }

    #[test]
    fn moved_app_rewrites_plists_and_reloads_the_engine() {
        let f = fake();
        let a = f.agents.clone();
        let old = f.exe("Downloads");
        a.install_engine(&old).unwrap();
        a.set_open_at_login(true, &old).unwrap();
        f.clear_calls();

        let new = f.exe("Applications");
        assert_eq!(
            a.state(Agent::Engine, &new).unwrap(),
            PlistState::Stale {
                exe: Some(old.to_str().unwrap().into())
            }
        );
        assert_eq!(a.repair(&new).unwrap(), vec![Agent::Engine, Agent::App]);
        let logs = pure::log_dir(&f.home);
        for agent in Agent::ALL {
            assert_eq!(
                fs::read_to_string(f.plist(agent)).unwrap(),
                pure::plist(agent, &new, &logs).unwrap()
            );
        }
        let uid = real_uid();
        assert_eq!(
            f.calls(),
            vec![
                format!("bootout|gui/{uid}/{}", Agent::Engine.label()),
                format!("bootstrap|gui/{uid}|{}", f.plist(Agent::Engine).display()),
            ]
        );
        assert!(f.is_loaded(Agent::Engine));
        // Second start: nothing to do.
        f.clear_calls();
        assert!(a.repair(&new).unwrap().is_empty());
        assert!(f.calls().is_empty());
    }

    #[test]
    fn repair_leaves_missing_plists_and_non_bundle_exes_alone() {
        let f = fake();
        let a = f.agents.clone();
        // Nothing installed: nothing written, no launchctl.
        assert!(a.repair(&f.exe("Applications")).unwrap().is_empty());
        assert!(!f.home.join("Library").exists());
        // A cargo-run binary does not repoint an installed agent.
        a.install_engine(&f.exe("Applications")).unwrap();
        f.clear_calls();
        let dev = f.home.join("src/target/debug/nestwork-app");
        assert!(a.repair(&dev).unwrap().is_empty());
        assert!(f.calls().is_empty());
        // Translocated: also left alone.
        let tl = Path::new(
            "/private/var/folders/xy/T/AppTranslocation/X/d/Nestwork.app/Contents/MacOS/Nestwork",
        );
        assert!(a.repair(tl).unwrap().is_empty());
        assert!(f.calls().is_empty());
    }

    #[test]
    fn symlinked_plist_is_refused_and_its_target_untouched() {
        let f = fake();
        let a = f.agents.clone();
        a.prepare_dirs().unwrap();
        let target = f.home.join("elsewhere.plist");
        fs::write(&target, "keep").unwrap();
        for agent in Agent::ALL {
            std::os::unix::fs::symlink(&target, f.plist(agent)).unwrap();
        }
        let exe = f.exe("Applications");
        assert!(matches!(
            a.install_engine(&exe),
            Err(AgentError::Symlink(_))
        ));
        assert!(matches!(
            a.set_open_at_login(true, &exe),
            Err(AgentError::Symlink(_))
        ));
        assert!(matches!(
            a.set_open_at_login(false, &exe),
            Err(AgentError::Symlink(_))
        ));
        assert!(matches!(a.open_at_login(), Err(AgentError::Symlink(_))));
        assert!(matches!(a.remove_engine(), Err(AgentError::Symlink(_))));
        assert!(matches!(a.repair(&exe), Err(AgentError::Symlink(_))));
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        assert!(f.calls().is_empty());
    }

    #[test]
    fn symlinked_launch_agents_dir_is_refused() {
        let f = fake();
        let a = f.agents.clone();
        let real = f.home.join("real-agents");
        fs::create_dir_all(&real).unwrap();
        fs::create_dir_all(f.home.join("Library")).unwrap();
        std::os::unix::fs::symlink(&real, pure::launch_agents_dir(&f.home)).unwrap();
        let err = a.install_engine(&f.exe("Applications")).unwrap_err();
        assert!(matches!(err, AgentError::Symlink(_)), "{err:?}");
        assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
    }

    #[test]
    fn foreign_plist_at_our_path_is_never_overwritten_or_removed() {
        let f = fake();
        let a = f.agents.clone();
        a.prepare_dirs().unwrap();
        let other = pure::plist(Agent::App, &f.exe("X"), &pure::log_dir(&f.home)).unwrap();
        let foreign = other.replace(Agent::App.label(), "com.example.other");
        for agent in Agent::ALL {
            fs::write(f.plist(agent), &foreign).unwrap();
        }
        let exe = f.exe("Applications");
        assert!(matches!(
            a.install_engine(&exe),
            Err(AgentError::NotOurs(_))
        ));
        assert!(matches!(
            a.set_open_at_login(true, &exe),
            Err(AgentError::NotOurs(_))
        ));
        assert!(matches!(
            a.set_open_at_login(false, &exe),
            Err(AgentError::NotOurs(_))
        ));
        assert!(matches!(a.remove_engine(), Err(AgentError::NotOurs(_))));
        assert!(!a.open_at_login().unwrap());
        assert!(a.repair(&exe).unwrap().is_empty());
        for agent in Agent::ALL {
            assert_eq!(fs::read_to_string(f.plist(agent)).unwrap(), foreign);
        }
        assert!(f.calls().is_empty());
    }

    #[test]
    fn translocated_exe_is_refused_with_the_message() {
        let f = fake();
        let a = f.agents.clone();
        let tl = Path::new(
            "/private/var/folders/ab/cd/T/AppTranslocation/1234-ABCD/d/Nestwork.app/Contents/MacOS/Nestwork",
        );
        let err = a.install_engine(tl).unwrap_err();
        assert!(matches!(err, AgentError::Translocated));
        assert!(
            err.to_string().contains("Move Nestwork to Applications"),
            "{err}"
        );
        assert!(matches!(
            a.set_open_at_login(true, tl),
            Err(AgentError::Translocated)
        ));
        assert!(!f.home.join("Library").exists());
        assert!(f.calls().is_empty());
    }

    #[test]
    fn open_at_login_toggle_writes_and_removes_without_launchctl() {
        let f = fake();
        let a = f.agents.clone();
        let exe = f.exe("Applications");
        assert!(!a.open_at_login().unwrap());
        a.set_open_at_login(true, &exe).unwrap();
        assert!(a.open_at_login().unwrap());
        assert_eq!(a.state(Agent::App, &exe).unwrap(), PlistState::Current);
        a.set_open_at_login(true, &exe).unwrap();
        a.set_open_at_login(false, &exe).unwrap();
        assert!(!a.open_at_login().unwrap());
        assert!(!f.plist(Agent::App).exists());
        a.set_open_at_login(false, &exe).unwrap();
        assert!(f.calls().is_empty());
        assert!(!f.is_loaded(Agent::App));
    }

    #[test]
    fn remove_engine_unloads_and_deletes_and_tolerates_not_loaded() {
        let f = fake();
        let a = f.agents.clone();
        a.install_engine(&f.exe("Applications")).unwrap();
        a.remove_engine().unwrap();
        assert!(!f.plist(Agent::Engine).exists());
        assert!(!f.is_loaded(Agent::Engine));
        // Nothing left: bootout says 3 (not loaded) → still success.
        f.clear_calls();
        a.remove_engine().unwrap();
        assert_eq!(
            f.calls(),
            vec![format!(
                "bootout|gui/{}/{}",
                real_uid(),
                Agent::Engine.label()
            )]
        );
    }

    #[test]
    fn stale_engine_plist_on_install_is_replaced_and_reloaded() {
        let f = fake();
        let a = f.agents.clone();
        a.install_engine(&f.exe("Old")).unwrap();
        f.set_loaded(Agent::Engine);
        a.install_engine(&f.exe("Applications")).unwrap();
        assert_eq!(
            a.state(Agent::Engine, &f.exe("Applications")).unwrap(),
            PlistState::Current
        );
        assert!(f.is_loaded(Agent::Engine));
    }

    #[test]
    fn launchctl_past_its_deadline_is_killed_and_reported() {
        let f = fake_with("sleep 30");
        let a = Agents {
            deadline: Duration::from_millis(300),
            ..f.agents.clone()
        };
        let started = Instant::now();
        let err = a.bootout(Agent::Engine).unwrap_err();
        assert!(
            matches!(err, AgentError::Launchctl { code: None, .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains("did not finish"), "{err}");
        // Generous margin for a loaded machine, far under the fake's 30 s.
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn oversized_or_non_file_plist_is_not_ours() {
        let f = fake();
        let a = f.agents.clone();
        a.prepare_dirs().unwrap();
        fs::create_dir(f.plist(Agent::App)).unwrap();
        assert!(matches!(a.open_at_login(), Err(AgentError::NotOurs(_))));
        let big = "x".repeat(pure::MAX_PLIST_BYTES as usize + 1);
        fs::write(f.plist(Agent::Engine), big).unwrap();
        assert!(matches!(
            a.install_engine(&f.exe("Applications")),
            Err(AgentError::NotOurs(_))
        ));
    }
}
