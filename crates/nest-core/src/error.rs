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

    #[error("peer {peer} is offline or unreachable")]
    PeerOffline { peer: String },

    #[error("{op} timed out after {}s", after.as_secs_f32())]
    Timeout { op: String, after: Duration },

    #[error(
        "host key for {peer} changed: pinned {expected}, offered {found}. \
         If this is expected, run `nestwork trust-reset {peer}`"
    )]
    HostKeyMismatch {
        peer: String,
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

    /// The other engine does not have this machine on its approved list.
    #[error("not approved by {peer}; run `nestwork approve` on {peer}")]
    NotApproved { peer: String },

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

#[cfg(test)]
mod tests {
    use super::*;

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

        let e = NestError::Timeout {
            op: "status".into(),
            after: Duration::from_millis(5_000),
        };
        assert_eq!(e.to_string(), "status timed out after 5s");

        let e = NestError::NotApproved {
            peer: "desktop".into(),
        };
        assert!(e.to_string().contains("nestwork approve"));
    }

    #[test]
    fn io_errors_convert() {
        fn fails() -> Result<()> {
            Err(std::io::Error::other("boom"))?
        }
        assert!(matches!(fails(), Err(NestError::Io(_))));
    }
}
