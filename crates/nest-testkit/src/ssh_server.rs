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
//!     // Windows-shaped peer: .windows_peer("/C:/Users/alice")   SFTP off: .no_sftp()
//!     // fault knobs: .never_confirm_channel_opens() .never_answer_requests() .never_finish_exec()
//!     //   .never_close_after_exit() .never_grant_window() .never_answer_close()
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
//! - `exec`: `/bin/sh -c <command>` (or `.login_shell(path)`); stdin/stdout/stderr
//!   piped; `exit-status`, or `exit-signal` when the child is killed by a
//!   signal (as Rayfish does).
//! - channel close from the client: SIGHUP to the process still running
//!   under it, as Rayfish does (recorded in `hangups`).
//! - `shell` without PTY: `/bin/sh` with pipes.
//! - `shell` with PTY: an echo-PTY stub (no real pty): echoes typed bytes,
//!   runs each line with `/bin/sh -c` and prints its output with CRLF,
//!   `exit [n]` or Ctrl-D on an empty line ends with status n. `window_change`
//!   requests are recorded.
//! - `sftp` subsystem: pipes to the system `sftp-server` ([`sftp_server_path`]);
//!   refused (`channel-failure`) with `.no_sftp()`, as Rayfish on Windows does
//!   without `sftp-server.exe` (rf:src/ssh_windows.rs:703-716). With
//!   `.windows_peer(home)` an in-process SFTP v3 stub answers `INIT` and
//!   `REALPATH` (every path → `home`, as Windows OpenSSH's sftp-server does
//!   for `.`) and `OP_UNSUPPORTED` to anything else, and exec requests are
//!   checked like Rayfish on Windows checks them (see `windows_peer`).
//! - `direct-tcpip`: connects to host:port from this machine.
//! - `direct-streamlocal`: connects to the Unix socket path.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// runs commands with /bin/sh and serves Unix streamlocal.
#![cfg(unix)]

use std::collections::HashMap;
use std::net::{Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{HashAlg, PrivateKey, PublicKey};
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, ChannelMsg, ChannelOpenFailure, MethodKind, MethodSet, Sig};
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
    /// Session channels the client closed.
    pub channel_closes: usize,
    /// Pids sent SIGHUP because the client closed their channel.
    pub hangups: Vec<u32>,
    /// Bytes received on PTY shell channels, in order.
    pub pty_input: Vec<u8>,
}

/// Builder for [`TestSshServer`]. Start with [`TestSshServer::builder`].
#[derive(Debug, Default)]
pub struct TestSshServerBuilder {
    any_user: bool,
    users: Vec<String>,
    host_key: Option<PrivateKey>,
    home_dir: Option<PathBuf>,
    sftp_server: Option<PathBuf>,
    no_sftp: bool,
    windows_home: Option<String>,
    login_shell: Option<PathBuf>,
    stalls: Stalls,
}

/// Fault knobs: a hostile but live peer that answers keepalives and nothing else.
#[derive(Debug, Default, Clone, Copy)]
struct Stalls {
    channel_opens: bool,
    requests: bool,
    exec_output: bool,
    close_after_exit: bool,
    window: bool,
    close: bool,
}

impl TestSshServerBuilder {
    /// Never confirm or refuse any channel open (session, direct-tcpip,
    /// direct-streamlocal). The client must time out.
    pub fn never_confirm_channel_opens(mut self) -> Self {
        self.stalls.channel_opens = true;
        self
    }

    /// Never answer pty/exec/shell/subsystem requests (no success, no failure).
    pub fn never_answer_requests(mut self) -> Self {
        self.stalls.requests = true;
        self
    }

    /// Accept exec requests but run nothing: no output, no exit status, no close.
    pub fn never_finish_exec(mut self) -> Self {
        self.stalls.exec_output = true;
        self
    }

    /// Send `exit-status`, then never send EOF or close the channel.
    pub fn never_close_after_exit(mut self) -> Self {
        self.stalls.close_after_exit = true;
        self
    }

    /// Advertise a zero receive window on every channel and never grow it:
    /// the client can open channels and send requests but no data.
    pub fn never_grant_window(mut self) -> Self {
        self.stalls.window = true;
        self
    }

    /// A peer that hangs when the client closes the channel of a command
    /// (exec or shell): the close is never handled (no hangup, no CLOSE back)
    /// and the connection answers nothing after it, keepalives included.
    /// Closing other channels (an SFTP probe) works.
    pub fn never_answer_close(mut self) -> Self {
        self.stalls.close = true;
        self
    }

    /// Run exec commands as `<shell> -c <command>`, like Rayfish runs the
    /// login shell from passwd (rf:src/ssh/session_env.rs:100-103).
    /// Default `/bin/sh`.
    pub fn login_shell(mut self, shell: impl Into<PathBuf>) -> Self {
        self.login_shell = Some(shell.into());
        self
    }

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

    /// Refuse the `sftp` subsystem (`channel-failure`), like Rayfish on a
    /// Windows machine without `sftp-server.exe` (rf:src/ssh_windows.rs:709-716).
    pub fn no_sftp(mut self) -> Self {
        self.no_sftp = true;
        self
    }

    /// Look like Rayfish on Windows where it matters to `exec`:
    /// - SFTP is an in-process stub whose `REALPATH` answers `home` (use the
    ///   `/C:/Users/<name>` form of Windows OpenSSH's sftp-server,
    ///   PowerShell/openssh-portable@588d479 contrib/win32/win32compat/misc.c:1080;
    ///   one NAME with name = long name = the path and empty attributes,
    ///   sftp-server.c:1275-1279 and 619-639 there);
    /// - an exec request that is not UTF-8, is over 32 000 bytes or contains
    ///   NUL gets `channel-failure` (rf:src/ssh_windows.rs:534-541).
    ///
    /// Accepted exec commands still run as `<login_shell> -c <command>`
    /// (there is no PowerShell here): set `.login_shell` to a stub and
    /// check `recorded().exec_commands`.
    pub fn windows_peer(mut self, home: impl Into<String>) -> Self {
        self.windows_home = Some(home.into());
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
            window_size: if self.stalls.window {
                0
            } else {
                server::Config::default().window_size
            },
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
            sftp: match (self.no_sftp, self.windows_home.clone()) {
                (true, _) => SftpMode::Off,
                (false, Some(home)) => SftpMode::Stub(home),
                (false, None) => match self.sftp_server.or_else(sftp_server_path) {
                    Some(path) => SftpMode::Server(path),
                    None => SftpMode::Off,
                },
            },
            windows_exec: self.windows_home.is_some(),
            login_shell: self.login_shell.unwrap_or_else(|| PathBuf::from("/bin/sh")),
            stalls: self.stalls,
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
    sftp: SftpMode,
    /// Check exec requests like Rayfish on Windows (`windows_peer`).
    windows_exec: bool,
    login_shell: PathBuf,
    stalls: Stalls,
    recorded: watch::Sender<Recorded>,
    /// Connection and channel tasks, aborted by `drop_connections`.
    tasks: Mutex<Vec<AbortHandle>>,
}

/// What answers the `sftp` subsystem.
enum SftpMode {
    /// The system (or given) `sftp-server`.
    Server(PathBuf),
    /// The in-process stub of `windows_peer`, with this home.
    Stub(String),
    /// `channel-failure`.
    Off,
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
            held_opens: Vec::new(),
            held_channels: Vec::new(),
            children: HashMap::new(),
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
    /// Stall knobs: opens never answered and channels never served, kept alive
    /// (dropping an open handle would refuse it).
    held_opens: Vec<ChannelOpenHandle>,
    held_channels: Vec<Channel<Msg>>,
    /// Pid of the process running under each started session channel.
    children: HashMap<ChannelId, ChildPid>,
}

/// Pid of a channel's running process (`None` once it exited).
type ChildPid = Arc<Mutex<Option<u32>>>;

impl ConnHandler {
    /// A pid slot for `channel`, read by `channel_close`.
    fn child_slot(&mut self, channel: ChannelId) -> ChildPid {
        self.children.entry(channel).or_default().clone()
    }

    /// With `never_confirm_channel_opens`, park the open (returns `None`);
    /// otherwise hand it back.
    fn stall_open(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
    ) -> Option<(Channel<Msg>, ChannelOpenHandle)> {
        if self.shared.stalls.channel_opens {
            self.held_channels.push(channel);
            self.held_opens.push(reply);
            None
        } else {
            Some((channel, reply))
        }
    }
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
        let Some((channel, reply)) = self.stall_open(channel, reply) else {
            return Ok(());
        };
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        // Like Rayfish (rf:src/ssh.rs:1225-1237): the client closed the
        // channel, so hang up what still runs under it. Rayfish signals the
        // process group of a PTY session; here every child is a single
        // process in the test runner's group, so only that pid is signalled.
        // Only the channel of a command (exec/shell) stalls: `nestwork exec`
        // closes its SFTP probe channel before it starts the command.
        if self.shared.stalls.close && self.children.contains_key(&channel) {
            std::future::pending::<()>().await;
        }
        self.channels.remove(&channel);
        self.ptys.remove(&channel);
        let pid = self
            .children
            .remove(&channel)
            .and_then(|slot| *slot.lock().unwrap());
        if let Some(pid) = pid {
            let _ = Command::new("kill")
                .args(["-HUP", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
        self.shared.record(|r| {
            r.channel_closes += 1;
            r.hangups.extend(pid);
        });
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
        if self.shared.stalls.requests {
            return Ok(());
        }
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
        if self.shared.stalls.requests {
            return Ok(());
        }
        // rf:src/ssh_windows.rs:534-541: strict UTF-8, at most 32 000 bytes, no NUL.
        if self.shared.windows_exec
            && (std::str::from_utf8(data).is_err() || data.len() > 32_000 || data.contains(&0))
        {
            session.channel_failure(channel)?;
            return Ok(());
        }
        let Some(ch) = self.channels.remove(&channel) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        session.channel_success(channel)?;
        if self.shared.stalls.exec_output {
            self.held_channels.push(ch);
            return Ok(());
        }
        let mut cmd = self.shared.command(&self.shared.login_shell);
        cmd.arg("-c").arg(&command);
        let slot = self.child_slot(channel);
        let stall = self.shared.stalls.close_after_exit;
        self.shared
            .spawn(run_piped(ch, cmd, true, session.handle(), slot, stall));
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shared.record(|r| r.shells += 1);
        if self.shared.stalls.requests {
            return Ok(());
        }
        let Some(ch) = self.channels.remove(&channel) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        session.channel_success(channel)?;
        let slot = self.child_slot(channel);
        if self.ptys.contains_key(&channel) {
            self.shared
                .spawn(run_pty_stub(ch, self.shared.clone(), slot));
        } else {
            let cmd = self.shared.command("/bin/sh");
            let stall = self.shared.stalls.close_after_exit;
            self.shared
                .spawn(run_piped(ch, cmd, true, session.handle(), slot, stall));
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
        if self.shared.stalls.requests {
            return Ok(());
        }
        match (name, &self.shared.sftp, self.channels.remove(&channel)) {
            ("sftp", SftpMode::Server(path), Some(ch)) => {
                session.channel_success(channel)?;
                let cmd = self.shared.command(path);
                self.shared.spawn(run_piped(
                    ch,
                    cmd,
                    false,
                    session.handle(),
                    ChildPid::default(),
                    false,
                ));
            }
            ("sftp", SftpMode::Stub(home), Some(ch)) => {
                session.channel_success(channel)?;
                self.shared.spawn(sftp_stub(ch, home.clone()));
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
        let Some((channel, reply)) = self.stall_open(channel, reply) else {
            return Ok(());
        };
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
        let Some((channel, reply)) = self.stall_open(channel, reply) else {
            return Ok(());
        };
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

/// Largest SFTP packet the stub reads (OpenSSH's `SFTP_MAX_MSG_LENGTH`).
const SFTP_STUB_MAX_PACKET: usize = 256 * 1024;

/// SFTP v3 stub of `windows_peer`: `INIT` → `VERSION 3`; `REALPATH` → one
/// NAME (`home`, `home`, empty attrs); anything else → `STATUS
/// OP_UNSUPPORTED`. Ends on EOF or a malformed packet.
async fn sftp_stub(channel: Channel<Msg>, home: String) {
    use tokio::io::AsyncReadExt;
    const INIT: u8 = 1;
    const VERSION: u8 = 2;
    const REALPATH: u8 = 16;
    const STATUS: u8 = 101;
    const NAME: u8 = 104;
    const OP_UNSUPPORTED: u32 = 8;
    fn put_str(out: &mut Vec<u8>, s: &str) {
        out.extend((s.len() as u32).to_be_bytes());
        out.extend(s.as_bytes());
    }
    let mut stream = channel.into_stream();
    loop {
        let mut len = [0u8; 4];
        if stream.read_exact(&mut len).await.is_err() {
            return;
        }
        let len = u32::from_be_bytes(len) as usize;
        if len == 0 || len > SFTP_STUB_MAX_PACKET {
            return;
        }
        let mut packet = vec![0u8; len];
        if stream.read_exact(&mut packet).await.is_err() {
            return;
        }
        let mut reply = Vec::new();
        match (packet[0], packet.get(1..5)) {
            (INIT, _) => {
                reply.push(VERSION);
                reply.extend(3u32.to_be_bytes());
            }
            (REALPATH, Some(id)) => {
                reply.push(NAME);
                reply.extend(id);
                reply.extend(1u32.to_be_bytes());
                put_str(&mut reply, &home);
                put_str(&mut reply, &home);
                reply.extend(0u32.to_be_bytes()); // attribute flags: none
            }
            (_, Some(id)) => {
                reply.push(STATUS);
                reply.extend(id);
                reply.extend(OP_UNSUPPORTED.to_be_bytes());
                put_str(&mut reply, "unsupported");
                put_str(&mut reply, "");
            }
            (_, None) => return,
        }
        let mut frame = (reply.len() as u32).to_be_bytes().to_vec();
        frame.extend(reply);
        if stream.write_all(&frame).await.is_err() || stream.flush().await.is_err() {
            return;
        }
    }
}

/// One-letter state of `pid` as `ps` shows it (`R`, `S`, `T` stopped,
/// `Z` zombie, …), or `None` if there is no such process. Reads `/proc` on
/// Linux, `ps` elsewhere.
pub fn process_state(pid: u32) -> Option<char> {
    #[cfg(target_os = "linux")]
    {
        // /proc/<pid>/stat: "<pid> (<comm>) <state> ..."; comm may hold ')'.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (_, rest) = stat.rsplit_once(')')?;
        rest.trim_start().chars().next()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout).trim().chars().next()
    }
}

/// Whether `pid` is still running: exists and is not a zombie. A process the
/// server hung up stays a zombie until its `run_piped` task reaps it, which
/// can be late when that task is still blocked on channel output, so
/// `kill -0` alone would call it alive.
pub fn process_running(pid: u32) -> bool {
    process_state(pid).is_some_and(|state| state != 'Z' && state != 'X')
}

/// Run `cmd` with stdin/stdout(/stderr) wired to the channel, then end the
/// channel like Rayfish does (`rf:src/ssh.rs:695-710`): `exit-status` for a
/// normal exit, `exit-signal` (no status) for a child killed by a signal.
async fn run_piped(
    channel: Channel<Msg>,
    mut cmd: Command,
    with_stderr: bool,
    handle: server::Handle,
    pid: ChildPid,
    never_close: bool,
) {
    let id = channel.id();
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
    *pid.lock().unwrap() = child.id();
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
    *pid.lock().unwrap() = None;
    input.abort();
    match status {
        Ok(s) => match (s.code(), {
            use std::os::unix::process::ExitStatusExt;
            s.signal()
        }) {
            (Some(code), _) => {
                let _ = tx.exit_status(code as u32).await;
            }
            (None, Some(sig)) => {
                let _ = handle
                    .exit_signal_request(
                        id,
                        sig_from_number(sig),
                        false,
                        String::new(),
                        String::new(),
                    )
                    .await;
            }
            (None, None) => {
                let _ = tx.exit_status(255).await;
            }
        },
        Err(_) => {
            let _ = tx.exit_status(255).await;
        }
    }
    if never_close {
        // Hold the channel open (no EOF, no close) until the server stops.
        std::future::pending::<()>().await;
    }
    let _ = tx.eof().await;
    let _ = tx.close().await;
}

/// Unix signal number → SSH signal name, as Rayfish maps it
/// (rf:src/ssh/session.rs:60-77 table, :119-125): its 16 names, else the bare
/// number (`Sig::Custom("31")`, no `SIG` prefix).
fn sig_from_number(n: i32) -> Sig {
    match n {
        1 => Sig::HUP,
        2 => Sig::INT,
        3 => Sig::QUIT,
        4 => Sig::ILL,
        6 => Sig::ABRT,
        8 => Sig::FPE,
        9 => Sig::KILL,
        11 => Sig::SEGV,
        13 => Sig::PIPE,
        14 => Sig::ALRM,
        15 => Sig::TERM,
        28 => Sig::Custom("WINCH".into()),
        #[cfg(target_os = "linux")]
        10 => Sig::USR1,
        #[cfg(target_os = "linux")]
        12 => Sig::Custom("USR2".into()),
        #[cfg(target_os = "linux")]
        18 => Sig::Custom("CONT".into()),
        #[cfg(target_os = "linux")]
        20 => Sig::Custom("TSTP".into()),
        #[cfg(target_os = "macos")]
        30 => Sig::USR1,
        #[cfg(target_os = "macos")]
        31 => Sig::Custom("USR2".into()),
        #[cfg(target_os = "macos")]
        19 => Sig::Custom("CONT".into()),
        #[cfg(target_os = "macos")]
        18 => Sig::Custom("TSTP".into()),
        other => Sig::Custom(other.to_string()),
    }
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
async fn run_pty_stub(channel: Channel<Msg>, shared: Arc<Shared>, pid: ChildPid) {
    let (mut rx, tx) = channel.split();
    const PROMPT: &[u8] = b"$ ";
    let _ = tx.data_bytes(PROMPT.to_vec()).await;
    let mut line: Vec<u8> = Vec::new();
    let mut exit_code: Option<u32> = None;
    'outer: while let Some(msg) = rx.wait().await {
        let data = match msg {
            ChannelMsg::Data { data } => {
                shared.record(|r| r.pty_input.extend_from_slice(&data));
                data
            }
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
                        cmd.arg("-c")
                            .arg(&text)
                            .stdin(Stdio::null())
                            .stdout(Stdio::piped())
                            .stderr(Stdio::piped());
                        // The line's process is what `channel_close` hangs up.
                        let output = match cmd.spawn() {
                            Ok(child) => {
                                *pid.lock().unwrap() = child.id();
                                let out = child.wait_with_output().await;
                                *pid.lock().unwrap() = None;
                                match out {
                                    Ok(o) => [o.stdout, o.stderr].concat(),
                                    Err(e) => format!("sh: {e}\n").into_bytes(),
                                }
                            }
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
