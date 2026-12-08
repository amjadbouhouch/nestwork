//! This computer's own firewall: read-only checks and the fixed Windows
//! rule. Slice L5 (plan-lan-access §1.4, §2.5).
//!
//! An open network (`nestwork open`) lets other machines through Rayfish's
//! firewall, but the computer's own firewall may still stop them:
//! - **Windows:** Windows Defender Firewall. Rayfish adds host rules only for
//!   mesh SSH and pings; the Rayfish adapter gets the Public profile. The
//!   one rule that lets the mesh in is [`RULE_NAME`], added by
//!   [`WINDOWS_RULE_SCRIPT`] (removed by [`WINDOWS_RULE_REMOVE`]). Nestwork
//!   never runs either: it prints the add script for the user to run in an
//!   elevated PowerShell, and the installer (X-W5) runs the same text.
//! - **Linux:** ufw or firewalld, when their systemd service is active (ufw:
//!   and `/etc/ufw/ufw.conf` does not say it is off). Their rules need root
//!   to read, so the hint says "may block".
//! - **macOS:** no check (the application firewall filters per app on every
//!   interface, as on Wi-Fi; docs only).
//!
//! Every check is read only and unelevated: each child process is run by
//! absolute path, with no stdin, a deadline ([`DEADLINE`]; Windows
//! [`WINDOWS_DEADLINE`]), an output cap and `kill_on_drop`, from async code
//! (no blocking on a runtime thread). When a check cannot tell, the answer
//! is "unknown" and no hint is shown.
//!
//! Tests never touch the real firewall: in a build with `test-boundary`,
//! [`check`] and [`interface`] read only from the shim directory named by
//! [`HOST_FW_TEST_ENV`], and do nothing when it is unset.

use std::ffi::OsString;
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;

/// The Windows Firewall rule's name (its instance id, unique per store).
pub const RULE_NAME: &str = "Nestwork-Mesh-In";
/// The rule's display name: what Windows Security and `netsh` show.
pub const RULE_DISPLAY_NAME: &str = "Nestwork: your machines over Rayfish";
/// The rule's group: the add script updates or the removal script deletes a
/// rule named [`RULE_NAME`] only when it is in this group.
pub const RULE_GROUP: &str = "Nestwork";

/// Adds (or updates in place) the one Windows Firewall rule that lets the
/// mesh in: inbound, allow, every protocol and profile, from and to mesh
/// addresses (`200::/7`) only, no edge traversal, in the persistent store,
/// group [`RULE_GROUP`]. Stops, changing nothing, when a rule of another
/// group owns the name. Needs an elevated PowerShell (5.1 or 7). Fixed text:
/// nothing is ever put into it.
///
/// One `& { … }` block, so a pasted copy runs as a whole: a `throw` stops it
/// (pasted line by line, the next lines would still run), and
/// `$ErrorActionPreference` stays inside it.
///
/// Scoped by address, not by `InterfaceAlias='rayfish'`: the installer adds
/// it possibly before the Rayfish adapter exists, and nothing here proves
/// that `New-NetFirewallRule` accepts the alias of a missing adapter (plan
/// §2.5). Mesh addresses live only on that adapter, and Windows' strong host
/// model drops packets for them that arrive on another one.
pub const WINDOWS_RULE_SCRIPT: &str = "\
& {
$ErrorActionPreference = 'Stop'
$name = 'Nestwork-Mesh-In'
$rules = @(Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object { $_.Name -eq $name })
if ($rules.Count -gt 1) { throw 'Multiple firewall rules own the Nestwork rule name.' }
if ($rules.Count -eq 1 -and $rules[0].Group -ne 'Nestwork') { throw 'An unrelated firewall rule owns the Nestwork rule name.' }
$p = @{ Direction = 'Inbound'; Action = 'Allow'; Enabled = 'True'; Profile = 'Any'; Protocol = 'Any'; LocalAddress = '200::/7'; RemoteAddress = '200::/7'; EdgeTraversalPolicy = 'Block' }
if ($rules.Count -eq 1) { $rules[0] | Set-NetFirewallRule @p } else { New-NetFirewallRule -Name $name -DisplayName 'Nestwork: your machines over Rayfish' -Group 'Nestwork' -PolicyStore PersistentStore @p | Out-Null }
}
";

/// Removes the rule [`WINDOWS_RULE_SCRIPT`] adds, only if it is in group
/// [`RULE_GROUP`]; nothing (and no error) when it is not there. Needs an
/// elevated PowerShell. Fixed text.
pub const WINDOWS_RULE_REMOVE: &str = "\
Get-NetFirewallRule -Name 'Nestwork-Mesh-In' -PolicyStore PersistentStore -ErrorAction SilentlyContinue | Where-Object { $_.Group -eq 'Nestwork' } | Remove-NetFirewallRule
";

/// The read-only check (`powershell -Command`): prints one line,
/// `nestwork-host-fw rule=<state> public=<n>`.
/// - `rule`: `present` (in group [`RULE_GROUP`], enabled), `disabled`,
///   `other` (another group owns the name), `missing` (the query's own
///   not-found error, by its error id), `error` (anything else, e.g. access
///   denied: [`check_windows`] then asks `netsh`).
/// - `public`: Windows Firewall on the Public profile, effective policy, as
///   a number (`1` on, `0` off); from the firewall COM object when
///   `Get-NetFirewallProfile` fails; `-1` when neither answers.
///
/// Numbers and error ids only, never localized words.
pub const WINDOWS_CHECK_SCRIPT: &str = "$ErrorActionPreference = 'Stop'; $rule = 'error'; \
try { $r = @(Get-NetFirewallRule -Name 'Nestwork-Mesh-In' -PolicyStore PersistentStore); \
if ($r.Count -ne 1 -or $r[0].Group -ne 'Nestwork') { $rule = 'other' } \
elseif ([int]$r[0].Enabled -eq 1) { $rule = 'present' } else { $rule = 'disabled' } } \
catch { if ($_.FullyQualifiedErrorId -like 'CmdletizationQuery_NotFound*') { $rule = 'missing' } }; \
$public = -1; \
try { $public = [int](Get-NetFirewallProfile -Name Public -PolicyStore ActiveStore).Enabled } \
catch { try { $public = [int](New-Object -ComObject HNetCfg.FwPolicy2).FirewallEnabled(4) } catch { } }; \
'nestwork-host-fw rule=' + $rule + ' public=' + $public";

/// The first word of the check's answer line.
const MARKER: &str = "nestwork-host-fw";

/// Deadline for each child process of a check (Linux: systemctl).
pub const DEADLINE: Duration = Duration::from_secs(5);

/// Deadline for each Windows child (PowerShell, netsh). The check script
/// took 2.9-3.2 s on a French Windows 11 laptop (loading the firewall
/// module), too close to [`DEADLINE`] for a busy machine.
pub const WINDOWS_DEADLINE: Duration = Duration::from_secs(8);

/// Most bytes read from a child's standard output; more means "unknown".
const MAX_OUTPUT: u64 = 64 * 1024;

/// Most bytes read from `/proc/net/if_inet6` (about 1000 addresses) or
/// `/etc/ufw/ufw.conf`.
const MAX_FILE: u64 = 64 * 1024;

/// ufw's own settings file (world-readable): `ENABLED=yes|no`.
pub const UFW_CONF: &str = "/etc/ufw/ufw.conf";

/// Test builds (`test-boundary`) only: the directory of shims [`check`] and
/// [`interface`] use instead of the real firewall. Windows: `shim.ps1`, run
/// by the real PowerShell with `-File` (for the `netsh` fallback with
/// `netsh` and netsh's arguments after it). Linux: `systemctl`, a shell
/// script run by `/bin/sh` with systemctl's arguments, `ufw.conf` and
/// `if_inet6`.
/// Unset in a test build: no check at all. Ignored by other builds.
pub const HOST_FW_TEST_ENV: &str = "NEST_TEST_HOST_FW";

/// What the check of this computer's firewall found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostFirewall {
    /// Nothing checked: macOS, or a test build without shims.
    NotChecked,
    Windows(WindowsFirewall),
    Linux(LinuxFirewall),
}

impl HostFirewall {
    /// Whether to tell the user: Windows → the rule is missing (or off) and
    /// Windows Firewall is on for the Public profile; Linux → ufw or
    /// firewalld is active. Never when a check could not tell.
    pub fn may_block(&self) -> bool {
        match self {
            Self::NotChecked => false,
            Self::Windows(w) => w.may_block(),
            Self::Linux(l) => l.ufw == Unit::Active || l.firewalld == Unit::Active,
        }
    }
}

/// Is [`RULE_NAME`] there?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleState {
    /// There, in group [`RULE_GROUP`] (and enabled, when PowerShell could
    /// tell; `netsh`'s answer for "enabled" is a localized word).
    Present,
    /// Not there, or there but turned off: [`WINDOWS_RULE_SCRIPT`] fixes
    /// both.
    Missing,
    /// Could not tell (error, timeout, PowerShell missing, access denied,
    /// or another group owns the name).
    Unknown,
}

/// The Windows answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsFirewall {
    pub rule: RuleState,
    /// Windows Firewall on for the Public profile (the one the Rayfish
    /// adapter gets); `None` when unknown.
    pub public_on: Option<bool>,
}

impl WindowsFirewall {
    pub fn may_block(&self) -> bool {
        self.rule == RuleState::Missing && self.public_on == Some(true)
    }
}

/// `systemctl is-active <unit>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// Active. For ufw also: its settings file does not say `ENABLED=no`
    /// (Ubuntu's `ufw.service` stays active while ufw is turned off).
    Active,
    /// `inactive`, `failed` or `unknown` (not installed); ufw: turned off
    /// in its settings file.
    Inactive,
    /// No systemctl, an error, a timeout, or a state in between
    /// (`activating`…).
    Unknown,
}

/// The Linux answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinuxFirewall {
    pub ufw: Unit,
    pub firewalld: Unit,
}

/// The mesh network interface, for the Linux hints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Interface {
    /// Found by this machine's mesh address, and named `rayfish` + 1-3
    /// digits.
    Checked(String),
    /// Not found, or an unexpected name: the hints say `rayfish0` and how to
    /// check it.
    Unchecked,
}

impl Interface {
    /// The name to put in a command: the checked name, else `rayfish0`.
    pub fn name(&self) -> &str {
        match self {
            Self::Checked(n) => n,
            Self::Unchecked => "rayfish0",
        }
    }
}

/// A program and its first arguments; a check appends the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub exe: PathBuf,
    pub args: Vec<OsString>,
}

impl Program {
    pub fn new(exe: impl Into<PathBuf>, args: &[&str]) -> Self {
        Self {
            exe: exe.into(),
            args: args.iter().map(OsString::from).collect(),
        }
    }
}

/// How [`check_windows`] asks.
#[derive(Debug, Clone)]
pub struct WindowsProbe {
    /// Runs [`WINDOWS_CHECK_SCRIPT`] (nothing appended).
    pub powershell: Program,
    /// `netsh.exe`; the check appends `advfirewall …`.
    pub netsh: Program,
    pub deadline: Duration,
}

impl WindowsProbe {
    /// The real ones: `%SystemRoot%\System32\WindowsPowerShell\v1.0\
    /// powershell.exe -NoProfile -NonInteractive -Command <check>` and
    /// `%SystemRoot%\System32\netsh.exe`, by absolute path (`C:\Windows`
    /// when `SystemRoot` is missing or not absolute).
    pub fn system() -> Self {
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let sys = root.join("System32");
        Self {
            powershell: Program::new(
                sys.join(r"WindowsPowerShell\v1.0\powershell.exe"),
                &[
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    WINDOWS_CHECK_SCRIPT,
                ],
            ),
            netsh: Program::new(sys.join("netsh.exe"), &[]),
            deadline: WINDOWS_DEADLINE,
        }
    }

    /// Shims (tests): `shim` run by the real PowerShell with `-File`; the
    /// netsh fallback runs it with `netsh` and netsh's arguments.
    pub fn shim(shim: &Path) -> Self {
        let system = Self::system();
        let file = |extra: &[&str]| {
            let mut args: Vec<OsString> = [
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ]
            .iter()
            .map(OsString::from)
            .collect();
            args.push(shim.into());
            args.extend(extra.iter().map(OsString::from));
            Program {
                exe: system.powershell.exe.clone(),
                args,
            }
        };
        Self {
            powershell: file(&[]),
            netsh: file(&["netsh"]),
            deadline: WINDOWS_DEADLINE,
        }
    }
}

/// How [`check_linux`] asks.
#[derive(Debug, Clone)]
pub struct LinuxProbe {
    /// systemctl; `None` = not on this machine (nothing checked).
    pub systemctl: Option<Program>,
    /// ufw's settings file ([`UFW_CONF`]).
    pub ufw_conf: PathBuf,
    pub deadline: Duration,
}

impl LinuxProbe {
    /// `/usr/bin/systemctl`, else `/bin/systemctl`, else none.
    pub async fn system() -> Self {
        let mut systemctl = None;
        for p in ["/usr/bin/systemctl", "/bin/systemctl"] {
            if tokio::fs::metadata(p).await.is_ok_and(|m| m.is_file()) {
                systemctl = Some(Program::new(p, &[]));
                break;
            }
        }
        Self {
            systemctl,
            ufw_conf: UFW_CONF.into(),
            deadline: DEADLINE,
        }
    }

    /// Shims (tests): the shell script `script`, run by `/bin/sh`, and the
    /// file `ufw_conf`.
    pub fn shim(script: &Path, ufw_conf: &Path) -> Self {
        Self {
            systemctl: Some(Program {
                exe: "/bin/sh".into(),
                args: vec![script.into()],
            }),
            ufw_conf: ufw_conf.into(),
            deadline: DEADLINE,
        }
    }
}

/// Check this computer's firewall (Windows, Linux; macOS: [`HostFirewall::NotChecked`]).
/// In a `test-boundary` build, only the shims in [`HOST_FW_TEST_ENV`].
pub async fn check() -> HostFirewall {
    #[cfg(feature = "test-boundary")]
    let Some(dir) = test_dir() else {
        return HostFirewall::NotChecked;
    };
    #[cfg(windows)]
    {
        #[cfg(feature = "test-boundary")]
        let probe = WindowsProbe::shim(&dir.join("shim.ps1"));
        #[cfg(not(feature = "test-boundary"))]
        let probe = WindowsProbe::system();
        HostFirewall::Windows(check_windows(&probe).await)
    }
    #[cfg(target_os = "linux")]
    {
        #[cfg(feature = "test-boundary")]
        let probe = LinuxProbe::shim(&dir.join("systemctl"), &dir.join("ufw.conf"));
        #[cfg(not(feature = "test-boundary"))]
        let probe = LinuxProbe::system().await;
        HostFirewall::Linux(check_linux(&probe).await)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        #[cfg(feature = "test-boundary")]
        let _ = dir;
        HostFirewall::NotChecked
    }
}

/// The shim directory, in a test build.
#[cfg(feature = "test-boundary")]
fn test_dir() -> Option<PathBuf> {
    std::env::var_os(HOST_FW_TEST_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The mesh interface (Linux): the `/proc/net/if_inet6` line with one of
/// `mesh` (this machine's mesh addresses). In a `test-boundary` build, the
/// shim directory's `if_inet6` (none set: [`Interface::Unchecked`]).
pub async fn interface(mesh: &[Ipv6Addr]) -> Interface {
    #[cfg(feature = "test-boundary")]
    let path = match test_dir() {
        Some(d) => d.join("if_inet6"),
        None => return Interface::Unchecked,
    };
    #[cfg(not(feature = "test-boundary"))]
    let path = PathBuf::from("/proc/net/if_inet6");
    interface_from(&path, mesh).await
}

/// [`interface`] from the file at `path`; read with a cap and a deadline.
pub async fn interface_from(path: &Path, mesh: &[Ipv6Addr]) -> Interface {
    match read_small(path).await {
        Some(text) => parse_if_inet6(&text, mesh),
        None => Interface::Unchecked,
    }
}

/// A small text file, read with a cap ([`MAX_FILE`]) and a deadline;
/// `None` when it cannot be read.
async fn read_small(path: &Path) -> Option<String> {
    let read = async {
        let file = tokio::fs::File::open(path).await?;
        let mut buf = Vec::new();
        file.take(MAX_FILE).read_to_end(&mut buf).await?;
        std::io::Result::Ok(buf)
    };
    match tokio::time::timeout(DEADLINE, read).await {
        Ok(Ok(buf)) => Some(String::from_utf8_lossy(&buf).into_owned()),
        _ => None,
    }
}

/// The interface of the first `/proc/net/if_inet6` line that holds one of
/// `mesh`, if its name is `rayfish` + 1-3 digits. Lines:
/// `<32 hex address> <ifindex> <prefix> <scope> <flags> <name>`. A cut last
/// line (the read cap) does not parse and is skipped.
pub fn parse_if_inet6(text: &str, mesh: &[Ipv6Addr]) -> Interface {
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [addr, _, _, _, _, name] = fields[..] else {
            continue;
        };
        if addr.len() != 32 {
            continue;
        }
        let Ok(bits) = u128::from_str_radix(addr, 16) else {
            continue;
        };
        if mesh.contains(&Ipv6Addr::from(bits)) {
            return if is_rayfish_name(name) {
                Interface::Checked(name.to_owned())
            } else {
                Interface::Unchecked
            };
        }
    }
    Interface::Unchecked
}

/// `^rayfish[0-9]{1,3}$` (Rayfish names its TUN `rayfish%d`, rf:src/tun.rs:468).
pub fn is_rayfish_name(name: &str) -> bool {
    name.strip_prefix("rayfish")
        .is_some_and(|d| (1..=3).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()))
}

/// ufw and firewalld, asked at once; an active ufw whose settings file
/// says `ENABLED=no` counts as [`Unit::Inactive`].
pub async fn check_linux(probe: &LinuxProbe) -> LinuxFirewall {
    let Some(systemctl) = &probe.systemctl else {
        return LinuxFirewall {
            ufw: Unit::Unknown,
            firewalld: Unit::Unknown,
        };
    };
    let ask = |unit: &'static str| async move {
        match run(systemctl, &["is-active", unit], probe.deadline).await {
            Some(r) => parse_is_active(r.code, &r.out),
            None => Unit::Unknown,
        }
    };
    let (mut ufw, firewalld) = tokio::join!(ask("ufw"), ask("firewalld"));
    if ufw == Unit::Active
        && read_small(&probe.ufw_conf)
            .await
            .and_then(|t| ufw_enabled(&t))
            == Some(false)
    {
        ufw = Unit::Inactive;
    }
    LinuxFirewall { ufw, firewalld }
}

/// `ENABLED=` in ufw's settings file (`yes`/`no`, maybe quoted; the last
/// one counts, as when the shell sources it); `None` without one.
pub fn ufw_enabled(conf: &str) -> Option<bool> {
    let mut enabled = None;
    for line in conf.lines().map(str::trim) {
        let Some(value) = line.strip_prefix("ENABLED=") else {
            continue;
        };
        let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
        enabled = match value.to_ascii_lowercase().as_str() {
            "yes" => Some(true),
            "no" => Some(false),
            _ => None,
        };
    }
    enabled
}

/// `systemctl is-active` output (not localized): `active` with exit 0 is
/// [`Unit::Active`]; `inactive`, `failed`, `unknown` are
/// [`Unit::Inactive`]; anything else is [`Unit::Unknown`].
pub fn parse_is_active(code: Option<i32>, out: &[u8]) -> Unit {
    let text = String::from_utf8_lossy(out);
    match text.lines().next().map(str::trim) {
        Some("active") if code == Some(0) => Unit::Active,
        Some("inactive" | "failed" | "unknown") => Unit::Inactive,
        _ => Unit::Unknown,
    }
}

/// The rule and the Public profile, by PowerShell; when PowerShell cannot
/// read the rule (e.g. access denied) but the profile is on, by `netsh`.
pub async fn check_windows(probe: &WindowsProbe) -> WindowsFirewall {
    let unknown = WindowsFirewall {
        rule: RuleState::Unknown,
        public_on: None,
    };
    let Some(ran) = run(&probe.powershell, &[], probe.deadline).await else {
        return unknown;
    };
    let Some(report) = parse_powershell(&ran.out) else {
        return unknown;
    };
    let rule = match report.rule {
        PsRule::Present => RuleState::Present,
        PsRule::Missing | PsRule::Disabled => RuleState::Missing,
        PsRule::Other => RuleState::Unknown,
        // Only worth asking when the answer could matter.
        PsRule::Error if report.public_on == Some(true) => netsh_rule(probe).await,
        PsRule::Error => RuleState::Unknown,
    };
    WindowsFirewall {
        rule,
        public_on: report.public_on,
    }
}

/// The rule by `netsh`, by display name (netsh's `name=` is the display
/// name). Its "no rule" answer is a localized sentence, so "missing" also
/// needs proof that netsh can read the firewall at all: the Public profile
/// read answering with success.
async fn netsh_rule(probe: &WindowsProbe) -> RuleState {
    let name = format!("name={RULE_DISPLAY_NAME}");
    let rule_args = ["advfirewall", "firewall", "show", "rule", name.as_str()];
    let profile_args = ["advfirewall", "show", "publicprofile", "state"];
    let (rule, profile) = tokio::join!(
        run(&probe.netsh, &rule_args, probe.deadline),
        run(&probe.netsh, &profile_args, probe.deadline),
    );
    let netsh_reads = profile.is_some_and(|p| p.code == Some(0));
    match rule {
        Some(r) => parse_netsh(r.code, &r.out, netsh_reads),
        None => RuleState::Unknown,
    }
}

/// What [`WINDOWS_CHECK_SCRIPT`] says about the rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PsRule {
    Present,
    Disabled,
    Other,
    Missing,
    Error,
}

/// [`WINDOWS_CHECK_SCRIPT`]'s answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PsReport {
    pub rule: PsRule,
    pub public_on: Option<bool>,
}

/// The `nestwork-host-fw rule=… public=…` line; `None` without one (the
/// script failed, or something else answered).
pub fn parse_powershell(out: &[u8]) -> Option<PsReport> {
    let text = String::from_utf8_lossy(out);
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| l.split_whitespace().next() == Some(MARKER))?;
    let mut rule = None;
    let mut public_on = None;
    for field in line.split_whitespace().skip(1) {
        match field.split_once('=') {
            Some(("rule", v)) => {
                rule = Some(match v {
                    "present" => PsRule::Present,
                    "disabled" => PsRule::Disabled,
                    "other" => PsRule::Other,
                    "missing" => PsRule::Missing,
                    _ => PsRule::Error,
                })
            }
            Some(("public", v)) => {
                public_on = match v {
                    "1" => Some(true),
                    "0" => Some(false),
                    _ => None,
                }
            }
            _ => {}
        }
    }
    Some(PsReport {
        rule: rule?,
        public_on,
    })
}

/// `netsh advfirewall firewall show rule name=<display name>` output, in
/// any language, by values only (keys and yes/no answers are localized):
/// - exit 0 with a value [`RULE_DISPLAY_NAME`] (the rule name) and a value
///   [`RULE_GROUP`] (its group) → [`RuleState::Present`]; without the group
///   (another rule has the display name) → [`RuleState::Unknown`];
/// - exit 1 with one line and no `key: value` line ("no rules match"),
///   when `netsh_reads` (netsh read the profile) → [`RuleState::Missing`];
/// - anything else → [`RuleState::Unknown`].
///
/// Whether the rule is enabled is not read: netsh says it with a localized
/// word.
pub fn parse_netsh(code: Option<i32>, out: &[u8], netsh_reads: bool) -> RuleState {
    let text = String::from_utf8_lossy(out);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    match code {
        Some(0) => {
            // Values after the first ':' (keys hold none; values may: the
            // display name, IPv6 ranges).
            // Every block netsh shows is a rule with that display name; the
            // group line is in the block (not verbose: no description).
            let values: Vec<&str> = lines
                .iter()
                .filter_map(|l| l.split_once(':'))
                .map(|(_, v)| v.trim())
                .collect();
            if values.contains(&RULE_DISPLAY_NAME) && values.contains(&RULE_GROUP) {
                RuleState::Present
            } else {
                RuleState::Unknown
            }
        }
        Some(1) if netsh_reads && lines.len() == 1 && !lines[0].contains(':') => RuleState::Missing,
        _ => RuleState::Unknown,
    }
}

/// A finished child: exit code and standard output.
#[derive(Debug)]
struct Ran {
    code: Option<i32>,
    out: Vec<u8>,
}

/// Run `program` + `extra`: no stdin, stdout read up to [`MAX_OUTPUT`],
/// stderr dropped, the whole run within `deadline`. `None` when it could
/// not start, overran the deadline or the cap, or failed to read; the child
/// is killed then (`kill_on_drop`), and nothing waits for it.
async fn run(program: &Program, extra: &[&str], deadline: Duration) -> Option<Ran> {
    let mut cmd = tokio::process::Command::new(&program.exe);
    cmd.args(&program.args)
        .args(extra)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        /// No console window when run from a windowed app.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            tracing::debug!(exe = %program.exe.display(), "host firewall check: cannot start: {e}");
            return None;
        }
    };
    let stdout = child.stdout.take()?;
    let work = async {
        let mut out = Vec::new();
        stdout.take(MAX_OUTPUT + 1).read_to_end(&mut out).await?;
        if out.len() as u64 > MAX_OUTPUT {
            return Ok(None);
        }
        let status = child.wait().await?;
        std::io::Result::Ok(Some(Ran {
            code: status.code(),
            out,
        }))
    };
    match tokio::time::timeout(deadline, work).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            tracing::debug!(exe = %program.exe.display(), "host firewall check: {e}");
            None
        }
        Err(_) => {
            tracing::debug!(exe = %program.exe.display(), "host firewall check: no answer within {deadline:?}");
            None
        }
    }
}

#[cfg(test)]
mod tests;
