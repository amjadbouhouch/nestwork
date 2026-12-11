//! Nestwork's view of Rayfish `Status`: one [`Machine`] per peer endpoint
//! (deduped across networks), online/unknown/offline state, and name lookup.
//!
//! Everything here is pure: it takes `ray_proto` structs and returns owned
//! values, so a UI or the engine cache can use it without a socket.
//!
//! Hostnames and other strings come from peers and the daemon, so they are
//! hostile input: [`clean_text`] strips control characters before anything is
//! stored. Stored text is cleaned but not shortened (only bounded at
//! [`MAX_TEXT_CHARS`]); display code cuts names with [`clean_name`].

use std::fmt;
use std::net::Ipv6Addr;

use ray_proto::ipc::{ConnType, NetworkRole, NetworkStatus, NodeStatus, PeerState, PeerStatus};
use serde::{Deserialize, Serialize};

use crate::error::{NestError, Result};

/// Longest name (hostname, network) we display; longer ones are cut with `…`.
pub const MAX_NAME_CHARS: usize = 63;

/// Longest daemon message or failure reason we pass on.
pub const MAX_MESSAGE_CHARS: usize = 300;

/// Hard bound on any stored daemon/peer string (memory guard, not a display cut).
pub const MAX_TEXT_CHARS: usize = 4096;

/// Mesh addresses as text (`"fd00::1"`) in every serde format. The binary
/// form (16 bytes) fails inside the control protocol's tagged enums: serde
/// buffers their fields as human-readable content and then expects a string.
mod ipv6_text {
    use std::net::Ipv6Addr;

    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(ip: &Ipv6Addr, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(ip)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Ipv6Addr, D::Error> {
        let text = std::borrow::Cow::<'de, str>::deserialize(d)?;
        text.parse().map_err(D::Error::custom)
    }
}

/// Coarse liveness as Nestwork shows it.
///
/// Rayfish's `Idle` means "no live link, presumed reachable": it is shown as
/// `Unknown`, never as `Offline`. Only `nestwork ping` gives the truth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Online {
    // Order matters: `max()` picks the best state across networks.
    Offline,
    Unknown,
    Online,
}

impl From<PeerState> for Online {
    fn from(s: PeerState) -> Self {
        match s {
            PeerState::Active => Online::Online,
            PeerState::Idle => Online::Unknown,
            PeerState::Offline => Online::Offline,
        }
    }
}

impl fmt::Display for Online {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Online::Online => "online",
            Online::Unknown => "unknown",
            Online::Offline => "offline",
        })
    }
}

/// How a live link to a peer is carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Conn {
    Direct,
    Relay,
    Tor,
    Unknown,
}

impl From<&ConnType> for Conn {
    fn from(c: &ConnType) -> Self {
        match c {
            ConnType::Direct => Conn::Direct,
            ConnType::Relay => Conn::Relay,
            ConnType::Tor => Conn::Tor,
            ConnType::Unknown => Conn::Unknown,
        }
    }
}

impl fmt::Display for Conn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Conn::Direct => "direct",
            Conn::Relay => "relay",
            Conn::Tor => "tor",
            Conn::Unknown => "unknown",
        })
    }
}

/// One network a machine is on, with its mesh address there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineNetwork {
    pub name: String,
    #[serde(with = "ipv6_text")]
    pub ipv6: Ipv6Addr,
    /// The machine holds this network's key.
    pub is_coordinator: bool,
    /// The name this network's roster gives the machine (cleaned), if any:
    /// Rayfish names a peer per network (`alice` on one, `alice-1` on
    /// another after a clash, rf:src/hostname.rs:127-158), and Magic DNS
    /// answers `<this>.<network>.ray` (rf:src/daemon/mesh/reconverge.rs:810-818).
    #[serde(default)]
    pub hostname: Option<String>,
}

/// One peer machine, merged across every network it shares with us.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Machine {
    /// Full Rayfish endpoint id (64 hex chars). The dedupe key.
    pub endpoint_id: String,
    /// First 10 hex chars, as Rayfish prints it.
    pub short_id: String,
    /// Cleaned hostname, if the peer has one.
    pub hostname: Option<String>,
    /// In the order the daemon lists networks. Never empty.
    pub networks: Vec<MachineNetwork>,
    /// Best state seen on any network.
    pub state: Online,
    /// Link type of the live connection, if any.
    pub conn: Option<Conn>,
    pub rtt_ms: Option<f64>,
    /// Coordinator on at least one network.
    pub is_coordinator: bool,
    /// Another device of the same Rayfish user.
    pub own_device: bool,
    /// The Rayfish user identity (hex) this device is paired to, when it
    /// differs from the device id (rf:src/daemon/mesh/diagnostics.rs:632-633).
    /// Rayfish keys SSH grants and inbound firewall rules on it.
    #[serde(default)]
    pub user_identity: Option<String>,
    /// The last dial failed on a mesh protocol mismatch (`ray update` needed).
    pub incompatible: bool,
}

impl Machine {
    /// `id` (hex) is this device or the Rayfish user it is paired to.
    pub fn holds_identity(&self, id: &str) -> bool {
        let id = id.to_ascii_lowercase();
        self.endpoint_id == id || self.user_identity.as_deref() == Some(id.as_str())
    }

    /// Hostname, or the short id when the peer has none.
    pub fn name(&self) -> &str {
        self.hostname.as_deref().unwrap_or(&self.short_id)
    }

    /// [`Machine::name`] cut to [`MAX_NAME_CHARS`] for tables and messages.
    pub fn display_name(&self) -> String {
        clean_name(self.name())
    }

    /// Mesh address for SSH/sockets: the one on the first network. `None`
    /// only for a `Machine` built by hand or deserialized without networks
    /// (never from [`Overview::from_status`]).
    pub fn ipv6(&self) -> Option<Ipv6Addr> {
        self.networks.first().map(|n| n.ipv6)
    }

    pub fn network_names(&self) -> Vec<&str> {
        self.networks.iter().map(|n| n.name.as_str()).collect()
    }

    /// The machine holds the key of `network` (the signed roster's flag).
    pub fn coordinates(&self, network: &str) -> bool {
        self.networks
            .iter()
            .any(|n| n.name == network && n.is_coordinator)
    }

    /// Its name on `network` (cleaned): the name that network's roster
    /// gives it, which can differ from [`Machine::name`] (`laptop-1` after a
    /// clash, rf:src/hostname.rs:127-158); else [`Machine::display_name`].
    pub fn name_on(&self, network: &str) -> String {
        self.networks
            .iter()
            .find(|n| n.name == network)
            .and_then(|n| n.hostname.as_deref())
            .filter(|h| !h.trim().is_empty())
            .map_or_else(|| self.display_name(), clean_name)
    }

    /// "desktop (a1b2c3d4e5, on home, work)": a label that tells two
    /// same-named machines apart.
    pub fn label(&self) -> String {
        format!(
            "{} ({}, on {})",
            self.display_name(),
            self.short_id,
            self.networks
                .iter()
                .map(|n| clean_name(&n.name))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// The mesh protocol versions of an incompatible network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionMismatch {
    pub network: u32,
    pub ours: u32,
}

/// One network this node is on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetworkInfo {
    pub name: String,
    /// `coordinator`, `member` or `direct`.
    pub role: String,
    #[serde(with = "ipv6_text")]
    pub my_ipv6: Ipv6Addr,
    pub my_hostname: Option<String>,
    /// Peers listed on this network (not counting us).
    pub peers: usize,
    /// Of those, how many have a live link.
    pub online: usize,
    pub incompatible: Option<VersionMismatch>,
    /// Join requests waiting for this node (coordinator only).
    pub pending_requests: usize,
}

impl NetworkInfo {
    /// This node coordinates the network (holds its key).
    pub fn is_coordinator(&self) -> bool {
        self.role == NetworkRole::Coordinator.to_string()
    }
}

/// Everything `nestwork status` / `peers` show, built from one `Status` reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Overview {
    pub endpoint_id: String,
    pub short_id: String,
    /// The VPN is up (false = standby, `ray up` needed).
    pub active: bool,
    pub daemon_version: String,
    pub networks: Vec<NetworkInfo>,
    /// Asked to join, not admitted yet.
    pub pending_networks: Vec<String>,
    /// Saved but not restored yet, with the last failure if any.
    pub inactive_networks: Vec<(String, Option<String>)>,
    /// Peers, deduped by endpoint id, sorted by name then id.
    pub machines: Vec<Machine>,
}

impl Overview {
    pub fn from_status(s: &NodeStatus) -> Self {
        Overview {
            endpoint_id: s.endpoint_id.to_string(),
            short_id: s.endpoint_id.fmt_short().to_string(),
            active: s.active,
            daemon_version: clean_name(&s.daemon_version),
            networks: s.networks.iter().map(network_info).collect(),
            pending_networks: s.pending_networks.iter().map(|n| clean_text(n)).collect(),
            inactive_networks: s
                .inactive_networks
                .iter()
                .map(|n| (clean_text(&n.name), n.reason.as_deref().map(clean_message)))
                .collect(),
            machines: machines(&s.networks),
        }
    }

    /// This node's hostname: the first one any network reports.
    pub fn my_hostname(&self) -> Option<&str> {
        self.networks.iter().find_map(|n| n.my_hostname.as_deref())
    }

    /// Find one machine by full endpoint id, mesh IPv6, hostname
    /// (case-insensitive) or short id.
    ///
    /// Errors: [`NestError::UnknownPeer`] when nothing matches,
    /// [`NestError::AmbiguousPeer`] listing every candidate when the name fits
    /// more than one machine.
    pub fn find(&self, name: &str) -> Result<&Machine> {
        find_machine(&self.machines, name)
    }
}

/// See [`Overview::find`].
pub fn find_machine<'a>(machines: &'a [Machine], name: &str) -> Result<&'a Machine> {
    let wanted = name.trim();
    let unknown = || NestError::UnknownPeer {
        name: clean_name(wanted),
    };
    if wanted.is_empty() {
        return Err(unknown());
    }
    let lower = wanted.to_ascii_lowercase();

    // Exact, unambiguous keys first.
    if let Some(m) = machines.iter().find(|m| m.endpoint_id == lower) {
        return Ok(m);
    }
    if let Ok(ip) = wanted.parse::<Ipv6Addr>()
        && let Some(m) = machines
            .iter()
            .find(|m| m.networks.iter().any(|n| n.ipv6 == ip))
    {
        return Ok(m);
    }

    let hits: Vec<&Machine> = machines
        .iter()
        .filter(|m| {
            m.short_id == lower
                || m.hostname
                    .as_deref()
                    .is_some_and(|h| h.eq_ignore_ascii_case(wanted))
        })
        .collect();
    match hits.as_slice() {
        [] => Err(unknown()),
        [one] => Ok(one),
        many => Err(NestError::AmbiguousPeer {
            name: clean_name(wanted),
            matches: many.iter().map(|m| m.label()).collect(),
        }),
    }
}

/// Merge the peers of every network into one machine per endpoint id.
///
/// Merge rules: networks keep daemon order; state is the best seen; link type
/// and RTT come from the entry with the best state that has a connection;
/// the first non-empty hostname wins; flags are OR-ed.
pub fn machines(networks: &[NetworkStatus]) -> Vec<Machine> {
    let mut out: Vec<Machine> = Vec::new();
    for net in networks {
        let net_name = clean_text(&net.name);
        for p in &net.peers {
            let id = p.endpoint_id.to_string();
            let entry = MachineNetwork {
                name: net_name.clone(),
                ipv6: p.ipv6,
                is_coordinator: p.is_coordinator,
                hostname: hostname(p),
            };
            match out.iter_mut().find(|m| m.endpoint_id == id) {
                Some(m) => merge(m, p, entry),
                None => out.push(new_machine(id, p, entry)),
            }
        }
    }
    out.sort_by(|a, b| {
        a.name()
            .to_lowercase()
            .cmp(&b.name().to_lowercase())
            .then_with(|| a.endpoint_id.cmp(&b.endpoint_id))
    });
    out
}

fn new_machine(endpoint_id: String, p: &PeerStatus, net: MachineNetwork) -> Machine {
    let (conn, rtt_ms) = link(p);
    Machine {
        short_id: p.endpoint_id.fmt_short().to_string(),
        endpoint_id,
        hostname: hostname(p),
        networks: vec![net],
        state: p.state.into(),
        conn,
        rtt_ms,
        is_coordinator: p.is_coordinator,
        own_device: p.is_own_device,
        user_identity: p.user_identity.map(|u| u.to_string()),
        incompatible: p.incompatible,
    }
}

fn merge(m: &mut Machine, p: &PeerStatus, net: MachineNetwork) {
    if !m.networks.iter().any(|n| n.name == net.name) {
        m.networks.push(net);
    }
    let state: Online = p.state.into();
    let (conn, rtt) = link(p);
    if conn.is_some() && (m.conn.is_none() || state > m.state) {
        m.conn = conn;
        m.rtt_ms = rtt;
    }
    m.state = m.state.max(state);
    if m.hostname.is_none() {
        m.hostname = hostname(p);
    }
    m.is_coordinator |= p.is_coordinator;
    m.own_device |= p.is_own_device;
    if m.user_identity.is_none() {
        m.user_identity = p.user_identity.map(|u| u.to_string());
    }
    m.incompatible |= p.incompatible;
}

fn hostname(p: &PeerStatus) -> Option<String> {
    p.hostname
        .as_deref()
        .map(clean_text)
        .filter(|h| !h.trim().is_empty())
}

fn link(p: &PeerStatus) -> (Option<Conn>, Option<f64>) {
    match &p.connection {
        Some(c) => (
            Some(Conn::from(&c.conn_type)),
            c.rtt_ms.filter(|r| r.is_finite() && *r >= 0.0),
        ),
        None => (None, None),
    }
}

fn network_info(n: &NetworkStatus) -> NetworkInfo {
    NetworkInfo {
        name: clean_text(&n.name),
        role: n.role.to_string(),
        my_ipv6: n.my_ipv6,
        my_hostname: n
            .my_hostname
            .as_deref()
            .map(clean_text)
            .filter(|h| !h.trim().is_empty()),
        peers: n.peers.len(),
        online: n
            .peers
            .iter()
            .filter(|p| p.state == PeerState::Active)
            .count(),
        incompatible: n.incompatible.as_ref().map(|v| VersionMismatch {
            network: v.network,
            ours: v.ours,
        }),
        pending_requests: n.pending_requests,
    }
}

/// Result of one `Ping` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PingReport {
    /// Name the daemon resolved (cleaned).
    pub peer_name: String,
    /// Network whose link carried the probes.
    pub network: String,
    pub conn: Conn,
    /// One entry per probe: RTT in ms, or `None` when no reply came.
    pub probes: Vec<Option<f64>>,
}

impl PingReport {
    pub fn sent(&self) -> usize {
        self.probes.len()
    }

    pub fn received(&self) -> usize {
        self.replies().count()
    }

    /// Lost probes in percent, rounded down. 0 when nothing was sent.
    pub fn loss_percent(&self) -> usize {
        match self.sent() {
            0 => 0,
            sent => (sent - self.received()) * 100 / sent,
        }
    }

    /// (min, avg, max) RTT over the replies, if any.
    pub fn rtt_stats(&self) -> Option<(f64, f64, f64)> {
        let n = self.received();
        if n == 0 {
            return None;
        }
        let min = self.replies().fold(f64::INFINITY, f64::min);
        let max = self.replies().fold(f64::NEG_INFINITY, f64::max);
        let avg = self.replies().sum::<f64>() / n as f64;
        Some((min, avg, max))
    }

    fn replies(&self) -> impl Iterator<Item = f64> + '_ {
        self.probes.iter().flatten().copied()
    }
}

/// Make daemon- or peer-supplied text safe to print: control and other
/// invisible format characters become `?`. Bounded at [`MAX_TEXT_CHARS`]
/// only; use [`clean_name`] / [`clean_message`] to cut for display.
pub fn clean_text(s: &str) -> String {
    clean_text_max(s, MAX_TEXT_CHARS)
}

/// [`clean_text`] cut to [`MAX_NAME_CHARS`]: for names in tables and messages.
pub fn clean_name(s: &str) -> String {
    clean_text_max(s, MAX_NAME_CHARS)
}

/// [`clean_text`] cut to [`MAX_MESSAGE_CHARS`]: for daemon errors and reasons.
pub fn clean_message(s: &str) -> String {
    clean_text_max(s, MAX_MESSAGE_CHARS)
}

/// [`clean_text`] with an explicit length cap.
pub fn clean_text_max(s: &str, max_chars: usize) -> String {
    let mut out: String = s
        .chars()
        .take(max_chars)
        .map(|c| if is_unsafe_char(c) { '?' } else { c })
        .collect();
    if s.chars().nth(max_chars).is_some() {
        out.push('…');
    }
    out
}

/// True for characters that must not reach a terminal or a label raw: C0/C1
/// controls and DEL, and invisible format characters that can hide or
/// reorder text: the soft hyphen (U+00AD), the Arabic letter mark (U+061C),
/// the Mongolian vowel separator (U+180E), zero-width space, joiners and
/// LRM/RLM (U+200B–U+200F), line/paragraph separators and bidi
/// embeddings/overrides (U+2028–U+202E), word joiner, invisible operators,
/// bidi isolates and the deprecated shaping controls (U+2060–U+206F), the
/// BOM / zero-width no-break space (U+FEFF), and tag characters
/// (U+E0000–U+E007F). The one list every sanitizer uses ([`clean_text`],
/// `files::escape_text`, `ssh::sanitize_label`, approvals names).
pub fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_text_hides_word_joiner_separators_and_arabic_mark() {
        for c in [
            '\u{2060}', '\u{2063}', '\u{2028}', '\u{2029}', '\u{061C}', '\u{200B}',
        ] {
            assert_eq!(clean_name(&format!("a{c}b")), "a?b", "U+{:04X}", c as u32);
        }
    }

    #[test]
    fn soft_hyphen_mongolian_separator_shaping_controls_and_tags_are_unsafe() {
        for c in [
            '\u{00AD}',
            '\u{180E}',
            '\u{206A}',
            '\u{206F}',
            '\u{E0000}',
            '\u{E0001}',
            '\u{E0078}',
            '\u{E007F}',
        ] {
            assert!(is_unsafe_char(c), "U+{:04X}", c as u32);
            assert_eq!(clean_name(&format!("a{c}b")), "a?b", "U+{:04X}", c as u32);
        }
        // Neighbours stay visible.
        for c in [
            '\u{00AC}',
            '\u{00AE}',
            '\u{1810}',
            '\u{2070}',
            '\u{E0080}',
            'é',
        ] {
            assert!(!is_unsafe_char(c), "U+{:04X}", c as u32);
        }
    }

    #[test]
    fn idle_is_unknown_not_offline() {
        assert_eq!(Online::from(PeerState::Idle), Online::Unknown);
        assert_eq!(Online::from(PeerState::Active), Online::Online);
        assert_eq!(Online::from(PeerState::Offline), Online::Offline);
        assert_eq!(Online::Unknown.to_string(), "unknown");
        assert!(Online::Online > Online::Unknown && Online::Unknown > Online::Offline);
    }

    #[test]
    fn clean_text_strips_escapes_and_caps_length() {
        assert_eq!(clean_text("desk\x1b[2Jtop"), "desk?[2Jtop");
        assert_eq!(clean_text("a\u{202E}b\nc"), "a?b?c");
        let long = "x".repeat(100);
        let cut = clean_name(&long);
        assert_eq!(cut.chars().count(), MAX_NAME_CHARS + 1);
        assert!(cut.ends_with('…'));
        // Stored text is cleaned, not cut to the name cap.
        assert_eq!(clean_text(&long), long);
        let reason = "r".repeat(1000);
        assert_eq!(
            clean_message(&reason).chars().count(),
            MAX_MESSAGE_CHARS + 1
        );
        assert_eq!(
            clean_text(&"y".repeat(10_000)).chars().count(),
            MAX_TEXT_CHARS + 1
        );
        assert_eq!(clean_text("café-ü"), "café-ü");
    }

    /// A `Machine` from an untrusted source (control socket, deserialized)
    /// may have no networks; nothing on it may panic.
    #[test]
    fn machine_without_networks_does_not_panic() {
        let m = Machine {
            endpoint_id: "ab".repeat(32),
            short_id: "abababab".into(),
            hostname: None,
            networks: Vec::new(),
            state: Online::Unknown,
            conn: None,
            rtt_ms: None,
            is_coordinator: false,
            own_device: false,
            user_identity: None,
            incompatible: false,
        };
        assert_eq!(m.ipv6(), None);
        assert_eq!(m.label(), "abababab (abababab, on )");
        assert_eq!(m.display_name(), "abababab");
        assert!(m.network_names().is_empty());
        let found = find_machine(std::slice::from_ref(&m), "fd00::1").unwrap_err();
        assert!(matches!(found, NestError::UnknownPeer { .. }));
    }

    #[test]
    fn long_hostname_kept_whole_in_model_cut_for_display() {
        let m = Machine {
            hostname: Some("h".repeat(80)),
            ..sample()
        };
        assert_eq!(m.name().len(), 80);
        assert_eq!(m.display_name().chars().count(), MAX_NAME_CHARS + 1);
    }

    #[test]
    fn name_and_key_are_per_network() {
        let mut m = Machine {
            hostname: Some("laptop".into()),
            ..sample()
        };
        m.networks.push(MachineNetwork {
            name: "work".into(),
            ipv6: "fd00::2".parse().unwrap(),
            is_coordinator: true,
            hostname: Some("laptop-1".into()),
        });
        assert_eq!(m.name_on("home"), "laptop");
        assert_eq!(m.name_on("work"), "laptop-1");
        assert_eq!(m.name_on("other"), "laptop");
        assert!(!m.coordinates("home"));
        assert!(m.coordinates("work"));
        assert!(!m.coordinates("other"));
    }

    fn sample() -> Machine {
        Machine {
            endpoint_id: "cd".repeat(32),
            short_id: "cdcdcdcdcd".into(),
            hostname: None,
            networks: vec![MachineNetwork {
                name: "home".into(),
                ipv6: "fd00::1".parse().unwrap(),
                is_coordinator: false,
                hostname: None,
            }],
            state: Online::Online,
            conn: None,
            rtt_ms: None,
            is_coordinator: false,
            own_device: false,
            user_identity: None,
            incompatible: false,
        }
    }

    #[test]
    fn ping_report_stats() {
        let r = PingReport {
            peer_name: "d".into(),
            network: "home".into(),
            conn: Conn::Direct,
            probes: vec![Some(10.0), None, Some(20.0)],
        };
        assert_eq!((r.sent(), r.received(), r.loss_percent()), (3, 2, 33));
        assert_eq!(r.rtt_stats(), Some((10.0, 15.0, 20.0)));
        let none = PingReport {
            probes: vec![None, None],
            ..r.clone()
        };
        assert_eq!(none.loss_percent(), 100);
        assert_eq!(none.rtt_stats(), None);
        let empty = PingReport {
            probes: vec![],
            ..r
        };
        assert_eq!(empty.loss_percent(), 0);
    }
}
