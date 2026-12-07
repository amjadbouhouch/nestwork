//! Setup detection (S-M3): `detect(facts) -> SetupState` from probe facts
//! (LaunchDaemon plist, Rayfish.app present, socket owner, `Status` result,
//! arch). Pure; table-tested for every "already installed" case of the plan.
//!
//! Detection never prompts and never writes: the fact gatherers below only
//! `lstat` paths, run `plutil -extract` (read-only, with a deadline) and send
//! the open-read `Status` request (rf:src/daemon/ipc_dispatch.rs:15-41).
//! Plan-menubar §1.1 "Already installed" maps to states like this:
//!
//! | Found | State | Action |
//! |---|---|---|
//! | standalone 0.5.21 running | `Ready` | none (`GrantAccess` after a "not authorized" reply) |
//! | standalone older | `Outdated` | `Update` |
//! | standalone newer | `TooNew` | none: warn, never downgrade |
//! | `auto_update` on | flag on the running states | warn |
//! | installed, not running | `Stopped` | `Start` (`Update` if its program is unsafe) |
//! | running, `active == false` | `Ready { active: false }` | `Connect` (sends `Up`, no prompt) |
//! | Rayfish.app present | `AppMode` | never install; `OpenRayfishApp` if its socket is missing |
//! | nothing installed | `NotInstalled` | `Install` |

#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::ray::RayClient;
use nest_core::ray::model::clean_text_max;

use crate::install::{self, RAYFISH_VERSION};

pub mod flow;

// ---------------------------------------------------------------------------
// Facts

/// What the probes found. Built by [`gather`] (or by hand in tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupFacts {
    /// `/Applications/Rayfish.app` exists.
    pub app_installed: bool,
    /// The standalone LaunchDaemon plist, if present.
    pub service: Option<ServiceFacts>,
    /// The daemon socket.
    pub socket: SocketFact,
    /// The `Status` reply.
    pub probe: RayProbe,
    /// Answer of the last change Nestwork sent, when it was a refusal that
    /// says something about the setup.
    pub refusal: Option<Refusal>,
    pub arch: Arch,
}

/// The LaunchDaemon `com.rayfish.vpn` and the program it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceFacts {
    /// `ProgramArguments[0]`; `None` when it cannot be read.
    pub program: Option<PathBuf>,
    /// The plist and the program, and every directory above them, are root-owned
    /// and not group/other-writable, and neither is a symlink (the root
    /// script's own check, which it repeats before running anything).
    pub safe: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocketFact {
    Missing,
    /// A socket owned by root.
    Root,
    /// Not a root-owned socket (another owner, a symlink, not a socket).
    /// Nestwork sends no change through it (nest-core `check_socket`).
    Untrusted,
}

/// The `Status` reply, reduced to what setup needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RayProbe {
    Running {
        /// `NodeStatus.daemon_version`; empty from daemons before the field
        /// (rf:ray-proto/src/ipc.rs:1434-1439).
        version: String,
        /// `NodeStatus.active`: false = standby (rf:ray-proto/src/ipc.rs:1427-1428).
        active: bool,
        /// `NodeStatus.auto_update` (rf:ray-proto/src/ipc.rs:1422-1426).
        auto_update: bool,
    },
    /// No daemon answers (no socket, or nobody listening).
    NotRunning,
    /// Anything else (permission, timeout, a garbled reply). Cleaned text.
    Failed(String),
}

/// A refusal from a change that tells setup what to offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// "permission denied: this user is not authorized"
    /// (rf:src/daemon/ipc_dispatch.rs:126-133) → offer "Grant access".
    NotOperator,
    /// Rayfish.app's packet tunnel refused `Up`/`Down`
    /// (rf:src/daemon/mesh/bootstrap.rs:1576-1586).
    ManagedByApp,
}

impl Refusal {
    /// The refusal a change's error means, if any.
    pub fn of(err: &NestError) -> Option<Self> {
        match err {
            NestError::RayPermission { .. } => Some(Refusal::NotOperator),
            NestError::RayManagedByApp => Some(Refusal::ManagedByApp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    Aarch64,
    X86_64,
    Other,
}

impl Arch {
    /// This build's architecture. (The root script picks the asset itself,
    /// from the hardware, so an Intel build under Rosetta still installs the
    /// Apple silicon binary.)
    pub fn current() -> Self {
        match std::env::consts::ARCH {
            "aarch64" => Arch::Aarch64,
            "x86_64" => Arch::X86_64,
            _ => Arch::Other,
        }
    }
}

// ---------------------------------------------------------------------------
// State

/// Where Rayfish stands on this Mac. One suggested [`Action`] each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupState {
    /// Nothing installed.
    NotInstalled,
    /// The pinned version runs.
    Ready {
        /// false = standby: the toggle sends `Up`.
        active: bool,
        auto_update: bool,
        /// A change was refused: this user is not Rayfish's operator.
        needs_operator: bool,
    },
    /// An older Rayfish runs (`version` empty: older than the version field).
    Outdated { version: String, auto_update: bool },
    /// A newer Rayfish runs than this Nestwork supports. Never downgraded.
    TooNew { version: String, auto_update: bool },
    /// The daemon's version is not a version number. Not touched.
    UnknownVersion { version: String, auto_update: bool },
    /// The standalone service is installed but no daemon answers.
    Stopped {
        /// The plist's program passed the root-owned check; else starting it
        /// is refused and a reinstall (`Update`) is offered.
        safe: bool,
    },
    /// Rayfish.app is installed (or its tunnel answered): use it, never
    /// install the standalone service next to it.
    AppMode { running: bool },
    /// The daemon socket is not a root-owned socket.
    UntrustedSocket,
    /// The daemon is there but `Status` failed. Cleaned text.
    Unreachable(String),
    /// Nothing installed and this processor has no Rayfish build.
    Unsupported,
}

/// What the app suggests for a state. The first four need the admin prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Install,
    Update,
    Start,
    GrantAccess,
    /// Send `Up` (operator; no prompt).
    Connect,
    /// "Open Rayfish and connect".
    OpenRayfishApp,
}

impl Action {
    /// The privileged mode this action runs, if any.
    pub fn mode(self) -> Option<install::Mode> {
        match self {
            Action::Install => Some(install::Mode::Install),
            Action::Update => Some(install::Mode::Update),
            Action::Start => Some(install::Mode::Start),
            Action::GrantAccess => Some(install::Mode::Grant),
            Action::None | Action::Connect | Action::OpenRayfishApp => None,
        }
    }
}

impl SetupState {
    pub fn action(&self) -> Action {
        match self {
            SetupState::NotInstalled => Action::Install,
            SetupState::Ready {
                needs_operator: true,
                ..
            } => Action::GrantAccess,
            SetupState::Ready { active: false, .. } => Action::Connect,
            SetupState::Ready { .. } => Action::None,
            SetupState::Outdated { .. } => Action::Update,
            SetupState::Stopped { safe: true } => Action::Start,
            SetupState::Stopped { safe: false } => Action::Update,
            SetupState::AppMode { running: false } => Action::OpenRayfishApp,
            SetupState::TooNew { .. }
            | SetupState::UnknownVersion { .. }
            | SetupState::AppMode { running: true }
            | SetupState::UntrustedSocket
            | SetupState::Unreachable(_)
            | SetupState::Unsupported => Action::None,
        }
    }

    /// Rayfish may update itself past the pinned version (warn).
    pub fn auto_update(&self) -> bool {
        match self {
            SetupState::Ready { auto_update, .. }
            | SetupState::Outdated { auto_update, .. }
            | SetupState::TooNew { auto_update, .. }
            | SetupState::UnknownVersion { auto_update, .. } => *auto_update,
            _ => false,
        }
    }
}

/// The state the facts describe. Pure.
pub fn detect(f: &SetupFacts) -> SetupState {
    if f.app_installed || f.refusal == Some(Refusal::ManagedByApp) {
        return SetupState::AppMode {
            running: matches!(f.probe, RayProbe::Running { .. }),
        };
    }
    if f.socket == SocketFact::Untrusted {
        return SetupState::UntrustedSocket;
    }
    match &f.probe {
        RayProbe::Running {
            version,
            active,
            auto_update,
        } => {
            let (version, auto_update) = (version.clone(), *auto_update);
            match compare_version(&version, RAYFISH_VERSION) {
                Some(std::cmp::Ordering::Equal) => SetupState::Ready {
                    active: *active,
                    auto_update,
                    needs_operator: f.refusal == Some(Refusal::NotOperator),
                },
                Some(std::cmp::Ordering::Less) => SetupState::Outdated {
                    version,
                    auto_update,
                },
                Some(std::cmp::Ordering::Greater) => SetupState::TooNew {
                    version,
                    auto_update,
                },
                None => SetupState::UnknownVersion {
                    version,
                    auto_update,
                },
            }
        }
        RayProbe::NotRunning => match &f.service {
            Some(service) => SetupState::Stopped { safe: service.safe },
            None if f.arch == Arch::Other => SetupState::Unsupported,
            None => SetupState::NotInstalled,
        },
        RayProbe::Failed(why) => SetupState::Unreachable(why.clone()),
    }
}

/// `a` vs `b` as `MAJOR.MINOR.PATCH[-pre][+build]`. A pre-release sorts
/// before its release. Empty `a` (daemon older than the version field) is
/// older than anything. `None` when `a` is not a version.
fn compare_version(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    if a.is_empty() {
        return Some(std::cmp::Ordering::Less);
    }
    let (ca, pa) = parse_version(a)?;
    let (cb, pb) = parse_version(b)?;
    let core = ca.cmp(&cb);
    if core != std::cmp::Ordering::Equal {
        return Some(core);
    }
    match (pa, pb) {
        (false, false) => Some(std::cmp::Ordering::Equal),
        (false, true) => Some(std::cmp::Ordering::Greater),
        (true, false) => Some(std::cmp::Ordering::Less),
        // Two pre-releases of one version: not ordered here.
        (true, true) => {
            (a.split('+').next() == b.split('+').next()).then_some(std::cmp::Ordering::Equal)
        }
    }
}

/// `([major, minor, patch], has_pre_release)`.
fn parse_version(v: &str) -> Option<([u64; 3], bool)> {
    let v = v.split('+').next()?;
    let (core, pre) = match v.split_once('-') {
        Some((core, pre)) if !pre.is_empty() => (core, true),
        Some(_) => return None,
        None => (v, false),
    };
    let mut parts = core.split('.');
    let mut out = [0u64; 3];
    for slot in &mut out {
        let p = parts.next()?;
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.len() > 9 {
            return None;
        }
        *slot = p.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some((out, pre))
}

// ---------------------------------------------------------------------------
// Gathering (read-only)

/// Where the probes look. [`ProbePaths::system`] in the app; temp paths in tests.
#[derive(Debug, Clone)]
pub struct ProbePaths {
    pub plist: PathBuf,
    pub app: PathBuf,
    pub socket: PathBuf,
    pub plutil: PathBuf,
    /// Owners a checked path may have: `[0]` outside tests.
    pub trusted_uids: Vec<u32>,
}

impl ProbePaths {
    pub fn system() -> Self {
        ProbePaths {
            plist: PathBuf::from(install::PLIST),
            app: PathBuf::from("/Applications/Rayfish.app"),
            socket: nest_core::ray::client::default_socket_path(),
            plutil: PathBuf::from("/usr/bin/plutil"),
            trusted_uids: vec![0],
        }
    }
}

/// `plutil` gets this long; it reads one small local file.
const PLUTIL_DEADLINE: Duration = Duration::from_secs(5);
/// Longest `ProgramArguments[0]` accepted, in bytes.
const MAX_PROGRAM_PATH: usize = 1024;

/// All facts but the daemon's (`probe`, `refusal`). Blocking (`lstat`,
/// `plutil`): call it from a blocking thread, not a runtime thread.
pub fn gather(paths: &ProbePaths, probe: RayProbe, refusal: Option<Refusal>) -> SetupFacts {
    SetupFacts {
        app_installed: std::fs::symlink_metadata(&paths.app).is_ok(),
        service: service_facts(paths),
        socket: socket_fact(&paths.socket, &paths.trusted_uids),
        probe,
        refusal,
        arch: Arch::current(),
    }
}

/// The LaunchDaemon and its program; `None` when there is no plist.
pub fn service_facts(paths: &ProbePaths) -> Option<ServiceFacts> {
    std::fs::symlink_metadata(&paths.plist).ok()?;
    let program = plist_program(&paths.plutil, &paths.plist);
    let safe = path_is_root_safe(&paths.plist, &paths.trusted_uids)
        && program
            .as_deref()
            .is_some_and(|p| path_is_root_safe(p, &paths.trusted_uids));
    Some(ServiceFacts { program, safe })
}

/// The socket at `path`: missing, a socket owned by a trusted uid, or not.
#[cfg(unix)]
pub fn socket_fact(path: &Path, trusted_uids: &[u32]) -> SocketFact {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SocketFact::Missing,
        Ok(m) if m.file_type().is_socket() && trusted_uids.contains(&m.uid()) => SocketFact::Root,
        _ => SocketFact::Untrusted,
    }
}

/// The same rule the root script applies: `path` is absolute with no `.`/`..`
/// components, and it and every directory above it is no symlink, owned by a
/// trusted uid and not group/other-writable.
#[cfg(unix)]
pub fn path_is_root_safe(path: &Path, trusted_uids: &[u32]) -> bool {
    use std::path::Component;
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return false;
    }
    path.ancestors().all(|p| {
        std::fs::symlink_metadata(p).is_ok_and(|m| {
            !m.file_type().is_symlink() && trusted_uids.contains(&m.uid()) && m.mode() & 0o022 == 0
        })
    })
}

/// Windows (X-W0): no uids or Unix sockets; anything there is untrusted
/// until the Windows setup facts land (X-WA2).
#[cfg(windows)]
pub fn socket_fact(path: &Path, _trusted_uids: &[u32]) -> SocketFact {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SocketFact::Missing,
        _ => SocketFact::Untrusted,
    }
}

/// Windows (X-W0): never safe; the Windows setup facts land with X-WA2.
#[cfg(windows)]
pub fn path_is_root_safe(_path: &Path, _trusted_uids: &[u32]) -> bool {
    false
}

/// `ProgramArguments[0]` of the plist, via `plutil -extract ... raw`.
fn plist_program(plutil: &Path, plist: &Path) -> Option<PathBuf> {
    let mut child = Command::new(plutil)
        .args(["-extract", "ProgramArguments.0", "raw", "-o", "-"])
        .arg(plist)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < PLUTIL_DEADLINE => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.strip_suffix('\n').unwrap_or(&text);
    if text.is_empty() || text.len() > MAX_PROGRAM_PATH || text.contains(['\n', '\0']) {
        return None;
    }
    Some(PathBuf::from(text))
}

/// Ask the daemon for `Status` (open read; one connection, `client`'s timeout).
pub async fn probe(client: &RayClient) -> RayProbe {
    match client.status().await {
        Ok(s) => RayProbe::Running {
            version: clean_text_max(&s.daemon_version, 64),
            active: s.active,
            auto_update: s.auto_update,
        },
        Err(e) => probe_error(&e),
    }
}

/// A failed `Status` as a probe result.
pub fn probe_error(err: &NestError) -> RayProbe {
    match err {
        NestError::RayUnavailable { .. } => RayProbe::NotRunning,
        other => RayProbe::Failed(clean_text_max(&other.to_string(), 200)),
    }
}

// Unix only until the Windows app slices (plan-xplat X-WA*): these tests use
// the fake Rayfish daemon (a Unix socket) or macOS paths and tools.
#[cfg(all(test, unix))]
mod tests;
