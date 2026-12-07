//! Dial a peer's engine: Rayfish `Machine` → mesh SSH → `direct-streamlocal`
//! to `<remote home>/.nestwork/run/link.sock` → nest-link handshake. Slice S8.
//!
//! ```ignore
//! let dialer = Dialer::new(paths, ray, identity, approvals, DialOptions::default());
//! let mut link = dialer.dial(&machine, &engine.local_info()).await?;
//! link.clipboard_get().await?;           // `PeerLink` derefs to `LinkClient`
//! link.close().await;
//! ```
//!
//! Steps, each with its own deadline, all inside [`DialOptions::deadline`]:
//! 1. SSH target: [`ssh::peer_for_machine`] (`[ssh.ports]`, else this machine's
//!    mesh SSH port from Rayfish; the Rayfish client has its own timeout);
//! 2. [`ssh::connect_with`]: host key pinned per endpoint id, login user from
//!    `[ssh.users]` or the local user (`ConnectOptions::connect_timeout`);
//! 3. remote home: SFTP `realpath(".")` ([`FilesOptions::deadline`]), asked
//!    once per (endpoint id, login user) and cached in the [`Dialer`];
//! 4. `direct-streamlocal` to the link socket (`ConnectOptions::op_timeout`);
//! 5. [`LinkClient::connect`]: the engine must claim the dialed endpoint id,
//!    its key is pinned, and it must approve us (`LinkConfig::handshake_timeout`).
//!
//! The remote path assumes the peer runs its engine with the default home
//! (`~/.nestwork`); an engine started with `NEST_HOME` elsewhere cannot be
//! dialed this way.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::ChannelStream;
use russh::client::Msg;

use crate::approvals::{Admission, ApprovalStore, PeerClaim};
use crate::config::Paths;
use crate::error::{NestError, Result};
use crate::files::{FilesOptions, Sftp};
use crate::identity::Identity;
use crate::link::client::{DialTarget, LinkClient};
use crate::link::handshake::LocalInfo;
use crate::link::server::LinkConfig;
use crate::ray::{Machine, RayClient};
use crate::ssh::{self, ConnectOptions, SshSession};

/// Path of the link socket under the remote home (`Paths::link_socket` of a
/// default home).
pub const REMOTE_LINK_SOCKET: &str = ".nestwork/run/link.sock";

/// Longest remote home path we accept from SFTP.
const MAX_HOME_LEN: usize = 1024;

/// Cached remote homes, at most this many (one per peer and login user).
const MAX_CACHED_HOMES: usize = 1024;

/// The byte stream of a link over SSH.
pub type LinkStream = ChannelStream<Msg>;

/// Deadlines of one dial.
#[derive(Debug, Clone)]
pub struct DialOptions {
    /// SSH connect (`connect_timeout`), channel opens (`op_timeout`), login user.
    pub ssh: ConnectOptions,
    /// SFTP start and `realpath(".")` (first dial of a peer only).
    pub files: FilesOptions,
    /// Handshake and reply deadlines of the link.
    pub link: LinkConfig,
    /// Outer deadline of the whole dial, from Rayfish lookup to handshake.
    pub deadline: Duration,
}

impl Default for DialOptions {
    fn default() -> Self {
        Self {
            ssh: ConnectOptions::default(),
            files: FilesOptions {
                request_timeout: Duration::from_secs(10),
                deadline: Duration::from_secs(10),
            },
            link: LinkConfig {
                read_timeout: Duration::from_secs(15),
                ..LinkConfig::default()
            },
            deadline: Duration::from_secs(30),
        }
    }
}

impl DialOptions {
    /// Upper bound of one dial-and-ask inside the engine (`clip push`/`pull`,
    /// `services <peer>`): two Rayfish calls (the peer lookup, and learning
    /// our own identity on first use), the whole dial, one request and its
    /// reply. The link is closed in the background after the answer
    /// ([`Dialer::close_later`]), so the close is not part of it. The CLI
    /// waits a little longer than this.
    pub fn call_timeout(&self) -> Duration {
        crate::ray::client::DEFAULT_TIMEOUT * 2
            + self.deadline
            + self.link.write_timeout
            + self.link.read_timeout
    }
}

/// An authenticated link to a peer's engine over mesh SSH. Derefs to the
/// [`LinkClient`]; keeps the SSH session open while it lives.
pub struct PeerLink {
    client: LinkClient<LinkStream>,
    label: String,
    // Declared last: dropped after the channel that runs over it.
    _ssh: SshSession,
}

impl std::fmt::Debug for PeerLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerLink")
            .field("peer", &self.label)
            .finish_non_exhaustive()
    }
}

impl PeerLink {
    /// The peer's display name (sanitized; may be chosen by the peer, so a
    /// quoted label only).
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Close the link and the SSH session.
    pub async fn close(self) {
        let Self { client, _ssh, .. } = self;
        client.close().await;
        let _ = _ssh.close().await;
    }
}

impl Deref for PeerLink {
    type Target = LinkClient<LinkStream>;
    fn deref(&self) -> &Self::Target {
        &self.client
    }
}

impl DerefMut for PeerLink {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.client
    }
}

/// Dials peer engines. Cheap to clone; clones share the remote-home cache.
#[derive(Clone)]
pub struct Dialer {
    paths: Paths,
    ray: RayClient,
    identity: Arc<Identity>,
    approvals: ApprovalStore,
    opts: DialOptions,
    /// (endpoint id, login user) → remote home.
    homes: Arc<Mutex<HashMap<(String, String), String>>>,
}

impl std::fmt::Debug for Dialer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dialer")
            .field("opts", &self.opts)
            .finish_non_exhaustive()
    }
}

impl Dialer {
    pub fn new(
        paths: Paths,
        ray: RayClient,
        identity: Arc<Identity>,
        approvals: ApprovalStore,
        opts: DialOptions,
    ) -> Self {
        Self {
            paths,
            ray,
            identity,
            approvals,
            opts,
            homes: Arc::default(),
        }
    }

    pub fn options(&self) -> &DialOptions {
        &self.opts
    }

    /// Connect to `machine`'s engine, claiming `local` in the handshake.
    ///
    /// Errors: `Timeout` (any step, or the whole dial), `PeerOffline`,
    /// `HostKeyMismatch`, `NotAuthorized` (mesh SSH refused the login user),
    /// `Protocol` (no engine answers on the peer), `EngineKeyMismatch`,
    /// `NotApproved` (its hint names this machine's fingerprint).
    pub async fn dial(&self, machine: &Machine, local: &LocalInfo) -> Result<PeerLink> {
        let deadline = self.opts.deadline;
        match tokio::time::timeout(deadline, self.dial_inner(machine, local)).await {
            Ok(r) => r,
            Err(_) => Err(NestError::Timeout {
                op: format!("reaching the engine of {:?}", machine.label()),
                after: deadline,
            }),
        }
    }

    /// The engine that answered on `link` proved its key in the handshake:
    /// it must be on our approved list (its claimed endpoint id does not
    /// count). If not, it is listed as pending and the error, made by
    /// `wrap`, names its fingerprint for `nestwork approve`. `outcome` says
    /// what did not happen ("nothing was sent"). The label is a quoted
    /// label only; the hint holds the locally computed fingerprint.
    pub async fn ensure_approved(
        &self,
        link: &PeerLink,
        machine: &Machine,
        outcome: &str,
        wrap: fn(String) -> NestError,
    ) -> Result<()> {
        let server = link.server();
        if self.approvals.approved(&server.key).await?.is_some() {
            return Ok(());
        }
        let fp = server.key.fingerprint();
        let label = link.label();
        let admission = self
            .approvals
            .admit(PeerClaim {
                key: server.key,
                name: label.to_owned(),
                endpoint_id: machine.endpoint_id.clone(),
            })
            .await;
        Err(wrap(match admission {
            Ok(Admission::Denied) => {
                format!("the engine answering on {label:?} ({fp}) is denied here; {outcome}")
            }
            _ => format!(
                "the engine answering on {label:?} ({fp}) is not approved here; {outcome}. \
                 To trust it, run `nestwork approve {fp}`"
            ),
        }))
    }

    /// Close `link` on its own task, bounded: an answer already in does not
    /// wait for the SSH close.
    pub fn close_later(&self, link: PeerLink) {
        let bound = self.opts.link.write_timeout + self.opts.ssh.op_timeout;
        tokio::spawn(async move {
            if tokio::time::timeout(bound, link.close()).await.is_err() {
                tracing::debug!("link close timed out");
            }
        });
    }

    /// The cached remote home of `endpoint_id` for login `user`, if any.
    pub fn cached_home(&self, endpoint_id: &str, user: &str) -> Option<String> {
        self.lock_homes()
            .get(&(endpoint_id.to_owned(), user.to_owned()))
            .cloned()
    }

    async fn dial_inner(&self, machine: &Machine, local: &LocalInfo) -> Result<PeerLink> {
        let peer = ssh::peer_for_machine(&self.paths, &self.ray, machine).await?;
        let label = peer.label();
        let session = ssh::connect_with(&self.paths, &peer, self.opts.ssh.clone()).await?;
        let key = (peer.endpoint_id.clone(), session.user().to_owned());
        let cached = self.lock_homes().get(&key).cloned();
        let home = match cached {
            Some(h) => h,
            None => {
                let h = self.remote_home(&session).await?;
                let mut homes = self.lock_homes();
                if homes.len() >= MAX_CACHED_HOMES {
                    homes.clear();
                }
                homes.insert(key.clone(), h.clone());
                h
            }
        };
        let path = link_socket_under(&home);
        let channel = match session.open_direct_streamlocal(&path).await {
            Ok(c) => c,
            Err(e) => {
                // The home may have moved (or the login user changed): ask again next time.
                self.lock_homes().remove(&key);
                return Err(match e {
                    NestError::Timeout { .. } => e,
                    other => NestError::Protocol(format!(
                        "no Nestwork engine answers on {label:?} (is `nestwork daemon` \
                         running there, as the login user?): {other}"
                    )),
                });
            }
        };
        let target = DialTarget {
            endpoint_id: machine.endpoint_id.clone(),
            name: label.clone(),
        };
        let client = LinkClient::connect(
            channel.into_stream(),
            &self.identity,
            local,
            &target,
            &self.approvals,
            &self.opts.link,
        )
        .await?;
        Ok(PeerLink {
            client,
            label,
            _ssh: session,
        })
    }

    async fn remote_home(&self, session: &SshSession) -> Result<String> {
        let sftp = Sftp::start_with(session, self.opts.files).await?;
        let home = sftp.home().await?;
        drop(sftp);
        validate_home(&home, &session.peer().label())?;
        Ok(home)
    }

    fn lock_homes(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), String>> {
        self.homes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `<home>/.nestwork/run/link.sock`, without a doubled `/`.
fn link_socket_under(home: &str) -> String {
    format!("{}/{REMOTE_LINK_SOCKET}", home.trim_end_matches('/'))
}

/// The home comes from the peer: absolute, bounded, no control characters.
fn validate_home(home: &str, label: &str) -> Result<()> {
    if !home.starts_with('/') || home.len() > MAX_HOME_LEN || home.chars().any(char::is_control) {
        return Err(NestError::Protocol(format!(
            "{label:?} reported an unusable home folder ({} bytes)",
            home.len()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_path_under_home() {
        assert_eq!(
            link_socket_under("/home/alice"),
            "/home/alice/.nestwork/run/link.sock"
        );
        assert_eq!(
            link_socket_under("/home/alice/"),
            "/home/alice/.nestwork/run/link.sock"
        );
        assert_eq!(link_socket_under("/"), "/.nestwork/run/link.sock");
    }

    #[test]
    fn home_must_be_absolute_and_clean() {
        assert!(validate_home("/Users/a b", "x").is_ok());
        for bad in [
            "",
            "relative",
            "/a\nb",
            "/a\u{1b}[2J",
            &format!("/{}", "x".repeat(2000)),
        ] {
            let err = validate_home(bad, "x").unwrap_err().to_string();
            assert!(!err.contains('\u{1b}') && !err.contains('\n'), "{err:?}");
        }
    }
}
