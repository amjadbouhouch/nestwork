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
