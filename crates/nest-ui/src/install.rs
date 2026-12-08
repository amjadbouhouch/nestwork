//! Privileged Rayfish install (S-M3, High review): the fixed root script text,
//! the `osascript` argv (numeric uid + fixed mode word only) and exit-code to
//! error mapping. Pinned Rayfish binary SHA-256s for every OS live here
//! ([`RAYFISH_ASSETS`]), next to the ray-proto tag pin in spirit: bump together.
//!
//! How it runs (plan-menubar §2.1): `nest-app::privileged` starts
//! `/usr/bin/osascript -e <applescript(mode)> <uid> <mode>`. The AppleScript is
//! a constant per mode; it passes its two arguments to the root script only
//! through `quoted form of`, under `env -i` (no inherited environment). The
//! root script ([`root_script`]) is a constant too: every URL, hash, path and
//! tool in it is fixed at compile time, and nothing reads the environment, the
//! app's location or a Rayfish reply.
//!
//! `install` / `update` (same steps): refuse if Rayfish.app is installed;
//! download the release asset for this Mac into a root-only `mktemp -d` dir;
//! check its SHA-256 against the pin; install it with `install -S -o root -g
//! wheel -m 0755` into `/usr/local/bin` when every directory from `/` down is
//! root-owned and not group/other-writable (created root:wheel 0755 when
//! missing), else into [`FALLBACK_DIR`] (plan §10 Q5) under the same rule;
//! then `<installed ray> install` and `<installed ray> set-operator <uid>`.
//!
//! Why `ray install`, not `ray up`: `ray up` installs and (re)starts the
//! service only when no daemon answers (rf:src/cli/service.rs:149-162,
//! 170-180); with an older daemon running it just sends `Up`, so an update
//! would leave the old daemon running. `ray install` always rewrites the plist
//! with the running binary's path, unloads and loads it, waits up to 30 s for
//! the daemon and sends `Up` (rf:src/cli/service.rs:399-410, 207-312), exiting
//! 1 when the daemon never answers or `Up` fails (rf:src/cli/service.rs:296-311,
//! rf:src/cli/status.rs:57-60). It grants operator only to `$SUDO_USER`
//! (rf:src/cli/service.rs:314-333), which osascript does not set, hence the
//! explicit `set-operator` (root-only, rf:src/daemon/ipc_dispatch.rs:78-85).
//!
//! `grant`: `<ray> set-operator <uid>`; `start`: `launchctl load -w <plist>`,
//! then wait for the daemon socket. Both use the program the LaunchDaemon
//! plist names, only after the plist and that program (and every directory
//! above them) pass the same root-owned, not group/other-writable check.

use std::fmt;
use std::time::Duration;

use nest_core::ray::model::clean_text_max;

/// The Rayfish release this Nestwork pins (same tag as `ray-proto` in the
/// root Cargo.toml). Bump with every hash in [`RAYFISH_ASSETS`].
pub const RAYFISH_VERSION: &str = "0.5.21";

/// One Rayfish release binary of [`RAYFISH_VERSION`] and its pinned SHA-256.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RayfishAsset {
    /// `std::env::consts::OS` of the host it is for: `macos`, `linux`, `windows`.
    pub os: &'static str,
    /// `std::env::consts::ARCH` of the host it is for: `aarch64`, `x86_64`.
    pub arch: &'static str,
    /// Linux only, the C library it is built against: `gnu` or `musl`
    /// (`cfg(target_env)` names). Empty on macOS and Windows.
    pub libc: &'static str,
    /// Release asset file name, fixed by Rayfish's `release_asset_name`
    /// (rf:src/update.rs:37-62): `ray-<os>-<arch>`, `-musl` appended for the
    /// musl build, and on Windows only `ray-windows-x86_64.msi`.
    pub name: &'static str,
    /// SHA-256 of the asset, 64 lowercase hex digits.
    pub sha256: &'static str,
}

/// Every Rayfish asset Nestwork may install, one per (os, arch, libc). Values
/// equal the release's `.sha256` sidecars (`<asset>.sha256` next to each asset,
/// read 2026-12-07); Nestwork never trusts a sidecar at install time, only
/// these pins. The two macOS binaries were also downloaded and hashed locally
/// (aarch64 30 933 248 bytes, equal to `/usr/local/bin/ray` on a Mac whose
/// `ray --version` is `0.5.21 (26b77034)`; x86_64 34 358 688 bytes). No
/// Windows arm64 entry: Rayfish ships no MSI for it (plan-xplat §10 Q9).
pub const RAYFISH_ASSETS: &[RayfishAsset] = &[
    RayfishAsset {
        os: "macos",
        arch: "aarch64",
        libc: "",
        name: "ray-macos-aarch64",
        sha256: "aaac175f41ab7bf7290508676cd6cf9f9b1dac4382f942d3cceab914818ba9fb",
    },
    RayfishAsset {
        os: "macos",
        arch: "x86_64",
        libc: "",
        name: "ray-macos-x86_64",
        sha256: "d652f491dcef46dfb5857919464502182fe5ef698193ce9ded92ca5489459f88",
    },
    RayfishAsset {
        os: "linux",
        arch: "x86_64",
        libc: "gnu",
        name: "ray-linux-x86_64",
        sha256: "b5655879080499b9b31ab9b65f2ebcd11676c023626b070679e7c8c09b58b3dd",
    },
    RayfishAsset {
        os: "linux",
        arch: "aarch64",
        libc: "gnu",
        name: "ray-linux-aarch64",
        sha256: "bdf6205016acc4af3cc91f5f87c881d659b07bcca552484ad9581027db412c61",
    },
    RayfishAsset {
        os: "linux",
        arch: "x86_64",
        libc: "musl",
        name: "ray-linux-x86_64-musl",
        sha256: "82a18d9d0cbf1b48417ec48c3c8a9487336429eb65d3c42535927cdafdccb4b4",
    },
    RayfishAsset {
        os: "linux",
        arch: "aarch64",
        libc: "musl",
        name: "ray-linux-aarch64-musl",
        sha256: "49e0e1282918b1ddccb3f8afd86c146d22a1ac14fc4467f85772a174328e75b2",
    },
    RayfishAsset {
        os: "windows",
        arch: "x86_64",
        libc: "",
        name: "ray-windows-x86_64.msi",
        sha256: "addfd26108a8e2bd9f8931e3a0956e50ed465d1727b967fddd26e32717a13d50",
    },
];

/// The pinned asset for (os, arch, libc), if Rayfish ships one. `const` so the
/// macOS pins below are resolved, and checked present, at compile time.
pub const fn rayfish_asset(os: &str, arch: &str, libc: &str) -> Option<&'static RayfishAsset> {
    let mut i = 0;
    while i < RAYFISH_ASSETS.len() {
        let a = &RAYFISH_ASSETS[i];
        if same(a.os, os) && same(a.arch, arch) && same(a.libc, libc) {
            return Some(a);
        }
        i += 1;
    }
    None
}

/// `a == b`, usable in `const fn` (`PartialEq` is not).
const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// `name sha256` per line, one line per [`RAYFISH_ASSETS`] entry, in table
/// order (`examples/rayfish_pins.rs` prints it for the release job and the
/// install scripts).
pub fn rayfish_pins() -> String {
    RAYFISH_ASSETS
        .iter()
        .map(|a| format!("{} {}\n", a.name, a.sha256))
        .collect()
}

const fn pinned(os: &str, arch: &str, libc: &str) -> &'static RayfishAsset {
    match rayfish_asset(os, arch, libc) {
        Some(a) => a,
        None => panic!("no pinned Rayfish asset"),
    }
}

/// The two assets the macOS root script chooses between.
const MACOS_AARCH64: &RayfishAsset = pinned("macos", "aarch64", "");
const MACOS_X86_64: &RayfishAsset = pinned("macos", "x86_64", "");

/// Release asset for Apple silicon (`MACOS_AARCH64.name`; a test checks).
pub const URL_AARCH64: &str =
    "https://github.com/rayfish/rayfish/releases/download/v0.5.21/ray-macos-aarch64";
/// Release asset for Intel Macs (`MACOS_X86_64.name`; a test checks).
pub const URL_X86_64: &str =
    "https://github.com/rayfish/rayfish/releases/download/v0.5.21/ray-macos-x86_64";

/// Pinned SHA-256 of [`URL_AARCH64`], read from [`RAYFISH_ASSETS`].
const SHA256_AARCH64: &str = MACOS_AARCH64.sha256;
/// Pinned SHA-256 of [`URL_X86_64`], read from [`RAYFISH_ASSETS`].
const SHA256_X86_64: &str = MACOS_X86_64.sha256;

/// Where Rayfish goes when `/usr/local/bin` is not safe (owned by a user, or
/// group/other-writable, e.g. Homebrew on Intel). Plan §10 Q5.
pub const FALLBACK_DIR: &str = "/Library/Application Support/Nestwork/bin";

/// The LaunchDaemon `ray install` writes (rf:src/cli/service.rs:97-101).
pub const PLIST: &str = "/Library/LaunchDaemons/com.rayfish.vpn.plist";

/// The daemon log Rayfish's plist names (rf:contrib/com.rayfish.vpn.plist).
pub const DAEMON_LOG: &str = "/var/log/rayfish.log";

/// The most output kept from each of osascript's stdout and stderr.
pub const OUTPUT_CAP: usize = 64 * 1024;

/// First line the AppleScript wrapper prints: `nestwork-status <n>`, where
/// `<n>` is 0 or the AppleScript error number (the script's exit status, or
/// -128 when the user cancels the password prompt).
const STATUS_PREFIX: &str = "nestwork-status ";

// ---------------------------------------------------------------------------
// Modes and the caller's uid

/// What the root script does. A fixed word on its command line; nothing else
/// about the request reaches root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Download, verify, install, start, grant operator.
    Install,
    /// Same steps as `Install`, offered when an older Rayfish runs.
    Update,
    /// `set-operator <uid>` with the installed Rayfish.
    Grant,
    /// Load the installed LaunchDaemon and wait for the daemon.
    Start,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::Install, Mode::Update, Mode::Grant, Mode::Start];

    /// The word the root script receives.
    pub fn word(self) -> &'static str {
        match self {
            Mode::Install => "install",
            Mode::Update => "update",
            Mode::Grant => "grant",
            Mode::Start => "start",
        }
    }

    /// How long the whole osascript run may take. The clock starts before the
    /// password dialog, which a person may take a minute or more to answer, so
    /// the dialog dominates the short modes.
    /// - Install/update, 6 min: the dialog, then the download (curl
    ///   `--connect-timeout 15 --max-time 240`: 31-34 MB needs only ~1.2
    ///   Mbit/s in 240 s), then `ray install` (waits up to 30 s for the daemon,
    ///   rf:src/cli/update.rs:503) and `set-operator`.
    /// - Grant and start, 3 min: the dialog, then `set-operator`, or
    ///   `launchctl load` plus up to 20 s waiting for the socket.
    ///
    /// Past the deadline osascript is killed and reaped; a root script already
    /// past the dialog may still finish, so the caller detects again
    /// ([`InstallError::Timeout`] says so) instead of prompting at once.
    pub fn deadline(self) -> Duration {
        match self {
            Mode::Install | Mode::Update => Duration::from_secs(6 * 60),
            Mode::Grant | Mode::Start => Duration::from_secs(3 * 60),
        }
    }

    /// The text of the macOS password dialog (`with prompt`).
    pub fn prompt(self) -> &'static str {
        match self {
            Mode::Install => {
                "Nestwork wants to install Rayfish 0.5.21, the network service it uses, \
                 and let your account control it."
            }
            Mode::Update => {
                "Nestwork wants to update Rayfish, the network service it uses, to 0.5.21."
            }
            Mode::Grant => {
                "Nestwork wants to let your account control Rayfish, the network service it uses."
            }
            Mode::Start => "Nestwork wants to start Rayfish, the network service it uses.",
        }
    }
}

/// A uid that may go to the root script: a positive number equal to the uid
/// of the process asking (never root's 0, never another user's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Uid(u32);

impl Uid {
    /// `uid` checked against `own` (the caller's `getuid()`).
    pub fn checked(uid: u32, own: u32) -> Result<Self, InstallError> {
        if uid == 0 {
            return Err(InstallError::InvalidUid(
                "root (uid 0) cannot be given access",
            ));
        }
        if uid != own {
            return Err(InstallError::InvalidUid("the uid is not this user's"));
        }
        Ok(Uid(uid))
    }

    /// Text that must be all ASCII digits with no leading zero (`^[1-9][0-9]*$`),
    /// then [`Uid::checked`].
    pub fn parse(text: &str, own: u32) -> Result<Self, InstallError> {
        let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        if !digits || text.starts_with('0') {
            return Err(InstallError::InvalidUid(
                "the uid must be a positive number",
            ));
        }
        let uid = text
            .parse::<u32>()
            .map_err(|_| InstallError::InvalidUid("the uid is out of range"))?;
        Self::checked(uid, own)
    }

    pub fn get(self) -> u32 {
        self.0
    }
}

// ---------------------------------------------------------------------------
// The root script

/// Script exit statuses, each its own error. 1 and 2 are left to the shell and
/// tools; 126/127 and 128+n mean the shell could not run a command or a signal.
mod code {
    pub const HASH_MISMATCH: i64 = 10;
    pub const UNSAFE_DIR: i64 = 11;
    pub const DOWNLOAD_FAILED: i64 = 12;
    pub const DAEMON_DID_NOT_START: i64 = 13;
    pub const OPERATOR_FAILED: i64 = 14;
    pub const UNSAFE_BINARY: i64 = 15;
    pub const NOT_INSTALLED: i64 = 16;
    pub const BAD_ARGS: i64 = 17;
    pub const UNSUPPORTED_ARCH: i64 = 18;
    pub const APP_PRESENT: i64 = 19;
    pub const INSTALL_FAILED: i64 = 20;
}

/// The constants block: every value the script uses. Production text only;
/// tests insert their own assignments after it (see `tests::script_with`).
fn script_header() -> String {
    format!(
        "#!/bin/sh
# Nestwork: install, update, start Rayfish {RAYFISH_VERSION} or give a user access to it.
# Runs as root (osascript ... with administrator privileges, under env -i).
# Arguments: <uid> <install|update|grant|start>. Nothing else reaches it.
RAY_VERSION='{RAYFISH_VERSION}'
URL_AARCH64='{URL_AARCH64}'
SHA256_AARCH64='{SHA256_AARCH64}'
URL_X86_64='{URL_X86_64}'
SHA256_X86_64='{SHA256_X86_64}'
BIN_DIR='/usr/local/bin'
FALLBACK_DIR='{FALLBACK_DIR}'
PLIST='{PLIST}'
APP_DIR='/Applications/Rayfish.app'
SOCKET='/var/run/rayfish.sock'
TMP_PARENT='/private/var/tmp'
TRUSTED_UIDS='0'
START_WAIT=20
CURL='/usr/bin/curl'
SHASUM='/usr/bin/shasum'
INSTALL='/usr/bin/install'
LS='/bin/ls'
MKTEMP='/usr/bin/mktemp'
RM='/bin/rm'
UNAME='/usr/bin/uname'
SYSCTL='/usr/sbin/sysctl'
PLUTIL='/usr/bin/plutil'
LAUNCHCTL='/bin/launchctl'
SLEEP='/bin/sleep'
"
    )
}

/// The steps. Fixed text: only the header's constants and the two checked
/// arguments are used. Every tool is called by absolute path (no PATH or
/// shell-function lookup); messages carry no paths from outside the header.
const SCRIPT_BODY: &str = r##"
set -u
umask 022
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
NL='
'
tmp=''

say() { printf 'nestwork-setup: %s\n' "$1" >&2; }
fail() { say "$2"; exit "$1"; }
cleanup() { if [ -n "$tmp" ]; then "$RM" -rf -- "$tmp"; fi; }
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

[ "$#" -eq 2 ] || fail 17 'expected two arguments: <uid> <mode>'
uid=$1
mode=$2
case $uid in
  ''|0*|*[!0-9]*) fail 17 'the user id must be a positive number' ;;
esac
[ "${#uid}" -le 10 ] || fail 17 'the user id is too long'
case $mode in
  install|update|grant|start) ;;
  *) fail 17 'unknown mode' ;;
esac

# path_ok PATH: absolute, no empty, . or .. component, no trailing slash, no newline.
path_ok() {
  case $1 in
    /*) ;;
    *) return 1 ;;
  esac
  case $1 in
    *"$NL"*|*//*|*/./*|*/../*|*/.|*/..) return 1 ;;
    */) [ "$1" = / ] || return 1 ;;
  esac
  return 0
}

# entry_ok PATH KIND: PATH is no symlink, is a directory (d) or regular file (f),
# is owned by a uid in TRUSTED_UIDS and is not writable by group or others.
entry_ok() {
  [ -L "$1" ] && return 1
  case $2 in
    d) [ -d "$1" ] || return 1 ;;
    *) [ -f "$1" ] || return 1 ;;
  esac
  line=$("$LS" -ldn -- "$1") || return 1
  set -f
  set -- $line
  set +f
  [ "$#" -ge 3 ] || return 1
  case $1 in
    ?????w*|????????w*) return 1 ;;
  esac
  case " $TRUSTED_UIDS " in
    *" $3 "*) return 0 ;;
  esac
  return 1
}

# dir_chain_ok DIR create|check: every directory from / down to DIR passes
# entry_ok. With create, a missing one is made root:wheel 0755 after its parent
# passed, then checked like the rest.
dir_chain_ok() {
  path_ok "$1" || return 1
  entry_ok / d || return 1
  cur=''
  rest=${1#/}
  while [ -n "$rest" ]; do
    comp=${rest%%/*}
    case $rest in
      */*) rest=${rest#*/} ;;
      *) rest='' ;;
    esac
    cur=$cur/$comp
    if [ ! -e "$cur" ] && [ ! -L "$cur" ]; then
      [ "$2" = create ] || return 1
      "$INSTALL" -d -o root -g wheel -m 0755 "$cur" || return 1
    fi
    entry_ok "$cur" d || return 1
  done
  return 0
}

# file_chain_ok FILE: FILE and every directory above it pass entry_ok.
file_chain_ok() {
  path_ok "$1" || return 1
  dir_chain_ok "${1%/*}" check || return 1
  entry_ok "$1" f
}

# plist_ray: sets RAY to the program the LaunchDaemon runs, after checks.
plist_ray() {
  if [ ! -e "$PLIST" ] && [ ! -L "$PLIST" ]; then
    fail 16 'Rayfish is not installed (no LaunchDaemon)'
  fi
  file_chain_ok "$PLIST" || fail 15 'the Rayfish LaunchDaemon file is not root-owned or is writable by others'
  RAY=$("$PLUTIL" -extract ProgramArguments.0 raw -o - "$PLIST" 2>/dev/null) || fail 15 'cannot read the Rayfish LaunchDaemon file'
  file_chain_ok "$RAY" || fail 15 'the Rayfish program the LaunchDaemon runs is not root-owned or is writable by others'
}

do_install() {
  if [ -e "$APP_DIR" ] || [ -L "$APP_DIR" ]; then
    fail 19 'Rayfish.app is installed; Nestwork uses it and does not install the Rayfish service'
  fi
  arm=$("$SYSCTL" -in hw.optional.arm64 2>/dev/null) || arm=''
  machine=$("$UNAME" -m 2>/dev/null) || machine=''
  if [ "$arm" = 1 ] || [ "$machine" = arm64 ]; then
    url=$URL_AARCH64
    sha=$SHA256_AARCH64
  elif [ "$machine" = x86_64 ]; then
    url=$URL_X86_64
    sha=$SHA256_X86_64
  else
    fail 18 'this processor is not supported by Rayfish for macOS'
  fi

  tmp=$("$MKTEMP" -d "$TMP_PARENT/nestwork-ray.XXXXXX") || { tmp=''; fail 20 'cannot create a private temporary directory'; }
  entry_ok "$tmp" d || fail 20 'the temporary directory is not private'
  "$CURL" -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --connect-timeout 15 --max-time 240 -o "$tmp/ray" "$url" </dev/null ||
    fail 12 'downloading Rayfish failed; nothing was installed. Check the network connection and try again'
  sum=$("$SHASUM" -a 256 "$tmp/ray") || fail 10 'cannot check the download; nothing was installed'
  [ "${sum%% *}" = "$sha" ] || fail 10 'the download did not match the pinned SHA-256; nothing was installed'

  if dir_chain_ok "$BIN_DIR" create; then
    dir=$BIN_DIR
  elif dir_chain_ok "$FALLBACK_DIR" create; then
    dir=$FALLBACK_DIR
  else
    fail 11 'no safe directory for Rayfish: /usr/local/bin and the Nestwork fallback directory are not root-owned or are writable by others; nothing was installed'
  fi
  target=$dir/ray
  if [ -d "$target" ] && [ ! -L "$target" ]; then
    fail 20 'cannot install Rayfish: a directory is in the way'
  fi
  "$INSTALL" -S -o root -g wheel -m 0755 "$tmp/ray" "$target" || fail 20 'cannot install Rayfish'
  file_chain_ok "$target" || fail 20 'the installed Rayfish program failed the ownership check'
  "$target" install </dev/null || fail 13 'Rayfish was installed but did not start; see /var/log/rayfish.log'
  "$target" set-operator "$uid" </dev/null || fail 14 'Rayfish runs, but giving your account access to it failed'
}

do_grant() {
  plist_ray
  "$RAY" set-operator "$uid" </dev/null || fail 14 'giving your account access to Rayfish failed; is Rayfish running?'
}

do_start() {
  plist_ray
  "$LAUNCHCTL" load -w "$PLIST" </dev/null || say 'launchctl reported an error; waiting for Rayfish anyway'
  n=0
  while [ ! -S "$SOCKET" ]; do
    [ "$n" -ge "$START_WAIT" ] && fail 13 'Rayfish did not start; see /var/log/rayfish.log'
    "$SLEEP" 1
    n=$((n + 1))
  done
}

case $mode in
  install|update) do_install ;;
  grant) do_grant ;;
  start) do_start ;;
esac
say 'done'
exit 0
"##;

/// The exact text root runs: constants, then the steps.
pub fn root_script() -> String {
    format!("{}{SCRIPT_BODY}", script_header())
}

// ---------------------------------------------------------------------------
// The Windows elevated script (plan-xplat §2.6)

/// The fixed PowerShell script that installs, updates or starts Rayfish on
/// Windows x64, or gives an account control of it, run elevated after one UAC
/// prompt; then it adds the Windows Firewall rule `Nestwork-Mesh-In`.
/// `install.ps1 -WithRayfish` carries this exact text (the release job
/// renders it in from `examples/rayfish_windows_script.rs`); the Windows app
/// will run the same text.
///
/// It is started as `powershell.exe -NoProfile -NonInteractive
/// -ExecutionPolicy Bypass -EncodedCommand <base64>`, the base64 holding
/// exactly `& {\n<script>\n} '<SID>' '<mode>' {\n<rule>\n}`: the caller's SID,
/// checked against `^S-1-(5-21|12-1)-[0-9]{1,10}(-[0-9]{1,10}){3}\z` (local,
/// domain or Entra ID user) before and inside the script, one of
/// [`WINDOWS_MODES`], and as `<rule>` the fixed text of
/// `nest_core::services::host_fw::WINDOWS_RULE_SCRIPT` (rendered into
/// `install.ps1` from `nest-core/examples/windows_rule_script.rs`). The rule
/// runs only after Rayfish is set up; its failure is exit 23, after the
/// Rayfish result was printed.
/// No temp file holds the script, so nothing can change it between the prompt
/// and the run. Its first lines set `PSModulePath` to `$PSHOME\Modules` and
/// `PATH` to System32 and `$PSHOME`, so no module or program of the calling
/// account's runs elevated.
///
/// Its steps (install/update): a download folder
/// `%ProgramData%\Nestwork\setup\<random>` that only SYSTEM and Administrators
/// can change (the two parent folders too; an existing parent that is a link,
/// or is owned by anyone else, stops it), the pinned MSI downloaded there
/// (one deadline for the whole download) and checked against
/// [`RAYFISH_ASSETS`]' SHA-256, `msiexec /i … /qn /norestart` (0 and 3010
/// succeed; its log `setup\msiexec.log` is kept when it fails),
/// `ray.exe set-operator "<DOMAIN\user>"` with the SID translated inside the
/// script, then a wait for the `rayfish` service. `grant`: set-operator only;
/// `start`: `Start-Service rayfish` and the wait. Plain text: no `{}` or
/// `@…@` placeholder, nothing substituted at build or render time (a test
/// checks the pin and the version in it).
pub const WINDOWS_SCRIPT: &str = include_str!("install/rayfish_windows.ps1");

/// The mode words [`WINDOWS_SCRIPT`] takes (as [`Mode::word`]).
pub const WINDOWS_MODES: [&str; 4] = ["install", "update", "grant", "start"];

/// [`WINDOWS_SCRIPT`] as it goes into the `-EncodedCommand`: without comment
/// lines, blank lines and indentation, lines joined by `\n`. The command line
/// holds it as UTF-16 in base64 (2.7 characters per character) under
/// Windows' 32 767, and the comments are most of the text. The script has no
/// here-string and no block comment (a test checks), so no code changes.
/// `install.ps1`'s `Get-CompactScript` does the same.
pub fn windows_compact(script: &str) -> String {
    script
        .lines()
        .map(str::trim_start)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// The AppleScript wrapper and osascript argv

/// `text` as an AppleScript string literal body: `\` and `"` escaped, line
/// breaks and tabs as `\n` `\r` `\t`.
fn applescript_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// The AppleScript program for `mode`: a constant (root script + prompt). It
/// takes `<uid> <mode>` as `argv` and hands them to the root script only as
/// `quoted form of`, and always returns `nestwork-status <n>` on its first line
/// (0, the script's exit status, or -128 when the user cancels).
pub fn applescript(mode: Mode) -> String {
    let script = applescript_literal(&root_script());
    let prompt = applescript_literal(mode.prompt());
    format!(
        "on run argv
\tif (count of argv) is not 2 then return \"{STATUS_PREFIX}17\"
\ttry
\t\tset out to do shell script \"/usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME=/var/root /bin/sh -c \" & quoted form of \"{script}\" & \" nestwork-setup \" & quoted form of (item 1 of argv) & \" \" & quoted form of (item 2 of argv) with prompt \"{prompt}\" with administrator privileges without altering line endings
\t\treturn \"{STATUS_PREFIX}0\" & linefeed & out
\ton error errMsg number errNum
\t\treturn \"{STATUS_PREFIX}\" & errNum & linefeed & errMsg
\tend try
end run
"
    )
}

/// Arguments for `/usr/bin/osascript`: the constant program, then the uid and
/// the mode word. Nothing else.
pub fn osascript_args(uid: Uid, mode: Mode) -> [String; 4] {
    [
        "-e".to_owned(),
        applescript(mode),
        uid.get().to_string(),
        mode.word().to_owned(),
    ]
}

// ---------------------------------------------------------------------------
// Outcome

/// Why a privileged run did not finish. `Display` is the text a user sees.
/// Never holds anything from the user; `detail` is the cleaned tail of the
/// script's messages (fixed texts and Rayfish's own output).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// The user closed the password dialog (AppleScript -128) or macOS
    /// refused the password (-60005/-60006). Nothing ran as root.
    Cancelled,
    /// The uid failed the check before any prompt.
    InvalidUid(&'static str),
    /// Another prompt of this process is open (one at a time).
    InProgress,
    /// The run did not end within the deadline; osascript was killed. The
    /// root script may still finish: detect again.
    Timeout {
        after: Duration,
    },
    /// osascript could not be started or watched.
    Spawn(String),
    DownloadFailed,
    HashMismatch,
    UnsafeDir,
    DaemonDidNotStart {
        detail: String,
    },
    OperatorFailed {
        detail: String,
    },
    /// The LaunchDaemon file or the program it names is not root-owned or is
    /// writable by others; it was not run.
    UnsafeBinary,
    NotInstalled,
    UnsupportedArch,
    /// Rayfish.app is installed; the standalone service is never installed next to it.
    AppPresent,
    InstallFailed {
        detail: String,
    },
    /// Any other status (`code` None: no status line at all).
    Failed {
        code: Option<i64>,
        detail: String,
    },
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let with_detail = |f: &mut fmt::Formatter<'_>, text: &str, detail: &str| {
            if detail.is_empty() {
                f.write_str(text)
            } else {
                write!(f, "{text} ({detail})")
            }
        };
        match self {
            Self::Cancelled => f.write_str("Nothing was changed."),
            Self::InvalidUid(why) => write!(f, "Nothing was changed: {why}."),
            Self::InProgress => f.write_str("A Rayfish setup is already in progress."),
            Self::Timeout { after } => write!(
                f,
                "Rayfish setup did not finish within {} s; it may still be running. Check again in a moment.",
                after.as_secs()
            ),
            Self::Spawn(why) => write!(f, "Cannot ask for the administrator password: {why}."),
            Self::DownloadFailed => f.write_str(
                "Downloading Rayfish failed; nothing was installed. Check the network connection and try again.",
            ),
            Self::HashMismatch => f.write_str(
                "The Rayfish download did not match the version Nestwork expects; nothing was installed.",
            ),
            Self::UnsafeDir => f.write_str(
                "No safe place to install Rayfish: /usr/local/bin and the Nestwork folder must be owned by \
                 root and not writable by other users; nothing was installed.",
            ),
            Self::DaemonDidNotStart { detail } => with_detail(
                f,
                &format!("Rayfish did not start; see {DAEMON_LOG}"),
                detail,
            ),
            Self::OperatorFailed { detail } => {
                with_detail(f, "Giving your account access to Rayfish failed", detail)
            }
            Self::UnsafeBinary => f.write_str(
                "The installed Rayfish is not owned by root or can be changed by other users; it was not run. \
                 Reinstall Rayfish from Nestwork.",
            ),
            Self::NotInstalled => f.write_str("Rayfish is not installed."),
            Self::UnsupportedArch => f.write_str("This Mac's processor is not supported by Rayfish."),
            Self::AppPresent => f.write_str(
                "The Rayfish app is installed; Nestwork uses it and does not install the Rayfish service.",
            ),
            Self::InstallFailed { detail } => with_detail(f, "Installing Rayfish failed", detail),
            Self::Failed { code, detail } => {
                let text = match code {
                    Some(n) => format!("Rayfish setup failed (status {n})"),
                    None => "Rayfish setup failed".to_owned(),
                };
                with_detail(f, &text, detail)
            }
        }
    }
}

impl std::error::Error for InstallError {}

/// Lines and characters of the script's messages kept in an error.
const DETAIL_LINES: usize = 4;
const DETAIL_CHARS: usize = 400;

/// The last few non-empty lines of `text`, joined, control characters removed.
fn detail_of(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(DETAIL_LINES)..].join("; ");
    clean_text_max(&tail, DETAIL_CHARS)
}

/// Map osascript's output to the result. `Ok` carries the tail of the
/// script's output (fixed texts and Rayfish's own messages, cleaned).
pub fn outcome(stdout: &[u8], stderr: &[u8]) -> Result<String, InstallError> {
    let stdout = String::from_utf8_lossy(stdout);
    let stderr = String::from_utf8_lossy(stderr);
    let (first, rest) = stdout.split_once('\n').unwrap_or((&stdout, ""));
    let Some(status) = first.trim_end().strip_prefix(STATUS_PREFIX) else {
        // No status line: osascript itself failed (or was refused before the
        // `try`). "User canceled. (-128)" can still show up here.
        if stderr.contains("(-128)") {
            return Err(InstallError::Cancelled);
        }
        return Err(InstallError::Failed {
            code: None,
            detail: detail_of(&stderr),
        });
    };
    let Ok(status) = status.trim().parse::<i64>() else {
        return Err(InstallError::Failed {
            code: None,
            detail: detail_of(&stderr),
        });
    };
    let detail = detail_of(rest);
    Err(match status {
        0 => return Ok(detail),
        // userCanceledErr; errAuthorizationDenied; errAuthorizationCanceled.
        -128 | -60005 | -60006 => InstallError::Cancelled,
        code::HASH_MISMATCH => InstallError::HashMismatch,
        code::UNSAFE_DIR => InstallError::UnsafeDir,
        code::DOWNLOAD_FAILED => InstallError::DownloadFailed,
        code::DAEMON_DID_NOT_START => InstallError::DaemonDidNotStart { detail },
        code::OPERATOR_FAILED => InstallError::OperatorFailed { detail },
        code::UNSAFE_BINARY => InstallError::UnsafeBinary,
        code::NOT_INSTALLED => InstallError::NotInstalled,
        code::UNSUPPORTED_ARCH => InstallError::UnsupportedArch,
        code::APP_PRESENT => InstallError::AppPresent,
        code::INSTALL_FAILED => InstallError::InstallFailed { detail },
        // The script refused its arguments: a bug here, not on the Mac.
        code::BAD_ARGS => InstallError::Failed {
            code: Some(code::BAD_ARGS),
            detail,
        },
        other => InstallError::Failed {
            code: Some(other),
            detail,
        },
    })
}

#[cfg(test)]
mod tests;
