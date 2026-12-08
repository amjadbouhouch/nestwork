//! The engine's control pipe on Windows. Slice X-W1. High review (control boundary).
//!
//! Plan-xplat §1.3/§2.3. The control socket of Unix becomes a named pipe made
//! with `interprocess` (its safe API; no `unsafe` here):
//! - **name** `\\.\pipe\nestwork-<32 hex>`, random per engine start
//!   ([`random_name`]), so nobody can create it before the engine does;
//! - **first instance**: the engine creates the pipe with
//!   `FILE_FLAG_FIRST_PIPE_INSTANCE` (`interprocess` sets it on the first
//!   instance, `named_pipe/tokio/listener.rs` `create_tokio` →
//!   `create_instance(true, ..)`), so a pipe someone else made under that name
//!   first is an error ([`Listener::bind`]), never shared;
//! - **DACL** ([`sddl`]): owner and full access for the current user's SID and
//!   SYSTEM only, protected (no inherited entries). Other users cannot open
//!   the pipe or add instances to it (that needs `FILE_CREATE_PIPE_INSTANCE`
//!   on it). The SID comes from `whoami.exe /user` ([`current_user_sid`]);
//! - **remote clients rejected** (`accept_remote: false` →
//!   `PIPE_REJECT_REMOTE_CLIENTS`, `named_pipe/listener/create_instance.rs`
//!   `pipe_mode`);
//! - **who serves it**: the engine writes `{ name, pid, proof }` to
//!   `run/control.pipe` (msgpack named map, private file, [`PipeRecord`]);
//!   `proof` is 32 random bytes per start ([`Proof`]). On every connection the
//!   engine first sends the proof (`server::serve_control`, and before a busy
//!   notice). A client opens only a pipe whose name passes [`is_valid_name`]
//!   (always local: `\\.\pipe\`, so never an SMB path) and sends nothing until
//!   the pipe's server pid ([`Stream::server_process_id`]) equals the record's
//!   and the first 32 bytes it reads equal the record's proof
//!   (`control::client`). Only the user can read the record, so a process that
//!   took a dead engine's pipe name, even one that got the dead engine's pid
//!   (Windows reuses pids), cannot send the proof.
//!
//! The DACL is the boundary on the server side: there is no per-connection
//! uid check as on Unix (`server::Boundary::allows`).
//!
//! Client impersonation: the client end is opened with std's
//! `security_qos_flags(SECURITY_IDENTIFICATION)` ([`Stream::connect`]; std adds
//! `SECURITY_SQOS_PRESENT`), as tokio's named pipe client does by default. The
//! token a pipe server can take from the client is captured at open time, so
//! this is what keeps any server (whatever its privileges) from acting as the
//! user: it may learn who the client is, not act as it. `interprocess`'s own
//! client open sets no quality of service (the default is impersonation), so
//! it is not used for clients.
//!
//! Flushing: `interprocess`'s `flush` (and its drop of a stream with unflushed
//! writes) calls `FlushFileBuffers`, which blocks a thread until the other end
//! has read everything: a client that never reads would hold that thread
//! forever. [`Stream`] does what tokio's own named pipes do instead: a write
//! is handed to the OS when `poll_write` returns, `flush` is a no-op, and a
//! dropped stream does not linger (mio completes writes already in flight,
//! mio `sys/windows/named_pipe.rs` `impl Drop for NamedPipe`).

use std::borrow::Cow;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::OnceLock;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use interprocess::os::windows::named_pipe::tokio::{DuplexPipeStream, PipeListener};
use interprocess::os::windows::named_pipe::{PipeListenerOptions, PipeMode, pipe_mode};
use interprocess::os::windows::security_descriptor::SecurityDescriptor;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};
use widestring::U16CString;

use crate::error::{NestError, Result};
use crate::identity::{os_random, private_fs};

/// Every engine pipe name starts with this; 32 lowercase hex digits follow.
pub const PIPE_PREFIX: &str = r"\\.\pipe\nestwork-";

/// Hex digits after [`PIPE_PREFIX`] (16 random bytes).
const NAME_HEX: usize = 32;

/// `ERROR_ACCESS_DENIED` (winerror.h): what creating a first instance returns
/// when the pipe exists already.
const ERROR_ACCESS_DENIED: i32 = 5;
/// `ERROR_PIPE_BUSY` (winerror.h): the pipe exists and has no free instance.
const ERROR_PIPE_BUSY: i32 = 231;

/// `FILE_FLAG_OVERLAPPED` (winbase.h): tokio drives the client end with
/// overlapped I/O.
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
/// `SECURITY_IDENTIFICATION` (winbase.h, `SecurityIdentification << 16`):
/// the pipe server may identify the client, not impersonate it.
const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
/// Pause between two opens of a busy pipe (all instances taken).
const BUSY_RETRY: Duration = Duration::from_millis(10);

/// `CREATE_NO_WINDOW` (winbase.h): run `whoami.exe` without a console window
/// (the engine may run without one).
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Longest a `whoami.exe` run may take.
const WHOAMI_TIMEOUT: Duration = Duration::from_secs(10);
/// Most `whoami.exe` output read (one CSV line is under 300 bytes).
const MAX_WHOAMI_OUTPUT: u64 = 4096;
/// Longest SID string accepted: `SECURITY_MAX_SID_STRING_CHARACTERS` (187,
/// winnt.h), the longest any valid SID can print as. Anything longer is not
/// a SID and is refused before it reaches [`sddl`].
const MAX_SID_LEN: usize = 187;

/// Largest `run/control.pipe` read (the record is under 200 bytes).
pub(crate) const MAX_RECORD: u64 = 1024;

/// A fresh pipe name: [`PIPE_PREFIX`] + 16 random bytes in hex.
pub fn random_name() -> Result<String> {
    let mut bytes = [0u8; NAME_HEX / 2];
    os_random(&mut bytes)?;
    let mut name = String::with_capacity(PIPE_PREFIX.len() + NAME_HEX);
    name.push_str(PIPE_PREFIX);
    for b in bytes {
        name.push_str(&format!("{b:02x}"));
    }
    Ok(name)
}

/// Is `name` an engine pipe name ([`PIPE_PREFIX`] + 32 lowercase hex)? Only
/// such a name is created or opened: a local pipe, never a path elsewhere.
pub fn is_valid_name(name: &str) -> bool {
    name.strip_prefix(PIPE_PREFIX).is_some_and(|hex| {
        hex.len() == NAME_HEX
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn invalid_name(name: &str) -> NestError {
    // `name` may come from a damaged file: shown as a quoted label only.
    NestError::Config(format!("{name:?} is not a Nestwork engine pipe name"))
}

/// Is `sid` a SID string (`S-1-` then numbers separated by `-`)? Nothing
/// else goes into [`sddl`].
fn is_valid_sid(sid: &str) -> bool {
    sid.len() <= MAX_SID_LEN
        && sid.strip_prefix("S-1-").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .split('-')
                    .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// The pipe's security descriptor for the user `sid`: owner `sid`; DACL
/// protected (`P`: nothing inherited), full access for `sid` and SYSTEM, no
/// one else.
pub(crate) fn sddl(sid: &str) -> String {
    format!("O:{sid}D:P(A;;GA;;;{sid})(A;;GA;;;SY)")
}

/// [`sddl`] parsed into a security descriptor (safe `interprocess` API).
fn security_descriptor(sid: &str) -> Result<SecurityDescriptor> {
    if !is_valid_sid(sid) {
        return Err(NestError::Config(format!("{sid:?} is not a SID")));
    }
    let text = U16CString::from_str(sddl(sid))
        .map_err(|_| NestError::Config("SDDL string has a NUL".into()))?;
    SecurityDescriptor::deserialize(&text).map_err(|e| {
        NestError::Io(io::Error::new(
            e.kind(),
            format!("cannot build the control pipe's permissions: {e}"),
        ))
    })
}

/// The listener options of the engine pipe `name` (already checked with
/// [`is_valid_name`]) with permissions `sd`.
///
/// No instance limit: [`Limits::max_connections`](super::super::server::Limits)
/// is the cap (one more connection is told "busy"). Each accept creates the
/// next instance right away, so an instance limit at or below the cap would
/// make an accept fail with the client already connected and stranded.
fn options(name: &str, sd: SecurityDescriptor) -> Result<PipeListenerOptions<'static>> {
    let path = U16CString::from_str(name).map_err(|_| invalid_name(name))?;
    let mut opts = PipeListenerOptions::new();
    opts.path = Cow::Owned(path);
    opts.mode = PipeMode::Bytes;
    opts.accept_remote = false;
    opts.instance_limit = None;
    opts.inheritable = false;
    opts.security_descriptor = Some(sd);
    Ok(opts)
}

static USER_SID: OnceLock<String> = OnceLock::new();

/// The SID of the user running Nestwork, from `whoami.exe /user` (run once
/// per process, then cached).
pub(crate) async fn current_user_sid() -> Result<String> {
    if let Some(sid) = USER_SID.get() {
        return Ok(sid.clone());
    }
    let sid = run_whoami().await?;
    Ok(USER_SID.get_or_init(|| sid).clone())
}

/// `%SystemRoot%\System32\whoami.exe` by absolute path (no `PATH` search);
/// `C:\Windows` when `SystemRoot` is missing or not absolute.
fn whoami_path() -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join("whoami.exe")
}

/// Run `whoami.exe /user /fo csv /nh`: output capped, the whole run bounded,
/// the process killed if it overruns.
async fn run_whoami() -> Result<String> {
    let exe = whoami_path();
    let fail = |what: String| {
        NestError::Config(format!(
            "cannot find your Windows account's SID with {}: {what}",
            exe.display()
        ))
    };
    let mut child = tokio::process::Command::new(&exe)
        .args(["/user", "/fo", "csv", "/nh"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| fail(e.to_string()))?;
    let stdout = child.stdout.take();
    let run = async {
        let mut out = Vec::new();
        if let Some(s) = stdout {
            s.take(MAX_WHOAMI_OUTPUT + 1).read_to_end(&mut out).await?;
        }
        if out.len() as u64 > MAX_WHOAMI_OUTPUT {
            return Ok((None, out));
        }
        child.wait().await.map(|st| (Some(st), out))
    };
    let (status, out) = match tokio::time::timeout(WHOAMI_TIMEOUT, run).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return Err(fail(e.to_string())),
        Err(_) => return Err(fail(format!("no answer within {WHOAMI_TIMEOUT:?}"))),
    };
    // `kill_on_drop` ends a whoami that is still running (output too long).
    match status {
        Some(st) if st.success() => {}
        Some(st) => return Err(fail(format!("it failed ({st})"))),
        None => return Err(fail("its output is too long".into())),
    }
    parse_whoami(&out).ok_or_else(|| fail("unexpected output".into()))
}

/// The SID from `whoami /user /fo csv /nh` output: the last field of the last
/// line (`"machine\user","S-1-5-21-…"`). Account names cannot hold a comma.
fn parse_whoami(out: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(out);
    let line = text.lines().map(str::trim).rfind(|l| !l.is_empty())?;
    let sid = line.rsplit(',').next()?.trim().trim_matches('"');
    is_valid_sid(sid).then(|| sid.to_owned())
}

/// The engine's control pipe server.
#[derive(Debug)]
pub struct Listener {
    inner: PipeListener<pipe_mode::Bytes, pipe_mode::Bytes>,
    name: String,
}

impl Listener {
    /// Create the first instance of pipe `name` with the current user's
    /// DACL. Refused if `name` is not an engine pipe name, or if the pipe
    /// exists already (someone else made it first: Nestwork never shares it).
    pub async fn bind(name: &str) -> Result<Self> {
        if !is_valid_name(name) {
            return Err(invalid_name(name));
        }
        let sid = current_user_sid().await?;
        let opts = options(name, security_descriptor(&sid)?)?;
        match opts.create_tokio_duplex::<pipe_mode::Bytes>() {
            Ok(inner) => Ok(Self {
                inner,
                name: name.to_owned(),
            }),
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(ERROR_ACCESS_DENIED | ERROR_PIPE_BUSY)
                ) =>
            {
                Err(NestError::Config(format!(
                    "another process already has a pipe named {name}; Nestwork will not share \
                     its control pipe. Start `nestwork daemon` again (it picks a new name)"
                )))
            }
            Err(e) => Err(NestError::Io(io::Error::new(
                e.kind(),
                format!("cannot create the control pipe {name}: {e}"),
            ))),
        }
    }

    /// The pipe's name (`\\.\pipe\nestwork-…`).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Wait for the next client (cancel safe: tokio's `NamedPipeServer::connect`
    /// is, and nothing after it awaits).
    pub async fn accept(&self) -> io::Result<(Stream, ())> {
        let inner = self.inner.accept().await?;
        Ok((Stream { inner }, ()))
    }
}

/// One control pipe connection (server or client end).
#[derive(Debug)]
pub struct Stream {
    inner: DuplexPipeStream<pipe_mode::Bytes>,
}

impl Stream {
    /// Open the engine pipe `name` as a client that the server may identify
    /// but not impersonate (module docs), retrying a busy pipe until
    /// `timeout` (then `TimedOut`). Refuses a name that is not an engine pipe
    /// name. `NotFound`: no such pipe (no engine); `PermissionDenied`: its
    /// DACL shuts us out. Nothing is written.
    pub async fn connect(name: &str, timeout: Duration) -> io::Result<Self> {
        if !is_valid_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                invalid_name(name).to_string(),
            ));
        }
        let deadline = Instant::now() + timeout;
        loop {
            // `CreateFileW` on a pipe does not wait: a busy pipe fails at once.
            match open_client(name) {
                Ok(file) => {
                    let inner =
                        DuplexPipeStream::<pipe_mode::Bytes>::try_from(OwnedHandle::from(file))
                            .map_err(|e| io::Error::other(format!("cannot use the pipe: {e}")))?;
                    return Ok(Self { inner });
                }
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("the pipe stayed busy for {timeout:?}"),
                        ));
                    }
                    tokio::time::sleep(left.min(BUSY_RETRY)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Process id of the server end (the engine, for a client).
    pub fn server_process_id(&self) -> io::Result<u32> {
        self.inner.server_process_id()
    }

    /// Process id of the client end.
    pub fn client_process_id(&self) -> io::Result<u32> {
        self.inner.client_process_id()
    }

    /// Resolves when the other end closes, sends a byte (read and dropped;
    /// at most one) or the pipe fails.
    pub(crate) async fn closed_or_sent(&self) {
        let mut b = [0u8; 1];
        let mut r = &self.inner;
        let _ = r.read(&mut b).await;
    }
}

/// Open the client end of pipe `name`: read and write, overlapped (for
/// tokio), identification-only quality of service. Safe std API.
fn open_client(name: &str) -> io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(name)
}

impl Drop for Stream {
    fn drop(&mut self) {
        // No `FlushFileBuffers` linger thread (module docs).
        self.inner.assume_flushed();
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut &self.get_mut().inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut &self.get_mut().inner).poll_write(cx, buf)
    }

    /// No-op, as for tokio's named pipes (module docs).
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    /// Pipes have no half-close; the connection ends when the stream drops.
    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Bytes in a [`Proof`].
pub const PROOF_LEN: usize = 32;

/// What the engine sends first on every connection to show it wrote the
/// record: 32 random bytes per engine start, stored only in the private
/// record. Never logged or shown (its `Debug` hides it).
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Proof([u8; PROOF_LEN]);

impl Proof {
    /// A fresh proof from the OS random source.
    pub fn random() -> Result<Self> {
        let mut b = [0u8; PROOF_LEN];
        os_random(&mut b)?;
        Ok(Self(b))
    }

    pub fn as_bytes(&self) -> &[u8; PROOF_LEN] {
        &self.0
    }

    /// Does `got` equal this proof? Constant time: every byte is looked at
    /// whatever the first difference.
    pub fn matches(&self, got: &[u8; PROOF_LEN]) -> bool {
        let diff = self
            .0
            .iter()
            .zip(got.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b));
        std::hint::black_box(diff) == 0
    }
}

impl std::fmt::Debug for Proof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Proof(..)")
    }
}

/// `run/control.pipe`: which pipe the engine serves, its pid and its proof.
///
/// `proof` is required (no `#[serde(default)]`): a record without it, or with
/// another length, is damaged. Records exist only from this version on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipeRecord {
    /// The pipe's name ([`is_valid_name`]).
    pub name: String,
    /// The engine's process id; the client requires the pipe's server pid
    /// to be this one.
    pub pid: u32,
    /// What the engine sends first on every connection ([`Proof`]).
    pub proof: Proof,
}

impl PipeRecord {
    /// Write it to `path` (temp file + rename, private; `run/` prepared).
    /// Blocking.
    pub(crate) fn write(&self, path: &Path) -> Result<()> {
        let bytes = rmp_serde::to_vec_named(self)
            .map_err(|_| NestError::Protocol("cannot encode the pipe record".into()))?;
        private_fs::write_private_file_atomic(path, &bytes).map(|_| ())
    }

    /// Read it from `path`. `Ok(None)` when there is no file (no engine
    /// started there). Refused: a reparse point, not a regular file, larger
    /// than [`MAX_RECORD`] (read stops there), not a record, or a name that
    /// is not an engine pipe name. Blocking.
    pub(crate) fn read(path: &Path) -> Result<Option<Self>> {
        let bytes = match private_fs::read_private_file(path, MAX_RECORD) {
            Ok(b) => b,
            Err(NestError::NotFound { .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        let damaged = || {
            NestError::Config(format!(
                "{} is damaged ({} bytes, not an engine pipe record); remove it and start \
                 `nestwork daemon`",
                path.display(),
                bytes.len()
            ))
        };
        let rec: Self = crate::link::codec::decode(&bytes).map_err(|_| damaged())?;
        if !is_valid_name(&rec.name) {
            return Err(damaged());
        }
        Ok(Some(rec))
    }

    /// Remove `path` if it still names pipe `name` (a newer engine's record
    /// stays). Best effort. Blocking.
    pub(crate) fn remove_if_named(path: &Path, name: &str) {
        if let Ok(Some(rec)) = Self::read(path)
            && rec.name == name
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use interprocess::os::windows::security_descriptor::AsSecurityDescriptorExt;
    use tokio::io::AsyncWriteExt;

    use super::*;

    /// `OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION` (winnt.h).
    const OWNER_AND_DACL: u32 = 0x1 | 0x4;

    /// A placeholder SID (never a real account in tests or docs).
    const SID: &str = "S-1-5-21-1000000001-1000000002-1000000003-1001";

    fn serialized(sd: &SecurityDescriptor) -> String {
        sd.serialize(OWNER_AND_DACL, |s| s.to_string_lossy())
            .unwrap()
    }

    #[test]
    fn sddl_round_trips_to_exactly_owner_user_and_system() {
        let expected = format!("O:{SID}D:P(A;;GA;;;{SID})(A;;GA;;;SY)");
        assert_eq!(sddl(SID), expected);
        let sd = security_descriptor(SID).unwrap();
        assert_eq!(serialized(&sd), expected);
    }

    #[tokio::test]
    async fn the_real_users_sddl_round_trips() {
        let sid = current_user_sid().await.unwrap();
        assert!(is_valid_sid(&sid), "{sid}");
        let sd = security_descriptor(&sid).unwrap();
        let text = serialized(&sd);
        // A well-known account may print as its alias (e.g. `LA`); the shape
        // must hold: one owner, a protected DACL, two allow-all entries, the
        // second SYSTEM.
        assert!(text.starts_with("O:"), "{text}");
        assert!(text.contains("D:P(A;;GA;;;"), "{text}");
        assert!(text.ends_with(")(A;;GA;;;SY)"), "{text}");
        assert_eq!(text.matches("(A;").count(), 2, "{text}");
        // Cached: the same answer without running whoami again.
        assert_eq!(current_user_sid().await.unwrap(), sid);
    }

    #[test]
    fn listener_options_reject_remote_clients_and_carry_the_dacl() {
        let name = random_name().unwrap();
        let opts = options(&name, security_descriptor(SID).unwrap()).unwrap();
        assert!(!opts.accept_remote, "remote clients must be rejected");
        assert!(!opts.inheritable);
        assert_eq!(opts.mode, PipeMode::Bytes);
        assert_eq!(opts.instance_limit, None);
        assert_eq!(opts.path.to_string_lossy(), name);
        let sd = opts.security_descriptor.as_ref().expect("a DACL");
        assert_eq!(
            serialized(sd),
            format!("O:{SID}D:P(A;;GA;;;{SID})(A;;GA;;;SY)")
        );
    }

    #[test]
    fn random_names_are_valid_and_differ() {
        let a = random_name().unwrap();
        let b = random_name().unwrap();
        assert!(is_valid_name(&a) && is_valid_name(&b), "{a} {b}");
        assert_ne!(a, b);
        assert_eq!(a.len(), PIPE_PREFIX.len() + NAME_HEX);
    }

    #[test]
    fn only_local_engine_pipe_names_are_valid() {
        let hex = "0123456789abcdef0123456789abcdef";
        assert!(is_valid_name(&format!("{PIPE_PREFIX}{hex}")));
        for bad in [
            String::new(),
            format!(r"\\server\pipe\nestwork-{hex}"),
            format!(r"\\?\pipe\nestwork-{hex}"),
            format!("{PIPE_PREFIX}{}", hex.to_uppercase()),
            format!("{PIPE_PREFIX}{}", &hex[1..]),
            format!("{PIPE_PREFIX}{hex}0"),
            format!("{PIPE_PREFIX}{}g", &hex[1..]),
            format!("{PIPE_PREFIX}{}\0", &hex[1..]),
            format!(r"\\.\pipe\rayfish{hex}"),
            format!(r"\\.\pipe\nestwork-..\{}", &hex[3..]),
        ] {
            assert!(!is_valid_name(&bad), "{bad:?}");
        }
    }

    #[test]
    fn whoami_output_parses_and_odd_output_is_refused() {
        let out = format!("\"desktop-1\\alice\",\"{SID}\"\r\n");
        assert_eq!(parse_whoami(out.as_bytes()).as_deref(), Some(SID));
        // Non-UTF-8 account names do not matter.
        let mut raw = b"\"desktop-1\\\xe9l\xe8ve\",\"".to_vec();
        raw.extend_from_slice(SID.as_bytes());
        raw.extend_from_slice(b"\"\r\n\r\n");
        assert_eq!(parse_whoami(&raw).as_deref(), Some(SID));
        for bad in [
            "",
            "\"desktop-1\\alice\"",
            "\"desktop-1\\alice\",\"S-1-\"",
            "\"a\",\"S-1-5-21-1)(A;;GA;;;WD\"",
            "\"a\",\"S-1-5--1\"",
            "\"a\",\"X-1-5-21\"",
        ] {
            assert_eq!(parse_whoami(bad.as_bytes()), None, "{bad:?}");
        }
        let long = format!("\"a\",\"S-1-5{}\"", "-1".repeat(100));
        assert_eq!(parse_whoami(long.as_bytes()), None);
    }

    #[test]
    fn a_sid_that_is_not_a_sid_never_reaches_the_sddl() {
        for bad in ["WD", "S-1-5-21-1)(A;;GA;;;WD)", "", "S-1-1-0;"] {
            assert!(security_descriptor(bad).is_err(), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn a_pipe_that_exists_already_is_never_shared() {
        let name = random_name().unwrap();
        let first = Listener::bind(&name).await.unwrap();
        let msg = Listener::bind(&name).await.unwrap_err().to_string();
        assert!(msg.contains("another process already has a pipe"), "{msg}");
        assert!(msg.contains("nestwork daemon"), "{msg}");
        // The first one still serves.
        let (c, s) = tokio::join!(
            Stream::connect(&name, Duration::from_secs(2)),
            first.accept()
        );
        let (c, (s, ())) = (c.unwrap(), s.unwrap());
        assert_eq!(c.server_process_id().unwrap(), std::process::id());
        assert_eq!(s.client_process_id().unwrap(), std::process::id());
    }

    #[tokio::test]
    async fn bind_and_connect_refuse_names_that_are_not_engine_pipes() {
        let bad = r"\\.\pipe\not-nestwork";
        assert!(Listener::bind(bad).await.is_err());
        let err = Stream::connect(bad, Duration::from_millis(100))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn connecting_to_a_missing_pipe_is_not_found_at_once() {
        let t = std::time::Instant::now();
        let err = Stream::connect(&random_name().unwrap(), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound, "{err}");
        assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    }

    /// A reply written just before the server drops its end still arrives:
    /// no flush, no linger (module docs).
    #[tokio::test]
    async fn bytes_written_before_a_drop_are_delivered() {
        let name = random_name().unwrap();
        let l = Listener::bind(&name).await.unwrap();
        let (c, s) = tokio::join!(Stream::connect(&name, Duration::from_secs(2)), l.accept());
        let (mut c, (mut s, ())) = (c.unwrap(), s.unwrap());
        s.write_all(b"hello").await.unwrap();
        s.flush().await.unwrap();
        drop(s);
        let mut got = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut got))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, b"hello");
    }

    fn run_dir() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let run = t.path().join("run");
        private_fs::ensure_private_dir(&run).unwrap();
        (t, run)
    }

    #[test]
    fn record_round_trips_and_is_removed_only_while_ours() {
        let (_t, run) = run_dir();
        let path = run.join("control.pipe");
        assert_eq!(PipeRecord::read(&path).unwrap(), None);
        let rec = PipeRecord {
            name: random_name().unwrap(),
            pid: 42,
            proof: Proof::random().unwrap(),
        };
        rec.write(&path).unwrap();
        assert_eq!(PipeRecord::read(&path).unwrap(), Some(rec.clone()));
        // A msgpack named map.
        let raw = std::fs::read(&path).unwrap();
        assert!(raw.windows(4).any(|w| w == b"name"), "{raw:?}");
        // The proof is never shown.
        let shown = format!("{rec:?}");
        assert!(shown.contains("Proof(..)"), "{shown}");
        let hex: String = rec.proof.as_bytes()[..4]
            .iter()
            .map(|b| format!("{b}"))
            .collect::<Vec<_>>()
            .join(", ");
        assert!(!shown.contains(&hex), "{shown}");
        PipeRecord::remove_if_named(&path, &random_name().unwrap());
        assert!(path.exists(), "another engine's record stays");
        PipeRecord::remove_if_named(&path, &rec.name);
        assert!(!path.exists());
    }

    #[test]
    fn damaged_or_oversized_records_are_refused() {
        let (_t, run) = run_dir();
        let path = run.join("control.pipe");
        let not_ours = PipeRecord {
            name: r"\\server\pipe\x".into(),
            pid: 1,
            proof: Proof::random().unwrap(),
        };
        let bytes = rmp_serde::to_vec_named(&not_ours).unwrap();
        for body in [b"\xc1garbage".to_vec(), Vec::new(), bytes] {
            crate::identity::private_fs::write_private_file_atomic(&path, &body).unwrap();
            let msg = PipeRecord::read(&path).unwrap_err().to_string();
            assert!(msg.contains("damaged"), "{msg}");
            assert!(!msg.contains("server"), "file text is not echoed: {msg}");
        }
        crate::identity::private_fs::write_private_file_atomic(
            &path,
            &vec![0x90; MAX_RECORD as usize + 1],
        )
        .unwrap();
        let msg = PipeRecord::read(&path).unwrap_err().to_string();
        assert!(msg.contains("too large"), "{msg}");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let msg = PipeRecord::read(&path).unwrap_err().to_string();
        assert!(msg.contains("not a regular file"), "{msg}");
    }
    /// I2 (d): a record without the proof, or with a proof of another
    /// length, is damaged: never a record to trust with the pid alone.
    #[test]
    fn record_without_a_proof_or_with_a_wrong_length_is_damaged() {
        #[derive(Serialize)]
        struct Old {
            name: String,
            pid: u32,
        }
        #[derive(Serialize)]
        struct Odd {
            name: String,
            pid: u32,
            proof: Vec<u8>,
        }
        let (_t, run) = run_dir();
        let path = run.join("control.pipe");
        let name = random_name().unwrap();
        let mut bodies = vec![
            rmp_serde::to_vec_named(&Old {
                name: name.clone(),
                pid: 1,
            })
            .unwrap(),
        ];
        for len in [0, 1, PROOF_LEN - 1, PROOF_LEN + 1, 64] {
            bodies.push(
                rmp_serde::to_vec_named(&Odd {
                    name: name.clone(),
                    pid: 1,
                    proof: vec![7; len],
                })
                .unwrap(),
            );
        }
        for body in bodies {
            crate::identity::private_fs::write_private_file_atomic(&path, &body).unwrap();
            let msg = PipeRecord::read(&path).unwrap_err().to_string();
            assert!(msg.contains("damaged"), "{} bytes: {msg}", body.len());
        }
        // The control: the same shape with 32 bytes reads.
        let ok = rmp_serde::to_vec_named(&Odd {
            name: name.clone(),
            pid: 1,
            proof: vec![7; PROOF_LEN],
        })
        .unwrap();
        crate::identity::private_fs::write_private_file_atomic(&path, &ok).unwrap();
        let rec = PipeRecord::read(&path).unwrap().unwrap();
        assert!(rec.proof.matches(&[7; PROOF_LEN]));
    }

    #[test]
    fn proofs_are_random_and_match_only_themselves() {
        let a = Proof::random().unwrap();
        let b = Proof::random().unwrap();
        assert_ne!(a.as_bytes(), b.as_bytes());
        assert!(a.matches(a.as_bytes()));
        assert!(!a.matches(b.as_bytes()));
        for i in [0, 17, PROOF_LEN - 1] {
            let mut near = *a.as_bytes();
            near[i] ^= 1;
            assert!(!a.matches(&near), "one bit off at {i}");
        }
        assert_eq!(format!("{a:?}"), "Proof(..)");
    }

    /// The pipe server, on a thread of its own (impersonation is per
    /// thread): accept one client, read its one byte, impersonate it, and
    /// open `probe` as the client. Returns that open's OS error, if any.
    fn impersonating_server(name: &str, probe: PathBuf) -> std::thread::JoinHandle<Option<i32>> {
        use std::io::Read as _;

        let mut opts = PipeListenerOptions::new();
        opts.path = Cow::Owned(U16CString::from_str(name).unwrap());
        opts.mode = PipeMode::Bytes;
        opts.accept_remote = false;
        let listener = opts.create_duplex::<pipe_mode::Bytes>().unwrap();
        std::thread::spawn(move || {
            let mut conn = listener.accept().unwrap();
            // A server impersonates the sender of the last message it read.
            let mut b = [0u8; 1];
            conn.read_exact(&mut b).unwrap();
            let guard = conn.impersonate_client().unwrap();
            let opened = std::fs::File::open(&probe);
            drop(guard);
            opened.err().map(|e| e.raw_os_error().unwrap_or(-1))
        })
    }

    /// I1: what a pipe server can do with our client end. With the
    /// identification level ([`open_client`]) it can impersonate us only to
    /// learn who we are: opening a file as us fails with
    /// `ERROR_BAD_IMPERSONATION_LEVEL`. The control: `interprocess`'s own
    /// client open (no quality of service) lets the same server open the
    /// file as us. Our own user and a file in our temp dir: nothing leaves
    /// this account.
    #[test]
    fn a_pipe_server_can_identify_our_client_but_not_act_as_it() {
        use std::io::Write as _;

        use interprocess::os::windows::named_pipe::DuplexPipeStream as SyncStream;

        /// `ERROR_BAD_IMPERSONATION_LEVEL` (winerror.h).
        const ERROR_BAD_IMPERSONATION_LEVEL: i32 = 1346;

        let t = tempfile::Builder::new().prefix("nw").tempdir().unwrap();
        let probe = t.path().join("probe");
        std::fs::write(&probe, b"x").unwrap();

        // Ours: identification only.
        let name = random_name().unwrap();
        let server = impersonating_server(&name, probe.clone());
        let mut ours = open_client(&name).unwrap();
        ours.write_all(b"?").unwrap();
        assert_eq!(
            server.join().unwrap(),
            Some(ERROR_BAD_IMPERSONATION_LEVEL),
            "the server acted as our client"
        );

        // The control: interprocess's client, impersonation level.
        let name = random_name().unwrap();
        let server = impersonating_server(&name, probe.clone());
        let mut theirs =
            SyncStream::<pipe_mode::Bytes>::connect_by_path(U16CString::from_str(&name).unwrap())
                .unwrap();
        theirs.write_all(b"?").unwrap();
        assert_eq!(
            server.join().unwrap(),
            None,
            "the control should let the server open the file as us"
        );
    }

    /// I1: `Stream::connect` uses the identification-level open and still
    /// carries bytes both ways (tokio, overlapped).
    #[tokio::test]
    async fn connect_round_trips_over_the_identification_level_open() {
        let name = random_name().unwrap();
        let l = Listener::bind(&name).await.unwrap();
        let (c, s) = tokio::join!(Stream::connect(&name, Duration::from_secs(2)), l.accept());
        let (mut c, (mut s, ())) = (c.unwrap(), s.unwrap());
        c.write_all(b"ping").await.unwrap();
        let mut got = [0u8; 4];
        s.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"ping");
        s.write_all(b"pong").await.unwrap();
        c.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"pong");
        assert_eq!(c.server_process_id().unwrap(), std::process::id());
        assert_eq!(s.client_process_id().unwrap(), std::process::id());
    }

    /// I1: a pipe with no free instance is retried until the deadline, then
    /// `TimedOut` (which the client reports as a timeout); an instance that
    /// frees up within the deadline is taken.
    #[tokio::test]
    async fn busy_pipe_is_retried_until_the_deadline() {
        let name = random_name().unwrap();
        let l = Listener::bind(&name).await.unwrap();
        // The only instance: taken by a client the engine has not accepted.
        let _first = Stream::connect(&name, Duration::from_secs(2))
            .await
            .unwrap();

        let wait = Duration::from_millis(300);
        let t = Instant::now();
        let err = Stream::connect(&name, wait).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");
        assert!(t.elapsed() >= wait, "gave up early: {:?}", t.elapsed());
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());

        // `accept` takes the first client and makes the next instance.
        let second = tokio::spawn({
            let name = name.clone();
            async move { Stream::connect(&name, Duration::from_secs(5)).await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!second.is_finished(), "the pipe was not busy");
        let _accepted = l.accept().await.unwrap();
        let second = tokio::time::timeout(Duration::from_secs(5), second)
            .await
            .unwrap()
            .unwrap();
        assert!(second.is_ok(), "{second:?}");
    }
}
