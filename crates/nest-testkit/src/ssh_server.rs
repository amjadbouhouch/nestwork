//! Local russh test server on `[::1]:0`: `none` auth with allowed users, exec, PTY shell,
//! `sftp` subsystem, `direct-tcpip`, `direct-streamlocal`. Slice S3.
//!
//! Stands in for Rayfish's embedded mesh SSH server in tests (S3, S4, S7, S8,
//! S9, S10). It runs everything as the current user; nothing needs root.
//!
//! ```no_run
//! # async fn demo() -> std::io::Result<()> {
//! use nest_testkit::ssh_server::TestSshServer;
//! let server = TestSshServer::builder()
//!     .allow_user("alice")          // or .allow_any_user()
//!     .host_key_seed([7; 32])       // fixed key; default is random
//!     .home_dir("/tmp/some/dir")    // cwd + HOME of exec/shell/sftp children
//!     .start()
//!     .await?;
//! let _addr = server.addr();        // [::1]:<port>
//! let _fp = server.host_key_fingerprint();
//! let _seen = server.recorded();    // auths, PTY requests, window changes, …
//! server.stop();                    // or drop
//! # Ok(()) }
//! ```
//!
//! Handlers:
//! - `exec`: `/bin/sh -c <command>`; stdin/stdout/stderr piped; exit status sent.
//! - `shell` without PTY: `/bin/sh` with pipes.
//! - `shell` with PTY: an echo-PTY stub (no real pty): echoes typed bytes,
//!   runs each line with `/bin/sh -c` and prints its output with CRLF,
//!   `exit [n]` or Ctrl-D on an empty line ends with status n. `window_change`
//!   requests are recorded.
//! - `sftp` subsystem: pipes to the system `sftp-server` ([`sftp_server_path`]).
//! - `direct-tcpip`: connects to host:port from this machine.
//! - `direct-streamlocal`: connects to the Unix socket path.

use std::collections::HashMap;
use std::net::{Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{HashAlg, PrivateKey, PublicKey};
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, ChannelMsg, ChannelOpenFailure, MethodKind, MethodSet};
use tokio::io::{AsyncRead, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::task::AbortHandle;

/// Known locations of OpenSSH's `sftp-server` (macOS, Debian/Ubuntu, Fedora/Arch).
pub const SFTP_SERVER_PATHS: &[&str] = &[
    "/usr/libexec/sftp-server",
    "/usr/lib/openssh/sftp-server",
    "/usr/libexec/openssh/sftp-server",
    "/usr/lib/ssh/sftp-server",
];

/// The system `sftp-server`, if installed. Tests that need it skip when `None`:
/// `let Some(_) = sftp_server_path() else { eprintln!("skip: no sftp-server"); return };`
pub fn sftp_server_path() -> Option<PathBuf> {
    SFTP_SERVER_PATHS
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

/// Deterministic Ed25519 host key from a 32-byte seed.
pub fn host_key_from_seed(seed: [u8; 32]) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&seed))
}

/// Fresh random Ed25519 host key.
pub fn random_host_key() -> PrivateKey {
    host_key_from_seed(rand::random())
}

/// `SHA256:…` fingerprint, same format as `nest_core::ssh::hostkeys::fingerprint`.
pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// One `none` auth attempt seen by the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthAttempt {
    pub user: String,
    pub accepted: bool,
}

/// A `pty-req` seen by the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyRequest {
    pub term: String,
    pub cols: u32,
    pub rows: u32,
}

/// A `window-change` seen by the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowChange {
    pub cols: u32,
    pub rows: u32,
}

/// Everything the server has seen, in arrival order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recorded {
    /// TCP connections accepted.
    pub connections: usize,
    pub auth_attempts: Vec<AuthAttempt>,
    /// Channels of any kind the client asked to open.
    pub channel_opens: usize,
    pub exec_commands: Vec<String>,
    pub shells: usize,
    pub pty_requests: Vec<PtyRequest>,
    pub window_changes: Vec<WindowChange>,
    pub env: Vec<(String, String)>,
    pub subsystems: Vec<String>,
    /// `direct-tcpip` targets (host, port).
    pub direct_tcpip: Vec<(String, u32)>,
    /// `direct-streamlocal` socket paths.
    pub direct_streamlocal: Vec<String>,
}

/// Builder for [`TestSshServer`]. Start with [`TestSshServer::builder`].
#[derive(Debug, Default)]
pub struct TestSshServerBuilder {
    any_user: bool,
    users: Vec<String>,
    host_key: Option<PrivateKey>,
    home_dir: Option<PathBuf>,
    sftp_server: Option<PathBuf>,
}

impl TestSshServerBuilder {
    /// Accept `none` auth for this user (repeatable). No user is allowed by default.
    pub fn allow_user(mut self, user: impl Into<String>) -> Self {
        self.users.push(user.into());
        self
    }

    /// Accept `none` auth for every user name.
    pub fn allow_any_user(mut self) -> Self {
        self.any_user = true;
        self
    }

    /// Use this host key (default: a random Ed25519 key).
    pub fn host_key(mut self, key: PrivateKey) -> Self {
        self.host_key = Some(key);
        self
    }

    /// Use the Ed25519 host key made from `seed` (same seed → same key).
    pub fn host_key_seed(self, seed: [u8; 32]) -> Self {
        self.host_key(host_key_from_seed(seed))
    }

    /// Working dir and `HOME` of exec/shell/sftp children (default: inherited).
    /// SFTP `realpath(".")` resolves to this dir.
    pub fn home_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.home_dir = Some(dir.into());
        self
    }

    /// Use this `sftp-server` binary instead of [`sftp_server_path`].
    pub fn sftp_server(mut self, path: impl Into<PathBuf>) -> Self {
        self.sftp_server = Some(path.into());
        self
    }

    /// Bind `[::1]:0` and start accepting.
    pub async fn start(self) -> std::io::Result<TestSshServer> {
        let host_key = self.host_key.unwrap_or_else(random_host_key);
        let public = host_key.public_key().clone();
        let mut methods = MethodSet::empty();
        methods.push(MethodKind::None);
        let config = Arc::new(server::Config {
            methods,
            keys: vec![host_key],
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            inactivity_timeout: None,
            nodelay: true,
            ..server::Config::default()
        });
        let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let (tx, _rx) = watch::channel(Recorded::default());
        let shared = Arc::new(Shared {
            users: if self.any_user {
                None
            } else {
                Some(self.users)
            },
            home_dir: self.home_dir,
            sftp_server: self.sftp_server.or_else(sftp_server_path),
            recorded: tx,
            tasks: Mutex::new(Vec::new()),
        });
        let accept = {
            let shared = shared.clone();
            tokio::spawn(accept_loop(listener, config, shared))
        };
        Ok(TestSshServer {
            addr,
            public,
            shared,
            accept: accept.abort_handle(),
        })
    }
}

/// A running test SSH server. Stops (and kills its children) on drop.
pub struct TestSshServer {
    addr: SocketAddr,
    public: PublicKey,
    shared: Arc<Shared>,
    accept: AbortHandle,
}

impl TestSshServer {
    pub fn builder() -> TestSshServerBuilder {
        TestSshServerBuilder::default()
    }

    /// `[::1]:<port>`.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Always `::1`.
    pub fn ipv6(&self) -> Ipv6Addr {
        Ipv6Addr::LOCALHOST
    }

    pub fn host_key(&self) -> &PublicKey {
        &self.public
    }

    pub fn host_key_fingerprint(&self) -> String {
        fingerprint(&self.public)
    }

    /// Snapshot of what the server has seen so far.
    pub fn recorded(&self) -> Recorded {
        self.shared.recorded.borrow().clone()
    }

    /// Wait until `pred` holds for the recorded state, or `timeout` passes.
    /// Returns the last snapshot and whether `pred` held.
    pub async fn wait_for(
        &self,
        timeout: Duration,
        pred: impl Fn(&Recorded) -> bool,
    ) -> (Recorded, bool) {
        let mut rx = self.shared.recorded.subscribe();
        let ok = tokio::time::timeout(timeout, rx.wait_for(|r| pred(r)))
            .await
            .is_ok_and(|r| r.is_ok());
        (self.recorded(), ok)
    }

    /// Drop every open connection (and kill their children); keep listening.
    /// Simulates a peer that goes away mid-session.
    pub fn drop_connections(&self) {
        let tasks = std::mem::take(&mut *self.shared.tasks.lock().unwrap());
        for t in tasks {
            t.abort();
        }
    }

    /// Stop listening and drop every connection.
    pub fn stop(&self) {
        self.accept.abort();
        self.drop_connections();
    }
}

impl Drop for TestSshServer {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Shared {
    /// `None` = any user.
    users: Option<Vec<String>>,
    home_dir: Option<PathBuf>,
    sftp_server: Option<PathBuf>,
    recorded: watch::Sender<Recorded>,
    /// Connection and channel tasks, aborted by `drop_connections`.
    tasks: Mutex<Vec<AbortHandle>>,
}

impl Shared {
    fn record(&self, f: impl FnOnce(&mut Recorded)) {
        self.recorded.send_modify(f);
    }

    fn spawn<F>(&self, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let handle = tokio::spawn(fut).abort_handle();
        let mut tasks = self.tasks.lock().unwrap();
        tasks.retain(|t| !t.is_finished());
        tasks.push(handle);
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut cmd = Command::new(program);
        if let Some(home) = &self.home_dir {
            cmd.current_dir(home).env("HOME", home);
        }
        cmd.kill_on_drop(true);
        cmd
    }
}

async fn accept_loop(listener: TcpListener, config: Arc<server::Config>, shared: Arc<Shared>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let _ = stream.set_nodelay(true);
        shared.record(|r| r.connections += 1);
        let handler = ConnHandler {
            shared: shared.clone(),
            channels: HashMap::new(),
            ptys: HashMap::new(),
        };
        let config = config.clone();
        shared.spawn(async move {
            if let Ok((_handle, session)) = server::start_stream(config, stream, handler).await {
                let _ = session.await;
            }
        });
    }
}

/// Per-connection handler.
struct ConnHandler {
    shared: Arc<Shared>,
    /// Session channels not yet given to a task (until exec/shell/subsystem).
    channels: HashMap<ChannelId, Channel<Msg>>,
    ptys: HashMap<ChannelId, PtyRequest>,
}

impl server::Handler for ConnHandler {
    type Error = russh::Error;

    async fn auth_none(&mut self, user: &str) -> Result<Auth, Self::Error> {
        let accepted = match &self.shared.users {
            None => true,
            Some(list) => list.iter().any(|u| u == user),
        };
        self.shared.record(|r| {
            r.auth_attempts.push(AuthAttempt {
                user: user.to_owned(),
                accepted,
            })
        });
        Ok(if accepted {
            Auth::Accept
        } else {
            Auth::Reject {
                proceed_with_methods: None,
                partial_success: false,
            }
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shared.record(|r| r.channel_opens += 1);
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.remove(&channel);
        self.ptys.remove(&channel);
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let req = PtyRequest {
            term: term.to_owned(),
            cols: col_width,
            rows: row_height,
        };
        self.shared.record(|r| r.pty_requests.push(req.clone()));
        self.ptys.insert(channel, req);
        session.channel_success(channel)?;
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shared.record(|r| {
            r.window_changes.push(WindowChange {
                cols: col_width,
                rows: row_height,
            })
        });
        session.channel_success(channel)?;
        Ok(())
    }

    async fn env_request(
        &mut self,
        channel: ChannelId,
        variable_name: &str,
        variable_value: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let pair = (variable_name.to_owned(), variable_value.to_owned());
        self.shared.record(|r| r.env.push(pair));
        session.channel_success(channel)?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        self.shared
            .record(|r| r.exec_commands.push(command.clone()));
        let Some(ch) = self.channels.remove(&channel) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        session.channel_success(channel)?;
        let mut cmd = self.shared.command("/bin/sh");
        cmd.arg("-c").arg(&command);
        self.shared.spawn(run_piped(ch, cmd, true));
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shared.record(|r| r.shells += 1);
        let Some(ch) = self.channels.remove(&channel) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        session.channel_success(channel)?;
        if self.ptys.contains_key(&channel) {
            self.shared.spawn(run_pty_stub(ch, self.shared.clone()));
        } else {
            let cmd = self.shared.command("/bin/sh");
            self.shared.spawn(run_piped(ch, cmd, true));
        }
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shared.record(|r| r.subsystems.push(name.to_owned()));
        let sftp = self.shared.sftp_server.clone();
        match (name, sftp, self.channels.remove(&channel)) {
            ("sftp", Some(path), Some(ch)) => {
                session.channel_success(channel)?;
                let cmd = self.shared.command(path);
                self.shared.spawn(run_piped(ch, cmd, false));
            }
            (_, _, ch) => {
                if let Some(ch) = ch {
                    self.channels.insert(channel, ch);
                }
                session.channel_failure(channel)?;
            }
        }
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let host = host_to_connect.to_owned();
        self.shared.record(|r| {
            r.channel_opens += 1;
            r.direct_tcpip.push((host.clone(), port_to_connect));
        });
        self.shared.spawn(async move {
            let Ok(port) = u16::try_from(port_to_connect) else {
                reply.reject(ChannelOpenFailure::ConnectFailed).await;
                return;
            };
            match TcpStream::connect((host.as_str(), port)).await {
                Ok(mut tcp) => {
                    reply.accept().await;
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
                }
                Err(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
            }
        });
        Ok(())
    }

    async fn channel_open_direct_streamlocal(
        &mut self,
        channel: Channel<Msg>,
        socket_path: &str,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let path = socket_path.to_owned();
        self.shared.record(|r| {
            r.channel_opens += 1;
            r.direct_streamlocal.push(path.clone());
        });
        self.shared.spawn(async move {
            match UnixStream::connect(Path::new(&path)).await {
                Ok(mut sock) => {
                    reply.accept().await;
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut sock).await;
                }
                Err(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
            }
        });
        Ok(())
    }
}

/// Run `cmd` with stdin/stdout(/stderr) wired to the channel, then send the exit status.
async fn run_piped(channel: Channel<Msg>, mut cmd: Command, with_stderr: bool) {
    let (mut rx, tx) = channel.split();
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    cmd.stderr(if with_stderr {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("test ssh server: cannot start command: {e}\n");
            let _ = tx.extended_data_bytes(1, msg.into_bytes()).await;
            let _ = tx.exit_status(127).await;
            let _ = tx.eof().await;
            let _ = tx.close().await;
            return;
        }
    };
    let mut stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let input = tokio::spawn(async move {
        while let Some(msg) = rx.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    if let Some(w) = stdin.as_mut()
                        && w.write_all(&data).await.is_err()
                    {
                        stdin = None;
                    }
                }
                ChannelMsg::Eof => stdin = None,
                _ => {}
            }
        }
    });
    let out = pump(stdout, tx.make_writer());
    let err = pump(stderr, tx.make_writer_ext(Some(1)));
    let _ = tokio::join!(out, err);
    let status = child.wait().await;
    input.abort();
    let code = match status {
        Ok(s) => s.code().map_or_else(
            || {
                use std::os::unix::process::ExitStatusExt;
                128 + s.signal().unwrap_or(0) as u32
            },
            |c| c as u32,
        ),
        Err(_) => 255,
    };
    let _ = tx.exit_status(code).await;
    let _ = tx.eof().await;
    let _ = tx.close().await;
}

async fn pump<R, W>(from: Option<R>, mut to: W)
where
    R: AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    if let Some(mut from) = from {
        let _ = tokio::io::copy(&mut from, &mut to).await;
        let _ = to.flush().await;
    }
}

/// Echo-PTY stub: echo typed bytes, run each line with `/bin/sh -c`, CRLF output.
async fn run_pty_stub(channel: Channel<Msg>, shared: Arc<Shared>) {
    let (mut rx, tx) = channel.split();
    const PROMPT: &[u8] = b"$ ";
    let _ = tx.data_bytes(PROMPT.to_vec()).await;
    let mut line: Vec<u8> = Vec::new();
    let mut exit_code: Option<u32> = None;
    'outer: while let Some(msg) = rx.wait().await {
        let data = match msg {
            ChannelMsg::Data { data } => data,
            ChannelMsg::Eof => {
                exit_code = Some(0);
                break;
            }
            _ => continue,
        };
        let mut echo = Vec::new();
        for &b in data.iter() {
            match b {
                b'\r' | b'\n' => {
                    echo.extend_from_slice(b"\r\n");
                    let _ = tx.data_bytes(std::mem::take(&mut echo)).await;
                    let text = String::from_utf8_lossy(&line).trim().to_owned();
                    line.clear();
                    if text == "exit" || text.starts_with("exit ") {
                        exit_code = Some(text[4..].trim().parse().unwrap_or(0));
                        break 'outer;
                    }
                    if !text.is_empty() {
                        let mut cmd = shared.command("/bin/sh");
                        cmd.arg("-c").arg(&text).stdin(Stdio::null());
                        let output = match cmd.output().await {
                            Ok(o) => [o.stdout, o.stderr].concat(),
                            Err(e) => format!("sh: {e}\n").into_bytes(),
                        };
                        let _ = tx.data_bytes(crlf(&output)).await;
                    }
                    echo.extend_from_slice(PROMPT);
                }
                0x04 if line.is_empty() => {
                    exit_code = Some(0);
                    break 'outer;
                }
                0x03 => {
                    line.clear();
                    echo.extend_from_slice(b"^C\r\n");
                    echo.extend_from_slice(PROMPT);
                }
                0x7f | 0x08 => {
                    if line.pop().is_some() {
                        echo.extend_from_slice(b"\x08 \x08");
                    }
                }
                _ => {
                    line.push(b);
                    echo.push(b);
                }
            }
        }
        if !echo.is_empty() {
            let _ = tx.data_bytes(echo).await;
        }
    }
    let _ = tx.exit_status(exit_code.unwrap_or(0)).await;
    let _ = tx.eof().await;
    let _ = tx.close().await;
}

fn crlf(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 8);
    for &b in data {
        if b == b'\n' {
            out.push(b'\r');
        }
        out.push(b);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_gives_stable_key() {
        let a = host_key_from_seed([1; 32]);
        let b = host_key_from_seed([1; 32]);
        let c = host_key_from_seed([2; 32]);
        assert_eq!(a.public_key(), b.public_key());
        assert_ne!(a.public_key(), c.public_key());
        assert_ne!(
            random_host_key().public_key(),
            random_host_key().public_key()
        );
    }

    #[test]
    fn crlf_translates_newlines() {
        assert_eq!(crlf(b"a\nb\n"), b"a\r\nb\r\n");
    }

    #[tokio::test]
    async fn binds_ipv6_loopback() {
        let s = TestSshServer::builder().start().await.unwrap();
        assert_eq!(s.addr().ip(), std::net::IpAddr::V6(Ipv6Addr::LOCALHOST));
        assert_ne!(s.port(), 0);
        assert!(s.host_key_fingerprint().starts_with("SHA256:"));
    }
}
