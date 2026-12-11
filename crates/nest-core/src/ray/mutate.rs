//! Changes to the Rayfish network with operator rights: invites, join, join
//! requests, mesh SSH grants, firewall port rules, kick (slice S2); create a
//! network, up, down (slice S-M1); open and close a network to its machines
//! (slice L1); rename this machine (slice R-1); make another device a
//! coordinator ([`coordinator`], slice C-1). **High review.**
//!
//! Every change goes through [`RayAdmin`], which, before it sends anything:
//! 1. checks arguments locally (invite code decode and length, `reusable` with
//!    `hostname`, ids, user names); a failure sends nothing;
//! 2. checks the network name against `Status` (an open read);
//! 3. checks the daemon socket: not a symlink, a real socket, owned by root
//!    ([`check_socket`]); then, on the connected stream, that the process
//!    serving it runs as root (peer credentials). Reads skip this.
//!    Windows: the client opens Rayfish's pipe only through
//!    `ray_proto::ipc::connect()`, which, for every request (reads too),
//!    refuses before anything is sent a pipe object not created by
//!    LocalSystem (a squatter while the service is stopped). It cannot tell
//!    an instance another logged-in user added while the service runs
//!    (Rayfish's pipe ACL; see [`super::client`]). [`SocketOwner`] has no
//!    effect there.
//!
//! Peers go to Rayfish as full endpoint ids, never as names: Rayfish resolves
//! a network-scoped peer by **exact hostname first**
//! (rf:src/daemon/network_registry.rs:1767-1800, rf:src/membership.rs:283),
//! so a peer could name itself after another's id. [`RayAdmin`] refuses to
//! send an id that some roster entry uses as its hostname.
//!
//! Invite codes are secrets: [`InviteCode`] has no `Display`, a redacted
//! `Debug`, and errors about it use fixed texts. Nothing here logs one.

use std::fmt;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt};
#[cfg(unix)]
use std::path::Path;
use std::time::Duration;

use ray_proto::invite::{MAX_CODE_LEN, decode_invite_code};
use ray_proto::ipc::{FirewallRuleView, IpcMessage, NodeStatus};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use tokio::net::UnixStream;

use super::client::{RayClient, unexpected};
use super::model::{Machine, Overview, clean_message, clean_name, clean_text};
use crate::error::{NestError, Result};
use crate::services::{
    Access, blocking_denies, has_open_rule_selector, is_open_rule, network_access,
    network_access_by_rules, rules_still_allowing,
};

/// Client-side timeout for `Join`: the daemon dials the coordinator and runs
/// the admission handshake before it answers (plan §2).
pub const JOIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Client-side timeout for `Create`: the daemon seals and publishes the new
/// network's signed record before it answers
/// (rf:src/daemon/network_registry.rs:1361-1505), which can take seconds.
/// Rayfish's own CLI waits without a limit (rf:src/cli/mod.rs:66-70).
pub const CREATE_TIMEOUT: Duration = Duration::from_secs(30);

/// Client-side timeout for `Up` / `Down`: the daemon brings the TUN link,
/// routes and DNS up or down before it answers
/// (rf:src/daemon/mesh/runtime.rs:1249-1510, 2167-2268).
pub const UP_DOWN_TIMEOUT: Duration = Duration::from_secs(15);

/// Client-side timeout for one `SetHostname`: before it answers, the daemon
/// tells each connected peer of the network in turn, opening a stream to
/// each with no limit of its own (rf:src/daemon/mod.rs:1261-1262,
/// 1299-1310), and a coordinator republishes the network's signed record
/// (rf:src/daemon/mod.rs:1263-1274). Rayfish saves the new name first
/// (rf:src/daemon/mod.rs:1219-1229), so a timeout may come after the rename
/// happened ([`RenameResult::NotConfirmed`]).
pub const RENAME_TIMEOUT: Duration = Duration::from_secs(30);

/// Names Rayfish treats as no name: several machines report them, so a
/// device whose OS name folds to one gets a random word instead
/// (rf:src/hostname.rs:7-11, 110-113). A rename refuses them
/// (orchestrator decision R-1).
pub const PLACEHOLDER_HOSTNAMES: [&str; 3] = ["localhost", "unknown", "android"];

/// Most rows taken from one Rayfish list (networks to rename, kick
/// targets): bounds the work and the reply whatever the daemon sends.
pub const MAX_LIST_ROWS: usize = 1_000;

/// Longest network name or hostname Rayfish takes (rf:src/hostname.rs:116-118).
pub const MAX_RAY_LABEL_LEN: usize = 63;

/// A network name Nestwork never creates, though Rayfish allows it: Rayfish
/// writes a firewall rule's any-network scope as `any`
/// (rf:src/firewall.rs:1214), so a network of that name is ambiguous in every
/// rule (see [`FirewallRule`]). Hostnames named `any` are not affected.
pub const RESERVED_NETWORK_NAME: &str = "any";

/// The packet tunnel's refusal of `Up`/`Down`/`Shutdown`
/// (rf:src/daemon/mesh/bootstrap.rs:1585); matched by prefix.
const APP_LIFECYCLE_REFUSAL: &str = "Use the Rayfish app to connect";

/// Default lifetime of a single-use invite (Rayfish's own default,
/// rf:src/cli/invite.rs:123-129).
pub const DEFAULT_INVITE_EXPIRY: Duration = Duration::from_secs(7 * 86_400);
/// Default lifetime of a reusable key (same source).
pub const DEFAULT_REUSABLE_EXPIRY: Duration = Duration::from_secs(30 * 86_400);
/// Longest invite lifetime Nestwork asks for.
pub const MAX_INVITE_EXPIRY: Duration = Duration::from_secs(365 * 86_400);

/// Test-only: when set to `1` in a **debug** build, [`RayAdmin::from_env`]
/// accepts a daemon socket owned by the current user instead of root (the
/// fake daemon in tests). Release builds ignore it.
pub const TRUST_USER_SOCKET_ENV: &str = "NEST_TEST_TRUST_USER_RAY_SOCKET";

/// Printed to stderr whenever [`TRUST_USER_SOCKET_ENV`] takes effect.
pub const TRUST_USER_SOCKET_WARNING: &str = "nestwork: warning: NEST_TEST_TRUST_USER_RAY_SOCKET=1 \
     (debug build): trusting a Rayfish socket owned by this user instead of root";

/// Longest login user name accepted for an SSH grant.
const MAX_USER_CHARS: usize = 32;
/// Most login users in one grant.
const MAX_USERS: usize = 16;

/// Make another device a coordinator (slice C-1).
mod coordinator;
pub use coordinator::{CoordinatorEntry, Coordinators, GRANT_TIMEOUT, Grant, GrantOutcome};

// ---------------------------------------------------------------------------
// Invite codes

/// A decoded invite code. Holds the secret: no `Display`, redacted `Debug`.
pub struct InviteCode {
    network_key: String,
    coordinator: String,
    secret: Vec<u8>,
    len: usize,
}

impl fmt::Debug for InviteCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InviteCode([redacted])")
    }
}

impl InviteCode {
    /// Check and decode a code locally (length cap, base58, checksum, keys)
    /// with `ray_proto::invite::decode_invite_code`. Errors never contain any
    /// part of `code`. Whitespace and byte order marks (U+FEFF) around the
    /// code are ignored: Windows PowerShell 5.1 can put a BOM in front of
    /// text it pipes to a program.
    pub fn parse(code: &str) -> Result<Self> {
        let code = code.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if code.is_empty() {
            return Err(NestError::InvalidInvite { reason: "empty" });
        }
        // Checked here too (decode does it as well) so the message is ours.
        if code.chars().count() > MAX_CODE_LEN {
            return Err(NestError::InvalidInvite {
                reason: "too long (an invite code has at most 120 characters)",
            });
        }
        let decoded = decode_invite_code(code).map_err(|e| {
            // The decoder's text can quote a character of the code (bs58
            // errors); map it to a fixed reason and drop the original.
            let text = e.to_string();
            let reason = if text.contains("checksum") {
                "checksum mismatch (was it copied in full?)"
            } else if text.contains("expected") {
                "wrong length (was it copied in full?)"
            } else if text.contains("key in invite") {
                "it does not contain valid Rayfish keys"
            } else {
                "it is not a Rayfish invite code (unexpected characters)"
            };
            NestError::InvalidInvite { reason }
        })?;
        Ok(Self {
            network_key: decoded.network_key.to_string(),
            coordinator: decoded.coordinator.to_string(),
            secret: decoded.secret,
            len: code.len(),
        })
    }

    /// Network public key (hex). Public, safe to show.
    pub fn network_key(&self) -> &str {
        &self.network_key
    }

    /// Endpoint id (hex) of the coordinator that minted it. Public.
    pub fn coordinator(&self) -> &str {
        &self.coordinator
    }

    /// Length of the code in characters (for logs: sizes only).
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

// ---------------------------------------------------------------------------
// Results

/// A freshly minted invite. `code` is the secret: show it once, never log it.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct CreatedInvite {
    pub code: String,
    pub id: String,
    pub expires_secs: u64,
    pub reusable: bool,
    pub hostname: Option<String>,
}

impl fmt::Debug for CreatedInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedInvite")
            .field("code", &"[redacted]")
            .field("id", &self.id)
            .field("expires_secs", &self.expires_secs)
            .field("reusable", &self.reusable)
            .field("hostname", &self.hostname)
            .finish()
    }
}

/// Options for [`RayAdmin::invite_create`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InviteOptions {
    /// `None` = Rayfish's default (7 d single-use, 30 d reusable).
    pub expires: Option<Duration>,
    /// Hostname the coordinator assigns on redemption (single-use only).
    pub hostname: Option<String>,
    /// Multi-use, expiring key.
    pub reusable: bool,
}

/// One invite of a network, as `InviteList` reports it (cleaned).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteEntry {
    pub id: String,
    /// `pending`, `active`, `redeemed`, `revoked`, `expired` or `refused: …`.
    pub status: String,
    pub created: u64,
    pub expires: u64,
    /// Short id of the machine that used it.
    pub redeemer: Option<String>,
    pub hostname: Option<String>,
    pub reusable: bool,
}

/// What [`RayAdmin::invite_revoke`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevokeOutcome {
    /// Revoked now; the daemon's message.
    Revoked { id: String, message: String },
    /// It was revoked before; nothing was sent.
    AlreadyRevoked { id: String },
}

/// Options for [`RayAdmin::join`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JoinOptions {
    /// Local name for the network on this machine.
    pub name: Option<String>,
    /// Hostname to ask for (a single-use invite may bind its own).
    pub hostname: Option<String>,
}

/// Result of a join.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum JoinOutcome {
    /// Admitted now.
    Joined { network: String, my_ipv6: String },
    /// Queued for the coordinator's approval; the daemon's message.
    Queued { message: String },
}

/// A network this machine just created and coordinates. The network key
/// Rayfish also returns is not kept (nothing in Nestwork needs it; `Status`
/// shows it to key holders).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreatedNetwork {
    /// The local name Rayfish registered (cleaned).
    pub name: String,
    /// This machine's mesh address on it.
    pub my_ipv6: String,
}

/// What [`RayAdmin::rename_self`] did on one network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameLine {
    /// The network (cleaned).
    pub network: String,
    /// This machine's name there before (cleaned); `None` when Rayfish
    /// listed none.
    pub old: Option<String>,
    pub result: RenameResult,
}

/// The result of a rename on one network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameResult {
    /// It already had that name: nothing was sent.
    Unchanged,
    /// Rayfish took the new name. `name` is the one it applied: on a
    /// network this machine coordinates, a name another member has gets a
    /// `-1`, `-2` … suffix at once (rf:src/daemon/mod.rs:1206-1212); on a
    /// network it is a member of, the coordinator may still change it
    /// later, and the next reading shows that.
    Renamed { name: String },
    /// Rayfish did not answer within [`RENAME_TIMEOUT`]
    /// ([`RayAdmin::rename_timeout`]). It saves the name
    /// before it answers (rf:src/daemon/mod.rs:1219-1229), so the network
    /// may have the new name already, or not: the next reading tells.
    /// Nothing more was sent after it.
    NotConfirmed,
    /// Not asked: an earlier network timed out ([`RenameResult::NotConfirmed`]),
    /// so this one kept its old name.
    NotTried,
    /// This network kept its old name; `reason` is one line (cleaned).
    Failed { reason: String },
}

impl RenameResult {
    pub fn is_renamed(&self) -> bool {
        matches!(self, RenameResult::Renamed { .. })
    }

    /// This network surely kept its old name (refused, not running yet, or
    /// not tried).
    pub fn kept_old(&self) -> bool {
        matches!(self, RenameResult::Failed { .. } | RenameResult::NotTried)
    }
}

/// The reason given for a saved network Rayfish has not started yet
/// (`Status.inactive_networks`) when Rayfish gives none.
pub const STILL_STARTING: &str = "Rayfish is still starting it; rename again in a minute";

/// One pending join request on a network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRequest {
    /// Short id as Rayfish prints it (hex). What Nestwork sends back.
    pub short_id: String,
    /// Hostname the joiner claims (peer-supplied; cleaned, display only).
    pub hostname: Option<String>,
    pub waiting_secs: u64,
}

/// The pending request [`RayAdmin::accept_request`] / `deny_request` acted
/// on, and the daemon's message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestDecision {
    pub request: JoinRequest,
    pub message: String,
}

/// Mesh SSH state from `FirewallSshShow` (open read).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshAccess {
    /// The embedded SSH server runs. When false, grants have no effect.
    pub enabled: bool,
    pub port: u16,
    /// Networks with at least one grant; `*` = grants for every shared network.
    pub networks: Vec<SshNetworkGrants>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshNetworkGrants {
    pub network: String,
    pub grants: Vec<SshGrant>,
}

/// One allow entry. `peer` is `*` (any peer) or an identity in hex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshGrant {
    pub peer: String,
    /// Empty = any non-root user; `*` = any user including root.
    pub users: Vec<String>,
}

/// One row a multi-device kick would remove.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KickRow {
    pub hostname: Option<String>,
    pub short_id: String,
}

/// What [`RayAdmin::kick`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum KickOutcome {
    /// Removed; the daemon's message.
    Kicked { message: String },
    /// The machine's user holds several devices on the network; nothing was
    /// removed. Call again with `confirm = true` to remove them all.
    NeedsConfirm { rows: Vec<KickRow> },
}

/// What [`RayAdmin::open_network`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenOutcome {
    /// The open rule was added; Rayfish's message (cleaned). Indices are
    /// from the read before the add.
    /// - `replaced`: every rule with the open rule's own selector
    ///   ([`has_open_rule_selector`]), allow or deny (see `action`): Rayfish
    ///   deleted them when it added the open rule
    ///   (rf:src/daemon/mesh/firewall.rs:97-98). An exact copy of the open
    ///   rule ([`is_open_rule`], an older one behind a deny) is left out: the
    ///   new rule is the same, so nothing was lost. Without `override_deny`
    ///   only allow rules can be here: in practice the network's own
    ///   suggested allow-all ([`Access::OpenBySuggestion`]; a local one
    ///   would have been [`OpenOutcome::AlreadyOpen`]), since such a deny
    ///   blocks the open. Closing brings none of them back, but one a network
    ///   suggested (`suggested_by: Some`) comes back when Rayfish next applies
    ///   that network's suggestions: appended after the open rule with
    ///   auto-accept, else queued for review again (rf:src/firewall.rs:330-334).
    /// - `overridden`: deny rules still in the list, now after the open rule,
    ///   so they no longer stop the network's machines (first match wins,
    ///   rf:src/firewall.rs:653-666). Empty unless `override_deny`.
    ///
    /// `was_open`: what already let the network's machines reach every port
    /// before the add and may not last ([`Access::OpenBySuggestion`],
    /// [`Access::DefaultAllow`], [`Access::FirewallOff`]); `None` when the
    /// network was closed. The open rule now keeps it open if that changes.
    /// A suggestion with the open rule's selector is not kept: it is in
    /// `replaced` too.
    Opened {
        message: String,
        replaced: Vec<FirewallRule>,
        overridden: Vec<FirewallRule>,
        was_open: Option<Access>,
    },
    /// Already open by a rule this machine added, which lasts until it is
    /// removed ([`Access::local_rule`]: [`Access::Open`], or a local
    /// [`Access::AllNetworksRule`]); nothing was sent.
    AlreadyOpen(Access),
    /// Inbound deny rules that the open rule (which Rayfish puts first)
    /// would override or delete for machines on the network today
    /// ([`blocking_denies`]: on the network, on `any`, or on another network
    /// a current member shares); nothing was sent. Checked whether the
    /// network is closed or open only in a way that may not last. Call again
    /// with `override_deny` to open anyway. A deny on a network that only a
    /// machine joining later shares cannot be known here.
    BlockedByDeny(Vec<FirewallRule>),
}

/// What [`RayAdmin::close_network`] did, and what still lets machines in.
#[derive(Debug)]
pub struct CloseOutcome {
    /// The open rules removed, as listed before (highest index first).
    /// Empty when there was none (then nothing was sent).
    pub removed: Vec<FirewallRule>,
    /// A remove failed after an earlier one succeeded: that error. (When
    /// the first remove fails, `close_network` returns the error instead.)
    pub interrupted: Option<NestError>,
    /// What still lets the network's machines in, from a fresh
    /// `FirewallShow` after the removes (the read before, when nothing was
    /// removed). `Err` when that read failed: the rules in `removed` are
    /// gone all the same, and the state after is unknown.
    pub after: Result<AfterClose>,
}

/// The state [`CloseOutcome::after`] reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterClose {
    /// The network's access now ([`network_access`]). Not
    /// [`Access::Closed`] when something else still opens every port (an
    /// open rule of another shape, a suggested rule, a rule for every
    /// network, default allow, firewall off).
    pub access: Access,
    /// Allow rules that still let some machine on the network in
    /// ([`rules_still_allowing`]: port shares, suggested rules, rules on
    /// `any` or on another network members share; ICMP-only rules left out).
    pub allowed: Vec<FirewallRule>,
}

// ---------------------------------------------------------------------------
// Socket check

/// Who must own the daemon socket before a change is sent. Unix only:
/// on Windows the owner is always LocalSystem, checked by
/// `ray_proto::ipc::connect()`, and the fake daemon's test pipe has no
/// owner check, so both values behave the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketOwner {
    /// uid 0. Always, outside tests.
    Root,
    /// The uid running Nestwork. Test-only (fake daemon).
    CurrentUser,
}

#[cfg(unix)]
impl SocketOwner {
    pub(super) fn uid(self) -> Result<u32> {
        match self {
            SocketOwner::Root => Ok(0),
            SocketOwner::CurrentUser => current_uid(),
        }
    }
}

/// The uid of this process, from the peer credentials of a socket pair
/// (std + tokio only; no libc).
#[cfg(unix)]
fn current_uid() -> Result<u32> {
    let (a, _b) = UnixStream::pair()?;
    Ok(a.peer_cred()?.uid())
}

/// Check the daemon socket path before a change: the path itself must not be
/// a symlink, must be a socket, and must be owned by `uid`. Uses `lstat`, so
/// a symlink is seen as one. Parent directories may be symlinks (macOS
/// `/var` → `/private/var`); the peer-credential check after connect covers
/// a swap between this check and the connect.
#[cfg(unix)]
pub fn check_socket(path: &Path, uid: u32) -> Result<()> {
    let untrusted = |reason: String| NestError::RaySocketUntrusted {
        socket: path.to_owned(),
        reason,
    };
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(NestError::RayUnavailable {
                socket: path.to_owned(),
            });
        }
        Err(e) => return Err(untrusted(format!("cannot be checked ({})", e.kind()))),
    };
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Err(untrusted("is a symbolic link".into()));
    }
    if !ft.is_socket() {
        return Err(untrusted("is not a socket".into()));
    }
    if meta.uid() != uid {
        return Err(untrusted(format!(
            "is owned by uid {}, not {}",
            meta.uid(),
            owner_name(uid)
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn owner_name(uid: u32) -> String {
    if uid == 0 {
        "root".into()
    } else {
        format!("uid {uid}")
    }
}

/// The process serving the connected socket must run as `uid`.
#[cfg(unix)]
pub(super) fn check_peer(stream: &UnixStream, socket: &Path, uid: u32) -> Result<()> {
    let cred = stream.peer_cred()?;
    if cred.uid() != uid {
        return Err(NestError::RaySocketUntrusted {
            socket: socket.to_owned(),
            reason: format!(
                "is served by a process of uid {}, not {}",
                cred.uid(),
                owner_name(uid)
            ),
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Local argument checks

/// Parse an invite lifetime: a number with `s`, `m`, `h` or `d` (`7d`, `12h`,
/// `30m`). Must be at least one minute and at most 365 days.
pub fn parse_expiry(s: &str) -> Result<Duration> {
    let s = s.trim();
    let bad = || {
        NestError::Usage(format!(
            "invalid expiry {:?}: use a number with s, m, h or d (e.g. 30m, 24h, 7d)",
            clean_name(s)
        ))
    };
    let (num, mult) = match s.char_indices().last() {
        Some((i, 's')) => (&s[..i], 1u64),
        Some((i, 'm')) => (&s[..i], 60),
        Some((i, 'h')) => (&s[..i], 3_600),
        Some((i, 'd')) => (&s[..i], 86_400),
        _ => return Err(bad()),
    };
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let secs = num
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .ok_or_else(bad)?;
    let d = Duration::from_secs(secs);
    check_expiry(d)?;
    Ok(d)
}

/// An invite lifetime must be at least one minute and at most
/// [`MAX_INVITE_EXPIRY`].
fn check_expiry(d: Duration) -> Result<()> {
    if d < Duration::from_secs(60) || d > MAX_INVITE_EXPIRY {
        return Err(NestError::Usage(
            "invite expiry must be between 1 minute and 365 days".into(),
        ));
    }
    Ok(())
}

/// A network name or hostname for `Create`, checked with Rayfish's own rule
/// (`is_valid_hostname`, rf:src/hostname.rs:116-125; applied to both at
/// rf:src/daemon/network_registry.rs:1371-1374, 1407-1410): 1-63 bytes of
/// `a-z`, `0-9` and `-`, not starting or ending with `-`. `what` names the
/// field in the message; the value is shown only through [`clean_name`].
pub fn check_ray_label(what: &str, s: &str) -> Result<()> {
    if s.is_empty() {
        return Err(NestError::Usage(format!("give a {what}")));
    }
    if s.chars().any(super::model::is_unsafe_char) {
        return Err(NestError::Usage(format!(
            "invalid {what} {:?}: it contains control or invisible characters",
            clean_name(s)
        )));
    }
    let allowed = s
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !allowed || s.starts_with('-') || s.ends_with('-') {
        return Err(NestError::Usage(format!(
            "invalid {what} {:?}: use lowercase letters a-z, digits and '-' \
             (not at the start or end)",
            clean_name(s)
        )));
    }
    if s.len() > MAX_RAY_LABEL_LEN {
        return Err(NestError::Usage(format!(
            "{what} is too long ({} characters; at most {MAX_RAY_LABEL_LEN})",
            s.len()
        )));
    }
    Ok(())
}

/// Fold a device name a person typed (`Laptop Pro`, `my_laptop`) into a
/// Rayfish hostname (orchestrator decision R-1): ASCII letters lowercased,
/// digits kept; spaces (any whitespace), `_`, `.` and `-` become `-`; every
/// other character is dropped, accented letters too (no transliteration:
/// `ÉCOLE` → `cole`); runs of `-` become one; no `-` at either end; at most
/// [`MAX_RAY_LABEL_LEN`] characters, with no `-` left at the end after the
/// cut. Empty when nothing usable is left (`!!!`): there is no name to send.
/// A non-empty result always passes [`check_ray_label`]; it may be one of
/// [`PLACEHOLDER_HOSTNAMES`] ([`is_placeholder_hostname`]), which a rename
/// refuses.
///
/// Rayfish folds the OS computer name with `mesh_form`
/// (rf:src/hostname.rs:76-112). The two agree on text made only of ASCII
/// letters, digits, whitespace, `-`, `_` and `.`. They differ on:
/// - any other character: Rayfish makes it a `-`, this drops it
///   (`CaféBar`: Rayfish `caf-bar`, here `cafbar`; `a+b`: `a-b`, here `ab`);
/// - a possessive `'s`: Rayfish drops it (`Alice's Laptop` → `alice-laptop`),
///   this drops only the apostrophe (`alices-laptop`);
/// - the placeholders: Rayfish gives no name for them (and picks a random
///   word), this returns them as they are.
pub fn fold_hostname(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_RAY_LABEL_LEN * 4));
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if (c.is_whitespace() || matches!(c, '_' | '.' | '-'))
            && !out.is_empty()
            && !out.ends_with('-')
        {
            out.push('-');
        }
        // A long paste: once past the limit nothing later can come back.
        if out.len() > MAX_RAY_LABEL_LEN {
            break;
        }
    }
    out.truncate(MAX_RAY_LABEL_LEN);
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// `name` is one of Rayfish's [`PLACEHOLDER_HOSTNAMES`].
pub fn is_placeholder_hostname(name: &str) -> bool {
    PLACEHOLDER_HOSTNAMES.contains(&name)
}

/// The name Rayfish says it applied, from its `SetHostname` answer
/// `hostname set to <name> (<name>.<network>.ray)` (rf:src/daemon/mod.rs:1276-1277);
/// `asked` when the text has another shape or the name is not a valid label.
fn applied_hostname(message: &str, asked: &str) -> String {
    message
        .strip_prefix("hostname set to ")
        .and_then(|rest| rest.split(' ').next())
        .filter(|name| check_ray_label("hostname", name).is_ok())
        .unwrap_or(asked)
        .to_owned()
}

/// An error that every later `SetHostname` would meet too: stop sending.
fn stops_every_rename(e: &NestError) -> bool {
    matches!(
        e,
        NestError::RayUnavailable { .. }
            | NestError::RayPermission { .. }
            | NestError::RaySocketUntrusted { .. }
            | NestError::RayManagedByApp
    )
}

/// Why a saved network Rayfish has not started (`InactiveNetwork`) keeps
/// its old name: its restore error, or [`STILL_STARTING`].
fn not_started_reason(reason: Option<&str>) -> String {
    match reason.map(clean_message).filter(|r| !r.is_empty()) {
        Some(r) => format!("Rayfish has not started it ({r}); rename again once it runs"),
        None => STILL_STARTING.to_owned(),
    }
}

/// A local network name: what the user typed, cleaned for messages.
fn check_network_arg(n: &str) -> Result<()> {
    if n.trim().is_empty() || n == "*" {
        return Err(NestError::Usage("give a network name".into()));
    }
    Ok(())
}

/// A network name Nestwork creates, opens or closes: a valid Rayfish name
/// ([`check_ray_label`]) and not [`RESERVED_NETWORK_NAME`] (a rule for it
/// shows exactly like a rule for every network, rf:src/firewall.rs:1214, so
/// it could not be found again). One text for every caller.
fn check_network_name(network: &str) -> Result<()> {
    check_ray_label("network name", network)?;
    if network == RESERVED_NETWORK_NAME {
        return Err(NestError::Usage(
            "the network name \"any\" is reserved: in firewall rules it means every network, \
             so Nestwork cannot tell a rule for a network named \"any\" from a rule for every \
             network. Nothing was changed."
                .into(),
        ));
    }
    Ok(())
}

/// The open rule for `network` (plan-lan-access §2.1): every protocol
/// (rf:src/firewall.rs:896-902), no port filter (one rule, shown `*`;
/// rf:src/daemon/mesh/firewall.rs:34-42), any peer
/// (rf:src/daemon/mesh/firewall.rs:66), only peers that share `network`
/// with this machine (rf:src/firewall.rs:577-583).
fn open_rule_request(network: &str) -> IpcMessage {
    IpcMessage::FirewallAdd {
        direction: ray_proto::Direction::In,
        action: ray_proto::Action::Allow,
        protocol: ray_proto::Protocol::Any,
        port: None,
        peer: None,
        network: Some(network.to_owned()),
    }
}

fn check_users(users: &[String]) -> Result<()> {
    if users.len() > MAX_USERS {
        return Err(NestError::Usage(format!(
            "at most {MAX_USERS} login users per grant"
        )));
    }
    for u in users {
        let ok = u == "*"
            || (!u.is_empty()
                && u.chars().count() <= MAX_USER_CHARS
                && u.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                && !u.starts_with('-'));
        if !ok {
            return Err(NestError::Usage(format!(
                "invalid login user {:?}: use letters, digits, '_', '-', '.' or '*' for any user",
                clean_name(u)
            )));
        }
    }
    Ok(())
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Transport of a port rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortProtocol {
    Tcp,
    Udp,
}

/// One firewall rule as `FirewallShow` lists it. `index` is its place in the
/// whole list (what `FirewallRemove` takes). Text fields are Rayfish's, with
/// control characters removed: `direction` `in`/`out`, `action`
/// `allow`/`deny`, `protocol` `tcp`/`udp`/`icmp`/`any`, `port` `*`, `443` or
/// `8000-9000`, `peer` `any` or a short id, `network` `any` or a name.
///
/// For an inbound rule, `peer` is the short id of the peer's Rayfish *user
/// identity*, not of the device (rf:src/daemon/mesh/firewall.rs:52-58): match
/// it against `Machine.user_identity`. `firewall_allow_port` replaces a rule
/// with the same selector, including a deny rule, as Rayfish does.
///
/// `network` `any` is ambiguous: Rayfish writes the any-network scope as
/// `any` (rf:src/firewall.rs:1214), and `any` is also a valid network name
/// (rf:src/daemon/network_registry.rs:1370-1374, rf:src/hostname.rs:116-125).
/// Rayfish's own CLI cannot tell them apart either
/// (rf:src/cli/firewall.rs:493). Nestwork always reads `any` as the
/// any-network scope; see `services` for what that means per check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallRule {
    pub index: usize,
    pub direction: String,
    pub action: String,
    pub protocol: String,
    pub port: String,
    pub peer: String,
    pub network: String,
    /// The network that suggested it (or `ssh`); None = added locally.
    pub suggested_by: Option<String>,
}

impl FirewallRule {
    fn from_view(index: usize, v: &FirewallRuleView) -> Self {
        Self {
            index,
            direction: v.direction.to_string(),
            action: v.action.to_string(),
            protocol: v.protocol.to_string(),
            port: clean_text(&v.port),
            peer: clean_text(&v.peer),
            network: clean_text(&v.network),
            suggested_by: v.suggested_by.as_deref().map(clean_text),
        }
    }
}

/// This machine's firewall (`FirewallShow`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallList {
    /// `allow` or `deny` for traffic no rule matches.
    pub default_inbound: String,
    pub default_outbound: String,
    /// Denied packets get a reset or unreachable reply instead of a drop.
    pub reject: bool,
    /// The firewall is off: every packet is allowed.
    pub disabled: bool,
    /// First match wins, in this order.
    pub rules: Vec<FirewallRule>,
}

/// Resolve `name` to a machine on `network`. The roster entry (its id) is
/// what goes to Rayfish.
pub fn machine_on<'a>(overview: &'a Overview, network: &str, name: &str) -> Result<&'a Machine> {
    let m = overview.find(name)?;
    if !m.networks.iter().any(|n| n.name == network) {
        return Err(NestError::NoMatch(format!(
            "{} is not on network {:?}",
            m.label(),
            clean_name(network)
        )));
    }
    Ok(m)
}

/// Refuse to send `id` when a peer uses it as its hostname: Rayfish would
/// pick that peer instead (a name match comes first). `network` = Some: the
/// peers of that network (network-scoped resolvers); None: every network
/// (`FirewallAdd` resolves by Magic DNS name on any network,
/// rf:src/daemon/network_registry.rs:1714-1738). Compared without case, as
/// DNS names are.
pub(super) fn refuse_id_spoof(status: &NodeStatus, network: Option<&str>, id: &str) -> Result<()> {
    let spoof = status
        .networks
        .iter()
        .filter(|n| network.is_none_or(|w| n.name == w))
        .flat_map(|n| n.peers.iter())
        .any(|p| {
            p.hostname
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(id))
                && p.endpoint_id.to_string() != id
        });
    if spoof {
        return Err(NestError::Protocol(
            "another machine on one of your networks uses this machine's id as its hostname, so \
             Rayfish could pick the wrong machine; nothing was sent"
                .into(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// RayAdmin

/// Sends changes to the Rayfish daemon. Cheap to clone; holds no connection.
#[derive(Debug, Clone)]
pub struct RayAdmin {
    client: RayClient,
    owner: SocketOwner,
    join_timeout: Duration,
    create_timeout: Duration,
    up_down_timeout: Duration,
    rename_timeout: Duration,
    grant_timeout: Duration,
}

impl RayAdmin {
    /// Changes over `client`; the socket must be owned by root.
    pub fn new(client: RayClient) -> Self {
        Self {
            client,
            owner: SocketOwner::Root,
            join_timeout: JOIN_TIMEOUT,
            create_timeout: CREATE_TIMEOUT,
            up_down_timeout: UP_DOWN_TIMEOUT,
            rename_timeout: RENAME_TIMEOUT,
            grant_timeout: GRANT_TIMEOUT,
        }
    }

    /// [`RayClient::from_env`]; in debug builds [`TRUST_USER_SOCKET_ENV`]=1
    /// accepts a socket owned by the current user (tests only).
    pub fn from_env() -> Self {
        let admin = Self::new(RayClient::from_env());
        if cfg!(debug_assertions)
            && std::env::var_os(TRUST_USER_SOCKET_ENV).is_some_and(|v| v == "1")
        {
            // Loud on purpose: a leftover export must not silently turn the
            // root check off.
            eprintln!("{TRUST_USER_SOCKET_WARNING}");
            return admin.with_socket_owner(SocketOwner::CurrentUser);
        }
        admin
    }

    /// Test hook: who must own the socket. Shipped code uses `Root`.
    #[doc(hidden)]
    pub fn with_socket_owner(mut self, owner: SocketOwner) -> Self {
        self.owner = owner;
        self
    }

    /// Test hook: a shorter join timeout than [`JOIN_TIMEOUT`].
    #[doc(hidden)]
    pub fn with_join_timeout(mut self, timeout: Duration) -> Self {
        self.join_timeout = timeout;
        self
    }

    /// Test hook: a shorter `Create` timeout than [`CREATE_TIMEOUT`].
    #[doc(hidden)]
    pub fn with_create_timeout(mut self, timeout: Duration) -> Self {
        self.create_timeout = timeout;
        self
    }

    /// Test hook: a shorter `Up`/`Down` timeout than [`UP_DOWN_TIMEOUT`].
    #[doc(hidden)]
    pub fn with_up_down_timeout(mut self, timeout: Duration) -> Self {
        self.up_down_timeout = timeout;
        self
    }

    /// Test hook: a shorter `SetHostname` timeout than [`RENAME_TIMEOUT`].
    #[doc(hidden)]
    pub fn with_rename_timeout(mut self, timeout: Duration) -> Self {
        self.rename_timeout = timeout;
        self
    }

    pub fn client(&self) -> &RayClient {
        &self.client
    }

    pub fn join_timeout(&self) -> Duration {
        self.join_timeout
    }

    pub fn create_timeout(&self) -> Duration {
        self.create_timeout
    }

    pub fn up_down_timeout(&self) -> Duration {
        self.up_down_timeout
    }

    pub fn rename_timeout(&self) -> Duration {
        self.rename_timeout
    }

    pub fn socket_owner(&self) -> SocketOwner {
        self.owner
    }

    /// Send a change: socket check, then one request whose connection must be
    /// served by the expected uid.
    #[cfg(unix)]
    pub(super) async fn mutate(
        &self,
        op: &str,
        msg: IpcMessage,
        timeout: Duration,
    ) -> Result<IpcMessage> {
        let uid = self.owner.uid()?;
        let socket = self.client.socket().to_owned();
        check_socket(&socket, uid)?;
        tracing::debug!(op, "sending rayfish change");
        self.client
            .request_verified(op, msg, timeout, move |s| check_peer(s, &socket, uid))
            .await
    }

    /// Windows: one request like a read; the client's
    /// `ray_proto::ipc::connect()` and its LocalSystem owner check (module
    /// docs say what it proves) replace the socket and peer checks.
    /// `timeout` covers the whole exchange: pipe open, send and reply.
    #[cfg(windows)]
    pub(super) async fn mutate(
        &self,
        op: &str,
        msg: IpcMessage,
        timeout: Duration,
    ) -> Result<IpcMessage> {
        tracing::debug!(op, "sending rayfish change");
        self.client.request_with_timeout(op, msg, timeout).await
    }

    /// `Status`, plus a check that `network` is one of ours.
    async fn status_with(&self, network: &str) -> Result<NodeStatus> {
        check_network_arg(network)?;
        let status = self.client.status().await?;
        if !status.networks.iter().any(|n| n.name == network) {
            return Err(NestError::UnknownNetwork {
                name: clean_name(network),
                known: status
                    .networks
                    .iter()
                    .map(|n| clean_name(&n.name))
                    .collect(),
            });
        }
        Ok(status)
    }

    // -- network lifecycle -------------------------------------------------

    /// Create a closed network named `name` and become its coordinator
    /// (`Create`, as `ray create --name <name>` sends it,
    /// rf:src/cli/network.rs:8-22): mode `Restricted` (closed: joiners need an
    /// invite or approval; rf:ray-proto/src/types.rs:28-32), no transport
    /// preference. `hostname` = this machine's name on it; `None` lets Rayfish
    /// pick its default. Both are checked with [`check_ray_label`] first, and
    /// the name must not be [`RESERVED_NETWORK_NAME`]; a failure sends
    /// nothing. A name already in use comes back as Rayfish's
    /// error ([`NestError::Ray`]). Timeout: [`CREATE_TIMEOUT`].
    pub async fn create_network(
        &self,
        name: &str,
        hostname: Option<&str>,
    ) -> Result<CreatedNetwork> {
        check_network_name(name)?;
        if let Some(h) = hostname {
            check_ray_label("hostname", h)?;
        }
        let msg = IpcMessage::Create {
            mode: ray_proto::GroupMode::Restricted,
            name: Some(name.to_owned()),
            hostname: hostname.map(str::to_owned),
            transport: None,
        };
        match self
            .mutate("create network", msg, self.create_timeout)
            .await?
        {
            // `network_key` is dropped here: not kept, never logged.
            IpcMessage::Created { name, my_ipv6, .. } => {
                tracing::debug!("rayfish network created");
                Ok(CreatedNetwork {
                    name: clean_name(&name),
                    my_ipv6: my_ipv6.to_string(),
                })
            }
            _ => Err(unexpected("create network")),
        }
    }

    /// Bring this node's data plane up (`Up`, no hostname change): TUN link,
    /// routes, Magic DNS. Returns Rayfish's message, cleaned: `VPN up`
    /// (possibly with warnings), or `already up` when it was active
    /// (rf:src/daemon/mesh/runtime.rs:1271-1278, 1490-1508).
    ///
    /// When the Rayfish.app packet tunnel runs the network, Rayfish refuses
    /// and this returns [`NestError::RayManagedByApp`]. Timeout:
    /// [`UP_DOWN_TIMEOUT`].
    pub async fn up(&self) -> Result<String> {
        self.up_down("up", IpcMessage::Up { hostname: None }).await
    }

    /// Put this node on **standby** (`Down`). Standby is not offline: Rayfish
    /// takes the data plane down (system DNS reverted, TUN link down, no
    /// forwarding) but keeps the control plane connected, so the node stays
    /// online to peers and keeps receiving roster updates
    /// (rf:src/daemon/mesh/runtime.rs:2162-2172). Fully offline needs
    /// `ray stop` (root). Returns Rayfish's message, cleaned: `VPN on standby
    /// (still connected to peers)`, or `already on standby`
    /// (rf:src/daemon/mesh/runtime.rs:2170-2172, 2264-2267).
    ///
    /// Rayfish.app mode and timeout: as [`RayAdmin::up`].
    pub async fn down(&self) -> Result<String> {
        self.up_down("down", IpcMessage::Down).await
    }

    async fn up_down(&self, op: &str, msg: IpcMessage) -> Result<String> {
        match self.mutate(op, msg, self.up_down_timeout).await {
            Ok(IpcMessage::Ok { message }) => Ok(clean_message(&message)),
            Ok(_) => Err(unexpected(op)),
            // rf:src/daemon/mesh/bootstrap.rs:1576-1586
            Err(NestError::Ray { message }) if message.starts_with(APP_LIFECYCLE_REFUSAL) => {
                Err(NestError::RayManagedByApp)
            }
            Err(e) => Err(e),
        }
    }

    // -- rename this machine (slice R-1) ----------------------------------

    /// Give this machine the name `hostname` on `network`, or on every
    /// network it is on (`None`): one `SetHostname { network, hostname }`
    /// per active network (rf:ray-proto/src/ipc.rs:232-235,
    /// rf:src/daemon/ipc_dispatch.rs:666-668; a change request, so it needs
    /// operator rights, rf:src/daemon/ipc_dispatch.rs:15-42, 52-60), as
    /// `ray set-hostname` sends it (rf:src/cli/status.rs:1353-1358). The new
    /// name also changes the machine's Magic DNS name
    /// `<hostname>.<network>.ray`.
    ///
    /// Before anything is sent: `hostname` must pass [`check_ray_label`]
    /// (callers fold what a person typed with [`fold_hostname`] first) and
    /// must not be one of [`PLACEHOLDER_HOSTNAMES`] ([`NestError::Usage`]);
    /// `Status` is read; `network` must be one this machine is on, running
    /// or saved ([`NestError::UnknownNetwork`]), and there must be at least
    /// one ([`NestError::NoMatch`]). A network where this machine already
    /// has the name gets nothing ([`RenameResult::Unchanged`]).
    ///
    /// A saved network Rayfish has not started yet
    /// (`Status.inactive_networks`, rf:src/daemon/mesh/diagnostics.rs:446-463)
    /// gets nothing either: Rayfish renames only on a running network
    /// (`network '…' not found`, rf:src/daemon/mod.rs:1190-1199). It is
    /// reported as [`RenameResult::Failed`] (it keeps its saved name,
    /// `InactiveNetwork.saved`), after the running networks.
    ///
    /// Errors that every network would meet (Rayfish not running, no
    /// operator rights, an untrusted socket, the Rayfish.app tunnel) end the
    /// call: returned as the error when no network was renamed yet, else
    /// recorded as [`RenameResult::Failed`] for this network and every one
    /// after it, which get nothing. A timeout ([`RENAME_TIMEOUT`] per
    /// request, [`RayAdmin::rename_timeout`]) also stops: that network is [`RenameResult::NotConfirmed`]
    /// and the ones after it [`RenameResult::NotTried`]. Any other refusal
    /// (e.g. Rayfish could not save the name) is recorded for its network
    /// and the next one is tried.
    pub async fn rename_self(
        &self,
        hostname: &str,
        network: Option<&str>,
    ) -> Result<Vec<RenameLine>> {
        check_ray_label("hostname", hostname)?;
        if is_placeholder_hostname(hostname) {
            return Err(NestError::Usage(format!(
                "{hostname:?} cannot be a name: Rayfish keeps it for devices that have none"
            )));
        }
        if let Some(n) = network {
            check_network_arg(n)?;
        }
        let status = self.client.status().await?;
        let wanted = |name: &str| network.is_none_or(|w| name == w);
        let running: Vec<&ray_proto::ipc::NetworkStatus> = status
            .networks
            .iter()
            .filter(|n| wanted(&n.name))
            .take(MAX_LIST_ROWS)
            .collect();
        let not_started: Vec<&ray_proto::ipc::InactiveNetwork> = status
            .inactive_networks
            .iter()
            .filter(|n| wanted(&n.name))
            .take(MAX_LIST_ROWS)
            .collect();
        if running.is_empty() && not_started.is_empty() {
            return Err(match network {
                Some(n) => NestError::UnknownNetwork {
                    name: clean_name(n),
                    known: status
                        .networks
                        .iter()
                        .map(|n| clean_name(&n.name))
                        .chain(status.inactive_networks.iter().map(|n| clean_name(&n.name)))
                        .collect(),
                },
                None => NestError::NoMatch(
                    "this machine is not on a network yet, so it has no name to change".into(),
                ),
            });
        }
        let mut lines = Vec::with_capacity(running.len() + not_started.len());
        let mut renamed_any = false;
        let mut stopped: Option<String> = None;
        let mut timed_out = false;
        for n in running {
            let old = n.my_hostname.as_deref();
            let result = if old == Some(hostname) {
                RenameResult::Unchanged
            } else if timed_out {
                RenameResult::NotTried
            } else if let Some(reason) = &stopped {
                RenameResult::Failed {
                    reason: reason.clone(),
                }
            } else {
                let msg = IpcMessage::SetHostname {
                    network: n.name.clone(),
                    hostname: hostname.to_owned(),
                };
                match self.mutate("set hostname", msg, self.rename_timeout).await {
                    Ok(IpcMessage::Ok { message }) => {
                        renamed_any = true;
                        RenameResult::Renamed {
                            name: applied_hostname(&message, hostname),
                        }
                    }
                    Ok(_) => RenameResult::Failed {
                        reason: unexpected("set hostname").to_string(),
                    },
                    Err(NestError::Timeout { .. }) => {
                        timed_out = true;
                        RenameResult::NotConfirmed
                    }
                    Err(e) if stops_every_rename(&e) => {
                        if !renamed_any {
                            return Err(e);
                        }
                        let reason = clean_message(&e.to_string());
                        stopped = Some(reason.clone());
                        RenameResult::Failed { reason }
                    }
                    Err(e) => RenameResult::Failed {
                        reason: clean_message(&e.to_string()),
                    },
                }
            };
            lines.push(RenameLine {
                network: clean_name(&n.name),
                old: old.map(clean_name),
                result,
            });
        }
        for n in not_started {
            let old = n.saved.as_ref().and_then(|s| s.my_hostname.as_deref());
            let result = if old == Some(hostname) {
                RenameResult::Unchanged
            } else {
                RenameResult::Failed {
                    reason: not_started_reason(n.reason.as_deref()),
                }
            };
            lines.push(RenameLine {
                network: clean_name(&n.name),
                old: old.map(clean_name),
                result,
            });
        }
        tracing::debug!(
            networks = lines.len(),
            renamed = lines.iter().filter(|l| l.result.is_renamed()).count(),
            "rename done"
        );
        Ok(lines)
    }

    // -- invites -----------------------------------------------------------

    /// Mint an invite (`InviteCreate`). The returned code is checked to be a
    /// valid invite before it is handed back.
    pub async fn invite_create(&self, network: &str, opts: InviteOptions) -> Result<CreatedInvite> {
        if opts.reusable && opts.hostname.is_some() {
            // Rayfish refuses this too (rf:src/daemon/mesh/invite.rs:114-119).
            return Err(NestError::Usage(
                "a reusable invite cannot bind a hostname (it admits many machines); \
                 drop the hostname or the reusable flag"
                    .into(),
            ));
        }
        if let Some(h) = &opts.hostname {
            check_ray_label("hostname", h)?;
        }
        let expires = opts.expires.unwrap_or(if opts.reusable {
            DEFAULT_REUSABLE_EXPIRY
        } else {
            DEFAULT_INVITE_EXPIRY
        });
        check_expiry(expires)?;
        self.status_with(network).await?;
        let msg = IpcMessage::InviteCreate {
            network: network.to_owned(),
            expires_secs: expires.as_secs(),
            hostname: opts.hostname.clone(),
            reusable: opts.reusable,
        };
        match self
            .mutate("invite create", msg, self.client.timeout())
            .await?
        {
            IpcMessage::InviteCreated {
                code,
                id,
                expires_secs,
            } => {
                // Only hand back what decodes as an invite, trimmed: what is
                // printed is exactly what was checked, so no `\r`, escape code
                // or line separator reaches the terminal. The code itself is
                // never in an error.
                let code = code.trim().to_owned();
                if InviteCode::parse(&code).is_err() {
                    return Err(NestError::Protocol(
                        "Rayfish returned an invite code that does not decode".into(),
                    ));
                }
                tracing::debug!(code_len = code.len(), id_len = id.len(), "invite created");
                Ok(CreatedInvite {
                    code,
                    id: clean_name(&id),
                    expires_secs,
                    reusable: opts.reusable,
                    hostname: opts.hostname,
                })
            }
            _ => Err(unexpected("invite create")),
        }
    }

    /// List a network's invites (`InviteList`, coordinator only; a change
    /// request in Rayfish's eyes, so it needs operator rights).
    pub async fn invite_list(&self, network: &str) -> Result<Vec<InviteEntry>> {
        self.status_with(network).await?;
        self.invite_list_unchecked(network).await
    }

    async fn invite_list_unchecked(&self, network: &str) -> Result<Vec<InviteEntry>> {
        let msg = IpcMessage::InviteList {
            network: network.to_owned(),
        };
        match self
            .mutate("invite list", msg, self.client.timeout())
            .await?
        {
            IpcMessage::InviteListResponse { invites } => Ok(invites
                .into_iter()
                .take(10_000)
                .map(|i| InviteEntry {
                    id: clean_name(&i.id),
                    status: clean_name(&i.status),
                    created: i.created,
                    expires: i.expires,
                    redeemer: i.redeemer.as_deref().map(clean_name),
                    hostname: i.hostname.as_deref().map(clean_name),
                    reusable: i.reusable,
                })
                .collect()),
            _ => Err(unexpected("invite list")),
        }
    }

    /// Revoke an invite by id (or unique id prefix). Looks the id up in
    /// `InviteList` first, because Rayfish answers `Ok` to a repeated revoke
    /// (rf:src/invite.rs:408-427): an already revoked invite is reported as
    /// such and nothing is sent; an unknown id is an error. The full id is
    /// sent, so a prefix can never hit a different invite.
    pub async fn invite_revoke(&self, network: &str, id: &str) -> Result<RevokeOutcome> {
        let wanted = id.trim().to_ascii_lowercase();
        if !is_hex(&wanted) || wanted.len() > 64 {
            return Err(NestError::Usage(format!(
                "invalid invite id {:?}: ids are hex, as `nestwork invite list` shows them",
                clean_name(id)
            )));
        }
        self.status_with(network).await?;
        let invites = self.invite_list_unchecked(network).await?;
        let exact: Vec<&InviteEntry> = invites.iter().filter(|i| i.id == wanted).collect();
        let hits: Vec<&InviteEntry> = if exact.is_empty() {
            invites
                .iter()
                .filter(|i| i.id.starts_with(&wanted))
                .collect()
        } else {
            exact
        };
        let invite = match hits.as_slice() {
            [] => {
                return Err(NestError::NoMatch(format!(
                    "no invite {:?} on {:?} (already removed, or never existed)",
                    clean_name(&wanted),
                    clean_name(network)
                )));
            }
            [one] => *one,
            _ => {
                return Err(NestError::NoMatch(format!(
                    "invite id {:?} matches {} invites; give more characters",
                    clean_name(&wanted),
                    hits.len()
                )));
            }
        };
        if invite.status == "revoked" {
            return Ok(RevokeOutcome::AlreadyRevoked {
                id: invite.id.clone(),
            });
        }
        let msg = IpcMessage::InviteRevoke {
            network: network.to_owned(),
            id: invite.id.clone(),
        };
        match self
            .mutate("invite revoke", msg, self.client.timeout())
            .await?
        {
            IpcMessage::Ok { message } => Ok(RevokeOutcome::Revoked {
                id: invite.id.clone(),
                message: clean_message(&message),
            }),
            _ => Err(unexpected("invite revoke")),
        }
    }

    // -- join --------------------------------------------------------------

    /// Join with an invite code (already decoded with [`InviteCode::parse`]),
    /// exactly as `ray join <code>` does (rf:src/cli/network.rs:88-112).
    /// Timeout: [`JOIN_TIMEOUT`].
    pub async fn join(&self, code: &InviteCode, opts: JoinOptions) -> Result<JoinOutcome> {
        if let Some(h) = &opts.hostname {
            check_ray_label("hostname", h)?;
        }
        if let Some(n) = &opts.name {
            check_network_arg(n)?;
        }
        let coordinator = code
            .coordinator
            .parse()
            .map_err(|_| NestError::InvalidInvite {
                reason: "it does not contain valid Rayfish keys",
            })?;
        let msg = IpcMessage::Join {
            network_key: code.network_key.clone(),
            name: opts.name,
            hostname: opts.hostname,
            transport: None,
            invite: Some(code.secret.clone()),
            coordinator: Some(coordinator),
            auto_accept_firewall: false,
            auto_accept_files: false,
        };
        tracing::debug!(code_len = code.len(), "joining with invite");
        match self.mutate("join", msg, self.join_timeout).await? {
            IpcMessage::Joined { name, my_ipv6 } => Ok(JoinOutcome::Joined {
                network: clean_name(&name),
                my_ipv6: my_ipv6.to_string(),
            }),
            IpcMessage::Ok { message } => Ok(JoinOutcome::Queued {
                message: clean_message(&message),
            }),
            _ => Err(unexpected("join")),
        }
    }

    // -- join requests -----------------------------------------------------

    /// Pending join requests on `network` (`Requests`, an open read).
    pub async fn requests(&self, network: &str) -> Result<Vec<JoinRequest>> {
        self.status_with(network).await?;
        self.requests_unchecked(network).await
    }

    async fn requests_unchecked(&self, network: &str) -> Result<Vec<JoinRequest>> {
        let msg = IpcMessage::Requests {
            network: network.to_owned(),
        };
        match self.client.request("requests", msg).await? {
            IpcMessage::PendingRequests { requests } => Ok(requests
                .into_iter()
                .take(10_000)
                .filter(|r| is_hex(&r.short_id) && r.short_id.len() <= 64)
                .map(|r| JoinRequest {
                    short_id: r.short_id.to_ascii_lowercase(),
                    hostname: r
                        .hostname
                        .as_deref()
                        .map(clean_text)
                        .filter(|h| !h.trim().is_empty()),
                    waiting_secs: r.waiting_secs,
                })
                .collect()),
            _ => Err(unexpected("requests")),
        }
    }

    /// Admit a pending joiner. `selector` is its short id (or a prefix) or
    /// the hostname it **claims** (anyone can claim any name); Rayfish always
    /// gets the short id. The result names the request that was admitted.
    pub async fn accept_request(&self, network: &str, selector: &str) -> Result<RequestDecision> {
        let request = self.pending_request(network, selector).await?;
        let msg = IpcMessage::AcceptRequest {
            network: network.to_owned(),
            id: request.short_id.clone(),
        };
        let message = self.ok_message("accept request", msg).await?;
        Ok(RequestDecision { request, message })
    }

    /// Drop a pending join request (see [`RayAdmin::accept_request`]).
    pub async fn deny_request(&self, network: &str, selector: &str) -> Result<RequestDecision> {
        let request = self.pending_request(network, selector).await?;
        let msg = IpcMessage::DenyRequest {
            network: network.to_owned(),
            id: request.short_id.clone(),
        };
        let message = self.ok_message("deny request", msg).await?;
        Ok(RequestDecision { request, message })
    }

    /// Find one pending request and return the short id to send. Rayfish's
    /// selector matches an exact hostname **before** an id prefix
    /// (rf:src/daemon/mod.rs:522-551), so a joiner could claim another
    /// joiner's short id as its hostname; that case is refused.
    async fn pending_request(&self, network: &str, selector: &str) -> Result<JoinRequest> {
        let wanted = selector.trim();
        if wanted.is_empty() {
            return Err(NestError::Usage("give a request id".into()));
        }
        let requests = self.requests(network).await?;
        let lower = wanted.to_ascii_lowercase();
        let by_id: Vec<&JoinRequest> = if is_hex(&lower) {
            requests
                .iter()
                .filter(|r| r.short_id.starts_with(&lower))
                .collect()
        } else {
            Vec::new()
        };
        let hits = if by_id.is_empty() {
            requests
                .iter()
                .filter(|r| r.hostname.as_deref() == Some(wanted))
                .collect()
        } else {
            by_id
        };
        let found = match hits.as_slice() {
            [] => {
                return Err(NestError::NoMatch(format!(
                    "no pending join request {:?} on {:?}",
                    clean_name(wanted),
                    clean_name(network)
                )));
            }
            [one] => *one,
            _ => {
                return Err(NestError::NoMatch(format!(
                    "{:?} matches {} pending requests; use the full short id",
                    clean_name(wanted),
                    hits.len()
                )));
            }
        };
        if requests
            .iter()
            .any(|r| r.hostname.as_deref() == Some(found.short_id.as_str()))
        {
            return Err(NestError::Protocol(
                "a pending request uses this request's id as its hostname, so Rayfish could \
                 pick the wrong one; nothing was sent. Deny the impostor first"
                    .into(),
            ));
        }
        Ok(found.clone())
    }

    async fn ok_message(&self, op: &str, msg: IpcMessage) -> Result<String> {
        match self.mutate(op, msg, self.client.timeout()).await? {
            IpcMessage::Ok { message } => Ok(clean_message(&message)),
            _ => Err(unexpected(op)),
        }
    }

    // -- mesh SSH ----------------------------------------------------------

    /// Mesh SSH server state and grants (`FirewallSshShow`, an open read).
    pub async fn ssh_status(&self) -> Result<SshAccess> {
        match self
            .client
            .request("ssh status", IpcMessage::FirewallSshShow)
            .await?
        {
            IpcMessage::FirewallSshState {
                enabled,
                port,
                networks,
            } => Ok(SshAccess {
                enabled,
                port,
                networks: networks
                    .into_iter()
                    .take(10_000)
                    .map(|(network, grants)| SshNetworkGrants {
                        network: clean_text(&network),
                        grants: grants
                            .into_iter()
                            .take(10_000)
                            .map(|g| SshGrant {
                                peer: clean_text(&g.peer),
                                users: g.users.iter().take(64).map(|u| clean_name(u)).collect(),
                            })
                            .collect(),
                    })
                    .collect(),
            }),
            _ => Err(unexpected("ssh status")),
        }
    }

    /// Let `peer` (any name `nestwork peers` shows) log in over mesh SSH on
    /// `network` as `users` (empty = any non-root user, `*` = any incl.
    /// root). Sends `FirewallSshAllow{allow: true}` with the full endpoint id.
    pub async fn ssh_grant(&self, network: &str, peer: &str, users: Vec<String>) -> Result<String> {
        check_users(&users)?;
        self.ssh_rule(network, peer, users, true).await
    }

    /// Remove `peer`'s SSH grant on `network` (`FirewallSshAllow{allow: false}`).
    ///
    /// Rayfish stores a grant under the **user identity** of the device it
    /// was given for, so a grant can outlive every device that shows it. A
    /// full 64-hex id equal to a stored grant on `network` is sent as that
    /// literal, even when no machine shows it: Rayfish matches a stored
    /// literal before it resolves any name (rf:src/daemon/mesh/firewall.rs:755-773),
    /// so no hostname can capture it. Anything else must name a machine on
    /// the network.
    pub async fn ssh_remove(&self, network: &str, peer: &str) -> Result<String> {
        if peer.len() == 64 && is_hex(peer) {
            self.status_with(network).await?;
            let id = peer.to_ascii_lowercase();
            let stored = self
                .ssh_status()
                .await?
                .networks
                .iter()
                .any(|n| n.network == network && n.grants.iter().any(|g| g.peer == id));
            if stored {
                let msg = IpcMessage::FirewallSshAllow {
                    network: network.to_owned(),
                    peer: id,
                    users: Vec::new(),
                    allow: false,
                };
                return self.ok_message("ssh remove", msg).await;
            }
        }
        self.ssh_rule(network, peer, Vec::new(), false).await
    }

    async fn ssh_rule(
        &self,
        network: &str,
        peer: &str,
        users: Vec<String>,
        allow: bool,
    ) -> Result<String> {
        let status = self.status_with(network).await?;
        let overview = Overview::from_status(&status);
        let machine = machine_on(&overview, network, peer)?;
        refuse_id_spoof(&status, Some(network), &machine.endpoint_id)?;
        let msg = IpcMessage::FirewallSshAllow {
            network: network.to_owned(),
            peer: machine.endpoint_id.clone(),
            users,
            allow,
        };
        self.ok_message(if allow { "ssh grant" } else { "ssh remove" }, msg)
            .await
    }

    // -- firewall ----------------------------------------------------------

    /// This machine's firewall (`FirewallShow`, an open read). With
    /// `network`, only the rules that apply there: scoped to it or to any
    /// network. Each rule keeps its index in the whole list. A rule of a
    /// network literally named `any` is listed for every network (see
    /// [`FirewallRule`]): too many rules, never too few.
    pub async fn firewall_list(&self, network: Option<&str>) -> Result<FirewallList> {
        match self
            .client
            .request("firewall show", IpcMessage::FirewallShow)
            .await?
        {
            IpcMessage::FirewallState {
                default_inbound,
                default_outbound,
                reject,
                disabled,
                rules,
            } => Ok(FirewallList {
                default_inbound: default_inbound.to_string(),
                default_outbound: default_outbound.to_string(),
                reject,
                disabled,
                rules: rules
                    .iter()
                    .take(10_000)
                    .enumerate()
                    .map(|(i, v)| FirewallRule::from_view(i, v))
                    .filter(|r| network.is_none_or(|n| r.network == "any" || r.network == n))
                    .collect(),
            }),
            _ => Err(unexpected("firewall show")),
        }
    }

    /// Allow inbound `protocol` traffic to `port` on `network`, from `peer`
    /// (any name `nestwork peers` shows, on that network) or from any peer.
    /// Sends `FirewallAdd{direction: in, action: allow}` with the peer as its
    /// full endpoint id. Rayfish keys an inbound peer rule on the peer's
    /// Rayfish user identity, so every device of that user matches it
    /// (rf:src/daemon/mesh/firewall.rs:44-58). Returns Rayfish's message.
    pub async fn firewall_allow_port(
        &self,
        network: &str,
        port: u16,
        protocol: PortProtocol,
        peer: Option<&str>,
    ) -> Result<String> {
        if port == 0 {
            return Err(NestError::Usage("port must be 1 to 65535".into()));
        }
        let status = self.status_with(network).await?;
        let peer = match peer {
            None => None,
            Some(name) => {
                let overview = Overview::from_status(&status);
                let machine = machine_on(&overview, network, name)?;
                refuse_id_spoof(&status, None, &machine.endpoint_id)?;
                Some(machine.endpoint_id.clone())
            }
        };
        let msg = IpcMessage::FirewallAdd {
            direction: ray_proto::Direction::In,
            action: ray_proto::Action::Allow,
            protocol: match protocol {
                PortProtocol::Tcp => ray_proto::Protocol::Tcp,
                PortProtocol::Udp => ray_proto::Protocol::Udp,
            },
            port: Some(port.to_string()),
            peer,
            network: Some(network.to_owned()),
        };
        self.ok_message("firewall add", msg).await
    }

    /// The OS answer's rule (orchestrator decision M-R6,
    /// [`crate::services::device_os::rule`]): let any machine on `network`
    /// reach TCP [`device_os::PORT`](crate::services::device_os::PORT) here,
    /// and nothing else. Sends `FirewallAdd { in, allow, tcp, port "47318",
    /// peer: None, network: Some(network) }` ([`Self::firewall_allow_port`]
    /// with no peer). The name is checked first like
    /// [`Self::open_network`]'s (a valid Rayfish name, not `any`), and
    /// `network` must be joined; a failed check sends nothing. Rayfish drops a
    /// rule with the same selector before inserting this one first
    /// (rf:src/daemon/mesh/firewall.rs:89-100): the caller checks there is
    /// none ([`crate::services::device_os::rule::present`],
    /// [`crate::services::device_os::rule::denied`]).
    pub async fn allow_device_os_port(&self, network: &str) -> Result<String> {
        check_network_name(network)?;
        self.firewall_allow_port(
            network,
            crate::services::device_os::PORT,
            PortProtocol::Tcp,
            None,
        )
        .await
    }

    /// Remove `rule`, as [`Self::firewall_list`] gave it. Rayfish removes by
    /// index only, so this reads `FirewallShow` again right before sending
    /// and refuses with [`NestError::Changed`] (nothing sent) when the rule at
    /// `rule.index` is not `rule` any more.
    ///
    /// A small race window remains: a change made between that read and
    /// Rayfish acting on `FirewallRemove` is not caught, and the rule then at
    /// that index is removed.
    pub async fn firewall_remove(&self, rule: &FirewallRule) -> Result<String> {
        let now = self.firewall_list(None).await?;
        if now.rules.get(rule.index) != Some(rule) {
            return Err(NestError::Changed(format!(
                "the firewall rule at index {} is not the one you chose any more",
                rule.index
            )));
        }
        let msg = IpcMessage::FirewallRemove { index: rule.index };
        self.ok_message("firewall remove", msg).await
    }

    // -- open / close a network (slice L1) -------------------------------

    /// Open `network` to the machines on it, like a home LAN: every service
    /// here that listens on the network becomes reachable from them. Sends
    /// one rule, `FirewallAdd { in, allow, any, port: None, peer: None,
    /// network: Some(network) }`, never Rayfish's global default.
    ///
    /// Before anything is sent: the name is checked ([`check_ray_label`],
    /// not `any`); `network` must be joined ([`NestError::UnknownNetwork`]);
    /// then `FirewallShow` and the `Status` roster decide ([`network_access`]):
    /// - already open by a rule this machine added ([`Access::local_rule`]):
    ///   [`OpenOutcome::AlreadyOpen`], nothing sent. Open only by the
    ///   network's suggestion, an inbound default of allow or a disabled
    ///   firewall does not count: those can change without the user, so the
    ///   rule is still sent (reported in `Opened::was_open`);
    /// - inbound deny rules that apply to a machine on the network today
    ///   ([`blocking_denies`]: on `network`, on `any`, or on another network
    ///   a current member shares with this machine): Rayfish inserts every
    ///   new rule at index 0 (rf:src/daemon/mesh/firewall.rs:89-100) and the
    ///   first match wins (rf:src/firewall.rs:653-666), so the open rule
    ///   would override them, and delete one with its own selector
    ///   (rf:src/firewall.rs:206-212): [`OpenOutcome::BlockedByDeny`],
    ///   nothing sent, unless `override_deny`;
    /// - else the rule is sent: [`OpenOutcome::Opened`], with every rule
    ///   Rayfish deleted for having its selector in `replaced` (the
    ///   network's own suggested allow-all among them).
    ///
    /// Not seen: a rule someone adds between the read and the add, and a
    /// deny rule on a network that a machine joining `network` later also
    /// shares (it is overridden for that machine once it joins).
    pub async fn open_network(&self, network: &str, override_deny: bool) -> Result<OpenOutcome> {
        check_network_name(network)?;
        let status = self.status_with(network).await?;
        let overview = Overview::from_status(&status);
        let list = self.firewall_list(None).await?;
        let access = network_access(&list, network, &overview);
        // With the firewall off, `access` hides the rules: look at them too.
        let by_rules = network_access_by_rules(&list, network, &overview);
        if by_rules.local_rule().is_some() {
            return Ok(OpenOutcome::AlreadyOpen(by_rules));
        }
        let blocking_denies = match access {
            Access::Closed {
                ref blocking_denies,
            } => blocking_denies.clone(),
            _ => blocking_denies(&list, network, &overview),
        };
        let was_open = access.is_open().then_some(access);
        if !blocking_denies.is_empty() && !override_deny {
            return Ok(OpenOutcome::BlockedByDeny(blocking_denies));
        }
        let message = self
            .ok_message("firewall add", open_rule_request(network))
            .await?;
        // Rayfish drops every rule with the new rule's selector, allow rules
        // too (rf:src/daemon/mesh/firewall.rs:97-98): all of them are
        // reported, except an exact copy of the open rule (an older one
        // behind a deny), which the new one replaces with no loss.
        let replaced: Vec<FirewallRule> = list
            .rules
            .iter()
            .filter(|r| has_open_rule_selector(r, network) && !is_open_rule(r, network))
            .cloned()
            .collect();
        let overridden: Vec<FirewallRule> = blocking_denies
            .into_iter()
            .filter(|r| !has_open_rule_selector(r, network))
            .collect();
        tracing::debug!(
            replaced = replaced.len(),
            overridden = overridden.len(),
            "network opened to its machines"
        );
        Ok(OpenOutcome::Opened {
            message,
            replaced,
            overridden,
            was_open,
        })
    }

    /// Close `network` again: remove every local open rule for it
    /// ([`is_open_rule`]: exactly the shape [`Self::open_network`] sends) and
    /// nothing else. Suggested rules, ranges, rules on `any`, port shares
    /// and deny rules stay. A rule that opening deleted
    /// ([`OpenOutcome::Opened`]`.replaced`) is not brought back. Each removal
    /// goes through [`Self::firewall_remove`] (re-read, refuse with
    /// [`NestError::Changed`] when the rule moved), highest index first so
    /// the others keep their index.
    ///
    /// `network` does not have to be joined: Rayfish keeps a network's
    /// rules after the machine leaves it (rf:src/daemon/network_registry.rs:958-970,
    /// 1048-1062), and this is how such a rule is removed. Its name is
    /// checked like [`Self::open_network`]'s.
    ///
    /// Errors (nothing removed): the name, `Status` or the first
    /// `FirewallShow` fails, or the first remove fails. Once a rule is
    /// removed the result is `Ok`: a later failed remove is
    /// [`CloseOutcome::interrupted`], a failed read after is
    /// [`CloseOutcome::after`] `Err`. Rayfish keeps at most one local rule
    /// per selector (`FirewallAdd` replaces it,
    /// rf:src/daemon/mesh/firewall.rs:97-98), so there is normally one rule
    /// to remove; a hand-edited `firewall.toml` may hold more.
    pub async fn close_network(&self, network: &str) -> Result<CloseOutcome> {
        check_network_name(network)?;
        let overview = Overview::from_status(&self.client.status().await?);
        let before = self.firewall_list(None).await?;
        let mut removed: Vec<FirewallRule> = before
            .rules
            .iter()
            .filter(|r| is_open_rule(r, network))
            .cloned()
            .collect();
        removed.sort_by_key(|r| std::cmp::Reverse(r.index));
        let mut interrupted = None;
        for (done, rule) in removed.iter().enumerate() {
            if let Err(e) = self.firewall_remove(rule).await {
                if done == 0 {
                    return Err(e);
                }
                interrupted = Some(e);
                removed.truncate(done);
                break;
            }
        }
        tracing::debug!(removed = removed.len(), "network closed to its machines");
        let after = if removed.is_empty() {
            Ok(before)
        } else {
            self.firewall_list(None).await
        }
        .map(|list| AfterClose {
            access: network_access(&list, network, &overview),
            allowed: rules_still_allowing(&list, network, &overview),
        });
        Ok(CloseOutcome {
            removed,
            interrupted,
            after,
        })
    }

    // -- kick --------------------------------------------------------------

    /// Remove a member from a closed network (`Kick`). A coordinator cannot
    /// be kicked (decision A): [`NestError::CoordinatorKick`] without sending.
    /// On an open network Rayfish refuses (a kicked peer re-joins at once):
    /// [`NestError::OpenNetworkKick`], from `Status` or the daemon's reply.
    /// When the machine's user holds several devices on the network, Rayfish
    /// answers `KickConfirm` and nothing is removed until `confirm` is true.
    pub async fn kick(&self, network: &str, peer: &str, confirm: bool) -> Result<KickOutcome> {
        let status = self.status_with(network).await?;
        let open_error = || NestError::OpenNetworkKick {
            network: clean_name(network),
        };
        // Status carries the mode for key holders, the only ones who may kick
        // (rf:src/daemon/mesh/diagnostics.rs:573-575).
        if status
            .networks
            .iter()
            .any(|n| n.name == network && n.mode == Some(ray_proto::GroupMode::Open))
        {
            return Err(open_error());
        }
        let overview = Overview::from_status(&status);
        let machine = machine_on(&overview, network, peer)?;
        let coordinator_here = machine
            .networks
            .iter()
            .any(|n| n.name == network && n.is_coordinator);
        let coordinator_error = || NestError::CoordinatorKick {
            machine: format!("{:?} ({})", machine.display_name(), machine.short_id),
            network: clean_name(network),
        };
        if coordinator_here {
            return Err(coordinator_error());
        }
        refuse_id_spoof(&status, Some(network), &machine.endpoint_id)?;
        let msg = IpcMessage::Kick {
            network: network.to_owned(),
            peer: machine.endpoint_id.clone(),
            confirm,
        };
        let reply = match self.mutate("kick", msg, self.client.timeout()).await {
            // Status was stale: Rayfish says it is a coordinator
            // (rf:src/daemon/mesh/runtime.rs:565-569).
            Err(NestError::Ray { message }) if message.contains("is a coordinator") => {
                return Err(coordinator_error());
            }
            // rf:src/daemon/mesh/runtime.rs:535-540
            Err(NestError::Ray { message }) if message.contains("is an open network") => {
                return Err(open_error());
            }
            other => other?,
        };
        match reply {
            IpcMessage::Ok { message } => Ok(KickOutcome::Kicked {
                message: clean_message(&message),
            }),
            IpcMessage::KickConfirm { targets, .. } => Ok(KickOutcome::NeedsConfirm {
                rows: targets
                    .into_iter()
                    .take(MAX_LIST_ROWS)
                    .map(|t| KickRow {
                        hostname: t.hostname.as_deref().map(clean_name),
                        short_id: clean_name(&t.short_id),
                    })
                    .collect(),
            }),
            _ => Err(unexpected("kick")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_timeout_default_is_30s() {
        assert_eq!(JOIN_TIMEOUT, Duration::from_secs(30));
        let admin = RayAdmin::new(RayClient::new("/nonexistent.sock"));
        assert_eq!(admin.join_timeout(), Duration::from_secs(30));
        assert_eq!(admin.socket_owner(), SocketOwner::Root);
    }

    #[test]
    fn create_and_up_down_timeouts_default() {
        let admin = RayAdmin::new(RayClient::new("/nonexistent.sock"));
        assert_eq!(admin.create_timeout(), Duration::from_secs(30));
        assert_eq!(admin.up_down_timeout(), Duration::from_secs(15));
    }

    /// Mirrors Rayfish's `is_valid_hostname` (rf:src/hostname.rs:116-125).
    #[test]
    fn ray_labels_follow_rayfish_rule() {
        for good in ["home", "a", "my-net-2", "0", &"x".repeat(63)] {
            assert!(check_ray_label("network name", good).is_ok(), "{good:?}");
        }
        let cases: &[(&str, &str)] = &[
            ("", "give a network name"),
            (&"x".repeat(64), "too long (64 characters; at most 63)"),
            ("ho\nme", "control or invisible"),
            ("ho\x1b[2Jme", "control or invisible"),
            ("ho\u{202E}me", "control or invisible"),
            ("ho\u{200B}me", "control or invisible"),
            ("Home", "lowercase letters"),
            ("my net", "lowercase letters"),
            ("my.net", "lowercase letters"),
            ("my_net", "lowercase letters"),
            ("-home", "lowercase letters"),
            ("home-", "lowercase letters"),
            ("café", "lowercase letters"),
            ("ｈome", "lowercase letters"),
        ];
        for (bad, want) in cases {
            let err = check_ray_label("network name", bad).unwrap_err();
            assert!(matches!(err, NestError::Usage(_)), "{bad:?}: {err:?}");
            let text = err.to_string();
            assert!(text.contains(want), "{bad:?}: {text}");
            // The raw control/bidi character never reaches the message.
            assert!(
                !text.chars().any(super::super::model::is_unsafe_char),
                "{bad:?}: {text:?}"
            );
        }
    }

    #[test]
    fn expiry_parses_units_and_bounds() {
        assert_eq!(parse_expiry("7d").unwrap(), Duration::from_secs(7 * 86_400));
        assert_eq!(parse_expiry("12h").unwrap(), Duration::from_secs(43_200));
        assert_eq!(parse_expiry("30m").unwrap(), Duration::from_secs(1_800));
        assert_eq!(parse_expiry("90s").unwrap(), Duration::from_secs(90));
        for bad in [
            "",
            "d",
            "7",
            "7w",
            "-1d",
            "1.5h",
            "30s",
            "366d",
            "99999999999999999999d",
        ] {
            assert!(parse_expiry(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn invite_code_debug_is_redacted() {
        let code = InviteCode {
            network_key: "n".into(),
            coordinator: "c".into(),
            secret: vec![7; 16],
            len: 110,
        };
        assert_eq!(format!("{code:?}"), "InviteCode([redacted])");
        let created = CreatedInvite {
            code: "SECRETCODE".into(),
            id: "ab12".into(),
            expires_secs: 60,
            reusable: false,
            hostname: None,
        };
        assert!(!format!("{created:?}").contains("SECRETCODE"));
    }

    #[test]
    fn users_are_checked() {
        assert!(check_users(&[]).is_ok());
        assert!(check_users(&["alice".into(), "*".into(), "svc_1.x".into()]).is_ok());
        for bad in ["", "-oProxy", "a b", "a;b", "é"] {
            assert!(check_users(&[bad.into()]).is_err(), "{bad:?}");
        }
        assert!(check_users(&vec!["a".to_owned(); MAX_USERS + 1]).is_err());
    }

    #[test]
    fn hostnames_are_one_lowercase_dns_label() {
        assert!(check_ray_label("hostname", "build-01").is_ok());
        for bad in ["", "-a", "a-", "a.b", "a b", "Build-01", &"x".repeat(64)] {
            assert!(check_ray_label("hostname", bad).is_err(), "{bad:?}");
        }
    }

    /// Orchestrator decision R-1's folding table.
    #[test]
    fn typed_names_fold_to_a_rayfish_hostname() {
        let long = format!("{}-tail", "a".repeat(62));
        let cases: &[(&str, &str)] = &[
            ("Laptop-Pro-2", "laptop-pro-2"),
            ("my laptop", "my-laptop"),
            ("--a__b..c--", "a-b-c"),
            // Accented letters are dropped, not transliterated.
            ("ÉCOLE", "cole"),
            ("Café Bar", "caf-bar"),
            // Where Rayfish's `mesh_form` differs (it would give `caf-bar`,
            // `a-b`, `alice-laptop`): see the doc.
            ("CaféBar", "cafbar"),
            ("a+b", "ab"),
            // Placeholders fold as they are; the rename refuses them.
            ("Localhost", "localhost"),
            ("  spaced\tout\nname  ", "spaced-out-name"),
            ("Alice's Laptop", "alices-laptop"),
            ("a/b\\c:d", "abcd"),
            ("a - _ . b", "a-b"),
            ("desktop", "desktop"),
            ("0", "0"),
            // 62 × a, then `-`: cut at 63, the trailing `-` goes.
            (long.as_str(), &"a".repeat(62)),
            ("!!!", ""),
            ("", ""),
            ("---", ""),
            ("ÉÀÜ", ""),
            ("ｈome", "ome"),
            ("a\u{200B}b\u{202E}c", "abc"),
        ];
        for (raw, want) in cases {
            let got = fold_hostname(raw);
            assert_eq!(&got, want, "{raw:?}");
            if !got.is_empty() {
                assert!(
                    check_ray_label("hostname", &got).is_ok(),
                    "{raw:?} → {got:?}"
                );
            }
        }
        // 64+ characters are cut to 63 with no trailing `-`.
        assert_eq!(fold_hostname(&"x".repeat(200)), "x".repeat(63));
        let cut = fold_hostname(&format!("{}-{}", "y".repeat(63), "z".repeat(5)));
        assert_eq!(cut, "y".repeat(63));
        let edge = fold_hostname(&format!("{} {}", "w".repeat(61), "v".repeat(5)));
        assert_eq!(edge.len(), 63);
        assert!(!edge.ends_with('-'), "{edge}");
        assert_eq!(edge, format!("{}-v", "w".repeat(61)));
    }

    #[test]
    fn applied_name_comes_from_rayfish_answer() {
        assert_eq!(
            applied_hostname("hostname set to desktop-1 (desktop-1.home.ray)", "desktop"),
            "desktop-1"
        );
        for other in [
            "",
            "done",
            "hostname set to ",
            "hostname set to Bad_Name (x)",
            "hostname set to \u{1b}[2J (x)",
        ] {
            assert_eq!(applied_hostname(other, "desktop"), "desktop", "{other:?}");
        }
    }

    #[test]
    fn permission_fixes_name_the_command() {
        use super::super::client::{APP_MODE_FIX, OPERATOR_FIX, permission_fix};
        assert_eq!(
            permission_fix(
                "permission denied: this user is not authorized to control rayfish.?\
                 Grant access with: sudo ray set-operator <user>"
            ),
            OPERATOR_FIX
        );
        assert_eq!(
            permission_fix(
                "permission denied: run ray as the macOS user who connected the Rayfish app"
            ),
            APP_MODE_FIX
        );
    }
}
