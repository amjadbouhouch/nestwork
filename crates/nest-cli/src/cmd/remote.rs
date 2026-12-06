//! `<peer>:<path>` → the machine (Rayfish status) → an SSH target. Slice S4.
//!
//! Shared by every command that reaches a peer over mesh SSH: `ls` and `cat`
//! (S4), `shell`/`exec` (S7), `forward` (S9). Keep the lookup here only.
//!
//! - [`parse_spec`]: split `desktop:~/x` (or `[fd00::1]:x` for a mesh IPv6).
//! - [`resolve_peer`]: name → `Overview::find` (S1 errors: unknown /
//!   ambiguous) → [`SshPeer`] on the mesh SSH port from `FirewallSshShow`.
//! - [`resolve`]: both, for a `<peer>:<path>` argument.
//! - [`connect`]: S3 connect with the default login user rules; prints the
//!   "new host key" notice to stderr.

use anyhow::Context;
use nest_core::ray::{Machine, RayClient};
use nest_core::ssh::{self, SshPeer, SshSession};
use nest_core::{NestError, Paths};

/// A resolved `<peer>:<path>` argument.
#[derive(Debug, Clone)]
pub struct Remote {
    pub peer: SshPeer,
    /// The path part as typed (`""` = remote home).
    pub path: String,
}

/// Split `<peer>:<path>` at the first `:`. A mesh IPv6 peer goes in
/// brackets: `[fd00::1]:notes.md`. The path may be empty (remote home).
pub fn parse_spec(spec: &str) -> anyhow::Result<(&str, &str)> {
    let (peer, path) = if let Some(rest) = spec.strip_prefix('[') {
        let (ip, after) = rest
            .split_once(']')
            .with_context(|| format!("{spec:?}: missing `]` after the IPv6 address"))?;
        let path = after
            .strip_prefix(':')
            .with_context(|| format!("{spec:?}: expected `:` after `]`"))?;
        (ip, path)
    } else {
        spec.split_once(':').with_context(|| {
            format!("{spec:?} names no machine; write <peer>:<path>, e.g. desktop:~/notes.md")
        })?
    };
    anyhow::ensure!(
        !peer.is_empty(),
        "{spec:?} names no machine; write <peer>:<path>, e.g. desktop:~/notes.md"
    );
    Ok((peer, path))
}

/// Find `name` in Rayfish status and build its SSH target. Errors:
/// Rayfish down (exit 3), unknown or ambiguous name (S1), no mesh IPv6.
pub async fn resolve_peer(name: &str) -> anyhow::Result<(Machine, SshPeer)> {
    let client = RayClient::from_env();
    let overview = client.overview().await?;
    let machine = overview.find(name)?.clone();
    if machine.ipv6().is_none() {
        return Err(NestError::Protocol(format!(
            "Rayfish reports no mesh IPv6 address for {}; cannot reach it over mesh SSH",
            machine.label()
        ))
        .into());
    }
    let port = ssh::mesh_ssh_port(&client).await?;
    let peer = SshPeer::from_machine(&machine, port);
    Ok((machine, peer))
}

/// [`parse_spec`] + [`resolve_peer`].
pub async fn resolve(spec: &str) -> anyhow::Result<Remote> {
    let (name, path) = parse_spec(spec)?;
    let (_machine, peer) = resolve_peer(name).await?;
    Ok(Remote {
        peer,
        path: path.to_owned(),
    })
}

/// Connect to `peer` as `user` (default: config override, else local user).
pub async fn connect(peer: &SshPeer, user: Option<&str>) -> anyhow::Result<SshSession> {
    let paths = Paths::from_env()?;
    let session = ssh::connect(&paths, peer, user).await?;
    if let Some(notice) = session.new_host_key_notice() {
        eprintln!("nestwork: {notice}");
    }
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_at_first_colon() {
        assert_eq!(parse_spec("desktop:~/x").unwrap(), ("desktop", "~/x"));
        assert_eq!(parse_spec("desktop:").unwrap(), ("desktop", ""));
        assert_eq!(parse_spec("d:a:b").unwrap(), ("d", "a:b"));
        assert_eq!(parse_spec("d:/etc/hosts").unwrap(), ("d", "/etc/hosts"));
    }

    #[test]
    fn bracketed_ipv6() {
        assert_eq!(parse_spec("[fd00::1]:n.md").unwrap(), ("fd00::1", "n.md"));
        assert_eq!(parse_spec("[fd00::1]:").unwrap(), ("fd00::1", ""));
        assert!(parse_spec("[fd00::1]n.md").is_err());
        assert!(parse_spec("[fd00::1").is_err());
    }

    #[test]
    fn needs_a_peer() {
        assert!(parse_spec("notes.md").is_err());
        assert!(parse_spec(":notes.md").is_err());
        assert!(parse_spec("[]:x").is_err());
    }
}
