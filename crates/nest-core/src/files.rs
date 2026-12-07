//! Remote directory listing and bounded file reads over SFTP. Slice S4.
//!
//! Runs on an [`SshSession`] (S3): [`Sftp::start`] opens the `sftp` subsystem,
//! then [`Sftp::list`] and [`Sftp::read`] can be called any number of times.
//! [`list`] and [`read`] are one-shot shortcuts.
//!
//! Whole account, no fake jail (plan §11 Q3): `..` and absolute paths are
//! sent as given; the SSH login user's rights are the boundary.
//! `~`, `~/…`, an empty path and relative paths are resolved against the
//! remote home, which is the server's `realpath(".")`. `~user` is not
//! expanded (it is a relative name like any other).
//!
//! Everything the server sends is hostile input:
//! - every SFTP request has a reply deadline (russh-sftp `request_timeout`),
//!   and every call has an outer deadline on top;
//! - incoming packets are capped at 256 KiB (russh-sftp `max_packet_len`);
//! - a listing stops reading at `max_entries` (default 5 000) and says it is
//!   truncated; each name is kept to [`MAX_NAME_BYTES`];
//! - a read asks for at most `max_bytes + 1` bytes in 32 KiB requests, never
//!   trusts the size the server reports, and rejects replies longer than asked;
//! - any failure (session dropped, timeout, bad packet) is an `Err`: partial
//!   content is never returned as if it were complete.
//!
//! **Non-UTF-8 names are lossy.** russh-sftp 4.0.0 (without its `raw-string`
//! feature, which the workspace does not enable) decodes every SFTP string with
//! `String::from_utf8_lossy`: invalid bytes become U+FFFD before we see them.
//! [`Entry::name_lossy`] marks such names; they cannot be opened by name.
//! The remote home path has the same limit.
//!
//! Names and paths may contain newlines, escape sequences or bidi controls:
//! show them with [`escape_text`], never raw.

use std::fmt::Write as _;
use std::future::Future;
use std::time::Duration;

use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::{Config, RawSftpSession};
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpHandle, StatusCode};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::error::{NestError, Result};
use crate::ssh::SshSession;

/// Most entries a listing returns by default.
pub const DEFAULT_MAX_ENTRIES: usize = 5_000;
/// Most bytes a read returns by default (1 MiB).
pub const DEFAULT_MAX_BYTES: u64 = 1 << 20;
/// A NUL byte in this many leading bytes makes a file binary.
pub const BINARY_SNIFF_LEN: usize = 8 * 1024;
/// Longest name kept per entry; longer names are cut and marked lossy.
/// (Real file systems stop at 255 bytes per name.)
pub const MAX_NAME_BYTES: usize = 1024;
/// Reply deadline for each SFTP request.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Outer deadline for a whole listing, and the base of a read's deadline.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(60);
/// Slowest link a read's deadline allows for: `deadline + max_bytes / this`.
pub const MIN_READ_THROUGHPUT: u64 = 256 * 1024;

/// Bytes asked per read request (OpenSSH serves up to 256 KiB).
const READ_CHUNK: u32 = 32 * 1024;
/// Largest SFTP packet accepted from the server.
const MAX_PACKET_LEN: u32 = 256 * 1024;
/// Empty `readdir` replies tolerated before the server is called broken.
const MAX_EMPTY_BATCHES: usize = 8;

/// Deadlines of an [`Sftp`] client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilesOptions {
    /// Reply deadline for each SFTP request (whole seconds, rounded up, ≥ 1 s).
    pub request_timeout: Duration,
    /// Outer deadline for starting the session and for a whole listing;
    /// a read gets this plus `max_bytes / MIN_READ_THROUGHPUT` seconds.
    pub deadline: Duration,
}

impl Default for FilesOptions {
    fn default() -> Self {
        Self {
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            deadline: DEFAULT_DEADLINE,
        }
    }
}

/// What an entry is. Symlinks are reported as such, never followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    Dir,
    File,
    Symlink,
    /// Socket, FIFO, device, or a type the server did not report.
    Other,
}

impl EntryKind {
    /// From a POSIX `st_mode` (type bits `0o170000`).
    pub fn from_mode(mode: Option<u32>) -> Self {
        match mode.map(|m| m & 0o170_000) {
            Some(0o040_000) => EntryKind::Dir,
            Some(0o100_000) => EntryKind::File,
            Some(0o120_000) => EntryKind::Symlink,
            _ => EntryKind::Other,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            EntryKind::Dir => "dir",
            EntryKind::File => "file",
            EntryKind::Symlink => "symlink",
            EntryKind::Other => "other",
        }
    }
}

/// One directory entry, as the server reported it (`lstat` view).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    /// The name, unescaped. May hold any character except `/` and NUL:
    /// display it with [`escape_text`].
    pub name: String,
    /// The name is not the exact remote bytes: it was not UTF-8 (shown
    /// lossy, U+FFFD) or longer than [`MAX_NAME_BYTES`] (cut). Also set for
    /// a valid name that contains U+FFFD itself.
    pub name_lossy: bool,
    pub kind: EntryKind,
    /// Size in bytes, if the server sent it.
    pub size: Option<u64>,
    /// Modification time, seconds since the Unix epoch (UTC).
    pub mtime: Option<u32>,
    /// Permission bits (`mode & 0o7777`), without the type bits.
    pub mode: Option<u32>,
}

impl Entry {
    fn new(name: String, attrs: &FileAttributes) -> Self {
        let (name, cut) = cap_name(name);
        Self {
            name_lossy: cut || name.contains('\u{FFFD}'),
            name,
            kind: EntryKind::from_mode(attrs.permissions),
            size: attrs.size,
            mtime: attrs.mtime,
            mode: attrs.permissions.map(|p| p & 0o7777),
        }
    }
}

/// A directory listing: dirs first, then by name (byte order).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Listing {
    /// The path that was listed, after `~`/relative resolution (not canonical).
    pub path: String,
    pub entries: Vec<Entry>,
    /// The directory has more entries than were returned.
    pub truncated: bool,
}

/// The first bytes of a remote file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileContent {
    /// The path that was read, after `~`/relative resolution.
    pub path: String,
    /// At most `max_bytes` bytes from offset 0.
    pub bytes: Vec<u8>,
    /// The file has more than `max_bytes` bytes.
    pub truncated: bool,
    /// A NUL byte in the first [`BINARY_SNIFF_LEN`] bytes.
    pub is_binary: bool,
    /// Size the server reported when the file was opened (informational).
    pub size: Option<u64>,
}

/// List `path` on the session's peer (opens and closes one SFTP channel).
pub async fn list(session: &SshSession, path: &str) -> Result<Listing> {
    Sftp::start(session)
        .await?
        .list(path, DEFAULT_MAX_ENTRIES)
        .await
}

/// Read at most `max_bytes` of `path` on the session's peer.
pub async fn read(session: &SshSession, path: &str, max_bytes: u64) -> Result<FileContent> {
    Sftp::start(session).await?.read(path, max_bytes).await
}

/// An SFTP client on one channel. Dropping it closes the channel.
pub struct Sftp {
    raw: RawSftpSession,
    label: String,
    opts: FilesOptions,
}

impl std::fmt::Debug for Sftp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sftp")
            .field("peer", &self.label)
            .field("opts", &self.opts)
            .finish_non_exhaustive()
    }
}

impl Sftp {
    /// Open the `sftp` subsystem on `session` with default deadlines.
    pub async fn start(session: &SshSession) -> Result<Self> {
        Self::start_with(session, FilesOptions::default()).await
    }

    pub async fn start_with(session: &SshSession, opts: FilesOptions) -> Result<Self> {
        let stream = session.open_subsystem("sftp").await?;
        Self::over_stream(stream, session.peer().label(), opts).await
    }

    /// SFTP over any byte stream (a subsystem channel, or a pipe in tests).
    /// `label` names the peer in messages; it must already be sanitized.
    pub async fn over_stream<S>(
        stream: S,
        label: impl Into<String>,
        opts: FilesOptions,
    ) -> Result<Self>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let cfg = Config {
            max_packet_len: MAX_PACKET_LEN,
            request_timeout_secs: whole_secs(opts.request_timeout),
            ..Config::default()
        };
        let sftp = Self {
            raw: RawSftpSession::new_with_config(stream, cfg),
            label: label.into(),
            opts,
        };
        sftp.bounded("starting SFTP", opts.deadline, async {
            sftp.raw
                .init()
                .await
                .map(drop)
                .map_err(|e| sftp.map_err(e, ""))
        })
        .await?;
        Ok(sftp)
    }

    /// The remote home directory (`realpath(".")`).
    pub async fn home(&self) -> Result<String> {
        self.bounded(
            "finding the home folder",
            self.opts.deadline,
            self.home_inner(),
        )
        .await
    }

    async fn home_inner(&self) -> Result<String> {
        let name = self
            .raw
            .realpath(".")
            .await
            .map_err(|e| self.map_err(e, "."))?;
        match name.files.into_iter().next() {
            Some(f) if !f.filename.is_empty() => Ok(f.filename),
            _ => Err(NestError::Protocol(format!(
                "{:?} sent no home folder",
                self.label
            ))),
        }
    }

    async fn resolve(&self, path: &str) -> Result<String> {
        if path.starts_with('/') {
            return Ok(path.to_owned());
        }
        Ok(resolve_against(&self.home_inner().await?, path))
    }

    /// List the directory at `path`: at most `max_entries` entries, dirs
    /// first then by name, `.` and `..` left out. A path that is not a
    /// directory lists as that one entry (like `ls file`).
    pub async fn list(&self, path: &str, max_entries: usize) -> Result<Listing> {
        self.bounded("listing a folder", self.opts.deadline, async {
            let full = self.resolve(path).await?;
            let handle = match self.raw.opendir(full.as_str()).await {
                Ok(h) => h.handle,
                // OpenSSH answers ENOTDIR with "no such file": look at what is there.
                Err(SftpError::Status(s)) if s.status_code == StatusCode::NoSuchFile => {
                    return self.list_non_dir(full).await;
                }
                Err(e) => return Err(self.map_err(e, &full)),
            };
            let result = self.read_dir(&handle, &full, max_entries).await;
            let _ = self.raw.close(handle).await;
            let (mut entries, truncated) = result?;
            sort_entries(&mut entries);
            Ok(Listing {
                path: full,
                entries,
                truncated,
            })
        })
        .await
    }

    async fn read_dir(
        &self,
        handle: &SftpHandle,
        full: &str,
        max_entries: usize,
    ) -> Result<(Vec<Entry>, bool)> {
        let mut entries = Vec::new();
        let mut empty_batches = 0;
        loop {
            let batch = match self.raw.readdir(handle.clone()).await {
                Ok(name) => name.files,
                Err(SftpError::Status(s)) if s.status_code == StatusCode::Eof => {
                    return Ok((entries, false));
                }
                Err(e) => return Err(self.map_err(e, full)),
            };
            if batch.is_empty() {
                empty_batches += 1;
                if empty_batches > MAX_EMPTY_BATCHES {
                    return Err(NestError::Protocol(format!(
                        "{:?} keeps sending empty folder batches for {}",
                        self.label,
                        escape_text(full)
                    )));
                }
                continue;
            }
            for f in batch {
                if f.filename == "." || f.filename == ".." {
                    continue;
                }
                if entries.len() >= max_entries {
                    return Ok((entries, true));
                }
                entries.push(Entry::new(f.filename, &f.attrs));
            }
        }
    }

    async fn list_non_dir(&self, full: String) -> Result<Listing> {
        let attrs = self
            .raw
            .lstat(full.as_str())
            .await
            .map_err(|e| self.map_err(e, &full))?
            .attrs;
        let base = full
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default();
        let name = if base.is_empty() {
            full.clone()
        } else {
            base.to_owned()
        };
        Ok(Listing {
            entries: vec![Entry::new(name, &attrs)],
            path: full,
            truncated: false,
        })
    }

    /// Read at most `max_bytes` bytes of the file at `path` from offset 0.
    pub async fn read(&self, path: &str, max_bytes: u64) -> Result<FileContent> {
        let deadline = self
            .opts
            .deadline
            .saturating_add(Duration::from_secs(max_bytes / MIN_READ_THROUGHPUT));
        self.bounded("reading a file", deadline, async {
            let full = self.resolve(path).await?;
            let handle = self
                .raw
                .open(full.as_str(), OpenFlags::READ, FileAttributes::empty())
                .await
                .map_err(|e| self.map_err(e, &full))?
                .handle;
            let result = self.read_open(&handle, &full, max_bytes).await;
            let _ = self.raw.close(handle).await;
            let (bytes, truncated, size) = result?;
            let sniff = &bytes[..bytes.len().min(BINARY_SNIFF_LEN)];
            Ok(FileContent {
                is_binary: sniff.contains(&0),
                path: full,
                bytes,
                truncated,
                size,
            })
        })
        .await
    }

    async fn read_open(
        &self,
        handle: &SftpHandle,
        full: &str,
        max_bytes: u64,
    ) -> Result<(Vec<u8>, bool, Option<u64>)> {
        let attrs = self
            .raw
            .fstat(handle.clone())
            .await
            .map_err(|e| self.map_err(e, full))?
            .attrs;
        if EntryKind::from_mode(attrs.permissions) == EntryKind::Dir {
            return Err(NestError::Io(std::io::Error::new(
                std::io::ErrorKind::IsADirectory,
                format!("{} is a folder; use `nestwork ls`", escape_text(full)),
            )));
        }
        // One byte past the cap tells "exactly max" from "more than max".
        let want = max_bytes.saturating_add(1);
        // The reported size is a hint only: never allocate more than 1 MiB up front.
        let hint = attrs.size.unwrap_or(0).min(want).min(1 << 20);
        let mut buf = Vec::with_capacity(usize::try_from(hint).unwrap_or(0));
        let mut offset = 0u64;
        while offset < want {
            let len = (want - offset).min(u64::from(READ_CHUNK)) as u32;
            match self.raw.read(handle.clone(), offset, len).await {
                Ok(data) => {
                    let n = data.data.len();
                    if n == 0 || n > len as usize {
                        return Err(NestError::Protocol(format!(
                            "{:?} answered a {len}-byte read with {n} bytes",
                            self.label
                        )));
                    }
                    buf.extend_from_slice(&data.data);
                    offset += n as u64;
                }
                Err(SftpError::Status(s)) if s.status_code == StatusCode::Eof => break,
                Err(e) => return Err(self.map_err(e, full)),
            }
        }
        let truncated = offset > max_bytes;
        buf.truncate(usize::try_from(max_bytes).unwrap_or(usize::MAX));
        Ok((buf, truncated, attrs.size))
    }

    async fn bounded<T>(
        &self,
        op: &str,
        deadline: Duration,
        fut: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        match tokio::time::timeout(deadline, fut).await {
            Ok(r) => r,
            Err(_) => Err(NestError::Timeout {
                op: format!("{op} on {:?}", self.label),
                after: deadline,
            }),
        }
    }

    /// Map an SFTP error. The server's free-text message is dropped (peer
    /// text); `path` is shown escaped.
    fn map_err(&self, e: SftpError, path: &str) -> NestError {
        let shown = escape_text(path);
        match e {
            SftpError::Status(s) => match s.status_code {
                StatusCode::NoSuchFile => NestError::NotFound { path: shown },
                StatusCode::PermissionDenied => NestError::PermissionDenied { path: shown },
                code => {
                    NestError::Protocol(format!("{:?} answered \"{code}\" for {shown}", self.label))
                }
            },
            SftpError::Timeout => NestError::Timeout {
                op: format!("SFTP request to {:?}", self.label),
                after: Duration::from_secs(whole_secs(self.opts.request_timeout)),
            },
            SftpError::IO(_) => self.closed(),
            // russh-sftp 4.0.0 has no variant for "the stream ended": a pending
            // request gets `UnexpectedBehavior("sender dropped")`, a new one
            // `UnexpectedBehavior("session closed")` (client/rawsession.rs), and a
            // dead write half a "SendError"/"RecvError" text. Matching the text
            // is tied to that pinned version; guarded by the tests
            // `session_dropped_mid_read_is_an_error_not_partial_content` and
            // `ssh_connection_dropped_before_read_is_an_error` (tests/files.rs).
            SftpError::UnexpectedBehavior(m)
                if m.contains("session closed")
                    || m.contains("sender dropped")
                    || m.starts_with("SendError")
                    || m.starts_with("RecvError") =>
            {
                self.closed()
            }
            SftpError::UnexpectedBehavior(_) | SftpError::UnexpectedPacket => {
                NestError::Protocol(format!("{:?} sent an unexpected SFTP reply", self.label))
            }
            SftpError::Limited(m) => NestError::Protocol(format!(
                "SFTP limit with {:?}: {}",
                self.label,
                escape_text(&m)
            )),
        }
    }

    fn closed(&self) -> NestError {
        NestError::PeerOffline {
            peer: format!("{:?} (the SFTP session closed)", self.label),
        }
    }
}

/// `~`, `~/x`, `""` and relative paths against `home`; absolute paths as given.
pub fn resolve_against(home: &str, path: &str) -> String {
    if path.starts_with('/') {
        return path.to_owned();
    }
    let rest = match path {
        "" | "~" => return home.to_owned(),
        p => p.strip_prefix("~/").unwrap_or(p),
    };
    if rest.is_empty() {
        return home.to_owned();
    }
    if home.ends_with('/') {
        format!("{home}{rest}")
    } else {
        format!("{home}/{rest}")
    }
}

/// Dirs first, then by name (byte order: stable, locale-free).
pub fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        (a.kind != EntryKind::Dir)
            .cmp(&(b.kind != EntryKind::Dir))
            .then_with(|| a.name.cmp(&b.name))
    });
}

fn cap_name(mut name: String) -> (String, bool) {
    if name.len() <= MAX_NAME_BYTES {
        return (name, false);
    }
    let mut cut = MAX_NAME_BYTES;
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    name.truncate(cut);
    (name, true)
}

fn whole_secs(d: Duration) -> u64 {
    let secs = d.as_secs() + u64::from(d.subsec_nanos() > 0);
    secs.max(1)
}

/// True for characters that must not reach a terminal raw: C0/C1 controls,
/// DEL, bidi embeddings/overrides/isolates and marks, zero-width characters,
/// line/paragraph separators and the BOM.
pub fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// One-line, terminal-safe form of a remote name or path. Backslash becomes
/// `\\`, `\n` `\r` `\t` stay readable, every other unsafe character becomes
/// `\xNN` or `\u{NNNN}`. Reversible, so two different names never look alike
/// through escaping.
pub fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if is_unsafe_char(c) && (c as u32) < 0x80 => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c if is_unsafe_char(c) => {
                let _ = write!(out, "\\u{{{:04x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: EntryKind) -> Entry {
        Entry {
            name: name.into(),
            name_lossy: false,
            kind,
            size: None,
            mtime: None,
            mode: None,
        }
    }

    #[test]
    fn resolve_tilde_relative_and_absolute() {
        let h = "/home/me";
        assert_eq!(resolve_against(h, ""), "/home/me");
        assert_eq!(resolve_against(h, "~"), "/home/me");
        assert_eq!(resolve_against(h, "~/"), "/home/me");
        assert_eq!(resolve_against(h, "~/Projects"), "/home/me/Projects");
        assert_eq!(resolve_against(h, "notes.md"), "/home/me/notes.md");
        assert_eq!(resolve_against(h, "../other"), "/home/me/../other");
        assert_eq!(resolve_against(h, "~bob/x"), "/home/me/~bob/x");
        assert_eq!(resolve_against(h, "/etc/hosts"), "/etc/hosts");
        assert_eq!(resolve_against("/", "x"), "/x");
    }

    #[test]
    fn kind_from_mode_type_bits() {
        assert_eq!(EntryKind::from_mode(Some(0o040_755)), EntryKind::Dir);
        assert_eq!(EntryKind::from_mode(Some(0o100_644)), EntryKind::File);
        assert_eq!(EntryKind::from_mode(Some(0o120_777)), EntryKind::Symlink);
        assert_eq!(EntryKind::from_mode(Some(0o140_755)), EntryKind::Other);
        assert_eq!(EntryKind::from_mode(None), EntryKind::Other);
    }

    #[test]
    fn dirs_first_then_bytewise_name() {
        let mut v = vec![
            entry("b", EntryKind::File),
            entry("z", EntryKind::Dir),
            entry("a", EntryKind::Symlink),
            entry("B", EntryKind::Dir),
        ];
        sort_entries(&mut v);
        let names: Vec<_> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["B", "z", "a", "b"]);
    }

    #[test]
    fn escape_is_terminal_safe_and_reversible() {
        assert_eq!(escape_text("plain name.txt"), "plain name.txt");
        assert_eq!(escape_text("日本語"), "日本語");
        assert_eq!(escape_text("a\nb\tc\rd"), "a\\nb\\tc\\rd");
        assert_eq!(escape_text("\x1b[31mred"), "\\x1b[31mred");
        assert_eq!(escape_text("\u{202E}txt.exe"), "\\u{202e}txt.exe");
        assert_eq!(escape_text("\u{9b}\u{7f}"), "\\u{009b}\\x7f");
        // A literal backslash-n differs from a newline.
        assert_eq!(escape_text("a\\nb"), "a\\\\nb");
        assert_ne!(escape_text("a\\nb"), escape_text("a\nb"));
        for s in ["\u{200B}", "\u{2066}", "\u{FEFF}", "\u{2028}", "\u{061C}"] {
            assert!(escape_text(s).starts_with("\\u{"), "{s:?}");
        }
    }

    #[test]
    fn long_names_are_cut_on_a_char_boundary_and_marked() {
        let attrs = FileAttributes::empty();
        let e = Entry::new("é".repeat(MAX_NAME_BYTES), &attrs);
        assert!(e.name.len() <= MAX_NAME_BYTES);
        assert!(e.name_lossy);
        let ok = Entry::new("x".repeat(MAX_NAME_BYTES), &attrs);
        assert!(!ok.name_lossy);
        assert!(Entry::new("bad\u{FFFD}".into(), &attrs).name_lossy);
    }

    #[test]
    fn whole_secs_rounds_up_with_floor_one() {
        assert_eq!(whole_secs(Duration::from_millis(1)), 1);
        assert_eq!(whole_secs(Duration::ZERO), 1);
        assert_eq!(whole_secs(Duration::from_millis(1500)), 2);
        assert_eq!(whole_secs(Duration::from_secs(15)), 15);
    }
}
