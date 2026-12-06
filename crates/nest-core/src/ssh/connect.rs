//! `connect(peer, user)` → session: timeouts, keepalive, error mapping. Slice S3.

use std::borrow::Cow;
use std::net::{SocketAddr, SocketAddrV6};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, Handle, Msg};
use russh::keys::PublicKeyOrCertificate;
use russh::{Channel, ChannelMsg, ChannelStream, Preferred};
use tokio::net::TcpStream;

use super::hostkeys::{KnownPeers, Trust};
use super::{SshConfig, SshPeer, local_username, login_user};
use crate::config::Paths;
use crate::error::{NestError, Result};

/// Whole connect (TCP + SSH handshake + host key check + auth) must finish in this.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Keepalive when the server is silent; 3 unanswered → session closed.
pub const DEFAULT_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
/// Unanswered keepalives before the session is dropped.
pub const KEEPALIVE_MAX: usize = 3;

/// Hint for a refused login (plan §1.3: the peer must allow us in Rayfish).
const NOT_AUTHORIZED_HINT: &str = "On that machine, allow this one: \
    `ray ssh allow <network> <this machine> --user <user>` (and `ray ssh on`)";

/// Knobs for [`connect_with`]. `Default` = the production values.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// Login user. `None` → per-peer override in `config.toml`, else local user name.
    pub user: Option<String>,
    pub connect_timeout: Duration,
    pub keepalive_interval: Duration,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            user: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            keepalive_interval: DEFAULT_KEEPALIVE_INTERVAL,
        }
    }
}

/// Connect to `peer` as `user` (or the default login user) with production settings.
pub async fn connect(paths: &Paths, peer: &SshPeer, user: Option<&str>) -> Result<SshSession> {
    connect_with(
        paths,
        peer,
        ConnectOptions {
            user: user.map(str::to_owned),
            ..ConnectOptions::default()
        },
    )
    .await
}

/// [`connect`] with explicit options.
///
/// Order: resolve user and address (no network) → TCP connect → SSH
/// handshake, where the host key is checked against `known_peers.toml`
/// before any authentication → `none` auth. A mismatch aborts the handshake:
/// no auth request is sent and no session exists.
pub async fn connect_with(
    paths: &Paths,
    peer: &SshPeer,
    opts: ConnectOptions,
) -> Result<SshSession> {
    super::hostkeys::validate_endpoint_id(&peer.endpoint_id)?;
    let Some(ipv6) = peer.ipv6 else {
        return Err(NestError::Protocol(format!(
            "Rayfish reports no mesh IPv6 address for {}; cannot connect over mesh SSH",
            peer.label()
        )));
    };
    let user = match &opts.user {
        Some(u) => login_user(Some(u), &SshConfig::default(), peer, None)?,
        None => {
            let cfg = {
                let paths = paths.clone();
                tokio::task::spawn_blocking(move || SshConfig::load(&paths))
                    .await
                    .map_err(|e| NestError::Io(std::io::Error::other(e)))??
            };
            login_user(None, &cfg, peer, local_username())?
        }
    };
    let addr = SocketAddr::V6(SocketAddrV6::new(ipv6, peer.ssh_port, 0, 0));

    let attempt = handshake(paths, peer, addr, &user, &opts);
    match tokio::time::timeout(opts.connect_timeout, attempt).await {
        Ok(result) => result,
        Err(_) => Err(NestError::Timeout {
            op: format!("SSH connect to {}", peer.label()),
            after: opts.connect_timeout,
        }),
    }
}

/// russh client config: compression off, keepalive on, no inactivity cut.
pub(crate) fn client_config(opts: &ConnectOptions) -> client::Config {
    client::Config {
        preferred: Preferred {
            // Rayfish disables compression (russh zlib bugs); never offer it.
            compression: Cow::Borrowed(&[russh::compression::NONE]),
            ..Preferred::default()
        },
        keepalive_interval: Some(opts.keepalive_interval),
        keepalive_max: KEEPALIVE_MAX,
        inactivity_timeout: None,
        nodelay: true,
        ..client::Config::default()
    }
}

async fn handshake(
    paths: &Paths,
    peer: &SshPeer,
    addr: SocketAddr,
    user: &str,
    opts: &ConnectOptions,
) -> Result<SshSession> {
    let tcp = TcpStream::connect(addr)
        .await
        .map_err(|e| map_io(peer, e))?;
    let _ = tcp.set_nodelay(true);

    let trust = Arc::new(Mutex::new(None));
    let handler = ClientHandler {
        store: KnownPeers::new(paths),
        endpoint_id: peer.endpoint_id.clone(),
        name: peer.name.clone(),
        trust: trust.clone(),
    };
    let config = Arc::new(client_config(opts));
    let mut handle = client::connect_stream(config, tcp, handler)
        .await
        .map_err(|e| e.into_nest(peer))?;

    // `check_server_key` ran during the handshake; without a verdict there is no session.
    let trust = trust
        .lock()
        .map_err(|_| NestError::Protocol("host key check state poisoned".into()))?
        .clone()
        .ok_or_else(|| {
            NestError::Protocol(format!("{} skipped the host key check", peer.label()))
        })?;

    let auth = handle
        .authenticate_none(user)
        .await
        .map_err(|e| ClientError::Ssh(e).into_nest(peer))?;
    if !auth.success() {
        let _ = handle
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await;
        return Err(NestError::NotAuthorized {
            peer: peer.label().to_owned(),
            user: user.to_owned(),
            hint: NOT_AUTHORIZED_HINT.to_owned(),
        });
    }
    tracing::debug!(endpoint_id = %peer.endpoint_id, new_key = trust.is_new(), "mesh SSH session open");
    Ok(SshSession {
        handle,
        peer: peer.clone(),
        user: user.to_owned(),
        trust,
    })
}

/// An authenticated mesh SSH session. Open channels on it; it is closed when dropped.
pub struct SshSession {
    handle: Handle<ClientHandler>,
    peer: SshPeer,
    user: String,
    trust: Trust,
}

impl std::fmt::Debug for SshSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshSession")
            .field("peer", &self.peer)
            .field("user", &self.user)
            .field("trust", &self.trust)
            .finish_non_exhaustive()
    }
}

/// Collected result of [`SshSession::exec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Remote exit status; `None` if the server sent none (e.g. killed by a signal).
    pub exit_status: Option<u32>,
    /// True if output passed `max_output` bytes and the rest was dropped.
    pub truncated: bool,
}

impl SshSession {
    pub fn peer(&self) -> &SshPeer {
        &self.peer
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    /// Host key verdict of this connection (`New` = pinned now, first use).
    pub fn trust(&self) -> &Trust {
        &self.trust
    }

    /// `SHA256:…` fingerprint of the peer's host key.
    pub fn host_key_fingerprint(&self) -> &str {
        self.trust.fingerprint()
    }

    /// `Some("new host key SHA256:…")` on first use: show it to the user.
    pub fn new_host_key_notice(&self) -> Option<String> {
        self.trust.is_new().then(|| {
            format!(
                "new host key {} for {} (pinned)",
                self.trust.fingerprint(),
                self.peer.label()
            )
        })
    }

    /// True once the connection is gone (peer dropped, keepalive failed, closed).
    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    /// A new `session` channel (for exec, shell with PTY, subsystems).
    pub async fn open_session(&self) -> Result<Channel<Msg>> {
        self.handle
            .channel_open_session()
            .await
            .map_err(|e| self.channel_error("session", e))
    }

    /// A channel running `subsystem` (e.g. `"sftp"`), as a byte stream.
    pub async fn open_subsystem(&self, subsystem: &str) -> Result<ChannelStream<Msg>> {
        let mut channel = self.open_session().await?;
        channel
            .request_subsystem(true, subsystem)
            .await
            .map_err(|e| self.channel_error("subsystem", e))?;
        wait_success(&mut channel, &self.peer, subsystem).await?;
        Ok(channel.into_stream())
    }

    /// `direct-tcpip` channel to `host:port` as seen from the peer (`ssh -L`).
    pub async fn open_direct_tcpip(&self, host: &str, port: u16) -> Result<Channel<Msg>> {
        self.handle
            .channel_open_direct_tcpip(host, u32::from(port), "::1", 0)
            .await
            .map_err(|e| self.channel_error("direct-tcpip", e))
    }

    /// `direct-streamlocal` channel to a Unix socket on the peer, opened as the login user.
    pub async fn open_direct_streamlocal(&self, socket_path: &str) -> Result<Channel<Msg>> {
        self.handle
            .channel_open_direct_streamlocal(socket_path)
            .await
            .map_err(|e| self.channel_error("direct-streamlocal", e))
    }

    /// Run `command` without a PTY and collect its output (at most
    /// `max_output` bytes of stdout + stderr). Building block for tests and
    /// small engine calls; the interactive UX lives in `term` (S7).
    pub async fn exec(&self, command: &str, max_output: usize) -> Result<ExecOutput> {
        let mut channel = self.open_session().await?;
        channel
            .exec(true, command)
            .await
            .map_err(|e| self.channel_error("exec", e))?;
        let mut out = ExecOutput {
            stdout: Vec::new(),
            stderr: Vec::new(),
            exit_status: None,
            truncated: false,
        };
        while let Some(msg) = channel.wait().await {
            let used = (out.stdout.len() + out.stderr.len()).min(max_output);
            match msg {
                ChannelMsg::Data { data } => {
                    out.truncated |= push_capped(&mut out.stdout, &data, max_output - used);
                }
                ChannelMsg::ExtendedData { data, ext: 1 } => {
                    out.truncated |= push_capped(&mut out.stderr, &data, max_output - used);
                }
                ChannelMsg::ExitStatus { exit_status } => out.exit_status = Some(exit_status),
                ChannelMsg::Failure => {
                    return Err(NestError::Protocol(format!(
                        "{} refused to run the command",
                        self.peer.label()
                    )));
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// Close the session politely.
    pub async fn close(self) -> Result<()> {
        self.handle
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await
            .map_err(|e| ClientError::Ssh(e).into_nest(&self.peer))
    }

    /// The underlying russh handle, for channel kinds not wrapped above.
    pub fn handle(&self) -> &Handle<ClientHandler> {
        &self.handle
    }

    fn channel_error(&self, kind: &str, e: russh::Error) -> NestError {
        match e {
            russh::Error::ChannelOpenFailure(reason) => NestError::Protocol(format!(
                "{} refused the {kind} channel: {reason:?}",
                self.peer.label()
            )),
            other => ClientError::Ssh(other).into_nest(&self.peer),
        }
    }
}

/// Append at most `room` bytes of `data`; true if some were dropped.
fn push_capped(buf: &mut Vec<u8>, data: &[u8], room: usize) -> bool {
    let take = data.len().min(room);
    buf.extend_from_slice(&data[..take]);
    take < data.len()
}

async fn wait_success(channel: &mut Channel<Msg>, peer: &SshPeer, what: &str) -> Result<()> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Failure) | None => {
                return Err(NestError::Protocol(format!(
                    "{} refused the {what:?} request",
                    peer.label()
                )));
            }
            Some(_) => {}
        }
    }
}

/// Error type of the russh handler: SSH errors plus our trust verdicts.
#[derive(Debug)]
pub enum ClientError {
    Ssh(russh::Error),
    Trust(NestError),
}

impl From<russh::Error> for ClientError {
    fn from(e: russh::Error) -> Self {
        ClientError::Ssh(e)
    }
}

impl ClientError {
    fn into_nest(self, peer: &SshPeer) -> NestError {
        match self {
            ClientError::Trust(e) => e,
            ClientError::Ssh(russh::Error::IO(e)) => map_io(peer, e),
            ClientError::Ssh(
                russh::Error::Disconnect
                | russh::Error::HUP
                | russh::Error::KeepaliveTimeout
                | russh::Error::SendError
                | russh::Error::ConnectionTimeout,
            ) => NestError::PeerOffline {
                peer: peer.label().to_owned(),
            },
            ClientError::Ssh(e) => {
                NestError::Protocol(format!("SSH with {} failed: {e}", peer.label()))
            }
        }
    }
}

fn map_io(peer: &SshPeer, e: std::io::Error) -> NestError {
    use std::io::ErrorKind::*;
    match e.kind() {
        ConnectionRefused | ConnectionReset | ConnectionAborted | HostUnreachable
        | NetworkUnreachable | NotConnected | UnexpectedEof | BrokenPipe | AddrNotAvailable => {
            NestError::PeerOffline {
                peer: peer.label().to_owned(),
            }
        }
        TimedOut => NestError::Timeout {
            op: format!("SSH connect to {}", peer.label()),
            after: DEFAULT_CONNECT_TIMEOUT,
        },
        _ => NestError::Io(e),
    }
}

/// russh client handler: checks the host key against `known_peers.toml`.
pub struct ClientHandler {
    store: KnownPeers,
    endpoint_id: String,
    name: String,
    trust: Arc<Mutex<Option<Trust>>>,
}

impl client::Handler for ClientHandler {
    type Error = ClientError;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let key = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(_) => {
                return Err(ClientError::Trust(NestError::Protocol(
                    "the peer offered a host certificate; Nestwork pins plain host keys only"
                        .into(),
                )));
            }
        };
        let store = self.store.clone();
        let (id, name) = (self.endpoint_id.clone(), self.name.clone());
        let verdict = tokio::task::spawn_blocking(move || store.check_or_pin(&id, &name, &key))
            .await
            .map_err(|e| ClientError::Trust(NestError::Io(std::io::Error::other(e))))?
            .map_err(ClientError::Trust)?;
        if let Ok(mut slot) = self.trust.lock() {
            // A rekey checks again; keep the first verdict (New stays New).
            slot.get_or_insert(verdict);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_defaults() {
        let o = ConnectOptions::default();
        assert_eq!(o.connect_timeout, Duration::from_secs(10));
        assert_eq!(o.keepalive_interval, Duration::from_secs(15));
        assert_eq!(o.user, None);
        assert_eq!(DEFAULT_CONNECT_TIMEOUT, Duration::from_secs(10));
    }

    #[test]
    fn client_config_has_compression_off_and_keepalive_on() {
        let c = client_config(&ConnectOptions::default());
        assert_eq!(
            c.preferred.compression.as_ref(),
            &[russh::compression::NONE]
        );
        assert_eq!(c.keepalive_interval, Some(Duration::from_secs(15)));
        assert_eq!(c.keepalive_max, 3);
        assert_eq!(c.inactivity_timeout, None);
    }

    #[test]
    fn refused_maps_to_peer_offline() {
        let p = SshPeer::new("id", None, "desk");
        let e = map_io(&p, std::io::ErrorKind::ConnectionRefused.into());
        assert!(matches!(e, NestError::PeerOffline { peer } if peer == "desk"));
    }

    #[test]
    fn hint_names_ray_ssh_allow() {
        assert!(NOT_AUTHORIZED_HINT.contains("ray ssh allow"));
    }
}
