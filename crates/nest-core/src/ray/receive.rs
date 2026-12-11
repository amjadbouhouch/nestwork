//! Receiving files without asking (slice F-2; owner decision 2026-12-10:
//! "drag and drop → sent", unless the user turns "Require approval" on).
//! **High review**: it saves files from the network on the user's disk.
//!
//! - **Settings** ([`FilesSettings`], `files.toml` in the Nestwork home, a
//!   private file like the other Nestwork state): "Require approval", off by
//!   default. The engine reads the file at every check ([`SettingsReading`]):
//!   missing → off; not valid TOML (or not UTF-8) → off, with a log line;
//!   not private, a symlink, or unreadable → refused like other Nestwork
//!   state, and nothing is accepted on its own until the user sets the
//!   switch again (which writes a fresh private file).
//! - **Auto-accept** ([`run`], started by the engine when
//!   `EngineConfig::receive` is set: `nestwork daemon` and the app's engine).
//!   Every [`RECEIVE_EVERY`] it reads Rayfish's file lists (`ListFiles`, an
//!   open read; every [`RECEIVE_EVERY_DOWN`] while Rayfish does not answer,
//!   logged once per outage). Unless approval is required, each waiting
//!   offer is accepted into the user's Downloads folder
//!   ([`super::transfer::downloads_dir`]) with `AcceptFile` and an explicit
//!   folder; Rayfish's own auto-accept is never used (its download folder is
//!   root's to set, rf:src/daemon/ipc_dispatch.rs:149, and it never resolves
//!   one on Windows, rf:src/daemon/mesh/files.rs:414). Limits
//!   ([`ReceiveState::plan`]): at most [`MAX_AUTO_ACCEPTS`] receives at once
//!   (Nestwork's own accept calls, or Rayfish's incoming transfers that are
//!   moving, whichever is more; a sender that stalls holds its slot until
//!   Rayfish gives up); each offer id is tried once per engine run (a
//!   failure leaves it waiting for a manual Accept, the reason shown); at
//!   most [`MAX_PER_SENDER_HOUR`] files per sender per hour; no accept
//!   while Rayfish is on standby or its status cannot be read; no accept
//!   when the free space of the Downloads volume, less what the receives
//!   already running may still write, less twice the file's size (as the
//!   sender says: Rayfish fetches into its store, then copies), would be
//!   below [`FREE_SPACE_MARGIN`] (the offer waits with [`NOT_ENOUGH_SPACE`]
//!   and is checked again each time); never an offer whose name
//!   [`needs_ok`] (a type Windows' shell acts on, or bidirectional
//!   controls: it waits with [`NEEDS_OK`]; orchestrator decision F-2).
//!   An offer that passes every check but waits only for a free slot is
//!   **queued** (F-3, [`ReceiveView::queued`]): no question to the user;
//!   the window lists it under Transfers as `Queued` with one Cancel
//!   (which rejects it), and it is saved when a slot frees.
//! - **Cancel of a receive** ([`cancel_receive`], F-3, orchestrator
//!   decision F-3): Rayfish's `CancelTransfer` on a receive stops the fetch
//!   and puts the offer back in its queue under the same offer id
//!   (rf:src/daemon/file_service.rs:1700-1712, 320-354); Nestwork then
//!   rejects that offer, so Cancel stops the file and drops it. From
//!   before the cancel until the offer is found, no offer like it (sender,
//!   name, size) that was not waiting before is accepted on its own
//!   ([`Receiver::hold`]); the offer found is never accepted on its own in
//!   this engine run (tried), also when the reject fails (it then waits
//!   with the reason).
//! - **Marking** ([`mark_downloaded`]): every file Nestwork accepted, on its
//!   own or by a click (`RayAdmin::accept_file`), is marked as downloaded
//!   from the network once Rayfish says it is saved: macOS
//!   `com.apple.quarantine` (as Safari writes it, agent "Nestwork"),
//!   Windows the `Zone.Identifier` stream with `ZoneId=3`; Linux nothing.
//!   A receive still running when its accept stops waiting is followed
//!   (`AcceptWatch`: the engine's own, and the app's and CLI's through
//!   `FilesWatch`) to the transfer Rayfish lists `Done`, and its file is
//!   marked when it is inside the folder the accept named ([`in_folder`]).
//!   Files Rayfish saves on its own (`ray files auto-accept`) are not
//!   followed. **Gap:** Rayfish writes the file and only then answers, so
//!   the file is in Downloads, unmarked, for that moment (and until the
//!   next check, at most [`RECEIVE_EVERY`] later, for a receive that
//!   outlived the accept's wait; not at all while no engine runs). A
//!   failed mark is logged and shown on the file's row. Nestwork never
//!   opens or runs a received file.
//!
//! Logs carry ids, sizes and error kinds only: no file names, paths or
//! contents.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::model::{Overview, clean_message, clean_name, clean_text_max};
use super::mutate::RayAdmin;
use super::transfer::{
    ACCEPT_WAIT, AcceptWatch, Accepted, FileQueues, IncomingFile, MAX_SHOWN_NAME_CHARS,
    MAX_SHOWN_PATH_CHARS, Transfer, TransferState, downloads_dir,
};
use crate::config::Paths;
use crate::error::{NestError, Result};
use crate::identity::private_fs;

/// How often the file lists are read while Rayfish answers.
pub const RECEIVE_EVERY: Duration = Duration::from_secs(3);

/// How often while Rayfish does not answer (missing, stopped).
pub const RECEIVE_EVERY_DOWN: Duration = Duration::from_secs(15);

/// Receives running at once at most.
pub const MAX_AUTO_ACCEPTS: usize = 2;

/// Free space an accept must leave on the Downloads volume.
pub const FREE_SPACE_MARGIN: u64 = 2 * 1024 * 1024 * 1024;

/// The reason an offer waits for lack of space.
pub const NOT_ENOUGH_SPACE: &str = "Not enough free space";

/// The reason an offer whose name [`needs_ok`] waits.
pub const NEEDS_OK: &str = "Needs your OK";

/// Files accepted on their own from one sender per [`PER_SENDER_WINDOW`]
/// at most (zero-byte files count); more wait for a click.
pub const MAX_PER_SENDER_HOUR: usize = 100;

/// The window of [`MAX_PER_SENDER_HOUR`].
pub const PER_SENDER_WINDOW: Duration = Duration::from_secs(60 * 60);

/// How long a receive Nestwork accepted may stay unlisted before it is
/// given up (Rayfish lists a receive as it starts).
pub const WATCH_FOR: Duration = Duration::from_secs(5 * 60);

/// Name endings Windows' shell acts on when a folder is merely shown or a
/// file clicked (links, shell commands, library and search descriptions,
/// ClickOnce): never accepted on its own (orchestrator decision F-2).
pub const NEEDS_OK_ENDINGS: [&str; 8] = [
    ".lnk",
    ".url",
    ".scf",
    ".library-ms",
    ".searchconnector-ms",
    ".desktop",
    ".website",
    ".appref-ms",
];

/// The reason an offer waits past [`MAX_PER_SENDER_HOUR`].
pub fn too_many_from(device: &str) -> String {
    format!("Too many files from {} this hour", clean_name(device))
}

/// Whether an offer named `name` (as the sender gave it) waits for a click
/// whatever the setting: it ends in one of [`NEEDS_OK_ENDINGS`] (any case,
/// also before trailing dots and spaces, which Windows drops), or holds a
/// bidirectional control character (which can show `exe.txt` for
/// `txt.exe`).
pub fn needs_ok(name: &str) -> bool {
    let bidi = |c: char| matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}');
    if name.chars().any(bidi) {
        return true;
    }
    let trimmed = name.trim_end_matches(['.', ' ']).to_lowercase();
    NEEDS_OK_ENDINGS.iter().any(|e| trimmed.ends_with(e))
}

/// Received files listed at most (newest first).
pub const MAX_RECENT: usize = 20;

/// A received file counts as new (the menu shows it) this long.
pub const FRESH_FOR: Duration = Duration::from_secs(60 * 60);

/// Offer ids (and saved paths) remembered per engine run at most; past it
/// the oldest are forgotten.
pub const MAX_REMEMBERED: usize = 4096;

/// Longest saved path kept for "Show in folder" (bytes); a longer one is
/// listed without it.
pub const MAX_KEPT_PATH_BYTES: usize = 4096;

/// How long a cancel of a receive waits for Rayfish to list its offer
/// waiting again (F-3; Rayfish returns it as the receive task ends).
pub const CANCEL_RETURN_WAIT: Duration = Duration::from_secs(10);

/// How often that wait reads the lists.
pub const CANCEL_POLL: Duration = Duration::from_millis(100);

/// How long the engine keeps holding offers like a canceled receive's
/// when its offer was not seen again (F-3).
pub const HOLD_FOR: Duration = Duration::from_secs(5 * 60);

/// What a cancel of a receive that finished first says (nothing was
/// rejected).
pub const FINISHED_FIRST: &str = "It finished before Cancel reached it; it is saved";

/// Largest `files.toml` read.
const MAX_SETTINGS_LEN: u64 = 4096;

// ---------------------------------------------------------------------------
// Settings

/// `files.toml`: what survives an engine restart.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesSettings {
    /// Files wait for Accept / Reject (F-1's behaviour). Off by default:
    /// files from devices on your networks are saved in Downloads as they
    /// arrive.
    #[serde(default)]
    pub require_approval: bool,
}

/// What reading `files.toml` gave, and what it means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsReading {
    /// Read (or missing: the defaults).
    Read(FilesSettings),
    /// The file is not valid: approval is off (defaults); the text says why.
    Corrupt(String),
    /// The file was refused (not private, a symlink, unreadable): nothing is
    /// accepted on its own until the user sets the switch again.
    Refused(String),
}

impl SettingsReading {
    /// Whether files wait for Accept (a refused file counts as on).
    pub fn require_approval(&self) -> bool {
        match self {
            SettingsReading::Read(s) => s.require_approval,
            SettingsReading::Corrupt(_) => false,
            SettingsReading::Refused(_) => true,
        }
    }

    /// What the user should know about the file, if anything.
    pub fn problem(&self) -> Option<String> {
        match self {
            SettingsReading::Read(_) => None,
            SettingsReading::Corrupt(why) => Some(format!(
                "{why}; Nestwork uses the default (approval off) until you set the switch again"
            )),
            SettingsReading::Refused(why) => Some(format!(
                "{why}; Nestwork accepts no file on its own until you set the switch again"
            )),
        }
    }
}

impl FilesSettings {
    /// Read `files.toml` (blocking). Missing → defaults. Errors: refused by
    /// [`private_fs`] (not private, symlink, unreadable) or not valid.
    pub fn load(paths: &Paths) -> Result<Self> {
        match Self::read(paths) {
            SettingsReading::Read(s) => Ok(s),
            SettingsReading::Corrupt(why) | SettingsReading::Refused(why) => {
                Err(NestError::Config(why))
            }
        }
    }

    /// Read `files.toml` (blocking) and sort the outcome
    /// ([`SettingsReading`]). Logs a corrupt file (no content).
    pub fn read(paths: &Paths) -> SettingsReading {
        let path = paths.files_settings();
        let bytes = match private_fs::read_private_file(&path, MAX_SETTINGS_LEN) {
            Ok(b) => b,
            Err(NestError::NotFound { .. }) => return SettingsReading::Read(Self::default()),
            Err(e) => return SettingsReading::Refused(clean_message(&e.to_string())),
        };
        let parsed = String::from_utf8(bytes)
            .map_err(|_| format!("{} is not UTF-8", path.display()))
            .and_then(|text| {
                toml::from_str::<Self>(&text)
                    .map_err(|_| format!("{} is not valid TOML settings", path.display()))
            });
        match parsed {
            Ok(s) => SettingsReading::Read(s),
            Err(why) => {
                tracing::warn!("files settings file is not valid; approval stays off");
                SettingsReading::Corrupt(clean_message(&why))
            }
        }
    }

    /// Write `files.toml` atomically, private, in the private home
    /// (blocking).
    pub fn save(&self, paths: &Paths) -> Result<()> {
        private_fs::ensure_private_dir(paths.home())?;
        let text =
            toml::to_string(self).map_err(|e| NestError::Config(format!("files settings: {e}")))?;
        let body = format!(
            "# Nestwork file settings; change with `nestwork files approval on|off`.\n{text}"
        );
        private_fs::write_private_file_atomic(&paths.files_settings(), body.as_bytes())?;
        Ok(())
    }
}

/// Set "Require approval" (F-2) for the CLI and the app: through the
/// running engine (`FilesApproval`; it saves the file and checks again at
/// once), else, when no engine answers or it is older, by saving the file
/// here for the next engine start. `Ok(true)`: the running engine took it.
pub async fn set_require_approval(paths: &Paths, on: bool) -> Result<bool> {
    let client = crate::control::client::ControlClient::new(paths);
    match client.files_approval(on).await {
        Ok(Some(_)) => Ok(true),
        Ok(None) | Err(NestError::EngineUnavailable { .. }) => {
            save_setting(paths, on).await?;
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Save "Require approval" into `files.toml` (in a worker thread).
pub async fn save_setting(paths: &Paths, on: bool) -> Result<()> {
    let paths = paths.clone();
    tokio::task::spawn_blocking(move || {
        FilesSettings {
            require_approval: on,
        }
        .save(&paths)
    })
    .await
    .map_err(|e| NestError::Io(std::io::Error::other(e)))?
}

// ---------------------------------------------------------------------------
// Marking files as downloaded

/// macOS extended attribute Gatekeeper reads.
pub const QUARANTINE_XATTR: &str = "com.apple.quarantine";

/// The agent name in the quarantine value.
pub const QUARANTINE_AGENT: &str = "Nestwork";

/// The flags field Safari writes (hex).
pub const QUARANTINE_FLAGS: &str = "0083";

/// The Windows alternate data stream Attachment Manager reads.
pub const ZONE_IDENTIFIER_STREAM: &str = "Zone.Identifier";

/// Its content: zone 3, the Internet zone (what browsers write, without
/// the URLs, which Nestwork has none of).
pub const ZONE_IDENTIFIER: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";

/// The `com.apple.quarantine` value, as Safari writes it:
/// `<flags>;<seconds since 1970, 8 hex digits>;<agent>;<event UUID>`.
/// `random` becomes a version 4 UUID (upper case).
pub fn quarantine_value(unix_secs: u64, random: [u8; 16]) -> String {
    format!(
        "{QUARANTINE_FLAGS};{unix_secs:08x};{QUARANTINE_AGENT};{}",
        uuid_v4(random)
    )
}

fn uuid_v4(mut b: [u8; 16]) -> String {
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// What [`mark_downloaded`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marked {
    /// The mark was written.
    Written,
    /// The file already carries one (kept: Gatekeeper may have recorded the
    /// user's decision in it).
    AlreadyMarked,
    /// This OS has no such mark (Linux).
    NotOnThisOs,
}

/// Mark the received file at `path` as downloaded from the network
/// (blocking; module docs say what each OS gets). Refused: a relative path,
/// a symlink or reparse point, anything but a regular file. The file is
/// never opened for its content.
pub fn mark_downloaded(path: &Path) -> std::io::Result<Marked> {
    use std::io::{Error, ErrorKind};
    if !path.is_absolute() {
        return Err(Error::new(ErrorKind::InvalidInput, "not an absolute path"));
    }
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(Error::new(ErrorKind::InvalidInput, "not a regular file"));
    }
    mark_os(path)
}

#[cfg(target_os = "macos")]
fn mark_os(path: &Path) -> std::io::Result<Marked> {
    use rustix::fs::{Mode, OFlags, XattrFlags};
    // No follow (a symlink swapped in fails), no wait on a FIFO; checked
    // again on the open handle. Read-only: the mark is metadata.
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let file = std::fs::File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut random = [0u8; 16];
    crate::identity::os_random(&mut random).map_err(std::io::Error::other)?;
    let value = quarantine_value(unix_now(), random);
    // CREATE: an existing mark is kept.
    match rustix::fs::fsetxattr(
        &file,
        QUARANTINE_XATTR,
        value.as_bytes(),
        XattrFlags::CREATE,
    ) {
        Ok(()) => Ok(Marked::Written),
        Err(rustix::io::Errno::EXIST) => Ok(Marked::AlreadyMarked),
        Err(e) => Err(e.into()),
    }
}

#[cfg(windows)]
fn mark_os(path: &Path) -> std::io::Result<Marked> {
    use std::io::Write;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    if std::fs::symlink_metadata(path)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a reparse point",
        ));
    }
    let mut stream = path.as_os_str().to_owned();
    stream.push(":");
    stream.push(ZONE_IDENTIFIER_STREAM);
    // A new stream only (an existing one is kept); a reparse point swapped
    // in is opened itself, never followed.
    let opened = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(PathBuf::from(stream));
    let mut file = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Ok(Marked::AlreadyMarked);
        }
        Err(e) => return Err(e),
    };
    file.write_all(ZONE_IDENTIFIER.as_bytes())?;
    Ok(Marked::Written)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn mark_os(_path: &Path) -> std::io::Result<Marked> {
    Ok(Marked::NotOnThisOs)
}

/// Mark `file` (blocking) and log the outcome by kind only. `Some(true)`:
/// marked (now or before); `Some(false)`: failed; `None`: no mark here.
pub(crate) fn mark_and_log(file: &Path) -> Option<bool> {
    match mark_downloaded(file) {
        Ok(Marked::NotOnThisOs) => None,
        Ok(m) => {
            tracing::debug!(outcome = ?m, "received file marked as downloaded");
            Some(true)
        }
        Err(e) => {
            tracing::warn!(error = ?e.kind(), "could not mark a received file as downloaded");
            Some(false)
        }
    }
}

/// The file Rayfish lists at `listed` (canonical) as a path inside
/// `folder`, when it is directly inside it: both parents are compared
/// canonicalized (a `\\?\` prefix on Windows, links and junctions on
/// the way), and the result is `folder` joined with its name. Blocking.
pub fn in_folder(listed: &Path, folder: &Path) -> Option<PathBuf> {
    let name = listed.file_name()?;
    let parent = std::fs::canonicalize(listed.parent()?).ok()?;
    let folder_real = std::fs::canonicalize(folder).ok()?;
    (parent == folder_real).then(|| folder.join(name))
}

// ---------------------------------------------------------------------------
// Free space

/// Free bytes for this user on the volume of `dir`, or of its nearest
/// existing parent (Rayfish creates a missing Downloads folder). Blocking.
pub fn free_bytes(dir: &Path) -> std::io::Result<u64> {
    let mut at = dir;
    while !at.exists() {
        at = at
            .parent()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
    }
    free_bytes_os(at)
}

#[cfg(unix)]
fn free_bytes_os(dir: &Path) -> std::io::Result<u64> {
    let s = rustix::fs::statvfs(dir)?;
    Ok(s.f_bavail.saturating_mul(s.f_frsize))
}

#[cfg(windows)]
fn free_bytes_os(dir: &Path) -> std::io::Result<u64> {
    crate::identity::volume_free_bytes(dir)
}

// ---------------------------------------------------------------------------
// What the engine shows

/// A file received into Downloads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceivedFile {
    /// Its number in this engine run: what "Show in folder" names.
    #[serde(default)]
    pub seq: u64,
    /// The name (cleaned, capped).
    #[serde(default)]
    pub name: String,
    /// The sending machine's name or Rayfish id (cleaned).
    #[serde(default)]
    pub from: String,
    /// Where it was saved, cleaned for display.
    #[serde(default)]
    pub shown_path: String,
    /// Where it was saved, exactly (for "Show in folder", which checks it
    /// again; never shown). Empty when longer than [`MAX_KEPT_PATH_BYTES`].
    #[serde(default)]
    pub path: String,
    /// Unix seconds when Nestwork saw it saved.
    #[serde(default)]
    pub at: u64,
    /// Younger than [`FRESH_FOR`] when the view was built.
    #[serde(default)]
    pub fresh: bool,
    /// Marking it as downloaded failed (the Files page says so).
    #[serde(default)]
    pub unmarked: bool,
}

/// Why an offer still waits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferNote {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub reason: String,
}

/// The engine's receiving, for the app and `nestwork files` (in
/// `EngineView`; every field defaults).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiveView {
    /// Files wait for Accept (setting on, or its file refused).
    #[serde(default)]
    pub require_approval: bool,
    /// What is wrong with `files.toml`, if anything.
    #[serde(default)]
    pub settings_error: Option<String>,
    /// Why nothing is accepted on its own now (standby, Rayfish not
    /// answering, no Downloads folder), if so.
    #[serde(default)]
    pub paused: Option<String>,
    /// The folder files are saved in (cleaned).
    #[serde(default)]
    pub folder: String,
    /// Why waiting offers were not accepted on their own, by id.
    #[serde(default)]
    pub notes: Vec<OfferNote>,
    /// Received files, newest first.
    #[serde(default)]
    pub recent: Vec<ReceivedFile>,
    /// F-3: offers the engine saves on its own as soon as a receive slot
    /// is free (no question to the user), by id.
    #[serde(default)]
    pub queued: Vec<u64>,
}

impl ReceiveView {
    /// Second fence for text that crossed the control socket.
    pub fn cleaned(mut self) -> Self {
        let msg = |s: &mut Option<String>| {
            if let Some(t) = s.as_mut() {
                *t = clean_message(t);
            }
        };
        msg(&mut self.settings_error);
        msg(&mut self.paused);
        self.folder = clean_text_max(&self.folder, MAX_SHOWN_PATH_CHARS);
        self.notes.truncate(MAX_REMEMBERED);
        for n in &mut self.notes {
            n.reason = clean_message(&n.reason);
        }
        self.queued.truncate(MAX_REMEMBERED);
        self.recent.truncate(MAX_RECENT);
        for r in &mut self.recent {
            r.name = clean_text_max(&r.name, MAX_SHOWN_NAME_CHARS);
            r.from = clean_message(&r.from);
            r.shown_path = clean_text_max(&r.shown_path, MAX_SHOWN_PATH_CHARS);
            if r.path.len() > MAX_KEPT_PATH_BYTES {
                r.path.clear();
            }
        }
        self
    }

    /// Whether offer `id` only waits for a free receive slot (F-3).
    pub fn is_queued(&self, id: u64) -> bool {
        self.queued.contains(&id)
    }

    /// The note of offer `id`.
    pub fn note(&self, id: u64) -> Option<&str> {
        self.notes
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.reason.as_str())
    }
}

// ---------------------------------------------------------------------------
// The decisions (pure)

/// One accept to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptJob {
    pub id: u64,
    pub name: String,
    pub from: String,
}

/// One received file to mark and list: a receive Nestwork accepted that
/// Rayfish lists `Done`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkJob {
    /// Where Rayfish lists it: canonicalized by Rayfish
    /// (rf:src/daemon/file_service/receive.rs:369-370), so `\\?\C:\…` on
    /// Windows and through any link on the way ([`in_folder`] compares).
    pub listed: PathBuf,
    /// The folder the accept named.
    pub folder: PathBuf,
    pub name: String,
    pub from: String,
}

/// What one check decided.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub accept: Vec<AcceptJob>,
    pub mark: Vec<MarkJob>,
    /// Receives Nestwork accepted that it could not follow to their end
    /// (they left Rayfish's list unseen, or never showed): not marked. The
    /// check logs each once.
    pub lost: usize,
}

/// One receive Nestwork accepted, followed until Rayfish lists it done.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Watch {
    w: AcceptWatch,
    /// The engine's own accept (offer id) while it runs.
    offer: Option<u64>,
    /// Its transfer, once a listing showed it.
    transfer: Option<u64>,
    /// Already marked and listed (the accept said where it was saved).
    listed: bool,
    /// Unix seconds: when it was added or its accept ended.
    since: u64,
}

/// A set that forgets its oldest entries (in insertion order) past
/// [`MAX_REMEMBERED`].
#[derive(Debug)]
struct Remembered<T> {
    set: BTreeSet<T>,
    order: VecDeque<T>,
}

impl<T> Default for Remembered<T> {
    fn default() -> Self {
        Self {
            set: BTreeSet::new(),
            order: VecDeque::new(),
        }
    }
}

impl<T: Ord + Clone> Remembered<T> {
    fn insert(&mut self, item: T) {
        if self.set.insert(item.clone()) {
            self.order.push_back(item);
        }
        while self.order.len() > MAX_REMEMBERED {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
    }

    fn contains(&self, item: &T) -> bool {
        self.set.contains(item)
    }
}

/// A receive being canceled here (F-3): until its offer is found again,
/// no waiting offer like it (same sender, name and size) that was not
/// waiting before the cancel is accepted on its own; each one seen is
/// marked tried.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hold {
    ticket: u64,
    peer: String,
    name: String,
    size: u64,
    before: BTreeSet<u64>,
    /// Unix seconds after which it is dropped (set when the cancel ended
    /// without finding the offer; None while the cancel runs).
    until: Option<u64>,
}

impl Hold {
    fn covers(&self, f: &IncomingFile) -> bool {
        offer_like(f, &self.peer, &self.name, self.size, &self.before)
    }
}

/// Whether the waiting offer `f` is like a receive from `peer` (Rayfish's
/// short id) of `name` (as listed, cleaned) and `size`, and was not
/// waiting before (`before`). Rayfish lists a receive under its offer's
/// sender, name and size (rf:src/daemon/file_service/receive.rs:244-248)
/// and returns the offer itself, same id, when the receive stops
/// (rf:src/daemon/file_service.rs:330-354).
fn offer_like(f: &IncomingFile, peer: &str, name: &str, size: u64, before: &BTreeSet<u64>) -> bool {
    f.from.id == peer && f.name == name && f.size == size && !before.contains(&f.id)
}

/// The receiving's state for one engine run.
#[derive(Debug, Default)]
pub struct ReceiveState {
    /// Offer ids an accept was started for (each once per run), and the
    /// offers of receives canceled here (F-3).
    tried: Remembered<u64>,
    /// Accepts running now.
    running: BTreeSet<u64>,
    notes: BTreeMap<u64, String>,
    /// F-3: offers the last check would accept but for a free slot.
    queued: BTreeSet<u64>,
    /// F-3: receives being canceled.
    holds: Vec<Hold>,
    /// F-3: offers of receives canceled here (their accept's error is not
    /// shown as a note).
    canceled: Remembered<u64>,
    next_hold: u64,
    /// Receives followed to their end (marking).
    watches: VecDeque<Watch>,
    /// Transfer ids a watch took.
    claimed: Remembered<u64>,
    /// Auto-accepts started in the last hour, by sender (short id).
    per_sender: BTreeMap<String, VecDeque<u64>>,
    recent: VecDeque<ReceivedFile>,
    next_seq: u64,
    settings: Option<SettingsReading>,
    paused: Option<String>,
    folder: Option<PathBuf>,
    /// Rayfish did not answer the last read (logged once).
    down: bool,
}

/// What a check knows besides the lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rayfish {
    /// Connected (`Status` says active).
    Active,
    /// On standby.
    Standby,
    /// Its status could not be read.
    Unknown,
    /// Not asked (nothing to accept).
    NotAsked,
}

impl ReceiveState {
    pub fn new(folder: Option<PathBuf>) -> Self {
        Self {
            folder,
            ..Self::default()
        }
    }

    pub fn set_settings(&mut self, s: SettingsReading) {
        self.settings = Some(s);
    }

    fn require_approval(&self) -> bool {
        self.settings
            .as_ref()
            .is_none_or(SettingsReading::require_approval)
    }

    /// Whether this listing has an offer that a check might accept now
    /// (then Rayfish's status and the free space are read).
    pub fn wants_to_accept(&self, q: &FileQueues) -> bool {
        self.folder.is_some()
            && !self.require_approval()
            && q.waiting.iter().any(|f| self.eligible(f))
    }

    /// An offer a check may accept on its own: not one whose name needs an
    /// OK, not tried, not being accepted, not held by a cancel (F-3).
    fn eligible(&self, f: &IncomingFile) -> bool {
        !f.needs_ok
            && !self.tried.contains(&f.id)
            && !self.running.contains(&f.id)
            && !self.holds.iter().any(|h| h.covers(f))
    }

    /// F-3: a cancel of the receive `t` starts; `before`: the offer ids
    /// waiting before it. Returns the ticket [`ReceiveState::release`]
    /// takes.
    pub fn hold(&mut self, t: &Transfer, before: BTreeSet<u64>) -> u64 {
        self.next_hold += 1;
        self.holds.push(Hold {
            ticket: self.next_hold,
            peer: t.peer.id.clone(),
            name: t.name.clone(),
            size: t.size,
            before,
            until: None,
        });
        self.next_hold
    }

    /// F-3: the cancel `ticket` ended at unix time `now`. `offer`: its
    /// offer, found waiting again: never accepted on its own from now on
    /// (also when the reject fails), and the hold ends. None (not found):
    /// the hold stays [`HOLD_FOR`], so an offer that comes back late is not
    /// accepted on its own either.
    pub fn release(&mut self, ticket: u64, offer: Option<u64>, now: u64) {
        match offer {
            Some(id) => {
                self.tried.insert(id);
                self.canceled.insert(id);
                self.queued.remove(&id);
                self.holds.retain(|h| h.ticket != ticket);
            }
            None => {
                for h in self.holds.iter_mut().filter(|h| h.ticket == ticket) {
                    h.until = Some(now.saturating_add(HOLD_FOR.as_secs()));
                }
            }
        }
    }

    /// F-3: the cancel `ticket` ended with nothing to hold (the receive
    /// finished first).
    pub fn unhold(&mut self, ticket: u64) {
        self.holds.retain(|h| h.ticket != ticket);
    }

    /// F-3: why offer `id` still waits (a canceled receive whose reject
    /// failed).
    pub fn note_offer(&mut self, id: u64, reason: String) {
        self.notes.insert(id, reason);
    }

    /// Rayfish answered nothing: returns true the first time in a row (log
    /// it then only).
    pub fn rayfish_down(&mut self) -> bool {
        self.paused = Some("Rayfish does not answer".into());
        !std::mem::replace(&mut self.down, true)
    }

    /// Follow a receive an app or CLI accept left running (`FilesWatch`).
    pub fn watch(&mut self, w: AcceptWatch, now: u64) {
        self.push_watch(Watch {
            w,
            offer: None,
            transfer: None,
            listed: false,
            since: now,
        });
    }

    fn push_watch(&mut self, w: Watch) {
        self.watches.push_back(w);
        while self.watches.len() > MAX_REMEMBERED {
            self.watches.pop_front();
        }
    }

    /// Decide one check at unix time `now`. `free`: free bytes of the
    /// Downloads volume (None: not read, Err: unreadable); `rayfish`: its
    /// state when asked.
    pub fn plan(
        &mut self,
        q: &FileQueues,
        rayfish: Rayfish,
        free: Option<std::result::Result<u64, String>>,
        margin: u64,
        max_accepts: usize,
        now: u64,
    ) -> Plan {
        self.down = false;
        let mut plan = Plan::default();
        // Notes go with their offers.
        self.notes.retain(|id, _| q.waiting_file(*id).is_some());
        plan.lost = self.follow(q, now, &mut plan.mark);
        self.paused = None;
        self.queued.clear();
        // F-3: an offer like a receive being canceled is never accepted on
        // its own (whatever the setting); holds that outlived their cancel
        // end.
        self.holds.retain(|h| h.until.is_none_or(|t| now < t));
        for f in &q.waiting {
            if self.holds.iter().any(|h| h.covers(f)) {
                self.tried.insert(f.id);
            }
        }
        let Some(folder) = self.folder.clone() else {
            self.paused = Some("Nestwork cannot find your home folder for Downloads".into());
            return plan;
        };
        if self.require_approval() {
            return plan;
        }
        for f in q.waiting.iter().filter(|f| f.needs_ok) {
            self.notes.insert(f.id, NEEDS_OK.to_owned());
        }
        if !self.wants_to_accept(q) {
            return plan;
        }
        match rayfish {
            Rayfish::Active => {}
            Rayfish::Standby => {
                self.paused = Some("Rayfish is on standby".into());
                return plan;
            }
            Rayfish::Unknown | Rayfish::NotAsked => {
                self.paused = Some("Nestwork cannot read Rayfish's status".into());
                return plan;
            }
        }
        let moving = q
            .transfers
            .iter()
            .filter(|t| !t.outgoing && t.state == TransferState::Transferring)
            .count();
        let mut slots = max_accepts.saturating_sub(self.running.len().max(moving));
        let mut free_left = match free {
            // Space the receives already running still take.
            Some(Ok(n)) => Some(n.saturating_sub(self.in_flight(q))),
            Some(Err(why)) => {
                for f in &q.waiting {
                    if self.eligible(f) {
                        self.notes.insert(
                            f.id,
                            format!("Nestwork cannot read the free space in Downloads: {why}"),
                        );
                    }
                }
                return plan;
            }
            None => None,
        };
        let hour_ago = now.saturating_sub(PER_SENDER_WINDOW.as_secs());
        for times in self.per_sender.values_mut() {
            while times.front().is_some_and(|t| *t <= hour_ago) {
                times.pop_front();
            }
        }
        self.per_sender.retain(|_, times| !times.is_empty());
        let floor = q.transfers.iter().map(|t| t.id).max().unwrap_or(0);
        let mut waiting: Vec<_> = q.waiting.iter().collect();
        waiting.sort_by_key(|f| f.id);
        for f in waiting {
            if !self.eligible(f) {
                continue;
            }
            let sent = self.per_sender.get(&f.from.id).map_or(0, VecDeque::len);
            if sent >= MAX_PER_SENDER_HOUR {
                self.notes.insert(f.id, too_many_from(f.from.label()));
                continue;
            }
            if let Some(left) = free_left {
                // Rayfish fetches into its store, then copies into Downloads.
                let need = f.size.saturating_mul(2);
                if left < need.saturating_add(margin) {
                    self.notes.insert(f.id, NOT_ENOUGH_SPACE.to_owned());
                    continue;
                }
                if slots > 0 {
                    free_left = Some(left - need);
                }
            }
            self.notes.remove(&f.id);
            if slots == 0 {
                // F-3: it only waits for a slot: queued, not a question.
                self.queued.insert(f.id);
                continue;
            }
            self.tried.insert(f.id);
            self.running.insert(f.id);
            slots -= 1;
            self.per_sender
                .entry(f.from.id.clone())
                .or_default()
                .push_back(now);
            self.push_watch(Watch {
                w: AcceptWatch {
                    name: f.name.clone(),
                    size: f.size,
                    peer: f.from.id.clone(),
                    floor,
                    folder: folder.clone(),
                },
                offer: Some(f.id),
                transfer: None,
                listed: false,
                since: now,
            });
            plan.accept.push(AcceptJob {
                id: f.id,
                name: f.name.clone(),
                from: f.from.label().to_owned(),
            });
        }
        plan
    }

    /// Bytes the receives running now may still write: for each receive
    /// Rayfish lists offered or moving, twice its size (store, then the copy
    /// into Downloads) less what arrived; twice the size of each accepted
    /// receive not listed yet.
    fn in_flight(&self, q: &FileQueues) -> u64 {
        let listed = q
            .transfers
            .iter()
            .filter(|t| {
                !t.outgoing
                    && matches!(
                        t.state,
                        TransferState::Offered | TransferState::Transferring
                    )
            })
            .map(|t| t.size.saturating_mul(2).saturating_sub(t.transferred))
            .fold(0u64, u64::saturating_add);
        let unlisted = self
            .watches
            .iter()
            .filter(|w| w.transfer.is_none() && !w.listed)
            .map(|w| w.w.size.saturating_mul(2))
            .fold(0u64, u64::saturating_add);
        listed.saturating_add(unlisted)
    }

    /// Match each watch to its transfer; a `Done` one becomes a mark job.
    /// Returns how many were lost from sight.
    fn follow(&mut self, q: &FileQueues, now: u64, marks: &mut Vec<MarkJob>) -> usize {
        let mut lost = 0;
        let mut keep = VecDeque::new();
        for mut w in std::mem::take(&mut self.watches) {
            if w.transfer.is_none() {
                let found = q
                    .transfers
                    .iter()
                    .filter(|t| {
                        !t.outgoing
                            && t.id > w.w.floor
                            && t.peer.id == w.w.peer
                            && t.name == w.w.name
                            && t.size == w.w.size
                            && !self.claimed.contains(&t.id)
                    })
                    .map(|t| t.id)
                    .min();
                if let Some(id) = found {
                    self.claimed.insert(id);
                    w.transfer = Some(id);
                }
            }
            let listed = w
                .transfer
                .and_then(|id| q.transfers.iter().find(|t| t.id == id));
            match listed {
                Some(t) => match t.state {
                    TransferState::Done if w.listed => {}
                    TransferState::Done => match &t.destination {
                        Some(d) => marks.push(MarkJob {
                            listed: d.clone(),
                            folder: w.w.folder.clone(),
                            name: t.name.clone(),
                            from: t.peer.label().to_owned(),
                        }),
                        None => lost += 1,
                    },
                    TransferState::Failed => {}
                    TransferState::Offered | TransferState::Transferring => keep.push_back(w),
                },
                // It left the list before a check saw it done.
                None if w.transfer.is_some() => lost += usize::from(!w.listed),
                // Not listed yet: Rayfish lists a receive as it starts, so
                // give up after a while (an accept running is kept).
                None => {
                    if w.offer.is_some() || now.saturating_sub(w.since) < WATCH_FOR.as_secs() {
                        keep.push_back(w);
                    } else {
                        lost += usize::from(!w.listed);
                    }
                }
            }
        }
        self.watches = keep;
        lost
    }

    /// An accept ended at unix time `now`. Saved: the file is listed (the
    /// accept marked it); still receiving: its watch marks it when done;
    /// an error stays as the offer's note.
    pub fn accept_finished(
        &mut self,
        job: &AcceptJob,
        result: std::result::Result<Accepted, String>,
        now: u64,
    ) {
        self.running.remove(&job.id);
        match result {
            Ok(Accepted::Saved {
                file: Some(file),
                marked,
                ..
            }) => {
                self.accept_ended(job.id, true, now);
                self.received(&file, &job.name, &job.from, now, marked == Some(false));
            }
            Ok(_) => self.accept_ended(job.id, false, now),
            Err(why) => {
                self.watches.retain(|w| w.offer != Some(job.id));
                if !self.canceled.contains(&job.id) {
                    self.notes.insert(
                        job.id,
                        format!("Nestwork could not accept it: {}", clean_message(&why)),
                    );
                }
            }
        }
    }

    fn accept_ended(&mut self, offer: u64, listed: bool, now: u64) {
        if let Some(w) = self.watches.iter_mut().find(|w| w.offer == Some(offer)) {
            w.offer = None;
            w.listed = listed;
            w.since = now;
        }
    }

    /// List a received file (newest first); `unmarked`: marking it failed.
    pub fn received(&mut self, file: &Path, name: &str, from: &str, now: u64, unmarked: bool) {
        self.next_seq += 1;
        let raw = file.to_string_lossy();
        self.recent.push_front(ReceivedFile {
            seq: self.next_seq,
            name: clean_text_max(name, MAX_SHOWN_NAME_CHARS),
            from: clean_message(from),
            shown_path: clean_text_max(&raw, MAX_SHOWN_PATH_CHARS),
            path: if raw.len() <= MAX_KEPT_PATH_BYTES {
                raw.into_owned()
            } else {
                String::new()
            },
            at: now,
            fresh: false,
            unmarked,
        });
        self.recent.truncate(MAX_RECENT);
    }

    /// The view at unix time `now`.
    pub fn view(&self, now: u64) -> ReceiveView {
        ReceiveView {
            require_approval: self.require_approval(),
            settings_error: self.settings.as_ref().and_then(SettingsReading::problem),
            paused: self.paused.clone(),
            folder: self
                .folder
                .as_ref()
                .map(|f| clean_text_max(&f.to_string_lossy(), MAX_SHOWN_PATH_CHARS))
                .unwrap_or_default(),
            notes: self
                .notes
                .iter()
                .map(|(id, reason)| OfferNote {
                    id: *id,
                    reason: reason.clone(),
                })
                .collect(),
            queued: self.queued.iter().copied().collect(),
            recent: self
                .recent
                .iter()
                .map(|r| ReceivedFile {
                    fresh: now.saturating_sub(r.at) < FRESH_FOR.as_secs(),
                    ..r.clone()
                })
                .collect(),
        }
    }
}

/// What went wrong, for a log line: the error's kind, never its text
/// (Rayfish's words can name the file or the Downloads path).
fn error_kind(e: &NestError) -> &'static str {
    match e {
        NestError::Ray { .. } => "rayfish refused",
        NestError::Timeout { .. } => "timed out",
        NestError::RayUnavailable { .. } => "rayfish not running",
        NestError::RayPermission { .. } => "no operator rights",
        NestError::RaySocketUntrusted { .. } => "rayfish socket not trusted",
        NestError::NoMatch(_) => "no longer waiting",
        NestError::Usage(_) => "bad request",
        NestError::Protocol(_) => "protocol",
        NestError::Io(_) => "i/o",
        _ => "other",
    }
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// ---------------------------------------------------------------------------
// The loop

/// How the engine runs auto-accept.
#[derive(Debug, Clone)]
pub struct ReceiveOptions {
    /// Accepts go through it (operator rights, socket checks).
    pub admin: RayAdmin,
    /// Where files are saved; None: [`downloads_dir`] (tests set a folder).
    pub folder: Option<PathBuf>,
    pub every: Duration,
    pub every_down: Duration,
    pub margin: u64,
    pub max_accepts: usize,
    /// How long one accept waits for Rayfish to say the file is saved.
    pub accept_wait: Duration,
    /// F-3: how often a cancel of a receive reads the lists for its offer
    /// ([`CANCEL_POLL`]; tests slow it to widen the moment it waits).
    pub cancel_poll: Duration,
}

impl ReceiveOptions {
    pub fn new(admin: RayAdmin) -> Self {
        Self {
            admin,
            folder: None,
            every: RECEIVE_EVERY,
            every_down: RECEIVE_EVERY_DOWN,
            margin: FREE_SPACE_MARGIN,
            max_accepts: MAX_AUTO_ACCEPTS,
            accept_wait: ACCEPT_WAIT,
            cancel_poll: CANCEL_POLL,
        }
    }
}

/// What the loop needs from the engine.
pub trait ReceiveHost: Clone + Send + Sync + 'static {
    /// Rayfish's state, from a status reading at most [`RECEIVE_EVERY`] old.
    fn rayfish(&self) -> impl Future<Output = Rayfish> + Send;
    /// The latest status reading, to name the senders (no new read).
    fn overview(&self) -> Option<Arc<Overview>>;
    /// The receiving changed: publish the view.
    fn changed(&self) -> impl Future<Output = ()> + Send;
}

/// The running auto-accept, shared with the engine (view, wake-ups).
#[derive(Debug)]
pub struct Receiver {
    paths: Paths,
    opts: ReceiveOptions,
    state: Mutex<ReceiveState>,
    wake: tokio::sync::Notify,
}

impl Receiver {
    pub fn new(paths: Paths, opts: ReceiveOptions) -> Self {
        let folder = opts.folder.clone().or_else(downloads_dir);
        Self {
            paths,
            opts,
            state: Mutex::new(ReceiveState::new(folder)),
            wake: tokio::sync::Notify::new(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ReceiveState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The view now.
    pub fn view(&self) -> ReceiveView {
        self.state().view(unix_now())
    }

    /// Check again now (the setting changed).
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Stop the receive `id` and reject its offer, holding it from
    /// auto-accept meanwhile (F-3, [`cancel_receive`]).
    pub async fn cancel(&self, id: u64) -> Result<ReceiveCanceled> {
        let wait = CancelWait {
            wait: CANCEL_RETURN_WAIT,
            poll: self.opts.cancel_poll,
        };
        cancel_receive(&self.opts.admin, id, Some(self), wait).await
    }

    /// Follow a receive an app or CLI accept left running, to mark it when
    /// done (`FilesWatch`).
    pub fn watch(&self, w: AcceptWatch) -> ReceiveView {
        self.state().watch(w, unix_now());
        self.wake();
        self.view()
    }

    /// Save "Require approval" (blocking write in a worker thread), read it
    /// back into the state and check again.
    pub async fn set_require_approval(&self, on: bool) -> Result<ReceiveView> {
        save_setting(&self.paths, on).await?;
        let paths = self.paths.clone();
        let reading = tokio::task::spawn_blocking(move || FilesSettings::read(&paths))
            .await
            .map_err(|e| NestError::Io(std::io::Error::other(e)))?;
        self.state().set_settings(reading);
        self.wake();
        Ok(self.view())
    }
}

// ---------------------------------------------------------------------------
// Cancel (F-3)

/// What a Cancel of a receive did (F-3; crosses the control socket).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ReceiveCanceled {
    /// Stopped, and its offer `offer` rejected: nothing is saved.
    Rejected {
        #[serde(default)]
        offer: u64,
    },
    /// Stopped; rejecting its offer failed (`why`, cleaned). It waits for
    /// Accept or Reject, and the engine never saves it on its own.
    RejectFailed {
        #[serde(default)]
        offer: u64,
        #[serde(default)]
        why: String,
    },
    /// Stopped; Rayfish did not list its offer again within
    /// [`CANCEL_RETURN_WAIT`] (nothing was rejected; the engine does not
    /// save an offer like it on its own for [`HOLD_FOR`]).
    NotListed,
    /// The receive ended before the cancel ([`FINISHED_FIRST`]); nothing
    /// was rejected.
    FinishedFirst,
    /// An outcome this build does not know.
    #[serde(other)]
    Unknown,
}

impl ReceiveCanceled {
    /// Second fence for text that crossed the control socket.
    pub fn cleaned(self) -> Self {
        match self {
            ReceiveCanceled::RejectFailed { offer, why } => ReceiveCanceled::RejectFailed {
                offer,
                why: clean_message(&why),
            },
            other => other,
        }
    }
}

/// What a Cancel did (F-3): a send from here, or a receive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Canceled {
    /// Rayfish's answer (cleaned); `moving`: the device was fetching it
    /// (Rayfish drops only this machine's copy: it may still arrive,
    /// rf:src/daemon/file_service.rs:1713-1731).
    Send {
        message: String,
        moving: bool,
    },
    Receive(ReceiveCanceled),
}

/// How long the CLI and the app wait for the engine's `FilesCancel`.
pub const CANCEL_REPLY_TIMEOUT: Duration = Duration::from_secs(60);

/// Cancel transfer `id` for the CLI and the app (F-3). A send from here:
/// [`RayAdmin::cancel_transfer`]. A receive: through the running engine
/// (`FilesCancel`, which holds its offer from auto-accept), else, when no
/// engine answers or it does not know the request, here
/// ([`cancel_receive`]; nothing else accepts on its own then, but an older
/// engine might, in the moment between the stop and the reject).
pub async fn cancel_file(paths: Option<&Paths>, admin: &RayAdmin, id: u64) -> Result<Canceled> {
    let list = admin.client().list_files(None).await?;
    let t = list
        .transfers
        .iter()
        .find(|t| t.id == id)
        .ok_or_else(|| not_cancelable(id))?;
    if t.outgoing {
        let moving = t.state == TransferState::Transferring;
        let message = admin.cancel_transfer(id).await?;
        return Ok(Canceled::Send { message, moving });
    }
    if t.state == TransferState::Done {
        return Ok(Canceled::Receive(ReceiveCanceled::FinishedFirst));
    }
    if let Some(paths) = paths {
        let client = crate::control::client::ControlClient::new(paths)
            .with_reply_timeout(CANCEL_REPLY_TIMEOUT);
        match client.files_cancel(id).await {
            Ok(Some(done)) => return Ok(Canceled::Receive(done)),
            Ok(None) | Err(NestError::EngineUnavailable { .. }) => {}
            Err(e) => return Err(e),
        }
    }
    cancel_receive(admin, id, None, CancelWait::default())
        .await
        .map(Canceled::Receive)
}

fn not_cancelable(id: u64) -> NestError {
    NestError::NoMatch(format!(
        "no file with id {id} is being sent or received; `nestwork files` lists them"
    ))
}

/// How long a cancel of a receive waits for its offer, and how often it
/// looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CancelWait {
    pub wait: Duration,
    pub poll: Duration,
}

impl Default for CancelWait {
    fn default() -> Self {
        Self {
            wait: CANCEL_RETURN_WAIT,
            poll: CANCEL_POLL,
        }
    }
}

/// Cancel the receive `id` and drop its file (F-3, orchestrator decision
/// F-3): `CancelTransfer` on a transfer a fresh listing shows incoming and
/// moving; Rayfish stops the fetch and puts the offer back in its queue
/// with its own id (rf:src/daemon/file_service.rs:1700-1712, 320-354);
/// the offer is found again (a waiting offer from the same sender with the
/// same name and size that was not waiting before; the lowest id when
/// several), within `wait.wait`, then rejected (`RejectFile`).
///
/// `receiver`: the running auto-accept, which is told before the stop
/// ([`Receiver`]'s hold) so it never accepts that offer on its own, also
/// when the reject fails (the offer then waits with the reason).
pub async fn cancel_receive(
    admin: &RayAdmin,
    id: u64,
    receiver: Option<&Receiver>,
    wait: CancelWait,
) -> Result<ReceiveCanceled> {
    let list = admin.client().list_files(None).await?;
    let t = list
        .transfers
        .iter()
        .find(|t| t.id == id && !t.outgoing)
        .ok_or_else(|| {
            NestError::NoMatch(format!(
                "no file with id {id} is being received; `nestwork files` lists them"
            ))
        })?;
    match t.state {
        TransferState::Done => return Ok(ReceiveCanceled::FinishedFirst),
        TransferState::Failed => {
            return Err(NestError::NoMatch(format!(
                "file {id} is no longer being received"
            )));
        }
        TransferState::Offered | TransferState::Transferring => {}
    }
    let t = t.clone();
    let before: BTreeSet<u64> = list.waiting.iter().map(|f| f.id).collect();
    let ticket = receiver.map(|r| r.state().hold(&t, before.clone()));
    let found = stop_and_find(admin, &t, &before, wait).await;
    let (Some(r), Some(ticket)) = (receiver, ticket) else {
        return finish_cancel(admin, None, found).await;
    };
    match &found {
        Ok(Found::Offer(offer)) => r.state().release(ticket, Some(*offer), unix_now()),
        Ok(Found::FinishedFirst) => r.state().unhold(ticket),
        Ok(Found::NotListed) | Err(_) => r.state().release(ticket, None, unix_now()),
    }
    let done = finish_cancel(admin, Some(r), found).await;
    r.wake();
    done
}

/// What the stop found.
#[derive(Debug)]
enum Found {
    Offer(u64),
    FinishedFirst,
    NotListed,
}

/// `CancelTransfer` on the receive `t`, then read the lists every
/// `wait.poll` until its offer waits again, it is listed done, or
/// `wait.wait` passed.
async fn stop_and_find(
    admin: &RayAdmin,
    t: &Transfer,
    before: &BTreeSet<u64>,
    wait: CancelWait,
) -> Result<Found> {
    tracing::info!(id = t.id, "canceling a receive");
    if let Err(e) = admin.stop_receive(t.id).await {
        // Rayfish refuses a receive that just ended ("no active transfer").
        if let Ok(list) = admin.client().list_files(None).await
            && list
                .transfers
                .iter()
                .any(|x| x.id == t.id && x.state == TransferState::Done)
        {
            return Ok(Found::FinishedFirst);
        }
        return Err(e);
    }
    let deadline = tokio::time::Instant::now() + wait.wait;
    loop {
        if let Ok(list) = admin.client().list_files(None).await {
            let offer = list
                .waiting
                .iter()
                .filter(|f| offer_like(f, &t.peer.id, &t.name, t.size, before))
                .map(|f| f.id)
                .min();
            if let Some(offer) = offer {
                return Ok(Found::Offer(offer));
            }
            // A receive that finished in the same moment counts as
            // finished (rf:src/daemon/file_service/receive.rs:279-286).
            if list
                .transfers
                .iter()
                .any(|x| x.id == t.id && x.state == TransferState::Done)
            {
                return Ok(Found::FinishedFirst);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(Found::NotListed);
        }
        tokio::time::sleep(wait.poll).await;
    }
}

/// Reject the offer found (the hold is already released).
async fn finish_cancel(
    admin: &RayAdmin,
    receiver: Option<&Receiver>,
    found: Result<Found>,
) -> Result<ReceiveCanceled> {
    match found? {
        Found::FinishedFirst => Ok(ReceiveCanceled::FinishedFirst),
        Found::NotListed => {
            tracing::warn!("a canceled receive's offer was not listed again; it is not rejected");
            Ok(ReceiveCanceled::NotListed)
        }
        Found::Offer(offer) => match admin.reject_file(offer).await {
            Ok(_) => {
                tracing::info!(offer, "canceled receive's offer rejected");
                Ok(ReceiveCanceled::Rejected { offer })
            }
            Err(e) => {
                tracing::info!(
                    offer,
                    error = error_kind(&e),
                    "rejecting a canceled receive's offer failed; it waits"
                );
                let why = clean_message(&e.to_string());
                if let Some(r) = receiver {
                    r.state().note_offer(
                        offer,
                        format!("Canceled; Nestwork could not reject it: {why}"),
                    );
                }
                Ok(ReceiveCanceled::RejectFailed { offer, why })
            }
        },
    }
}

/// Run auto-accept until `cancel` (module docs).
pub async fn run<H: ReceiveHost>(receiver: Arc<Receiver>, host: H, cancel: CancellationToken) {
    loop {
        let every = tokio::select! {
            () = cancel.cancelled() => return,
            every = check(&receiver, &host, &cancel) => every,
        };
        host.changed().await;
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(every) => {}
            () = receiver.wake.notified() => {}
        }
    }
}

/// One check; returns the time to the next.
async fn check<H: ReceiveHost>(
    receiver: &Arc<Receiver>,
    host: &H,
    cancel: &CancellationToken,
) -> Duration {
    let opts = &receiver.opts;
    let paths = receiver.paths.clone();
    if let Ok(reading) = tokio::task::spawn_blocking(move || FilesSettings::read(&paths)).await {
        receiver.state().set_settings(reading);
    }
    let overview = host.overview();
    let q = match opts.admin.client().list_files(overview.as_deref()).await {
        Ok(q) => q,
        Err(e) => {
            if receiver.state().rayfish_down() {
                tracing::info!(
                    error = error_kind(&e),
                    "file lists not readable; auto-accept waits for Rayfish"
                );
            }
            return opts.every_down;
        }
    };
    let (wants, folder) = {
        let s = receiver.state();
        (s.wants_to_accept(&q), s.folder.clone())
    };
    let (rayfish, free) = match (wants, folder) {
        (true, Some(folder)) => {
            let rayfish = host.rayfish().await;
            let free = if rayfish == Rayfish::Active {
                let read = tokio::task::spawn_blocking(move || free_bytes(&folder)).await;
                Some(match read {
                    Ok(Ok(n)) => Ok(n),
                    Ok(Err(e)) => Err(clean_message(&e.to_string())),
                    Err(_) => Err("the check stopped".into()),
                })
            } else {
                None
            };
            (rayfish, free)
        }
        _ => (Rayfish::NotAsked, None),
    };
    let plan = receiver
        .state()
        .plan(&q, rayfish, free, opts.margin, opts.max_accepts, unix_now());
    if plan.lost > 0 {
        tracing::warn!(
            count = plan.lost,
            "files Nestwork accepted left Rayfish's list unseen; they are not marked as downloaded"
        );
    }
    for job in plan.mark {
        let (listed, folder) = (job.listed.clone(), job.folder.clone());
        let marked = tokio::task::spawn_blocking(move || {
            let file = in_folder(&listed, &folder)?;
            let marked = mark_and_log(&file);
            Some((file, marked))
        })
        .await;
        match marked {
            Ok(Some((file, marked))) => receiver.state().received(
                &file,
                &job.name,
                &job.from,
                unix_now(),
                marked == Some(false),
            ),
            _ => tracing::warn!(
                "a file Nestwork accepted is not in the folder it named; it is not marked as downloaded"
            ),
        }
    }
    let folder = receiver.state().folder.clone();
    if let Some(folder) = folder {
        for job in plan.accept {
            let receiver = receiver.clone();
            let host = host.clone();
            let folder = folder.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move {
                tracing::info!(id = job.id, "accepting a file on its own");
                let wait = receiver.opts.accept_wait;
                let accept = receiver
                    .opts
                    .admin
                    .accept_file_waiting(job.id, &folder, wait);
                let result = tokio::select! {
                    () = cancel.cancelled() => return,
                    r = accept => r,
                };
                if let Err(e) = &result {
                    tracing::info!(
                        id = job.id,
                        error = error_kind(e),
                        "accepting a file failed; it waits"
                    );
                }
                let result = result.map_err(|e| e.to_string());
                receiver.state().accept_finished(&job, result, unix_now());
                host.changed().await;
            });
        }
    }
    opts.every
}

#[cfg(test)]
mod tests;
