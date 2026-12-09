//! Mesh SSH client (russh, `none` auth, compression off). Slice S3. High review.
//!
//! Rayfish runs a plain SSH server on each node's mesh IPv6 (port 22 by
//! default). It authenticates the *peer* by its mesh source address and a
//! per-network allow list, so the client uses auth method `none` with the
//! wanted login user. Our side still verifies the host key: keys are pinned
//! per Rayfish endpoint id (trust on first use, [`hostkeys`]).
//!
//! Entry point: [`connect`] → [`SshSession`]. Files (S4), terminal (S7),
//! the engine link (S8) and port forwards (S9) open channels on that session.

pub mod connect;
pub mod hostkeys;

use std::collections::BTreeMap;
use std::net::Ipv6Addr;

use serde::Deserialize;

use crate::config::Paths;
use crate::error::{NestError, Result};
use crate::ray::{Machine, RayClient};

pub use connect::{
    ConnectOptions, DEFAULT_CONNECT_TIMEOUT, DEFAULT_KEEPALIVE_INTERVAL, DEFAULT_OP_TIMEOUT,
    ExecOutput, PtySpec, SshSession, connect, connect_with,
};
pub use hostkeys::{KnownPeers, Trust};

/// Mesh SSH port when Rayfish does not report another one.
pub const DEFAULT_SSH_PORT: u16 = 22;

/// The machine to reach. Filled from Rayfish status by the caller (S1's
/// `Machine` maps onto this later).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshPeer {
    /// Rayfish endpoint id: the identity host keys are pinned to.
    pub endpoint_id: String,
    /// Mesh IPv6 address (`PeerStatus.ipv6`). `None` → cannot connect.
    pub ipv6: Option<Ipv6Addr>,
    /// Mesh SSH port (`FirewallSshState.port`, default 22).
    pub ssh_port: u16,
    /// Display name (hostname or short id). Used in messages only.
    pub name: String,
}

impl SshPeer {
    pub fn new(
        endpoint_id: impl Into<String>,
        ipv6: Option<Ipv6Addr>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            endpoint_id: endpoint_id.into(),
            ipv6,
            ssh_port: DEFAULT_SSH_PORT,
            name: name.into(),
        }
    }

    pub fn with_port(mut self, port: u16) -> Self {
        self.ssh_port = port;
        self
    }

    /// The SSH target for a machine found with `Overview::find` (S1): its
    /// endpoint id, mesh IPv6 (`Machine::ipv6`, `None` if Rayfish reported
    /// none) and name, on `ssh_port` (see [`mesh_ssh_port`]).
    pub fn from_machine(machine: &Machine, ssh_port: u16) -> Self {
        Self {
            endpoint_id: machine.endpoint_id.clone(),
            ipv6: machine.ipv6(),
            ssh_port,
            name: machine.name().to_owned(),
        }
    }

    /// Name for messages: the display name, else the endpoint id, with
    /// control, zero-width and bidi characters removed and the length capped.
    /// The name is chosen by the peer: show it as a quoted label only, never
    /// inside a command the user is told to run.
    pub fn label(&self) -> String {
        let name = sanitize_label(&self.name);
        if name.is_empty() {
            sanitize_label(&self.endpoint_id)
        } else {
            name
        }
    }

    /// Label for SSH errors: the sanitized name plus the short endpoint id,
    /// as in `desk (a1b2c3d4e5)`, so two machines that share a name are told
    /// apart. Without a name (or when the name is the short id itself), the
    /// short id alone. A quoted label, never part of a command hint.
    pub fn error_label(&self) -> String {
        let name = sanitize_label(&self.name);
        let short = self.short_id();
        if name.is_empty() || name == short {
            short
        } else {
            format!("{name} ({short})")
        }
    }

    /// The first [`SHORT_ID_CHARS`] characters of the endpoint id, as
    /// Rayfish prints a short id (iroh `fmt_short`), sanitized for display.
    pub fn short_id(&self) -> String {
        sanitize_label(&self.endpoint_id)
            .chars()
            .take(SHORT_ID_CHARS)
            .collect()
    }
}

/// Length of a short endpoint id: Rayfish prints the first 5 bytes as hex.
pub const SHORT_ID_CHARS: usize = 10;

/// The SSH target for `machine`: mesh SSH port from `[ssh.ports]` in
/// `config.toml` if set for it (endpoint id first, then exact name), else
/// this machine's own port from Rayfish ([`mesh_ssh_port`]; only asked when
/// no override applies).
pub async fn peer_for_machine(
    paths: &Paths,
    client: &RayClient,
    machine: &Machine,
) -> Result<SshPeer> {
    let peer = SshPeer::from_machine(machine, DEFAULT_SSH_PORT);
    let cfg = {
        let paths = paths.clone();
        tokio::task::spawn_blocking(move || SshConfig::load(&paths))
            .await
            .map_err(|e| NestError::Io(std::io::Error::other(e)))??
    };
    let port = match cfg.port_for(&peer) {
        Some(p) => p,
        None => mesh_ssh_port(client).await?,
    };
    Ok(peer.with_port(port))
}

/// This machine's mesh SSH port from Rayfish (`FirewallSshShow`, an open
/// read: rf:src/daemon/ipc_dispatch.rs:25; reply built in
/// rf:src/daemon/mesh/firewall.rs:849-889). Port 0 → [`DEFAULT_SSH_PORT`].
///
/// Rayfish reports only this node's configured port (`ssh_port` in its
/// config, default 22); it does not publish peers' ports, and a peer's NAT
/// rewrites only its *own* configured port (rf:src/forward.rs:194-198).
/// Nestwork uses the local port for a peer unless `[ssh.ports]` names one
/// ([`peer_for_machine`]). A wrong port shows as "offline or unreachable"
/// (the hint names `[ssh.ports]`); if that port is open on the peer it may
/// reach another SSH server there, whose key TOFU would then pin.
pub async fn mesh_ssh_port(client: &RayClient) -> Result<u16> {
    // One place sends `FirewallSshShow`: S2's `RayAdmin::ssh_status`.
    let port = crate::ray::mutate::RayAdmin::new(client.clone())
        .ssh_status()
        .await?
        .port;
    Ok(if port == 0 { DEFAULT_SSH_PORT } else { port })
}

/// Longest label shown in messages.
const MAX_LABEL_CHARS: usize = 64;

/// Drop control characters (incl. ESC), zero-width and bidi characters (the
/// shared list, [`crate::ray::model::is_unsafe_char`]) and backticks (they
/// delimit commands in our hints); cap length.
pub(crate) fn sanitize_label(text: &str) -> String {
    text.chars()
        .filter(|c| !crate::ray::model::is_unsafe_char(*c) && *c != '`')
        .take(MAX_LABEL_CHARS)
        .collect()
}

/// The `[ssh]` section of `config.toml`.
///
/// ```toml
/// [ssh.users]
/// # login user per peer; key = peer name or Rayfish endpoint id
/// desktop = "alice"
/// "3f2a…full-endpoint-id" = "admin"
///
/// [ssh.ports]
/// # mesh SSH port per peer, when it differs from this machine's
/// desktop = 2222
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SshConfig {
    /// Login user per peer (name or endpoint id). Default: the local user name.
    #[serde(default)]
    pub users: BTreeMap<String, String>,
    /// Mesh SSH port per peer (name or endpoint id). Default: this machine's
    /// own mesh SSH port from Rayfish ([`mesh_ssh_port`]).
    #[serde(default)]
    pub ports: BTreeMap<String, u16>,
}

#[derive(Debug, Default, Deserialize)]
struct ConfigFile {
    #[serde(default)]
    ssh: Option<toml::Value>,
}

impl SshConfig {
    /// Read the `[ssh]` section of `config.toml`. A missing file or section is
    /// the default. A file that does not parse is an error naming the file.
    /// Other sections are ignored (other slices own them).
    pub fn load(paths: &Paths) -> Result<Self> {
        let path = paths.config_file();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => {
                return Err(NestError::Config(format!(
                    "cannot read {}: {e}",
                    path.display()
                )));
            }
        };
        Self::parse(&text)
            .map_err(|why| NestError::Config(format!("{} is not valid: {why}", path.display())))
    }

    /// Parse the `[ssh]` section out of a whole `config.toml` text.
    pub fn parse(text: &str) -> std::result::Result<Self, String> {
        let file: ConfigFile = toml::from_str(text).map_err(|e| e.to_string())?;
        let Some(section) = file.ssh else {
            return Ok(Self::default());
        };
        let cfg: SshConfig = section
            .try_into()
            .map_err(|e: toml::de::Error| format!("[ssh]: {e}"))?;
        for (peer, user) in &cfg.users {
            validate_user(user).map_err(|why| format!("[ssh.users] {peer:?}: {why}"))?;
        }
        if let Some(peer) = cfg.ports.iter().find(|(_, p)| **p == 0).map(|(k, _)| k) {
            return Err(format!("[ssh.ports] {peer:?}: port must be 1-65535"));
        }
        Ok(cfg)
    }

    /// Configured login user for `peer`: by endpoint id first, then by the
    /// exact name. No case folding: a peer that renames itself must not pick
    /// up another machine's login user by a case trick.
    pub fn user_for(&self, peer: &SshPeer) -> Option<&str> {
        per_peer(&self.users, peer).map(String::as_str)
    }

    /// Configured mesh SSH port for `peer`; same matching as [`Self::user_for`].
    pub fn port_for(&self, peer: &SshPeer) -> Option<u16> {
        per_peer(&self.ports, peer).copied()
    }
}

/// Entry for `peer`: by endpoint id first, then by the exact (non-empty) name.
fn per_peer<'a, V>(map: &'a BTreeMap<String, V>, peer: &SshPeer) -> Option<&'a V> {
    map.get(&peer.endpoint_id).or_else(|| {
        (!peer.name.is_empty())
            .then(|| map.get(&peer.name))
            .flatten()
    })
}

/// Login user rule (plan §11.4): explicit `user`, else the per-peer config
/// override, else the local user name.
pub fn login_user(
    explicit: Option<&str>,
    config: &SshConfig,
    peer: &SshPeer,
    local: Option<String>,
) -> Result<String> {
    let user = match explicit.or_else(|| config.user_for(peer)) {
        Some(u) => u.to_owned(),
        None => local.ok_or_else(|| {
            NestError::Config(format!(
                "cannot tell the local user name (USER and LOGNAME are unset); \
                 set it for {} in config.toml under [ssh.users]",
                peer.error_label()
            ))
        })?,
    };
    validate_user(&user).map_err(|why| NestError::Config(format!("login user {user:?}: {why}")))?;
    Ok(user)
}

/// The local user name from `USER`, else `LOGNAME`.
pub fn local_username() -> Option<String> {
    ["USER", "LOGNAME"]
        .iter()
        .filter_map(std::env::var_os)
        .filter_map(|v| v.into_string().ok())
        .find(|v| !v.is_empty())
}

fn validate_user(user: &str) -> std::result::Result<(), &'static str> {
    if user.is_empty() {
        return Err("must not be empty");
    }
    if user.len() > 64 {
        return Err("longer than 64 characters");
    }
    // The user lands inside the `ray ssh allow … --user <user>` hint: keep it
    // to characters that are inert in a shell.
    if user.starts_with('-')
        || !user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@'))
    {
        return Err(
            "may contain only letters, digits, '.', '_', '-' and '@', and must not start with '-'",
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> SshPeer {
        SshPeer::new("abc123", Some(Ipv6Addr::LOCALHOST), "Desktop")
    }

    #[test]
    fn default_user_is_local_name() {
        let cfg = SshConfig::default();
        assert_eq!(
            login_user(None, &cfg, &peer(), Some("me".into())).unwrap(),
            "me"
        );
        assert!(matches!(
            login_user(None, &cfg, &peer(), None),
            Err(NestError::Config(m)) if m.contains("[ssh.users]")
        ));
    }

    #[test]
    fn per_peer_override_by_id_then_name() {
        let cfg = SshConfig::parse(
            "[other]\nx = 1\n[ssh.users]\ndesktop = \"alice\"\nabc123 = \"root\"\n",
        )
        .unwrap();
        assert_eq!(
            login_user(None, &cfg, &peer(), Some("me".into())).unwrap(),
            "root"
        );
        let by_name = SshConfig::parse("[ssh.users]\nDesktop = \"alice\"\n").unwrap();
        assert_eq!(
            login_user(None, &by_name, &peer(), Some("me".into())).unwrap(),
            "alice"
        );
        // Explicit wins.
        assert_eq!(
            login_user(Some("bob"), &by_name, &peer(), None).unwrap(),
            "bob"
        );
    }

    #[test]
    fn name_match_is_exact_no_case_folding() {
        // Config pins "desktop"; a peer that calls itself "Desktop" gets no override.
        let cfg = SshConfig::parse("[ssh.users]\ndesktop = \"admin\"\n").unwrap();
        assert_eq!(cfg.user_for(&peer()), None);
        assert_eq!(
            login_user(None, &cfg, &peer(), Some("me".into())).unwrap(),
            "me"
        );
    }

    #[test]
    fn user_names_are_shell_inert() {
        for ok in ["alice", "a.b_c-d", "me@corp"] {
            assert!(validate_user(ok).is_ok(), "{ok}");
        }
        for bad in ["a;b", "$(id)", "`id`", "-oProxy", "a|b", "a'b", "é"] {
            assert!(validate_user(bad).is_err(), "{bad}");
            assert!(login_user(Some(bad), &SshConfig::default(), &peer(), None).is_err());
        }
    }

    #[test]
    fn label_drops_escapes_and_bidi_and_is_capped() {
        let p = SshPeer::new("id", None, "evil\x1b]0;pwn\x07\u{202E}name");
        assert_eq!(p.label(), "evil]0;pwnname");
        let long = SshPeer::new("id", None, "x".repeat(500));
        assert_eq!(long.label().chars().count(), 64);
        assert_eq!(SshPeer::new("id\n", None, "\x1b").label(), "id");
        assert_eq!(SshPeer::new("id", None, "a`id`b").label(), "aidb");
        assert_eq!(p.error_label(), "evil]0;pwnname (id)");
        assert_eq!(long.error_label(), format!("{} (id)", "x".repeat(64)));
    }

    #[test]
    fn label_drops_zero_width_and_every_bidi_control() {
        let hidden = [
            '\u{200B}', '\u{200C}', '\u{200D}', '\u{2060}', '\u{FEFF}', '\u{061C}', '\u{200E}',
            '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}',
            '\u{2067}', '\u{2068}', '\u{2069}', '\u{2028}', '\u{2029}',
        ];
        for c in hidden {
            let p = SshPeer::new("id", None, format!("de{c}sk"));
            assert_eq!(p.label(), "desk", "U+{:04X}", c as u32);
            assert_eq!(p.error_label(), "desk (id)", "U+{:04X}", c as u32);
        }
        // Visible non-ASCII stays.
        assert_eq!(SshPeer::new("id", None, "bürö").label(), "bürö");
    }

    #[test]
    fn label_tells_same_named_machines_apart_by_short_id() {
        let a = SshPeer::new("a1b2c3d4e5".to_owned() + &"0".repeat(54), None, "desk");
        let b = SshPeer::new("f6e5d4c3b2".to_owned() + &"0".repeat(54), None, "desk");
        assert_eq!(a.error_label(), "desk (a1b2c3d4e5)");
        assert_eq!(b.error_label(), "desk (f6e5d4c3b2)");
        assert_ne!(a.error_label(), b.error_label());
        // A peer without a hostname is named by its short id: shown once.
        let c = SshPeer::new("a1b2c3d4e5ff", None, "a1b2c3d4e5");
        assert_eq!(c.error_label(), "a1b2c3d4e5");
        let d = SshPeer::new("0123456789abcdef", None, "");
        assert_eq!(d.error_label(), "0123456789");
    }

    #[test]
    fn port_override_by_id_then_exact_name() {
        let cfg = SshConfig::parse(
            "[ssh.ports]\nDesktop = 2222\nabc123 = 2200\ndesktop = 9\n[ssh.users]\nx = \"y\"\n",
        )
        .unwrap();
        assert_eq!(cfg.port_for(&peer()), Some(2200));
        let by_name = SshConfig::parse("[ssh.ports]\nDesktop = 2222\n").unwrap();
        assert_eq!(by_name.port_for(&peer()), Some(2222));
        let other_case = SshConfig::parse("[ssh.ports]\ndesktop = 2222\n").unwrap();
        assert_eq!(other_case.port_for(&peer()), None);
        assert!(SshConfig::parse("[ssh.ports]\nd = 0\n").is_err());
        assert!(SshConfig::parse("[ssh.ports]\nd = 70000\n").is_err());
        assert!(SshConfig::parse("[ssh.ports]\nd = \"22\"\n").is_err());
    }

    #[test]
    fn bad_config_is_an_error() {
        assert!(SshConfig::parse("[ssh]\nusers = 3\n").is_err());
        assert!(SshConfig::parse("[ssh]\ntypo = 1\n").is_err());
        assert!(SshConfig::parse("[ssh.users]\nd = \"two words\"\n").is_err());
        assert!(SshConfig::parse("not toml [").is_err());
        assert_eq!(SshConfig::parse("").unwrap(), SshConfig::default());
    }

    #[test]
    fn load_names_the_file_on_error_and_defaults_when_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path().join("h")).unwrap();
        assert_eq!(SshConfig::load(&paths).unwrap(), SshConfig::default());
        std::fs::create_dir(paths.home()).unwrap();
        std::fs::write(paths.config_file(), "[ssh.users]\nx = \n").unwrap();
        let msg = SshConfig::load(&paths).unwrap_err().to_string();
        assert!(msg.contains("config.toml"), "{msg}");
    }

    #[test]
    fn from_machine_takes_id_ipv6_name_and_port() {
        use crate::ray::{MachineNetwork, Online};
        let ip: Ipv6Addr = "fd00::7".parse().unwrap();
        let mut m = Machine {
            endpoint_id: "ab".repeat(32),
            short_id: "ababababab".into(),
            hostname: Some("desk".into()),
            networks: vec![MachineNetwork {
                name: "home".into(),
                ipv6: ip,
                is_coordinator: false,
                hostname: None,
            }],
            state: Online::Online,
            conn: None,
            rtt_ms: None,
            is_coordinator: false,
            own_device: false,
            incompatible: false,
            user_identity: None,
        };
        let p = SshPeer::from_machine(&m, 2222);
        assert_eq!(p.endpoint_id, "ab".repeat(32));
        assert_eq!(p.ipv6, Some(ip));
        assert_eq!(p.ssh_port, 2222);
        assert_eq!(p.name, "desk");
        m.hostname = None;
        m.networks.clear();
        let p = SshPeer::from_machine(&m, 22);
        assert_eq!(p.name, "ababababab");
        assert_eq!(p.ipv6, None);
    }

    #[test]
    fn label_falls_back_to_endpoint_id() {
        let p = SshPeer::new("abc", None, "");
        assert_eq!(p.label(), "abc");
        assert_eq!(p.ssh_port, 22);
        assert_eq!(p.with_port(2222).ssh_port, 2222);
    }
}
