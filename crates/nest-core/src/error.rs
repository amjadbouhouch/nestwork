//! The one error type of the engine. Callers (CLI, UI) match on the kind;
//! the `Display` text is the message a user sees.
//!
//! Never put invite codes, keys, clipboard text or file contents in a variant.

use std::path::PathBuf;
use std::time::Duration;

/// Result alias used across `nest-core`.
pub type Result<T, E = NestError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum NestError {
    /// No Rayfish daemon answers on the socket.
    #[error("Rayfish is not running (no daemon at {})", socket.display())]
    RayUnavailable { socket: PathBuf },

    /// Another `nestwork daemon` holds the single-instance lock of this home (S6).
    #[error(
        "a Nestwork engine is already running for this home (lock {} is held; control socket {})",
        lock.display(),
        socket.display()
    )]
    EngineAlreadyRunning { lock: PathBuf, socket: PathBuf },

    /// The engine answered a control request with an error that has no
    /// variant of its own (S6). `0` is the engine's message, control
    /// characters removed.
    #[error("engine: {0}")]
    Engine(String),

    /// The daemon refused a mutation; `hint` says how to fix it
    /// (e.g. `sudo ray set-operator $USER`).
    #[error("Rayfish refused the request: permission denied. {hint}")]
    RayPermission { hint: String },

    /// Rayfish runs as the Rayfish.app packet tunnel on this Mac, which
    /// refuses `Up`/`Down` from anyone but the app
    /// (rf:src/daemon/mesh/bootstrap.rs:1576-1586). Nothing changed.
    #[error(
        "the Rayfish app runs the network on this Mac. Use the Rayfish app to connect or disconnect"
    )]
    RayManagedByApp,

    /// No Nestwork engine (`nestwork daemon`) answers on the control socket.
    #[error(
        "the Nestwork engine is not running (no engine at {}); start it with `nestwork daemon`",
        socket.display()
    )]
    EngineUnavailable { socket: PathBuf },

    /// The daemon answered with an error that is not a permission problem
    /// (e.g. "unknown peer", "network not found"). `message` is the daemon's
    /// text with control characters removed.
    #[error("Rayfish: {message}")]
    Ray { message: String },

    /// No machine on any network matches the name the user gave.
    #[error("no machine named {name:?} on your networks; run `nestwork peers` to list them")]
    UnknownPeer { name: String },

    /// The name matches more than one machine (same hostname on two networks).
    /// `matches` names each candidate with its short id and networks.
    #[error(
        "{name:?} matches several machines: {}; use the short id instead",
        matches.join("; ")
    )]
    AmbiguousPeer { name: String, matches: Vec<String> },

    /// An invite code failed local checks; nothing was sent. `reason` is a
    /// fixed text and never contains any part of the code.
    #[error("invalid invite code: {reason}")]
    InvalidInvite { reason: &'static str },

    /// The Rayfish socket failed its ownership check. Nothing was sent.
    /// Unix: checked before every change (root-owned, a real socket, not a
    /// symlink). Windows: checked by `ray_proto::ipc::connect()` before
    /// every request (the pipe must be owned by LocalSystem).
    #[error("{}", untrusted_socket_message(socket, reason))]
    RaySocketUntrusted { socket: PathBuf, reason: String },

    /// No network of this node has that name. `known` lists the names it has.
    #[error(
        "no network named {name:?} on this machine{}",
        if known.is_empty() {
            "; it has no networks yet".to_owned()
        } else {
            format!("; its networks: {}", known.iter().map(|n| format!("{n:?}")).collect::<Vec<_>>().join(", "))
        }
    )]
    UnknownNetwork { name: String, known: Vec<String> },

    /// Kick of a machine that holds the network key (coordinator decision A,
    /// plan §11.10): Rayfish cannot revoke a key once granted
    /// (rf:src/daemon/mesh/runtime.rs:565).
    #[error(
        "{machine} is a coordinator of {network:?}: it holds the network key, and Rayfish \
         cannot take a key back, so a kick would not remove its access. To lock it out, \
         re-create the network: create a new network, invite the machines you still trust, \
         then delete the old one"
    )]
    CoordinatorKick { machine: String, network: String },

    /// Making a device a coordinator (or canceling that) needs this machine
    /// to hold the network's key (slice C-1); it does not, so nothing was
    /// sent. `network` is a quoted label only.
    #[error(
        "this machine does not coordinate {network:?}, so it cannot make another device a \
         coordinator there; run this on a coordinator of {network:?}"
    )]
    NotCoordinator { network: String },

    /// A bad argument caught before anything was sent (e.g. `reusable` with
    /// `hostname`, a malformed id). The CLI exits 2.
    #[error("{0}")]
    Usage(String),

    /// A part of Nestwork this OS does not have yet (e.g. the engine's
    /// control socket on Windows until X-W1). A fixed text naming what is
    /// missing; nothing was sent or changed. The CLI exits 2.
    #[error("{0}")]
    Unsupported(&'static str),

    /// A well-formed name or id matched nothing, or more than one thing
    /// (an invite id, a pending request, a machine not on that network).
    #[error("{0}")]
    NoMatch(String),

    /// Kick on an open network: Rayfish refuses it, because a kicked machine
    /// could join again at once (rf:src/daemon/mesh/runtime.rs:535-540).
    #[error(
        "{network:?} is an open network: a kicked machine could join again at once, so \
         Rayfish only kicks members of closed networks"
    )]
    OpenNetworkKick { network: String },

    /// State read before a change no longer matches (e.g. the firewall rule
    /// at an index changed); nothing was sent.
    #[error("{0}; nothing was changed. Read it again and retry")]
    Changed(String),

    #[error("peer {peer} is offline or unreachable")]
    PeerOffline { peer: String },

    #[error("{op} timed out after {}s", after.as_secs_f32())]
    Timeout { op: String, after: Duration },

    /// `peer` is the peer's self-chosen name: a quoted label only. The command
    /// hint uses `endpoint_id`, whose characters are validated, so a hostile
    /// hostname can never end up inside a command the user pastes.
    #[error(
        "host key for {peer:?} ({endpoint_id}) changed: pinned {expected}, offered {found}. \
         If this is expected, run `nestwork trust-reset {endpoint_id}`"
    )]
    HostKeyMismatch {
        peer: String,
        endpoint_id: String,
        expected: String,
        found: String,
    },

    /// The nest-link key of a peer engine differs from the one pinned for it
    /// (S5). Distinct from `HostKeyMismatch`, which is about SSH host keys.
    #[error(
        "engine key for {peer:?} changed: pinned {expected}, offered {found}. \
         If Nestwork was reinstalled there, run `nestwork trust-reset {endpoint_id}`"
    )]
    EngineKeyMismatch {
        /// Display label only (may be peer-supplied); never inside the hint.
        peer: String,
        /// Command-safe endpoint id (ASCII alphanumerics only) used in the hint.
        endpoint_id: String,
        expected: String,
        found: String,
    },

    /// No pending, approved or denied engine has this fingerprint (S5).
    #[error(
        "no pending, approved or denied engine has fingerprint {fingerprint}; \
         run `nestwork pending` to list requests"
    )]
    UnknownEngine { fingerprint: String },

    /// A fingerprint prefix matches more than one engine (S5). `candidates`
    /// are the full fingerprints of every match (never peer-supplied text).
    #[error(
        "fingerprint {prefix} matches {} engines: {}; give the full fingerprint",
        candidates.len(),
        candidates.join(", ")
    )]
    AmbiguousEngine {
        prefix: String,
        candidates: Vec<String>,
    },

    /// An engine refused another one that is not on its approved list.
    ///
    /// `peer` is the engine that refused, as a quoted label only (it may be a
    /// name the other machine chose). `fingerprint` is the engine that was
    /// refused (when we dialed: this machine's own fingerprint); it is the
    /// only value inside the command hint, so the hint is always safe to paste.
    #[error(
        "not approved by {peer:?}: that machine has not approved this engine yet. \
         On {peer:?}, run `nestwork approve {fingerprint}`"
    )]
    NotApproved { peer: String, fingerprint: String },

    /// The local clipboard has nothing that may be sent, or cannot be used
    /// (S8). The text never contains clipboard content, only sizes and reasons.
    #[error("clipboard: {0}")]
    Clipboard(String),

    /// The system clipboard here failed (NW-63). `fault` is the kind a peer
    /// may be told ([`crate::link::rpc::RpcError::reason`]); `message` is our
    /// own text for it, never backend text or clipboard content.
    #[error("clipboard: {message}")]
    ClipboardFault {
        fault: crate::link::rpc::ClipFault,
        message: String,
    },

    /// Another machine's services list could not be used (S9), e.g. the
    /// engine answering there is not approved here. Engine-made text only.
    #[error("services: {0}")]
    Services(String),

    /// Mesh SSH refused the login user.
    #[error("{peer} refused SSH login as {user}. {hint}")]
    NotAuthorized {
        peer: String,
        user: String,
        hint: String,
    },

    #[error("not found: {path}")]
    NotFound { path: String },

    #[error("permission denied: {path}")]
    PermissionDenied { path: String },

    /// Bad config or environment (e.g. no home directory).
    #[error("config error: {0}")]
    Config(String),

    /// The other side sent something we cannot decode or did not expect.
    #[error("protocol error: {0}")]
    Protocol(String),

    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl NestError {
    /// Why a clipboard call failed, for the peer that asked: the fault of a
    /// [`NestError::ClipboardFault`], else `Other`.
    pub fn clip_fault(&self) -> crate::link::rpc::ClipFault {
        match self {
            NestError::ClipboardFault { fault, .. } => *fault,
            _ => crate::link::rpc::ClipFault::Other,
        }
    }
}

/// Text of [`NestError::RaySocketUntrusted`] on this OS.
fn untrusted_socket_message(socket: &std::path::Path, reason: &str) -> String {
    if cfg!(windows) {
        format!(
            "refusing to talk to Rayfish: {} {reason}. Rayfish's pipe must belong to the \
             Rayfish service (LocalSystem); check that the Rayfish service is installed and running",
            socket.display()
        )
    } else {
        format!(
            "refusing to send a change to Rayfish: {} {reason}. The Rayfish daemon socket \
             must be a socket owned by root; check your Rayfish install or {}",
            socket.display(),
            crate::config::NEST_RAY_SOCKET_ENV
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_socket_text_fits_the_os() {
        let e = NestError::RaySocketUntrusted {
            socket: PathBuf::from("S"),
            reason: "R".into(),
        };
        #[cfg(unix)]
        assert_eq!(
            e.to_string(),
            "refusing to send a change to Rayfish: S R. The Rayfish daemon socket must be a \
             socket owned by root; check your Rayfish install or NEST_RAY_SOCKET"
        );
        // Windows: every request is checked (reads too), and a shipped build
        // has no NEST_RAY_SOCKET to suggest.
        #[cfg(windows)]
        assert_eq!(
            e.to_string(),
            "refusing to talk to Rayfish: S R. Rayfish's pipe must belong to the Rayfish \
             service (LocalSystem); check that the Rayfish service is installed and running"
        );
    }

    #[test]
    fn messages_name_the_fix() {
        let e = NestError::RayUnavailable {
            socket: PathBuf::from("/var/run/rayfish.sock"),
        };
        assert_eq!(
            e.to_string(),
            "Rayfish is not running (no daemon at /var/run/rayfish.sock)"
        );

        let e = NestError::EngineUnavailable {
            socket: PathBuf::from("/h/.nestwork/run/control.sock"),
        };
        assert!(e.to_string().contains("nestwork daemon"));

        assert!(
            NestError::RayManagedByApp
                .to_string()
                .contains("Use the Rayfish app to connect or disconnect")
        );

        let e = NestError::Timeout {
            op: "status".into(),
            after: Duration::from_millis(5_000),
        };
        assert_eq!(e.to_string(), "status timed out after 5s");

        let e = NestError::NotApproved {
            peer: "desktop".into(),
            fingerprint: "nest:AAAA-BBBB-CCCC-DDDD-EEEE".into(),
        };
        assert!(
            e.to_string()
                .contains("run `nestwork approve nest:AAAA-BBBB-CCCC-DDDD-EEEE`"),
            "{e}"
        );
    }

    #[test]
    fn io_errors_convert() {
        fn fails() -> Result<()> {
            Err(std::io::Error::other("boom"))?
        }
        assert!(matches!(fails(), Err(NestError::Io(_))));
    }
}
