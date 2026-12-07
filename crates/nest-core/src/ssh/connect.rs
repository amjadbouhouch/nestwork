//! `connect(peer, user)` → session: timeouts, keepalive, error mapping. Slice S3.
//!
//! Deadlines (AGENTS.md: nothing waits on the network without one):
//! - the whole connect (TCP, handshake, host key, auth): `connect_timeout` (10 s);
//! - every channel open and every channel request we wait an answer for:
//!   `op_timeout` (15 s);
//! - [`SshSession::exec`]: a caller-given deadline for the whole command.
//!
//! Data on a channel handed back to the caller ([`SshSession::open_session`],
//! [`SshSession::start_exec`], [`SshSession::start_shell`], the direct
//! channels, [`SshSession::open_subsystem`]) is the caller's to read; the
//! caller owns those read deadlines (an interactive shell may idle for hours).

use std::borrow::Cow;
use std::future::Future;
use std::net::{SocketAddr, SocketAddrV6};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, Handle, Msg};
use russh::keys::PublicKeyOrCertificate;
use russh::{Channel, ChannelMsg, ChannelStream, Preferred, Sig};
use tokio::net::TcpStream;

use super::hostkeys::{KnownPeers, Trust};
use super::{SshConfig, SshPeer, local_username, login_user, sanitize_label};
use crate::config::Paths;
use crate::error::{NestError, Result};

/// Whole connect (TCP + SSH handshake + host key check + auth) must finish in this.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Each channel open / channel request on an open session must be answered in this.
pub const DEFAULT_OP_TIMEOUT: Duration = Duration::from_secs(15);
/// Keepalive when the server is silent; 3 unanswered → session closed.
pub const DEFAULT_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
/// Unanswered keepalives before the session is dropped.
pub const KEEPALIVE_MAX: usize = 3;

/// Hint appended to "offline" and "timed out" connect errors.
const SSH_ON_HINT: &str = "if the machine is up, turn mesh SSH on there with `ray ssh on`; \
     if its mesh SSH port differs from this one, set it for that machine under \
     [ssh.ports] in config.toml";

/// Knobs for [`connect_with`]. `Default` = the production values.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// Login user. `None` → per-peer override in `config.toml`, else local user name.
    pub user: Option<String>,
    pub connect_timeout: Duration,
    /// Deadline for each channel open and channel request on the session.
    pub op_timeout: Duration,
    pub keepalive_interval: Duration,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            user: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            op_timeout: DEFAULT_OP_TIMEOUT,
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
            "Rayfish reports no mesh IPv6 address for {:?}; cannot connect over mesh SSH",
            peer.error_label()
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

    // Shared with the handler so a failure after a first-use pin can still say so.
    let verdict = Arc::new(Mutex::new(None));
    let attempt = handshake(paths, peer, addr, &user, &opts, verdict.clone());
    let result = match tokio::time::timeout(opts.connect_timeout, attempt).await {
        Ok(result) => result,
        Err(_) => Err(NestError::Timeout {
            op: String::new(),
            after: opts.connect_timeout,
        }),
    };
    let pinned_now = verdict
        .lock()
        .ok()
        .and_then(|v| v.clone())
        .filter(Trust::is_new);
    result.map_err(|e| connect_error(e, peer, pinned_now.as_ref()))
}

/// Add the fix hint (and a first-use pin, so the "new host key" notice is
/// never lost) to an error from the connect phase. Only the endpoint id,
/// port, login user and fingerprints go inside backticks; the peer's name is
/// a label outside them.
fn connect_error(e: NestError, peer: &SshPeer, pinned_now: Option<&Trust>) -> NestError {
    let label = peer.error_label();
    let note = pinned_now
        .map(|t| {
            format!(
                "; new host key {} was pinned on this attempt",
                t.fingerprint()
            )
        })
        .unwrap_or_default();
    match e {
        NestError::PeerOffline { .. } => NestError::PeerOffline {
            peer: format!(
                "{label:?} (mesh SSH port {}; {SSH_ON_HINT}{note})",
                peer.ssh_port
            ),
        },
        NestError::Timeout { after, .. } => NestError::Timeout {
            op: format!("SSH connect to {label:?} ({SSH_ON_HINT}{note})"),
            after,
        },
        NestError::NotAuthorized { peer, user, hint } => NestError::NotAuthorized {
            peer,
            user,
            hint: match pinned_now {
                Some(t) => format!(
                    "{hint} New host key {} was pinned on this attempt.",
                    t.fingerprint()
                ),
                None => hint,
            },
        },
        NestError::Protocol(m) if !note.is_empty() => NestError::Protocol(format!("{m}{note}")),
        other => other,
    }
}

/// Hint for a refused login (plan §1.3: the peer must allow us in Rayfish).
/// `user` passed [`super::validate_user`] (no shell metacharacters).
fn not_authorized_hint(user: &str) -> String {
    format!(
        "On that machine, allow this one: `ray ssh allow <network> <this machine> --user {user}`"
    )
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
    verdict: Arc<Mutex<Option<Trust>>>,
) -> Result<SshSession> {
    let tcp = TcpStream::connect(addr)
        .await
        .map_err(|e| map_io(peer, e, opts.connect_timeout))?;
    let _ = tcp.set_nodelay(true);

    let handler = ClientHandler {
        store: KnownPeers::new(paths),
        endpoint_id: peer.endpoint_id.clone(),
        name: peer.name.clone(),
        trust: verdict.clone(),
    };
    let config = Arc::new(client_config(opts));
    let mut handle = client::connect_stream(config, tcp, handler)
        .await
        .map_err(|e| e.into_nest(peer, opts.connect_timeout))?;

    // `check_server_key` ran during the handshake; without a verdict there is no session.
    let trust = verdict
        .lock()
        .map_err(|_| NestError::Protocol("host key check state poisoned".into()))?
        .clone()
        .ok_or_else(|| {
            NestError::Protocol(format!(
                "{:?} skipped the host key check",
                peer.error_label()
            ))
        })?;

    let auth = handle
        .authenticate_none(user)
        .await
        .map_err(|e| ClientError::Ssh(e).into_nest(peer, opts.connect_timeout))?;
    if !auth.success() {
        let _ = handle
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await;
        return Err(NestError::NotAuthorized {
            peer: peer.error_label(),
            user: user.to_owned(),
            hint: not_authorized_hint(user),
        });
    }
    tracing::debug!(endpoint_id = %peer.endpoint_id, new_key = trust.is_new(), "mesh SSH session open");
    Ok(SshSession {
        handle,
        peer: peer.clone(),
        user: user.to_owned(),
        trust,
        op_timeout: opts.op_timeout,
    })
}

/// PTY wanted by [`SshSession::start_shell`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtySpec {
    /// `TERM` value, e.g. `xterm-256color`.
    pub term: String,
    pub cols: u32,
    pub rows: u32,
}

/// An authenticated mesh SSH session. Open channels on it; it is closed when dropped.
pub struct SshSession {
    handle: Handle<ClientHandler>,
    peer: SshPeer,
    user: String,
    trust: Trust,
    op_timeout: Duration,
}

impl std::fmt::Debug for SshSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshSession")
            .field("peer", &self.peer)
            .field("user", &self.user)
            .field("trust", &self.trust)
            .field("op_timeout", &self.op_timeout)
            .finish_non_exhaustive()
    }
}

/// Collected result of [`SshSession::exec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Remote exit status; `None` if the command ended by a signal or the server sent none.
    pub exit_status: Option<u32>,
    /// Signal that ended the command (`"KILL"`, `"TERM"`, …), from `exit-signal`.
    pub exit_signal: Option<String>,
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

    /// `Some("new host key SHA256:… for \"desk\" (pinned)")` on first use: show it.
    pub fn new_host_key_notice(&self) -> Option<String> {
        self.trust.is_new().then(|| {
            format!(
                "new host key {} for {:?} ({}) (pinned)",
                self.trust.fingerprint(),
                self.peer.label(),
                self.peer.endpoint_id
            )
        })
    }

    /// Deadline used for each channel open / request on this session.
    pub fn op_timeout(&self) -> Duration {
        self.op_timeout
    }

    /// True once the connection is gone (peer dropped, keepalive failed, closed).
    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    /// A new `session` channel. Prefer [`Self::start_exec`] / [`Self::start_shell`],
    /// which also wait (with a deadline) for the server to accept the request.
    pub async fn open_session(&self) -> Result<Channel<Msg>> {
        self.bounded("opening a session channel", async {
            self.handle
                .channel_open_session()
                .await
                .map_err(|e| self.channel_error("session", e))
        })
        .await
    }

    /// Session channel running `command` (no PTY); returns once the server
    /// accepted the exec request. Read output and exit status from the channel.
    pub async fn start_exec(&self, command: &str) -> Result<Channel<Msg>> {
        let mut channel = self.open_session().await?;
        self.bounded("starting a command", async {
            channel
                .exec(true, command)
                .await
                .map_err(|e| self.channel_error("exec", e))?;
            wait_success(&mut channel, &self.peer, "exec").await
        })
        .await?;
        Ok(channel)
    }

    /// Session channel running the login shell, with a PTY if `pty` is set;
    /// returns once the server accepted the PTY and shell requests.
    pub async fn start_shell(&self, pty: Option<&PtySpec>) -> Result<Channel<Msg>> {
        let mut channel = self.open_session().await?;
        self.bounded("starting a shell", async {
            if let Some(p) = pty {
                channel
                    .request_pty(true, &p.term, p.cols, p.rows, 0, 0, &[])
                    .await
                    .map_err(|e| self.channel_error("pty", e))?;
                wait_success(&mut channel, &self.peer, "pty-req").await?;
            }
            channel
                .request_shell(true)
                .await
                .map_err(|e| self.channel_error("shell", e))?;
            wait_success(&mut channel, &self.peer, "shell").await
        })
        .await?;
        Ok(channel)
    }

    /// A channel running `subsystem` (e.g. `"sftp"`), as a byte stream.
    pub async fn open_subsystem(&self, subsystem: &str) -> Result<ChannelStream<Msg>> {
        let mut channel = self.open_session().await?;
        self.bounded("starting a subsystem", async {
            channel
                .request_subsystem(true, subsystem)
                .await
                .map_err(|e| self.channel_error("subsystem", e))?;
            wait_success(&mut channel, &self.peer, subsystem).await
        })
        .await?;
        Ok(channel.into_stream())
    }

    /// `direct-tcpip` channel to `host:port` as seen from the peer (`ssh -L`).
    pub async fn open_direct_tcpip(&self, host: &str, port: u16) -> Result<Channel<Msg>> {
        self.bounded("opening a direct-tcpip channel", async {
            self.handle
                .channel_open_direct_tcpip(host, u32::from(port), "::1", 0)
                .await
                .map_err(|e| self.channel_error("direct-tcpip", e))
        })
        .await
    }

    /// `direct-streamlocal` channel to a Unix socket on the peer, opened as the login user.
    pub async fn open_direct_streamlocal(&self, socket_path: &str) -> Result<Channel<Msg>> {
        self.bounded("opening a direct-streamlocal channel", async {
            self.handle
                .channel_open_direct_streamlocal(socket_path)
                .await
                .map_err(|e| self.channel_error("direct-streamlocal", e))
        })
        .await
    }

    /// Run `command` without a PTY and collect its output (at most
    /// `max_output` bytes of stdout + stderr). The whole run must end within
    /// `deadline`, else `Timeout`. Building block for tests and small engine
    /// calls; the interactive UX lives in `term` (S7).
    pub async fn exec(
        &self,
        command: &str,
        max_output: usize,
        deadline: Duration,
    ) -> Result<ExecOutput> {
        let run = async {
            let mut channel = self.start_exec(command).await?;
            let mut out = ExecOutput {
                stdout: Vec::new(),
                stderr: Vec::new(),
                exit_status: None,
                exit_signal: None,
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
                    ChannelMsg::ExitSignal { signal_name, .. } => {
                        out.exit_signal = Some(signal_name_of(&signal_name));
                    }
                    _ => {}
                }
            }
            Ok(out)
        };
        match tokio::time::timeout(deadline, run).await {
            Ok(r) => r,
            Err(_) => Err(NestError::Timeout {
                op: format!("command on {:?}", self.peer.error_label()),
                after: deadline,
            }),
        }
    }

    /// Close the session politely (bounded by the op timeout).
    pub async fn close(self) -> Result<()> {
        self.bounded("closing the session", async {
            self.handle
                .disconnect(russh::Disconnect::ByApplication, "", "en")
                .await
                .map_err(|e| ClientError::Ssh(e).into_nest(&self.peer, self.op_timeout))
        })
        .await
    }

    /// The underlying russh handle. Crate-only: every public path goes
    /// through the deadlines and error mapping above, and a crate caller
    /// bounds what it awaits on it (`term` sends its close ping inside the
    /// op timeout).
    pub(crate) fn handle(&self) -> &Handle<ClientHandler> {
        &self.handle
    }

    async fn bounded<T>(&self, op: &str, fut: impl Future<Output = Result<T>>) -> Result<T> {
        match tokio::time::timeout(self.op_timeout, fut).await {
            Ok(r) => r,
            Err(_) => Err(NestError::Timeout {
                op: format!("{op} on {:?}", self.peer.error_label()),
                after: self.op_timeout,
            }),
        }
    }

    fn channel_error(&self, kind: &str, e: russh::Error) -> NestError {
        match e {
            russh::Error::ChannelOpenFailure(reason) => NestError::Protocol(format!(
                "{:?} refused the {kind} channel: {reason:?}",
                self.peer.error_label()
            )),
            other => ClientError::Ssh(other).into_nest(&self.peer, self.op_timeout),
        }
    }
}

/// RFC 4254 signal name (without `SIG`). Custom names come from the peer: sanitized.
pub(crate) fn signal_name_of(sig: &Sig) -> String {
    let name = match sig {
        Sig::ABRT => "ABRT",
        Sig::ALRM => "ALRM",
        Sig::FPE => "FPE",
        Sig::HUP => "HUP",
        Sig::ILL => "ILL",
        Sig::INT => "INT",
        Sig::KILL => "KILL",
        Sig::PIPE => "PIPE",
        Sig::QUIT => "QUIT",
        Sig::SEGV => "SEGV",
        Sig::TERM => "TERM",
        Sig::USR1 => "USR1",
        Sig::Custom(c) => {
            return c
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '@' || *ch == '.')
                .take(32)
                .collect();
        }
    };
    name.to_owned()
}

/// Append at most `room` bytes of `data`; true if some were dropped.
fn push_capped(buf: &mut Vec<u8>, data: &[u8], room: usize) -> bool {
    let take = data.len().min(room);
    buf.extend_from_slice(&data[..take]);
    take < data.len()
}

/// Wait for the answer to a `want_reply` request. Caller bounds it.
async fn wait_success(channel: &mut Channel<Msg>, peer: &SshPeer, what: &str) -> Result<()> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Failure) | None => {
                return Err(NestError::Protocol(format!(
                    "{:?} refused the {what:?} request",
                    peer.error_label()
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
    fn into_nest(self, peer: &SshPeer, timeout: Duration) -> NestError {
        match self {
            ClientError::Trust(e) => e,
            ClientError::Ssh(russh::Error::IO(e)) => map_io(peer, e, timeout),
            ClientError::Ssh(
                russh::Error::Disconnect
                | russh::Error::HUP
                | russh::Error::KeepaliveTimeout
                | russh::Error::SendError
                | russh::Error::ConnectionTimeout,
            ) => NestError::PeerOffline {
                peer: peer.error_label(),
            },
            ClientError::Ssh(e) => {
                NestError::Protocol(format!("SSH with {:?} failed: {e}", peer.error_label()))
            }
        }
    }
}

/// Map a socket error; `timeout` is the deadline that was in force.
fn map_io(peer: &SshPeer, e: std::io::Error, timeout: Duration) -> NestError {
    use std::io::ErrorKind::*;
    match e.kind() {
        ConnectionRefused | ConnectionReset | ConnectionAborted | HostUnreachable
        | NetworkUnreachable | NotConnected | UnexpectedEof | BrokenPipe | AddrNotAvailable => {
            NestError::PeerOffline {
                peer: peer.error_label(),
            }
        }
        TimedOut => NestError::Timeout {
            op: format!("SSH to {:?}", peer.error_label()),
            after: timeout,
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

    /// russh 0.66.1 calls this on the **initial** key exchange only; a later
    /// rekey is not shown to the handler (`kex_done` gets no host key). The
    /// verdict of the first exchange is the one that counts. A rekey runs
    /// inside the already verified, encrypted session, so only the peer we
    /// verified can start one; a network attacker cannot.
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
        let (id, name) = (self.endpoint_id.clone(), sanitize_label(&self.name));
        let verdict = tokio::task::spawn_blocking(move || store.check_or_pin(&id, &name, &key))
            .await
            .map_err(|e| ClientError::Trust(NestError::Io(std::io::Error::other(e))))?
            .map_err(ClientError::Trust)?;
        if let Ok(mut slot) = self.trust.lock() {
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
        assert_eq!(o.op_timeout, Duration::from_secs(15));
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
        let e = map_io(
            &p,
            std::io::ErrorKind::ConnectionRefused.into(),
            DEFAULT_CONNECT_TIMEOUT,
        );
        assert!(matches!(e, NestError::PeerOffline { peer } if peer == "desk (id)"));
    }

    #[test]
    fn io_timeout_reports_the_deadline_in_force() {
        let p = SshPeer::new("id", None, "desk");
        let used = Duration::from_millis(1234);
        let e = map_io(&p, std::io::ErrorKind::TimedOut.into(), used);
        assert!(matches!(e, NestError::Timeout { after, .. } if after == used));
    }

    #[test]
    fn not_authorized_hint_names_ray_ssh_allow_and_the_user() {
        let h = not_authorized_hint("alice");
        assert!(h.contains("`ray ssh allow <network> <this machine> --user alice`"));
        assert!(!h.contains("ray ssh on"));
    }

    #[test]
    fn custom_signal_names_are_sanitized() {
        assert_eq!(signal_name_of(&Sig::KILL), "KILL");
        assert_eq!(signal_name_of(&Sig::Custom("X\x1b[2J; rm".into())), "X2Jrm");
    }
}
