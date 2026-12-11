//! Files between your machines, through Rayfish's own file sharing (slice
//! F-1, like Tailscale's Taildrop). **High review.**
//!
//! What Rayfish v0.5.21 does, and what this module relies on:
//! - **Send** is one connection per file, as `ray send` does
//!   (rf:src/cli/files.rs:158-173). Unix: this process opens the file and
//!   passes the open descriptor with `SendFileFd` (SCM_RIGHTS,
//!   rf:src/cli/files.rs:175-230, rf:ray-proto/src/ipc.rs:2118-2148), so the
//!   root daemon never opens a path of ours; it refuses a path send
//!   (`SendFile`) from anyone but root (rf:src/daemon/ipc_dispatch.rs:72-78).
//!   Windows: `SendFileBegin` then 256 KiB `SendFileChunk`s and a final
//!   `done` chunk on the same pipe (rf:src/cli/files.rs:232-291); the service
//!   takes names of 1-255 bytes, chunks of at most 256 KiB, a non-final
//!   chunk never empty, at most 4 GiB in all, and waits 30 s for each chunk
//!   (rf:src/daemon/mesh/bootstrap.rs:1885-1945, 1712). Rayfish keeps only
//!   the file name's last component (rf:src/daemon/file_service.rs:1194-1201,
//!   1250-1256) and answers once the bytes are in its store: the offer is
//!   queued and delivered in the background
//!   (rf:src/daemon/file_service.rs:1288-1364). Sending needs operator
//!   rights (not an open read, rf:src/daemon/ipc_dispatch.rs:15-42).
//! - **List** (`ListFiles`, an open read) answers with the offers waiting
//!   here, the sends queued for an offline machine and the transfers that
//!   run or ended in the last minute (rf:src/daemon/file_service.rs:1750-1804,
//!   rf:src/daemon/transfers.rs:39-45). Peers appear as Rayfish's short id
//!   (10 hex, `fmt_short`).
//! - **Accept** (`AcceptFile`, operator rights) saves the file into the
//!   directory the request names; without one the daemon would use *its
//!   own* Downloads folder (rf:src/daemon/file_service/receive.rs:714-723),
//!   so, like `ray files accept` (rf:src/cli/files.rs:470-482), Nestwork
//!   always names this user's: `<home>/Downloads` ([`downloads_dir`]).
//!   Rayfish creates missing folders, and on Unix refuses a folder the
//!   caller does not own (rf:src/daemon/file_service/receive_dest.rs:136-142,
//!   313-346). The reply is `saved to <path>`
//!   (rf:src/daemon/file_service/receive.rs:342-381). Rayfish answers only
//!   when the whole file is saved; the receive runs in a task of its own and
//!   goes on if the caller stops waiting
//!   (rf:src/daemon/file_service.rs:1066-1078, receive.rs:208-210), so
//!   [`RayAdmin::accept_file`] waits [`ACCEPT_WAIT`] and then says whether
//!   the offer has left the waiting list ([`Accepted::Receiving`]).
//! - **Reject** (`RejectFile`, operator rights) drops the offer here; the
//!   sender is not told (rf:ray-proto/src/ipc.rs:327-332).
//! - **Cancel** (`CancelTransfer`, operator rights, F-2) stops a send from
//!   here that is queued, offered or moving
//!   ([`RayAdmin::cancel_transfer`]); Rayfish only drops this machine's
//!   copy, so a fetch already running may still finish
//!   (rf:src/daemon/file_service.rs:1700-1732). On a receive (F-3,
//!   [`RayAdmin::stop_receive`]) it stops the fetch and returns the offer
//!   to the queue when the receive task ends
//!   (rf:src/daemon/file_service.rs:1700-1712, 330-354);
//!   [`super::receive::cancel_receive`] then rejects it.
//! - **Receiving on its own** and marking received files as downloaded:
//!   [`super::receive`] (F-2).
//!
//! Every file name, peer and message from Rayfish is peer or daemon text:
//! cleaned and capped here ([`clean_text_max`], [`clean_message`]) before
//! anything shows it. Accept and reject send only an id that a fresh
//! `ListFiles` lists as waiting. Nothing here logs a file name or content
//! (sizes and ids only).

use std::path::{Path, PathBuf};
use std::time::Duration;

use ray_proto::ipc::{
    IpcMessage, OutboxFileInfo, PendingFileInfo, TransferFileInfo, TransferFileState,
};
use serde::{Deserialize, Serialize};

use super::client::{RayClient, Stage, transport_error, unexpected};
use super::model::{Machine, Overview, clean_message, clean_name, clean_text_max};
use super::mutate::{RayAdmin, refuse_id_spoof};
use crate::error::{NestError, Result};

/// Longest file name Rayfish's Windows service takes, in bytes
/// (rf:src/daemon/mesh/bootstrap.rs:1896-1899). Checked on every OS so a
/// name that one OS can send, the other can too.
pub const MAX_FILE_NAME_BYTES: usize = 255;

/// Largest file the Windows service takes through its pipe
/// (rf:src/daemon/mesh/bootstrap.rs:1712, 1921-1924).
pub const WINDOWS_MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Bytes per `SendFileChunk` (rf:src/cli/files.rs:236; the service's cap,
/// rf:src/daemon/mesh/bootstrap.rs:1893, 1917).
pub const SEND_CHUNK_BYTES: usize = 256 * 1024;

/// Base of a send's time limit; [`send_timeout`] adds time per byte.
pub const SEND_BASE_TIMEOUT: Duration = Duration::from_secs(30);

/// Slowest copy into Rayfish's store a send's time limit allows for.
pub const MIN_SEND_THROUGHPUT: u64 = 4 * 1024 * 1024;

/// How long an accept waits for Rayfish to say the file is saved.
pub const ACCEPT_WAIT: Duration = Duration::from_secs(30);

/// Rows kept per list of a `ListFiles` reply (Rayfish keeps at most 256
/// offers and 256 finished transfers, rf:src/daemon/file_service.rs:545,
/// rf:src/daemon/transfers.rs:45); past it the reading says it is cut.
pub const MAX_LISTED: usize = 512;

/// Longest file name shown (characters).
pub const MAX_SHOWN_NAME_CHARS: usize = 120;

/// Longest path shown (characters).
pub const MAX_SHOWN_PATH_CHARS: usize = 400;

/// Time limit of one send of `size` bytes: [`SEND_BASE_TIMEOUT`] plus one
/// second per [`MIN_SEND_THROUGHPUT`] bytes (rounded up). Saturates.
pub fn send_timeout(size: u64) -> Duration {
    SEND_BASE_TIMEOUT.saturating_add(Duration::from_secs(size.div_ceil(MIN_SEND_THROUGHPUT)))
}

/// The folder Nestwork asks Rayfish to save accepted files in:
/// `<home>/Downloads` (home: `HOME`, on Windows `USERPROFILE`). `None` when
/// the home is unknown or not absolute. Windows: a Downloads folder moved
/// elsewhere in its properties is not followed.
pub fn downloads_dir() -> Option<PathBuf> {
    downloads_in(std::env::home_dir())
}

/// Pure rule behind [`downloads_dir`].
pub fn downloads_in(home: Option<PathBuf>) -> Option<PathBuf> {
    home.filter(|h| h.is_absolute())
        .map(|h| h.join("Downloads"))
}

/// `12 B`, `1.5 KiB`, `3.2 MiB`, `4.0 GiB` (binary units, one decimal
/// past bytes).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

// ---------------------------------------------------------------------------
// Reading

/// The machine a Rayfish short id (or full id) names, when exactly one
/// machine's endpoint id starts with it. Ids shorter than Rayfish's short
/// id (10 hex) name nothing.
pub fn machine_for_peer<'a>(overview: &'a Overview, peer: &str) -> Option<&'a Machine> {
    let peer = peer.to_ascii_lowercase();
    if peer.len() < 10 || !peer.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut hits = overview
        .machines
        .iter()
        .filter(|m| m.endpoint_id.starts_with(&peer));
    match (hits.next(), hits.next()) {
        (Some(m), None) => Some(m),
        _ => None,
    }
}

/// A peer as Rayfish names it in the file lists, and the machine that is,
/// if this reading knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FilePeer {
    /// Rayfish's text (a short id), cleaned.
    pub id: String,
    /// The machine's full endpoint id, when one machine matches.
    pub key: Option<String>,
    /// That machine's name (cleaned, capped), when one matches.
    pub name: Option<String>,
}

impl FilePeer {
    fn of(peer: &str, overview: Option<&Overview>) -> FilePeer {
        let machine = overview.and_then(|o| machine_for_peer(o, peer));
        FilePeer {
            id: clean_name(peer),
            key: machine.map(|m| m.endpoint_id.clone()),
            name: machine.map(Machine::display_name),
        }
    }

    /// The machine's name, else Rayfish's id.
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}

/// A file a machine offers this one; nothing is fetched before it is
/// accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IncomingFile {
    /// What accept and reject name.
    pub id: u64,
    pub from: FilePeer,
    /// The sender's name for it (cleaned, capped).
    pub name: String,
    /// The size the sender claims.
    pub size: u64,
    /// Rayfish says the sender is another device of this Rayfish user.
    pub own_device: bool,
    /// F-2: its name (as the sender gave it, before cleaning) is a type
    /// Windows' shell acts on or holds bidirectional controls
    /// ([`super::receive::needs_ok`]): never accepted on its own.
    #[serde(skip)]
    pub needs_ok: bool,
}

/// A send queued until its machine is online.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueuedSend {
    pub id: u64,
    pub to: FilePeer,
    pub name: String,
    pub size: u64,
}

/// What Rayfish says a transfer is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    /// Outgoing: offered; the machine has not started fetching it.
    Offered,
    Transferring,
    Done,
    Failed,
}

impl TransferState {
    pub fn label(self) -> &'static str {
        match self {
            TransferState::Offered => "offered",
            TransferState::Transferring => "transferring",
            TransferState::Done => "done",
            TransferState::Failed => "failed",
        }
    }
}

/// One running or recently ended transfer (Rayfish keeps an ended one
/// listed for a minute).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Transfer {
    pub id: u64,
    /// Sent from this machine (else received).
    pub outgoing: bool,
    pub peer: FilePeer,
    pub name: String,
    pub size: u64,
    /// Bytes moved so far, never more than `size` here.
    pub transferred: u64,
    pub state: TransferState,
    /// Rayfish's reason, for a failed one (cleaned).
    pub error: Option<String>,
    /// Where Rayfish saved a received file (cleaned).
    pub saved_to: Option<String>,
    /// The same, exactly as Rayfish said it (F-2: marking and "Show in
    /// folder", which check it first). Never shown, never serialized.
    #[serde(skip)]
    pub destination: Option<PathBuf>,
}

impl Transfer {
    /// A transfer Rayfish can still cancel: a send from here that is
    /// offered or moving, or (F-3) a receive that is moving.
    pub fn can_cancel(&self) -> bool {
        matches!(
            self.state,
            TransferState::Offered | TransferState::Transferring
        )
    }
}

/// One `ListFiles` reading.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct FileQueues {
    /// Offers waiting for this machine to accept or reject.
    pub waiting: Vec<IncomingFile>,
    /// Sends from here waiting for their machine to come online.
    pub queued: Vec<QueuedSend>,
    pub transfers: Vec<Transfer>,
    /// A list had more than [`MAX_LISTED`] rows; the rest were dropped.
    pub truncated: bool,
}

impl FileQueues {
    /// Build from Rayfish's reply; `overview` names the peers.
    pub fn from_reply(
        files: Vec<PendingFileInfo>,
        outbox: Vec<OutboxFileInfo>,
        transfers: Vec<TransferFileInfo>,
        overview: Option<&Overview>,
    ) -> FileQueues {
        let truncated =
            files.len() > MAX_LISTED || outbox.len() > MAX_LISTED || transfers.len() > MAX_LISTED;
        FileQueues {
            waiting: files
                .into_iter()
                .take(MAX_LISTED)
                .map(|f| IncomingFile {
                    id: f.id,
                    from: FilePeer::of(&f.from, overview),
                    name: shown_name(&f.filename),
                    size: f.size,
                    own_device: f.own_device,
                    needs_ok: super::receive::needs_ok(&f.filename),
                })
                .collect(),
            queued: outbox
                .into_iter()
                .take(MAX_LISTED)
                .map(|f| QueuedSend {
                    id: f.id,
                    to: FilePeer::of(&f.peer, overview),
                    name: shown_name(&f.filename),
                    size: f.size,
                })
                .collect(),
            transfers: transfers
                .into_iter()
                .take(MAX_LISTED)
                .map(|t| Transfer {
                    id: t.id,
                    outgoing: t.outgoing,
                    peer: FilePeer::of(&t.peer, overview),
                    name: shown_name(&t.filename),
                    size: t.size,
                    transferred: t.transferred.min(t.size),
                    state: match t.state {
                        TransferFileState::Offered => TransferState::Offered,
                        TransferFileState::Transferring => TransferState::Transferring,
                        TransferFileState::Done => TransferState::Done,
                        TransferFileState::Failed => TransferState::Failed,
                    },
                    error: t.error.as_deref().map(clean_message),
                    saved_to: t
                        .destination
                        .as_deref()
                        .map(|p| shown_path(&p.to_string_lossy())),
                    destination: t.destination,
                })
                .collect(),
            truncated,
        }
    }

    /// The waiting offer with `id`.
    pub fn waiting_file(&self, id: u64) -> Option<&IncomingFile> {
        self.waiting.iter().find(|f| f.id == id)
    }
}

/// A peer-supplied file name for display: cleaned, capped.
pub fn shown_name(name: &str) -> String {
    clean_text_max(name, MAX_SHOWN_NAME_CHARS)
}

/// A daemon-supplied path for display: cleaned, capped.
pub fn shown_path(path: &str) -> String {
    clean_text_max(path, MAX_SHOWN_PATH_CHARS)
}

impl RayClient {
    /// `ListFiles` (an open read): the files waiting here, queued sends and
    /// transfers. `overview` names the peers (None: short ids only).
    pub async fn list_files(&self, overview: Option<&Overview>) -> Result<FileQueues> {
        match self.request("list files", IpcMessage::ListFiles).await? {
            IpcMessage::FileList {
                files,
                outbox,
                transfers,
            } => Ok(FileQueues::from_reply(files, outbox, transfers, overview)),
            _ => Err(unexpected("list files")),
        }
    }
}

// ---------------------------------------------------------------------------
// Sending

/// The name Rayfish gets for the file at `path`: its last component, as
/// `ray send` sends it (rf:src/cli/files.rs:188-191, 245-248). Refused
/// (nothing sent): no name, not valid text, more than
/// [`MAX_FILE_NAME_BYTES`] bytes, or a name a receiver refuses: `/`, `\`
/// or NUL in it, `.` or `..` (Rayfish declines those offers,
/// rf:src/daemon/file_service.rs:547-561).
pub fn file_name_for_send(path: &Path) -> Result<String> {
    let name = path
        .file_name()
        .ok_or_else(|| NestError::Usage(format!("{} names no file", path.display())))?;
    let name = name.to_str().ok_or_else(|| {
        NestError::Usage(format!(
            "{}: the file name is not valid text; rename the file to send it",
            path.display()
        ))
    })?;
    if name.len() > MAX_FILE_NAME_BYTES {
        return Err(NestError::Usage(format!(
            "{}: the file name is longer than {MAX_FILE_NAME_BYTES} bytes; rename the file to send it",
            path.display()
        )));
    }
    let why = if name.is_empty() {
        Some("it is empty")
    } else if name == "." || name == ".." {
        Some("`.` and `..` name a folder, not a file")
    } else if name.contains('\0') {
        Some("it contains a NUL character")
    } else if name.contains(['/', '\\']) {
        Some("it contains / or \\")
    } else {
        None
    };
    if let Some(why) = why {
        return Err(NestError::Usage(format!(
            "{}: a receiving machine refuses this file name ({why}); rename the file to send it",
            path.display()
        )));
    }
    Ok(name.to_owned())
}

/// One file Rayfish took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentFile {
    /// The name the receiver sees (cleaned for display).
    pub name: String,
    pub size: u64,
    /// Rayfish's answer (cleaned): `sending …` or `queued … for …`.
    pub message: String,
}

/// What an accept did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accepted {
    /// Rayfish saved the file. `path`: where, from its reply `saved to
    /// <path>` (cleaned), when the reply has that form; `message`: the
    /// whole reply (cleaned).
    Saved {
        path: Option<String>,
        message: String,
        /// The saved file exactly (F-2), when the reply names one inside
        /// the folder Nestwork asked for; it was then marked as downloaded
        /// ([`super::receive::mark_downloaded`]).
        file: Option<PathBuf>,
        /// The mark: written or already there (`Some(true)`), failed
        /// (`Some(false)`), or none (no `file`, or Linux).
        marked: Option<bool>,
    },
    /// No answer within the wait, and a new listing no longer shows the
    /// offer as waiting: Rayfish took it and is still receiving it.
    Receiving,
}

/// What follows one accept to its end (F-2): the receive Rayfish starts
/// for offer `name`/`size`/`peer` gets the next free transfer id above
/// `floor` (rf:src/daemon/file_service/receive.rs:213-260: the offer leaves
/// the queue and `register_receive` lists it under the sender's short id,
/// its file name and size). The engine marks the file it lists `Done` once
/// it is inside `folder` ([`super::receive`]). Sent by the app and the CLI
/// to the engine for a receive still running when their accept stopped
/// waiting (`FilesWatch`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptWatch {
    /// The offer's name as listed (cleaned, as transfers list it).
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub size: u64,
    /// The sender's short id, as Rayfish lists it.
    #[serde(default)]
    pub peer: String,
    /// The largest transfer id listed before the accept.
    #[serde(default)]
    pub floor: u64,
    /// The folder the accept named.
    #[serde(default)]
    pub folder: PathBuf,
}

/// The file in Rayfish's `saved to <path>` reply, exactly, when it is
/// directly inside `folder` (the folder the accept named).
pub fn saved_file_in(message: &str, folder: &Path) -> Option<PathBuf> {
    let file = PathBuf::from(
        message
            .strip_prefix("saved to ")
            .filter(|p| !p.is_empty())?,
    );
    (file.parent() == Some(folder)).then_some(file)
}

/// The path in Rayfish's `saved to <path>` reply (cleaned).
pub fn saved_path(message: &str) -> Option<String> {
    message
        .strip_prefix("saved to ")
        .filter(|p| !p.is_empty())
        .map(shown_path)
}

/// Resolve the machine a user names for a send: what `nestwork peers`
/// takes ([`Overview::find`]: hostname, short id, full id, mesh IPv6),
/// else a `.ray` name: `<host>.ray` like `<host>`, and
/// `<host>.<network>.ray` as the machine named `<host>` on that network.
pub fn find_machine_for_send<'a>(overview: &'a Overview, name: &str) -> Result<&'a Machine> {
    let first = match overview.find(name) {
        Ok(m) => return Ok(m),
        Err(e) => e,
    };
    let lower = name.trim().to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".ray") else {
        return Err(first);
    };
    match stem.split_once('.') {
        None => overview.find(stem),
        Some((host, network)) => {
            let hits: Vec<&Machine> = overview
                .machines
                .iter()
                .filter(|m| {
                    m.networks.iter().any(|n| {
                        n.name.eq_ignore_ascii_case(network)
                            && n.hostname
                                .as_deref()
                                .or(m.hostname.as_deref())
                                .is_some_and(|h| h.eq_ignore_ascii_case(host))
                    })
                })
                .collect();
            match hits.as_slice() {
                [one] => Ok(one),
                [] => Err(first),
                many => Err(NestError::AmbiguousPeer {
                    name: clean_name(name),
                    matches: many.iter().map(|m| m.label()).collect(),
                }),
            }
        }
    }
}

/// An open file Nestwork sends: checked to be a regular file on the open
/// handle.
struct Opened {
    file: tokio::fs::File,
    name: String,
    size: u64,
}

/// Open `path` for reading. Unix: with `O_NONBLOCK`, so a FIFO swapped in
/// after the by-path check cannot hang the open waiting for a writer; the
/// flag is cleared again once the handle is a regular file (anything else
/// is refused by the caller's check on the handle).
#[cfg(unix)]
async fn open_read(path: &Path) -> std::io::Result<tokio::fs::File> {
    use rustix::fs::{Mode, OFlags};
    let path = path.to_owned();
    let file = tokio::task::spawn_blocking(move || -> std::io::Result<std::fs::File> {
        let fd = rustix::fs::open(
            &path,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let file = std::fs::File::from(fd);
        if file.metadata()?.is_file() {
            let flags = rustix::fs::fcntl_getfl(&file)?;
            rustix::fs::fcntl_setfl(&file, flags.difference(OFlags::NONBLOCK))?;
        }
        Ok(file)
    })
    .await
    .map_err(std::io::Error::other)??;
    Ok(tokio::fs::File::from_std(file))
}

/// Open `path` for reading. Windows: a plain open (named pipes live under
/// `\\.\pipe\`, not in a folder a file could be swapped in); the caller
/// re-checks the handle.
#[cfg(windows)]
async fn open_read(path: &Path) -> std::io::Result<tokio::fs::File> {
    tokio::fs::File::open(path).await
}

/// Open `path` as this user and check it is a regular file.
async fn open_for_send(path: &Path) -> Result<Opened> {
    let name = file_name_for_send(path)?;
    let not_a_file = || {
        NestError::Usage(format!(
            "{} is not a regular file (folders and devices are not sent)",
            path.display()
        ))
    };
    // First by path, so a folder says so (Windows refuses to open one with
    // "access denied"); then again on the open handle below.
    if tokio::fs::metadata(path).await.is_ok_and(|m| !m.is_file()) {
        return Err(not_a_file());
    }
    let file = open_read(path).await.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => NestError::NotFound {
            path: path.display().to_string(),
        },
        std::io::ErrorKind::PermissionDenied => NestError::PermissionDenied {
            path: path.display().to_string(),
        },
        kind => NestError::Io(std::io::Error::new(
            kind,
            format!("cannot read {}: {e}", path.display()),
        )),
    })?;
    // On the open handle: what is sent is what was checked.
    let meta = file.metadata().await?;
    if !meta.is_file() {
        return Err(not_a_file());
    }
    let size = meta.len();
    if cfg!(windows) && size > WINDOWS_MAX_FILE_BYTES {
        return Err(NestError::Usage(format!(
            "{} is larger than 4 GiB, the most Rayfish takes on Windows",
            path.display()
        )));
    }
    Ok(Opened { file, name, size })
}

/// The full endpoint id of a machine on one of this node's networks in
/// `status`, refused when another peer could capture it by name.
fn checked_peer(status: &ray_proto::ipc::NodeStatus, key: &str) -> Result<String> {
    let key = key.to_ascii_lowercase();
    let known = status
        .networks
        .iter()
        .flat_map(|n| n.peers.iter())
        .any(|p| p.endpoint_id.to_string() == key);
    if key.len() != 64 || !known {
        return Err(NestError::NoMatch(
            "that machine is not on your networks (any more); run `nestwork peers`".into(),
        ));
    }
    // Rayfish resolves a send's peer by Magic DNS name first
    // (rf:src/daemon/network_registry.rs:1714-1738, 1744-1747), so a peer
    // named after this id on any network could take the file.
    refuse_id_spoof(status, None, &key)?;
    Ok(key)
}

impl RayAdmin {
    /// Send the file at `path` to the machine with endpoint id `key` (a
    /// full id from a [`Overview`] reading). Local checks first (a regular
    /// file this user can open, [`file_name_for_send`]); then the id is
    /// checked against a fresh `Status`; then one connection, as the module
    /// docs say per OS, under [`send_timeout`].
    pub async fn send_file(&self, key: &str, path: &Path) -> Result<SentFile> {
        let opened = open_for_send(path).await?;
        let status = self.client().status().await?;
        let peer = checked_peer(&status, key)?;
        let (name, size) = (opened.name.clone(), opened.size);
        tracing::debug!(size, "sending a file through rayfish");
        let reply = self.send_opened(opened, peer).await?;
        match reply {
            IpcMessage::Ok { message } => Ok(SentFile {
                name: shown_name(&name),
                size,
                message: clean_message(&message),
            }),
            _ => Err(unexpected("send file")),
        }
    }

    /// Unix: socket checks as for every change, then `SendFileFd` with the
    /// open file (rf:src/cli/files.rs:193-202).
    #[cfg(unix)]
    async fn send_opened(&self, opened: Opened, peer: String) -> Result<IpcMessage> {
        use std::os::fd::AsFd;

        let uid = self.socket_owner().uid()?;
        let socket = self.client().socket().to_owned();
        super::mutate::check_socket(&socket, uid)?;
        let file = opened.file.into_std().await;
        let msg = IpcMessage::SendFileFd {
            filename: opened.name,
            peer,
        };
        let exchange = async {
            let stream = self.client().connect_stream().await?;
            super::mutate::check_peer(&stream, &socket, uid)?;
            ray_proto::ipc::send_with_fd(&stream, &msg, file.as_fd())
                .await
                .map_err(|e| transport_error(Stage::Send, e.chain()))?;
            let mut framed = ray_proto::ipc::framed(stream);
            ray_proto::ipc::recv(&mut framed)
                .await
                .map_err(|e| transport_error(Stage::Reply, e.chain()))
        };
        self.client()
            .within("send file", send_timeout(opened.size), exchange)
            .await
    }

    /// Windows: `SendFileBegin`, the bytes in [`SEND_CHUNK_BYTES`] chunks,
    /// a final `done` chunk, then the reply (rf:src/cli/files.rs:250-290).
    /// A file that grows past 4 GiB while it is read is cut off with an
    /// error (the service would refuse it). When a write fails, Rayfish
    /// may have answered first (e.g. permission denied after
    /// `SendFileBegin`, rf:src/daemon/mesh/bootstrap.rs:1885-1889): that
    /// answer is read and wins.
    #[cfg(windows)]
    async fn send_opened(&self, opened: Opened, peer: String) -> Result<IpcMessage> {
        use ray_proto::ipc;
        use tokio::io::AsyncReadExt;

        let Opened {
            mut file,
            name,
            size,
        } = opened;
        let exchange = async {
            let mut framed = self.client().connect_framed().await?;
            let begin = IpcMessage::SendFileBegin {
                filename: name,
                peer,
                size,
            };
            let mut sent = ipc::send(&mut framed, begin).await;
            let mut total: u64 = 0;
            let mut buf = vec![0u8; SEND_CHUNK_BYTES];
            while sent.is_ok() {
                let n = file.read(&mut buf).await?;
                if n == 0 {
                    sent = ipc::send(
                        &mut framed,
                        IpcMessage::SendFileChunk {
                            data: Vec::new(),
                            done: true,
                        },
                    )
                    .await;
                    break;
                }
                total = total.saturating_add(n as u64);
                if total > WINDOWS_MAX_FILE_BYTES {
                    return Err(NestError::Usage(
                        "the file grew past 4 GiB while it was sent, the most Rayfish takes on \
                         Windows; nothing was sent"
                            .into(),
                    ));
                }
                sent = ipc::send(
                    &mut framed,
                    IpcMessage::SendFileChunk {
                        data: buf[..n].to_vec(),
                        done: false,
                    },
                )
                .await;
            }
            match sent {
                Ok(()) => ipc::recv(&mut framed)
                    .await
                    .map_err(|e| transport_error(Stage::Reply, e.chain())),
                Err(send_err) => match ipc::recv(&mut framed).await {
                    Ok(reply @ IpcMessage::Error { .. }) => Ok(reply),
                    _ => Err(transport_error(Stage::Send, send_err.chain())),
                },
            }
        };
        self.client()
            .within("send file", send_timeout(size), exchange)
            .await
    }

    /// Accept the waiting file `id` into `into` (absolute; Rayfish creates
    /// it if missing). The id must be listed as waiting by a fresh
    /// `ListFiles`. Waits [`ACCEPT_WAIT`] for Rayfish to say it is saved;
    /// a saved file inside `into` is then marked as downloaded from the
    /// network (F-2, [`super::receive::mark_downloaded`]).
    pub async fn accept_file(&self, id: u64, into: &Path) -> Result<Accepted> {
        self.accept_file_waiting(id, into, ACCEPT_WAIT).await
    }

    /// [`RayAdmin::accept_file`] with its own wait (tests).
    #[doc(hidden)]
    pub async fn accept_file_waiting(
        &self,
        id: u64,
        into: &Path,
        wait: Duration,
    ) -> Result<Accepted> {
        self.accept_file_watched(id, into, wait)
            .await
            .map(|(accepted, _)| accepted)
    }

    /// [`RayAdmin::accept_file`], with what follows the receive to its end
    /// ([`AcceptWatch`]): the engine marks a file still being received
    /// when the wait ends.
    pub async fn accept_file_watched(
        &self,
        id: u64,
        into: &Path,
        wait: Duration,
    ) -> Result<(Accepted, AcceptWatch)> {
        if !into.is_absolute() {
            return Err(NestError::Usage(format!(
                "{} is not an absolute folder path",
                into.display()
            )));
        }
        let output = into
            .to_str()
            .ok_or_else(|| {
                NestError::Usage(format!(
                    "{}: the folder path is not valid text",
                    into.display()
                ))
            })?
            .to_owned();
        let list = self.client().list_files(None).await?;
        let offer = list.waiting_file(id).ok_or_else(|| not_waiting(id))?;
        let watch = AcceptWatch {
            name: offer.name.clone(),
            size: offer.size,
            peer: offer.from.id.clone(),
            floor: list.transfers.iter().map(|t| t.id).max().unwrap_or(0),
            folder: into.to_path_buf(),
        };
        tracing::debug!(id, "accepting a file through rayfish");
        let msg = IpcMessage::AcceptFile {
            id,
            output: Some(output),
        };
        match self.mutate("accept file", msg, wait).await {
            Ok(IpcMessage::Ok { message }) => {
                // F-2: mark it as downloaded from the network at once (the
                // file was visible, unmarked, since Rayfish saved it).
                let file = saved_file_in(&message, into);
                let marked = match file.clone() {
                    Some(f) => {
                        tokio::task::spawn_blocking(move || super::receive::mark_and_log(&f))
                            .await
                            .unwrap_or(Some(false))
                    }
                    None => None,
                };
                let accepted = Accepted::Saved {
                    path: saved_path(&message),
                    message: clean_message(&message),
                    file,
                    marked,
                };
                Ok((accepted, watch))
            }
            Ok(_) => Err(unexpected("accept file")),
            Err(timeout @ NestError::Timeout { .. }) => {
                // Still waiting means Rayfish did not take it.
                match self.client().list_files(None).await {
                    Ok(list) if list.waiting_file(id).is_none() => Ok((Accepted::Receiving, watch)),
                    _ => Err(timeout),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Reject the waiting file `id` (listed as waiting by a fresh
    /// `ListFiles`). Returns Rayfish's answer (cleaned).
    pub async fn reject_file(&self, id: u64) -> Result<String> {
        self.waiting_or_refuse(id).await?;
        tracing::debug!(id, "rejecting a file through rayfish");
        let timeout = self.client().timeout();
        match self
            .mutate("reject file", IpcMessage::RejectFile { id }, timeout)
            .await?
        {
            IpcMessage::Ok { message } => Ok(clean_message(&message)),
            _ => Err(unexpected("reject file")),
        }
    }

    /// Cancel the outgoing transfer `id` (F-2): `CancelTransfer`, which
    /// Rayfish takes for a send that is queued, offered or moving
    /// (rf:src/daemon/file_service.rs:1700-1736, transfers.rs:279-294). The
    /// id must be an outgoing transfer a fresh `ListFiles` lists as offered
    /// or transferring (Rayfish's own check would also cancel a *receive*
    /// with that id, rf:src/daemon/file_service.rs:1707-1712). Returns
    /// Rayfish's answer (cleaned).
    pub async fn cancel_transfer(&self, id: u64) -> Result<String> {
        let list = self.client().list_files(None).await?;
        if !list
            .transfers
            .iter()
            .any(|t| t.id == id && t.outgoing && t.can_cancel())
        {
            return Err(NestError::NoMatch(format!(
                "no send with id {id} is queued or moving; `nestwork files` lists them"
            )));
        }
        tracing::debug!(id, "canceling a send through rayfish");
        let timeout = self.client().timeout();
        match self
            .mutate("cancel send", IpcMessage::CancelTransfer { id }, timeout)
            .await?
        {
            IpcMessage::Ok { message } => Ok(clean_message(&message)),
            _ => Err(unexpected("cancel send")),
        }
    }

    /// Stop the receive `listed` (F-3): `CancelTransfer` on a transfer the
    /// caller's fresh `ListFiles` lists as incoming and offered or moving
    /// (refused otherwise, without a request). Rayfish cancels the fetch
    /// and, when the receive task ends, returns the offer to its queue
    /// under the same offer id, with what arrived
    /// (rf:src/daemon/file_service.rs:1700-1712, 320-354), so it could be
    /// accepted again: callers reject it
    /// ([`super::receive::cancel_receive`]). Returns Rayfish's answer
    /// (cleaned).
    pub async fn stop_receive(&self, listed: &Transfer) -> Result<String> {
        let id = listed.id;
        if listed.outgoing || !listed.can_cancel() {
            return Err(NestError::NoMatch(format!(
                "no file with id {id} is being received; `nestwork files` lists them"
            )));
        }
        tracing::debug!(id, "canceling a receive through rayfish");
        let timeout = self.client().timeout();
        match self
            .mutate("cancel receive", IpcMessage::CancelTransfer { id }, timeout)
            .await?
        {
            IpcMessage::Ok { message } => Ok(clean_message(&message)),
            _ => Err(unexpected("cancel receive")),
        }
    }

    /// Reject offer `id` that the caller's fresh `ListFiles` lists as
    /// waiting (F-3's cancel, which just read the lists): no second read.
    pub(crate) async fn reject_listed(&self, id: u64) -> Result<String> {
        tracing::debug!(id, "rejecting a file through rayfish");
        let timeout = self.client().timeout();
        match self
            .mutate("reject file", IpcMessage::RejectFile { id }, timeout)
            .await?
        {
            IpcMessage::Ok { message } => Ok(clean_message(&message)),
            _ => Err(unexpected("reject file")),
        }
    }

    async fn waiting_or_refuse(&self, id: u64) -> Result<()> {
        let list = self.client().list_files(None).await?;
        if list.waiting_file(id).is_none() {
            return Err(not_waiting(id));
        }
        Ok(())
    }
}

fn not_waiting(id: u64) -> NestError {
    NestError::NoMatch(format!(
        "no file with id {id} is waiting for you; `nestwork files` lists them"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ray::model::{MachineNetwork, Online};

    fn machine(seed: u8, host: Option<&str>, nets: &[(&str, Option<&str>)]) -> Machine {
        let id = format!("{seed:02x}").repeat(32);
        Machine {
            short_id: id[..10].to_owned(),
            endpoint_id: id,
            hostname: host.map(str::to_owned),
            networks: nets
                .iter()
                .enumerate()
                .map(|(i, (n, h))| MachineNetwork {
                    name: (*n).to_owned(),
                    ipv6: format!("fd00::{seed:x}:{i}").parse().unwrap(),
                    is_coordinator: false,
                    hostname: h.map(str::to_owned),
                })
                .collect(),
            state: Online::Online,
            conn: None,
            rtt_ms: None,
            is_coordinator: false,
            own_device: false,
            user_identity: None,
            incompatible: false,
        }
    }

    fn overview(machines: Vec<Machine>) -> Overview {
        Overview {
            endpoint_id: "ee".repeat(32),
            short_id: "eeeeeeeeee".into(),
            active: true,
            daemon_version: "0.5.21".into(),
            networks: Vec::new(),
            pending_networks: Vec::new(),
            inactive_networks: Vec::new(),
            machines,
        }
    }

    #[test]
    fn sizes_read_like_rayfish() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1024), "1.0 KiB");
        assert_eq!(format_size(1536), "1.5 KiB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_size(WINDOWS_MAX_FILE_BYTES), "4.0 GiB");
        assert_eq!(format_size(u64::MAX), "16384.0 PiB");
    }

    #[test]
    fn send_time_limit_grows_with_size_and_saturates() {
        assert_eq!(send_timeout(0), SEND_BASE_TIMEOUT);
        assert_eq!(send_timeout(1), SEND_BASE_TIMEOUT + Duration::from_secs(1));
        assert_eq!(
            send_timeout(WINDOWS_MAX_FILE_BYTES),
            SEND_BASE_TIMEOUT + Duration::from_secs(1024)
        );
        let _ = send_timeout(u64::MAX);
    }

    #[test]
    fn downloads_folder_is_under_an_absolute_home_only() {
        let home = std::env::temp_dir();
        assert_eq!(
            downloads_in(Some(home.clone())),
            Some(home.join("Downloads"))
        );
        assert_eq!(downloads_in(Some(PathBuf::from("rel"))), None);
        assert_eq!(downloads_in(None), None);
    }

    #[test]
    fn file_names_rayfish_and_receivers_take() {
        let ok = |p: &str| file_name_for_send(Path::new(p)).unwrap();
        assert_eq!(ok("dir/report.pdf"), "report.pdf");
        assert_eq!(ok("a b.txt"), "a b.txt");
        let long = "x".repeat(MAX_FILE_NAME_BYTES);
        assert_eq!(ok(&long), long);
        for bad in ["/", "..", "dir/..", &"y".repeat(MAX_FILE_NAME_BYTES + 1)] {
            assert!(
                matches!(file_name_for_send(Path::new(bad)), Err(NestError::Usage(_))),
                "{bad}"
            );
        }
        // A backslash is a separator on Windows; on Unix it is part of the
        // name, which a receiver refuses.
        #[cfg(unix)]
        assert!(matches!(
            file_name_for_send(Path::new("a\\b")),
            Err(NestError::Usage(m)) if m.contains("(it contains / or \\)")
        ));
        #[cfg(windows)]
        assert_eq!(ok("a\\b"), "b");
        // Each refusal says its own reason.
        assert!(matches!(
            file_name_for_send(Path::new("dir/a\0b")),
            Err(NestError::Usage(m)) if m.contains("(it contains a NUL character)")
        ));
        assert!(matches!(
            file_name_for_send(Path::new("..")),
            Err(NestError::Usage(m)) if m.ends_with("names no file")
        ));
    }

    /// A FIFO (swapped in after the by-path check) neither hangs the open
    /// nor gets sent.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_fifo_does_not_hang_the_open() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        let file = tokio::time::timeout(Duration::from_secs(5), open_read(&fifo))
            .await
            .expect("opening a FIFO must not wait for a writer")
            .unwrap();
        assert!(!file.metadata().await.unwrap().is_file());
        assert!(matches!(
            open_for_send(&fifo).await,
            Err(NestError::Usage(m)) if m.contains("not a regular file")
        ));
    }

    /// A regular file is read normally (the flag is cleared).
    #[tokio::test]
    async fn a_regular_file_opens_for_reading() {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, b"hello").unwrap();
        let mut opened = open_for_send(&path).await.unwrap();
        assert_eq!((opened.name.as_str(), opened.size), ("a.txt", 5));
        let mut data = Vec::new();
        opened.file.read_to_end(&mut data).await.unwrap();
        assert_eq!(data, b"hello");
    }

    #[test]
    fn short_ids_name_a_machine_only_when_one_matches() {
        let a = machine(0xab, Some("desk"), &[("home", None)]);
        let o = overview(vec![a.clone(), machine(0xcd, None, &[("home", None)])]);
        assert_eq!(machine_for_peer(&o, &a.short_id), Some(&o.machines[0]));
        assert_eq!(
            machine_for_peer(&o, &a.endpoint_id.to_ascii_uppercase()),
            Some(&o.machines[0])
        );
        assert_eq!(
            machine_for_peer(&o, "abab"),
            None,
            "shorter than a short id"
        );
        assert_eq!(machine_for_peer(&o, "zzzzzzzzzz"), None);
        assert_eq!(machine_for_peer(&o, "efefefefef"), None);
        // Two machines with the same first 10 hex: neither.
        let mut b = machine(0xab, Some("twin"), &[("home", None)]);
        b.endpoint_id = format!("{}{}", &a.endpoint_id[..10], "0".repeat(54));
        let o = overview(vec![a.clone(), b]);
        assert_eq!(machine_for_peer(&o, &a.short_id), None);
    }

    fn pending(id: u64, from: &str, name: &str) -> PendingFileInfo {
        PendingFileInfo {
            id,
            from: from.into(),
            filename: name.into(),
            size: 10,
            mime_type: "text/plain".into(),
            own_device: false,
        }
    }

    #[test]
    fn replies_are_cleaned_capped_and_named() {
        let a = machine(0xab, Some("desk"), &[("home", None)]);
        let o = overview(vec![a.clone()]);
        let long = "n".repeat(MAX_SHOWN_NAME_CHARS + 50);
        let files = vec![
            pending(1, &a.short_id, "evil\u{1b}[31m\u{202e}txt.exe"),
            pending(2, "0123456789", &long),
        ];
        let transfers = vec![TransferFileInfo {
            error: Some("bad\nthing".into()),
            id: 9,
            outgoing: false,
            peer: a.short_id.clone(),
            filename: "x".into(),
            size: 5,
            transferred: 900,
            state: TransferFileState::Done,
            destination: Some(PathBuf::from("/home/u/Downloads/x\u{7}")),
        }];
        let q = FileQueues::from_reply(files, Vec::new(), transfers, Some(&o));
        assert_eq!(q.waiting[0].name, "evil?[31m?txt.exe");
        assert_eq!(q.waiting[0].from.name.as_deref(), Some("desk"));
        assert_eq!(
            q.waiting[0].from.key.as_deref(),
            Some(a.endpoint_id.as_str())
        );
        assert_eq!(q.waiting[1].from.label(), "0123456789");
        assert_eq!(q.waiting[1].name.chars().count(), MAX_SHOWN_NAME_CHARS + 1);
        assert!(q.waiting[1].name.ends_with('…'));
        let t = &q.transfers[0];
        assert_eq!(t.transferred, 5, "never more than the size");
        assert_eq!(t.error.as_deref(), Some("bad?thing"));
        assert_eq!(t.saved_to.as_deref(), Some("/home/u/Downloads/x?"));
        assert!(!q.truncated);
        assert_eq!(q.waiting_file(2).map(|f| f.id), Some(2));
        assert_eq!(q.waiting_file(3), None);
    }

    #[test]
    fn a_flood_of_rows_is_cut() {
        let files = (0..MAX_LISTED as u64 + 10)
            .map(|i| pending(i, "0123456789", "f"))
            .collect();
        let q = FileQueues::from_reply(files, Vec::new(), Vec::new(), None);
        assert_eq!(q.waiting.len(), MAX_LISTED);
        assert!(q.truncated);
    }

    #[test]
    fn saved_path_reads_rayfishs_reply() {
        assert_eq!(
            saved_path("saved to /Users/me/Downloads/a.txt").as_deref(),
            Some("/Users/me/Downloads/a.txt")
        );
        assert_eq!(saved_path("saved to "), None);
        assert_eq!(saved_path("receiving file 3"), None);
        assert_eq!(
            saved_path("saved to C:\\x\u{1b}").as_deref(),
            Some("C:\\x?")
        );
    }

    #[test]
    fn send_targets_resolve_like_peers_plus_ray_names() {
        let desk = machine(
            0xab,
            Some("desk"),
            &[("home", None), ("work", Some("desk-1"))],
        );
        let other = machine(0xcd, Some("desk"), &[("lab", None)]);
        let o = overview(vec![desk.clone(), other]);
        // Plain hostname: two machines are called desk.
        assert!(matches!(
            find_machine_for_send(&o, "desk"),
            Err(NestError::AmbiguousPeer { .. })
        ));
        assert_eq!(
            find_machine_for_send(&o, "desk.home.ray")
                .unwrap()
                .endpoint_id,
            desk.endpoint_id
        );
        assert_eq!(
            find_machine_for_send(&o, "DESK-1.work.ray")
                .unwrap()
                .endpoint_id,
            desk.endpoint_id
        );
        assert_eq!(
            find_machine_for_send(&o, &desk.short_id)
                .unwrap()
                .endpoint_id,
            desk.endpoint_id
        );
        assert!(matches!(
            find_machine_for_send(&o, "desk.ray"),
            Err(NestError::AmbiguousPeer { .. })
        ));
        assert!(matches!(
            find_machine_for_send(&o, "nobody.home.ray"),
            Err(NestError::UnknownPeer { .. })
        ));
        assert!(matches!(
            find_machine_for_send(&o, "nobody"),
            Err(NestError::UnknownPeer { .. })
        ));
    }
}
