//! What the IPv4 bridge reads from Windows: Windows Firewall's inbound
//! block rules and this machine's IPv4 address (NW-60). High review.
//!
//! The bridge's hop to the program is local, so Windows Firewall never
//! filters it. A program the user blocked (for example "Cancel" on Windows'
//! "allow this app?" prompt, which adds block rules) would otherwise become
//! reachable from the mesh. The bridge treats the mesh like a **Private**
//! network: it does not pass a port on when Windows Firewall, with its
//! Private profile on, blocks all inbound traffic there or has an enabled
//! inbound block rule for the Private profile (or every profile) that covers
//! TCP, the port and the listening program ([`Rules::blocks`]).
//!
//! When in doubt, a rule counts as covering: a rule scoped to addresses,
//! interfaces or a service is treated as if it had no scope; a port list
//! with a word Nestwork does not read (`RPC`, …) covers every port; a
//! program path that did not come through intact, or a listener whose path
//! Windows does not show this user, matches every program rule.
//!
//! [`SCRIPT`] reads both through the firewall's COM object and
//! `Find-NetRoute` (the source address Windows picks for 192.0.2.1,
//! TEST-NET-1: the default route's). It opens no socket, so it cannot make
//! Windows Firewall ask anything. Read only, unelevated; numbers and paths
//! only, never localized words. The engine runs it at most every
//! [`super::HOST_REFRESH`], with a deadline.

use std::net::Ipv4Addr;

use super::usable_host_ipv4;

/// The read-only script (`powershell -NoProfile -NonInteractive -Command`).
/// Output, UTF-8:
/// - `nestwork-bridge-host private=<n> blockall=<n>`: Windows Firewall on
///   for the Private profile, and "block all incoming connections" there
///   (`1`/`0`);
/// - one line per enabled inbound block rule: `rule`, protocol number,
///   local ports, profile mask and program path (environment variables
///   expanded), tab-separated;
/// - `ipv4 <address>` or `ipv4 none`;
/// - `nestwork-bridge-host end`.
///
/// Fixed text: nothing is ever put into it.
pub const SCRIPT: &str = "$ErrorActionPreference = 'Stop'; \
[Console]::OutputEncoding = [Text.Encoding]::UTF8; $t = [char]9; \
$p = New-Object -ComObject HNetCfg.FwPolicy2; \
'nestwork-bridge-host private=' + [int]$p.FirewallEnabled(2) + ' blockall=' + [int]$p.BlockAllInboundTraffic(2); \
foreach ($r in $p.Rules) { if ($r.Enabled -and $r.Direction -eq 1 -and $r.Action -eq 0) { \
'rule' + $t + $r.Protocol + $t + [string]$r.LocalPorts + $t + $r.Profiles + $t + \
[Environment]::ExpandEnvironmentVariables([string]$r.ApplicationName) } }; \
$v4 = 'none'; \
try { $a = @(Find-NetRoute -RemoteIPAddress 192.0.2.1 -ErrorAction Stop | Where-Object { $_.IPAddress }); \
if ($a.Count -ge 1) { $v4 = [string]$a[0].IPAddress } } catch { }; \
'ipv4 ' + $v4; 'nestwork-bridge-host end'";

/// Most bytes of [`SCRIPT`] output read; a longer output counts as failed
/// (a machine with ~700 block rules prints ~100 KiB).
pub const MAX_OUTPUT: u64 = 4 * 1024 * 1024;

const MARKER: &str = "nestwork-bridge-host";

/// `NET_FW_PROFILE2_PRIVATE`.
const PROFILE_PRIVATE: i64 = 0x2;
/// `NET_FW_IP_PROTOCOL_TCP` and `NET_FW_IP_PROTOCOL_ANY`.
const PROTOCOL_TCP: u32 = 6;
const PROTOCOL_ANY: u32 = 256;

/// One enabled inbound block rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockRule {
    pub protocol: u32,
    /// `*`, or a comma list of ports, ranges and words.
    pub local_ports: String,
    pub profiles: i64,
    /// Empty: every program.
    pub program: String,
}

/// Windows Firewall as it applies to the mesh, treated as a Private network.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    /// Windows Firewall is on for the Private profile.
    pub private_on: bool,
    /// "Block all incoming connections" for the Private profile.
    pub block_all: bool,
    pub rules: Vec<BlockRule>,
}

impl Rules {
    /// No block at all (tests, and Windows Firewall off).
    pub fn none() -> Self {
        Self::default()
    }

    /// Whether a mesh connection to `port` would be blocked on a Private
    /// network. `programs`: the executable paths of the programs listening
    /// on the port (an empty one: unknown).
    pub fn blocks(&self, port: u16, programs: &[String]) -> bool {
        if !self.private_on {
            return false;
        }
        if self.block_all {
            return true;
        }
        self.rules.iter().any(|r| {
            r.profiles & PROFILE_PRIVATE != 0
                && (r.protocol == PROTOCOL_TCP || r.protocol == PROTOCOL_ANY)
                && ports_cover(&r.local_ports, port)
                && program_matches(&r.program, programs)
        })
    }
}

/// `*` or empty: every port; else a comma list of ports and `a-b` ranges.
/// A word (`RPC`, `IPHTTPS`, …) or anything unreadable covers every port.
pub fn ports_cover(spec: &str, port: u16) -> bool {
    let spec = spec.trim();
    if spec.is_empty() || spec == "*" {
        return true;
    }
    spec.split(',').map(str::trim).any(|part| {
        if let Ok(p) = part.parse::<u16>() {
            return p == port;
        }
        if let Some((a, b)) = part.split_once('-')
            && let (Ok(a), Ok(b)) = (a.trim().parse::<u16>(), b.trim().parse::<u16>())
        {
            return (a..=b).contains(&port);
        }
        true
    })
}

/// A path as Windows compares it: case-insensitive, `\` separators, no
/// `\\?\` prefix.
fn normalize(path: &str) -> String {
    let p = path.trim().replace('/', "\\");
    let p = p.strip_prefix(r"\\?\").unwrap_or(&p);
    p.to_lowercase()
}

/// Whether a rule's program covers the listening `programs`. An empty rule
/// program covers every program; so does a path that did not come through
/// intact (`?` or U+FFFD), and so does any rule program when a listener's
/// path is unknown (empty) or there is none.
pub fn program_matches(rule_program: &str, programs: &[String]) -> bool {
    let rule = normalize(rule_program);
    if rule.is_empty() || rule.contains('?') || rule.contains('\u{fffd}') {
        return true;
    }
    if programs.is_empty() || programs.iter().any(|p| p.trim().is_empty()) {
        return true;
    }
    programs.iter().any(|p| normalize(p) == rule)
}

/// What [`SCRIPT`] printed: the rules and the IPv4 address (`None`: no
/// usable one). `None` when the output is not complete or not as expected:
/// the bridge then passes nothing on.
pub fn parse(out: &str) -> Option<(Rules, Option<Ipv4Addr>)> {
    let mut lines = out.lines().map(|l| l.trim_end_matches('\r'));
    let head = lines.next()?.trim_start_matches('\u{feff}');
    let mut words = head.split(' ');
    if words.next()? != MARKER {
        return None;
    }
    let flag = |w: Option<&str>, key: &str| -> Option<bool> {
        match w?.strip_prefix(key)? {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        }
    };
    let mut rules = Rules {
        private_on: flag(words.next(), "private=")?,
        block_all: flag(words.next(), "blockall=")?,
        rules: Vec::new(),
    };
    let mut ipv4: Option<Option<Ipv4Addr>> = None;
    let mut ended = false;
    for line in lines {
        if ended {
            return None;
        }
        if let Some(rest) = line.strip_prefix("rule\t") {
            if ipv4.is_some() {
                return None;
            }
            let f: Vec<&str> = rest.split('\t').collect();
            let [protocol, ports, profiles, program] = f[..] else {
                return None;
            };
            rules.rules.push(BlockRule {
                protocol: protocol.trim().parse().ok()?,
                local_ports: ports.to_owned(),
                profiles: profiles.trim().parse().ok()?,
                program: program.to_owned(),
            });
        } else if let Some(v) = line.strip_prefix("ipv4 ") {
            if ipv4.is_some() {
                return None;
            }
            ipv4 = Some(match v.trim() {
                "none" => None,
                a => a
                    .parse::<Ipv4Addr>()
                    .ok()
                    .filter(|ip| usable_host_ipv4(*ip)),
            });
        } else if line == format!("{MARKER} end") {
            ended = true;
        } else if !line.trim().is_empty() {
            return None;
        }
    }
    if !ended {
        return None;
    }
    Some((rules, ipv4?))
}
