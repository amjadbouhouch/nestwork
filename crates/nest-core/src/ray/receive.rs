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
//!   moving, whichever is more); each offer id is tried once per engine run
//!   (a failure leaves it waiting for a manual Accept, the reason shown);
//!   no accept while Rayfish is on standby or its status cannot be read;
//!   no accept when the free space of the Downloads volume minus the file's
//!   size (as the sender says) would be below [`FREE_SPACE_MARGIN`] (the
//!   offer waits with [`NOT_ENOUGH_SPACE`] and is checked again each time).
//! - **Marking** ([`mark_downloaded`]): every file Nestwork accepted, on its
//!   own or by a click (`RayAdmin::accept_file`), is marked as downloaded
//!   from the network once Rayfish says it is saved: macOS
//!   `com.apple.quarantine` (as Safari writes it, agent "Nestwork"),
//!   Windows the `Zone.Identifier` stream with `ZoneId=3`; Linux nothing.
//!   **Gap:** Rayfish writes the file and only then answers, so the file is
//!   in Downloads, unmarked, for that moment (and until the next check, at
//!   most [`RECEIVE_EVERY`] later, for a receive that outlived the accept's
//!   wait). Nestwork never opens or runs a received file.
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

use super::model::{Overview, clean_message, clean_text_max};
use super::mutate::RayAdmin;
use super::transfer::{
    ACCEPT_WAIT, Accepted, FileQueues, MAX_SHOWN_NAME_CHARS, MAX_SHOWN_PATH_CHARS, TransferState,
    downloads_dir,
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

/// Largest `files.toml` read.
const MAX_SETTINGS_LEN: u64 = 4096;

// ---------------------------------------------------------------------------
// Settings

/// `files.toml`: what survives an engine restart.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesSettings {
    /// Files wait for Accept / Reject (F-1's behaviour). Off by default:
    /// files from your devices are saved in Downloads as they arrive.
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
            let paths = paths.clone();
            tokio::task::spawn_blocking(move || {
                FilesSettings {
                    require_approval: on,
                }
                .save(&paths)
            })
            .await
            .map_err(|_| NestError::Config("saving the files settings stopped".into()))??;
            Ok(false)
        }
        Err(e) => Err(e),
    }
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

/// Mark `file` (blocking) and log the outcome by kind only.
pub(crate) fn mark_and_log(file: &Path) {
    match mark_downloaded(file) {
        Ok(m) => tracing::debug!(outcome = ?m, "received file marked as downloaded"),
        Err(e) => tracing::warn!(error = ?e.kind(), "could not mark a received file as downloaded"),
    }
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

/// One received file to mark and list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkJob {
    pub file: PathBuf,
    pub name: String,
    pub from: String,
}

/// What one check decided.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub accept: Vec<AcceptJob>,
    pub mark: Vec<MarkJob>,
}

/// The receiving's state for one engine run.
#[derive(Debug, Default)]
pub struct ReceiveState {
    /// Offer ids an accept was started for (each once per run).
    tried: BTreeSet<u64>,
    /// Accepts running now.
    running: BTreeSet<u64>,
    notes: BTreeMap<u64, String>,
    /// Saved files already marked and listed.
    seen: BTreeSet<PathBuf>,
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
            && q.waiting
                .iter()
                .any(|f| !self.tried.contains(&f.id) && !self.running.contains(&f.id))
    }

    /// Rayfish answered nothing: returns true the first time in a row (log
    /// it then only).
    pub fn rayfish_down(&mut self) -> bool {
        self.paused = Some("Rayfish does not answer".into());
        !std::mem::replace(&mut self.down, true)
    }

    /// Decide one check. `free`: free bytes of the Downloads volume (None:
    /// not read, Err: unreadable); `rayfish`: its state when asked.
    pub fn plan(
        &mut self,
        q: &FileQueues,
        rayfish: Rayfish,
        free: Option<std::result::Result<u64, String>>,
        margin: u64,
        max_accepts: usize,
    ) -> Plan {
        self.down = false;
        let mut plan = Plan::default();
        // Notes go with their offers.
        self.notes.retain(|id, _| q.waiting_file(*id).is_some());
        // Saved files: received here, into the folder Nestwork names.
        if let Some(folder) = &self.folder {
            for t in &q.transfers {
                if t.outgoing || t.state != TransferState::Done {
                    continue;
                }
                let Some(file) = &t.destination else { continue };
                if file.parent() != Some(folder.as_path()) || self.seen.contains(file) {
                    continue;
                }
                remember(&mut self.seen, file.clone());
                plan.mark.push(MarkJob {
                    file: file.clone(),
                    name: t.name.clone(),
                    from: t.peer.label().to_owned(),
                });
            }
        }
        self.paused = None;
        if self.folder.is_none() {
            self.paused = Some("Nestwork cannot find your home folder for Downloads".into());
            return plan;
        }
        if self.require_approval() || !self.wants_to_accept(q) {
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
            Some(Ok(n)) => Some(n),
            Some(Err(why)) => {
                for f in &q.waiting {
                    if !self.tried.contains(&f.id) && !self.running.contains(&f.id) {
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
        let mut waiting: Vec<_> = q.waiting.iter().collect();
        waiting.sort_by_key(|f| f.id);
        for f in waiting {
            if slots == 0 {
                break;
            }
            if self.tried.contains(&f.id) || self.running.contains(&f.id) {
                continue;
            }
            if let Some(left) = free_left {
                if left.saturating_sub(f.size) < margin {
                    self.notes.insert(f.id, NOT_ENOUGH_SPACE.to_owned());
                    continue;
                }
                free_left = Some(left - f.size);
            }
            self.notes.remove(&f.id);
            remember(&mut self.tried, f.id);
            self.running.insert(f.id);
            slots -= 1;
            plan.accept.push(AcceptJob {
                id: f.id,
                name: f.name.clone(),
                from: f.from.label().to_owned(),
            });
        }
        plan
    }

    /// An accept ended. Saved: the file is listed (the caller marked it);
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
                file: Some(file), ..
            }) => {
                if !self.seen.contains(&file) {
                    remember(&mut self.seen, file.clone());
                    self.received(&file, &job.name, &job.from, now);
                }
            }
            // Receiving: the next checks list it once Rayfish says Done.
            Ok(_) => {}
            Err(why) => {
                self.notes.insert(
                    job.id,
                    format!("Nestwork could not accept it: {}", clean_message(&why)),
                );
            }
        }
    }

    /// List a received file (newest first).
    pub fn received(&mut self, file: &Path, name: &str, from: &str, now: u64) {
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

/// Insert into a capped set: past [`MAX_REMEMBERED`] the smallest goes.
fn remember<T: Ord>(set: &mut BTreeSet<T>, item: T) {
    set.insert(item);
    while set.len() > MAX_REMEMBERED {
        set.pop_first();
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

    /// Save "Require approval" (blocking write in a worker thread), read it
    /// back into the state and check again.
    pub async fn set_require_approval(&self, on: bool) -> Result<ReceiveView> {
        let paths = self.paths.clone();
        let reading = tokio::task::spawn_blocking(move || {
            FilesSettings {
                require_approval: on,
            }
            .save(&paths)
            .map(|()| FilesSettings::read(&paths))
        })
        .await
        .map_err(|e| NestError::Io(std::io::Error::other(e)))??;
        self.state().set_settings(reading);
        self.wake();
        Ok(self.view())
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
                tracing::info!(error = %e, "file lists not readable; auto-accept waits for Rayfish");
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
        .plan(&q, rayfish, free, opts.margin, opts.max_accepts);
    for job in plan.mark {
        let file = job.file.clone();
        let _ = tokio::task::spawn_blocking(move || mark_and_log(&file)).await;
        receiver
            .state()
            .received(&job.file, &job.name, &job.from, unix_now());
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
                    r = accept => r.map_err(|e| e.to_string()),
                };
                if let Err(e) = &result {
                    tracing::info!(id = job.id, error = %e, "accepting a file failed; it waits");
                }
                receiver.state().accept_finished(&job, result, unix_now());
                host.changed().await;
            });
        }
    }
    opts.every
}

#[cfg(test)]
mod tests;
