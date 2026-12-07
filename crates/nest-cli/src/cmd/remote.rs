//! `<peer>:<path>` → the machine (Rayfish status) → an SSH target. Slice S4.
//!
//! Shared by every command that reaches a peer over mesh SSH: `ls` and `cat`
//! (S4), `shell`/`exec` (S7), `forward` (S9). Keep the lookup here only.
//!
//! - [`Target`] / [`parse_target`]: a clap `value_parser` for `desktop:~/x`
//!   (or `[fd00::1]:x` for a mesh IPv6); a malformed target is a usage
//!   error (exit 2) before anything runs.
//! - [`resolve_peer`]: name → `Overview::find` (S1 errors: unknown /
//!   ambiguous) → [`SshPeer`] via `ssh::peer_for_machine` (port from
//!   `[ssh.ports]`, else `FirewallSshShow`). A missing mesh IPv6 is reported
//!   by `ssh::connect` (S3), in one place.
//! - [`resolve`]: [`resolve_peer`] for a parsed [`Target`].
//! - [`connect`]: S3 connect with the default login user rules; prints the
//!   "new host key" notice to stderr.
//!
//! Use in a command: `#[arg(value_parser = remote::parse_target)] target: remote::Target`.

use nest_core::Paths;
use nest_core::ray::{Machine, RayClient};
use nest_core::ssh::{self, SshPeer, SshSession};

/// A parsed `<peer>:<path>` argument (no lookup yet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Machine name, short id, endpoint id or mesh IPv6, as typed.
    pub peer: String,
    /// The path part as typed (`""` = remote home).
    pub path: String,
}

/// A resolved `<peer>:<path>` argument.
#[derive(Debug, Clone)]
pub struct Remote {
    pub peer: SshPeer,
    /// The path part as typed (`""` = remote home).
    pub path: String,
}

const TARGET_FORM: &str = "write <peer>:<path>, e.g. desktop:~/notes.md";

/// clap `value_parser`: split `<peer>:<path>` at the first `:`. A mesh IPv6
/// peer goes in brackets: `[fd00::1]:notes.md`. The path may be empty
/// (remote home). Errors become clap usage errors (exit 2).
pub fn parse_target(spec: &str) -> Result<Target, String> {
    let (peer, path) = if let Some(rest) = spec.strip_prefix('[') {
        let (ip, after) = rest
            .split_once(']')
            .ok_or_else(|| format!("missing `]` after the IPv6 address; {TARGET_FORM}"))?;
        let path = after
            .strip_prefix(':')
            .ok_or_else(|| format!("expected `:` after `]`; {TARGET_FORM}"))?;
        (ip, path)
    } else {
        spec.split_once(':')
            .ok_or_else(|| format!("names no machine; {TARGET_FORM}"))?
    };
    if peer.is_empty() {
        return Err(format!("names no machine; {TARGET_FORM}"));
    }
    Ok(Target {
        peer: peer.to_owned(),
        path: path.to_owned(),
    })
}

/// Find `name` in Rayfish status and build its SSH target. Errors:
/// Rayfish down (exit 3), unknown or ambiguous name (S1), bad config.toml.
pub async fn resolve_peer(name: &str) -> anyhow::Result<(Machine, SshPeer)> {
    let client = RayClient::from_env();
    let overview = client.overview().await?;
    let machine = overview.find(name)?.clone();
    let paths = Paths::from_env()?;
    let peer = ssh::peer_for_machine(&paths, &client, &machine).await?;
    Ok((machine, peer))
}

/// [`resolve_peer`] for a parsed target.
pub async fn resolve(target: &Target) -> anyhow::Result<Remote> {
    let (_machine, peer) = resolve_peer(&target.peer).await?;
    Ok(Remote {
        peer,
        path: target.path.clone(),
    })
}

/// Connect to `peer` as `user` (default: config override, else local user).
pub async fn connect(peer: &SshPeer, user: Option<&str>) -> anyhow::Result<SshSession> {
    let paths = Paths::from_env()?;
    let session = ssh::connect(&paths, peer, user).await?;
    if let Some(notice) = session.new_host_key_notice() {
        // Not `eprintln!`: it panics when stderr is closed (EPIPE/EIO).
        use std::io::Write;
        let _ = writeln!(std::io::stderr().lock(), "nestwork: {notice}");
    }
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(spec: &str) -> (String, String) {
        let t = parse_target(spec).unwrap();
        (t.peer, t.path)
    }

    fn pair(a: &str, b: &str) -> (String, String) {
        (a.to_owned(), b.to_owned())
    }

    #[test]
    fn splits_at_first_colon() {
        assert_eq!(t("desktop:~/x"), pair("desktop", "~/x"));
        assert_eq!(t("desktop:"), pair("desktop", ""));
        assert_eq!(t("d:a:b"), pair("d", "a:b"));
        assert_eq!(t("d:/etc/hosts"), pair("d", "/etc/hosts"));
    }

    #[test]
    fn bracketed_ipv6() {
        assert_eq!(t("[fd00::1]:n.md"), pair("fd00::1", "n.md"));
        assert_eq!(t("[fd00::1]:"), pair("fd00::1", ""));
        assert!(parse_target("[fd00::1]n.md").is_err());
        assert!(parse_target("[fd00::1").is_err());
    }

    #[test]
    fn needs_a_peer() {
        assert!(parse_target("notes.md").is_err());
        assert!(parse_target(":notes.md").is_err());
        assert!(parse_target("[]:x").is_err());
    }
}
