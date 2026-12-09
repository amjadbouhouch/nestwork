//! Push/pull clipboard text to approved peers over nest-link. Slice S8. High review.
//!
//! [`ClipSync`] is the engine's clipboard state:
//! - **sending** ([`ClipSync::push_to`], auto mode via
//!   [`ClipSync::send_auto_one`]): [`Snapshot::sendable`] text only (non-empty,
//!   at most [`MAX_TEXT`] bytes, never a concealed copy); the peer is reached
//!   with the [`Dialer`] (mesh SSH → `link.sock`), and its link server decides
//!   whether we are approved there;
//! - **receiving** ([`ClipSync::receive`], the `ClipboardPush` handler): the
//!   link server has already checked that the sender's *key* is approved here
//!   (at the handshake and again for this request) and that the text fits the
//!   cap; we refuse stale auto pushes (per-key sequence numbers; a manual
//!   push always applies), record the text's hash so the watcher does not
//!   send it back (no A → B → A echo), and set the clipboard with the
//!   exclude-from-history marker;
//! - **serving** ([`ClipSync::serve_get`], `ClipboardGet`): same rules as
//!   sending; on an OS that cannot tell password-manager copies apart
//!   (Linux for now), only while auto mode is on here;
//! - **pulling** ([`ClipSync::pull`]): like receiving, from a peer we dialed.
//!
//! Auto mode and pull deal only with engines whose key — verified in the
//! handshake, never the endpoint id they claim — is on our approved list.
//!
//! Nothing here logs or returns clipboard text: sizes, salted hashes and
//! peer names only.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::{
    ArboardClipboard, CLIPBOARD_TIMEOUT, Clipboard, GatedClipboard, Hasher, MAX_TEXT, Snapshot,
    TextHash, Unsendable,
};
use crate::approvals::{ApprovalStore, clean};
use crate::config::Paths;
use crate::error::{NestError, Result};
use crate::identity::{Identity, PUBLIC_KEY_LEN, private_fs};
use crate::link::dial::{DialOptions, Dialer};
use crate::link::handshake::LocalInfo;
use crate::link::rpc::{ClipboardContent, ClipboardPush, ErrorCode, RpcError};
use crate::link::server::LinkPeer;
use crate::ray::{Machine, Online, RayClient};

/// Default clipboard poll period of the watcher.
pub const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Largest `clip.toml` read.
const MAX_SETTINGS_LEN: u64 = 4096;

/// Most senders whose last sequence number is remembered.
const MAX_SENDERS: usize = 1024;

/// Most received texts remembered until the watcher has seen them.
const MAX_RECEIVED: usize = 16;

// ---------------------------------------------------------------------------
// Settings (persisted) and options
// ---------------------------------------------------------------------------

/// `clip.toml`: what survives an engine restart.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipSettings {
    /// Send every new copy to approved, online machines. Off by default.
    #[serde(default)]
    pub auto: bool,
}

impl ClipSettings {
    /// Read `clip.toml` (blocking). Missing → defaults. A file that is not
    /// private, a symlink, or does not parse is an error (the engine then
    /// keeps auto mode off).
    pub fn load(paths: &Paths) -> Result<Self> {
        let path = paths.clip_settings();
        let bytes = match private_fs::read_private_file(&path, MAX_SETTINGS_LEN) {
            Ok(b) => b,
            Err(NestError::NotFound { .. }) => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let text = String::from_utf8(bytes)
            .map_err(|_| NestError::Config(format!("{} is not UTF-8", path.display())))?;
        toml::from_str(&text)
            .map_err(|e| NestError::Config(format!("{} is not valid: {e}", path.display())))
    }

    /// Write `clip.toml` atomically, 0600, in the private home (blocking).
    pub fn save(&self, paths: &Paths) -> Result<()> {
        private_fs::ensure_private_dir(paths.home())?;
        let text =
            toml::to_string(self).map_err(|e| NestError::Config(format!("clip settings: {e}")))?;
        let body = format!(
            "# Nestwork clipboard settings; change with `nestwork clip auto on|off`.\n{text}"
        );
        private_fs::write_private_file_atomic(&paths.clip_settings(), body.as_bytes())?;
        Ok(())
    }
}

/// How the engine runs the clipboard.
#[derive(Clone)]
pub struct ClipOptions {
    /// Default: the system clipboard ([`ArboardClipboard`]). Tests pass a
    /// [`MemoryClipboard`](super::MemoryClipboard).
    pub clipboard: Arc<dyn Clipboard>,
    /// Watcher poll period (auto mode only; nothing is read while it is off).
    pub poll_interval: Duration,
    /// A new copy must stay unchanged this long before auto mode sends it.
    pub debounce: Duration,
    /// Deadlines for reaching a peer's engine.
    pub dial: DialOptions,
    /// Deadline of one clipboard read or write ([`GatedClipboard`]).
    pub clipboard_timeout: Duration,
}

impl std::fmt::Debug for ClipOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipOptions")
            .field("clipboard", &self.clipboard.name())
            .field("poll_interval", &self.poll_interval)
            .field("debounce", &self.debounce)
            .field("dial", &self.dial)
            .field("clipboard_timeout", &self.clipboard_timeout)
            .finish()
    }
}

impl Default for ClipOptions {
    fn default() -> Self {
        Self {
            clipboard: Arc::new(ArboardClipboard::new()),
            poll_interval: POLL_INTERVAL,
            debounce: POLL_INTERVAL,
            dial: DialOptions::default(),
            clipboard_timeout: CLIPBOARD_TIMEOUT,
        }
    }
}

// ---------------------------------------------------------------------------
// API types (control protocol payloads; msgpack named maps)
// ---------------------------------------------------------------------------

/// One clipboard transfer, for `clip status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipEvent {
    /// Peer label (Rayfish name, or the name we approved it under).
    #[serde(default)]
    pub peer: String,
    #[serde(default)]
    pub bytes: u64,
    /// Unix seconds.
    #[serde(default)]
    pub at: u64,
}

/// What `nestwork clip status` shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipStatus {
    #[serde(default)]
    pub auto: bool,
    /// `system` or `memory`.
    #[serde(default)]
    pub backend: String,
    /// This OS can tell password-manager copies apart (macOS, Windows).
    #[serde(default)]
    pub concealed_check: bool,
    #[serde(default)]
    pub max_bytes: u64,
    /// Texts sent / received since the engine started.
    #[serde(default)]
    pub sent: u64,
    #[serde(default)]
    pub received: u64,
    #[serde(default)]
    pub last_sent: Option<ClipEvent>,
    #[serde(default)]
    pub last_received: Option<ClipEvent>,
    /// Last auto-mode failure (no clipboard text in it).
    #[serde(default)]
    pub last_error: Option<String>,
}

/// Result of `clip push` / `clip pull`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipReport {
    #[serde(default)]
    pub peer: String,
    #[serde(default)]
    pub bytes: u64,
}

// ---------------------------------------------------------------------------
// ClipSync
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct State {
    /// The clipboard content the watcher has dealt with (sent, skipped, or
    /// written by us after a receive/pull). A copy with this hash is not new.
    last_seen: Option<TextHash>,
    /// The baseline read failed (clipboard not readable yet): the watcher's
    /// first successful read becomes the baseline instead.
    baseline_pending: bool,
    /// Last sequence number we sent.
    seq: u64,
    /// Texts written here by a receive or pull that the watcher has not
    /// seen on the clipboard yet (newest last). The watcher never sends them.
    written: std::collections::VecDeque<TextHash>,
    /// Per sender key: highest sequence number applied (refuses stale auto pushes).
    last_in: HashMap<[u8; PUBLIC_KEY_LEN], u64>,
    sent: u64,
    received: u64,
    last_sent: Option<ClipEvent>,
    last_received: Option<ClipEvent>,
    last_error: Option<String>,
}

/// A copy on its way out in auto mode: one sequence number for every peer.
/// `Debug` shows the size and hash only.
#[derive(Clone)]
pub struct Outgoing {
    text: Arc<str>,
    hash: TextHash,
    seq: u64,
    /// Auto-mode generation it was copied in ([`ClipSync::is_current`]).
    generation: u64,
}

impl std::fmt::Debug for Outgoing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Outgoing({} bytes, {}, seq {}, gen {})",
            self.text.len(),
            self.hash,
            self.seq,
            self.generation
        )
    }
}

/// The engine's clipboard. Cheap to share (`Arc`).
pub struct ClipSync {
    paths: Paths,
    clipboard: GatedClipboard,
    identity: Arc<Identity>,
    approvals: ApprovalStore,
    dialer: Dialer,
    hasher: Hasher,
    opts: ClipOptions,
    auto: watch::Sender<bool>,
    /// Bumped by every [`ClipSync::set_auto`]: a copy from an older
    /// generation is never sent, so nothing queued before auto mode went
    /// off goes out after it comes back on.
    generation: AtomicU64,
    /// Held for a whole [`ClipSync::set_auto`]: concurrent calls run one
    /// after the other, so memory, `clip.toml` and each reply agree.
    auto_change: tokio::sync::Mutex<()>,
    /// Held by [`ClipSync::receive`] from its ordering check to its
    /// sequence update, across the clipboard write: a push checked while
    /// a newer one is still being written waits for it, then is refused.
    receiving: tokio::sync::Mutex<()>,
    state: Mutex<State>,
}

impl std::fmt::Debug for ClipSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipSync")
            .field("auto", &*self.auto.borrow())
            .field("opts", &self.opts)
            .finish_non_exhaustive()
    }
}

/// Unix seconds now.
fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn refused(message: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::Refused, message)
}

/// Refusal of an auto push older than the last one applied from that engine.
pub const STALE_MSG: &str = "older than the last copy received";

/// Message of the [`ErrorCode::SharingOff`] refusal (`ClipboardGet` on an
/// OS without the concealed check, auto mode off). No command in it: the
/// dialing side writes its own hint from the code.
pub const SHARING_OFF_MSG: &str =
    "clipboard sharing is off on this machine (no password-manager check, auto mode off)";

/// Upper bound of one `clip push` / `clip pull` inside the engine
/// ([`DialOptions::call_timeout`]). The CLI waits a little longer than this.
pub fn transfer_timeout(dial: &DialOptions) -> Duration {
    dial.call_timeout()
}

impl ClipSync {
    /// `auto` is the persisted setting ([`ClipSettings::load`]). When it is
    /// on, call [`ClipSync::take_baseline`] before the watcher starts.
    pub fn new(
        paths: Paths,
        ray: RayClient,
        identity: Arc<Identity>,
        approvals: ApprovalStore,
        opts: ClipOptions,
        auto: bool,
    ) -> Result<Self> {
        let dialer = Dialer::new(
            paths.clone(),
            ray,
            identity.clone(),
            approvals.clone(),
            opts.dial.clone(),
        );
        Ok(Self {
            paths,
            clipboard: GatedClipboard::new(opts.clipboard.clone(), opts.clipboard_timeout),
            identity,
            approvals,
            dialer,
            hasher: Hasher::new()?,
            opts,
            auto: watch::channel(auto).0,
            generation: AtomicU64::new(0),
            auto_change: tokio::sync::Mutex::new(()),
            receiving: tokio::sync::Mutex::new(()),
            state: Mutex::new(State::default()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn options(&self) -> &ClipOptions {
        &self.opts
    }

    /// The dialer this engine reaches peer engines with (also used by
    /// `services <peer>`; it shares the remote-home cache and deadlines).
    pub fn dialer(&self) -> &Dialer {
        &self.dialer
    }

    pub fn clipboard(&self) -> &GatedClipboard {
        &self.clipboard
    }

    pub fn hash(&self, text: &str) -> TextHash {
        self.hasher.hash(text)
    }

    pub fn auto(&self) -> bool {
        *self.auto.borrow()
    }

    /// Follow auto mode changes (the watcher).
    pub fn subscribe_auto(&self) -> watch::Receiver<bool> {
        self.auto.subscribe()
    }

    /// Turn auto mode on or off and save it (`clip.toml`). The setting
    /// changes only if the file was written. Turning it on takes the
    /// baseline first ([`ClipSync::take_baseline`]). Calls run one at a
    /// time; each reply shows the state that call left.
    pub async fn set_auto(&self, on: bool) -> Result<ClipStatus> {
        let _one = self.auto_change.lock().await;
        // First: copies queued until now are dropped, whatever happens next.
        self.generation.fetch_add(1, Ordering::SeqCst);
        let paths = self.paths.clone();
        tokio::task::spawn_blocking(move || ClipSettings { auto: on }.save(&paths))
            .await
            .map_err(|e| NestError::Io(std::io::Error::other(format!("clip settings: {e}"))))??;
        if on && !self.auto() {
            self.take_baseline().await;
        }
        self.auto.send_replace(on);
        tracing::info!(auto = on, "clipboard auto mode changed");
        Ok(self.status())
    }

    /// The current auto-mode generation. The watcher loads it before it
    /// reads the clipboard and stamps what it read with it
    /// ([`ClipSync::outgoing`]).
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Whether auto mode is on and `out` was copied in its current
    /// generation (not before a [`ClipSync::set_auto`]).
    pub fn is_current(&self, out: &Outgoing) -> bool {
        self.auto() && out.generation == self.generation.load(Ordering::SeqCst)
    }

    /// Baseline: what is on the clipboard now is not a new copy, so auto
    /// mode sends only copies made after this returns. Taken when auto mode
    /// turns on and when the engine starts with it saved on. If the
    /// clipboard cannot be read now, the watcher's first successful read
    /// becomes the baseline.
    pub async fn take_baseline(&self) {
        match super::read(&self.clipboard).await {
            Ok(snap) => {
                self.lock().baseline_pending = false;
                if let Some(t) = snap.text() {
                    self.claim_new(self.hash(t));
                }
            }
            Err(e) => {
                tracing::debug!(error = %e, "clipboard: baseline read failed; next read is the baseline");
                self.lock().baseline_pending = true;
            }
        }
    }

    /// The watcher read the clipboard successfully: if the baseline is
    /// still to be taken, `h` is it (and not a new copy). Returns whether it was.
    pub fn settle_baseline(&self, h: Option<TextHash>) -> bool {
        let mut s = self.lock();
        if !std::mem::take(&mut s.baseline_pending) {
            return false;
        }
        if h.is_some() {
            s.last_seen = h;
        }
        true
    }

    pub fn status(&self) -> ClipStatus {
        let s = self.lock();
        ClipStatus {
            auto: self.auto(),
            backend: self.clipboard.backend().name().to_owned(),
            concealed_check: self.clipboard.backend().detects_concealed(),
            max_bytes: MAX_TEXT as u64,
            sent: s.sent,
            received: s.received,
            last_sent: s.last_sent.clone(),
            last_received: s.last_received.clone(),
            last_error: s.last_error.clone(),
        }
    }

    /// The hash the watcher treats as "already handled".
    pub fn last_seen(&self) -> Option<TextHash> {
        self.lock().last_seen
    }

    /// We are about to write `h` to the clipboard (receive or pull): the
    /// watcher must treat it as handled, even if it is in the middle of a poll.
    fn mark_written(&self, h: TextHash) {
        let mut s = self.lock();
        s.last_seen = Some(h);
        if s.written.len() >= MAX_RECEIVED {
            s.written.pop_front();
        }
        s.written.push_back(h);
    }

    /// The watcher saw `h` on the clipboard, unchanged for the debounce time.
    /// `true` = a new copy made on this machine, to send; `false` = already
    /// handled (sent before, or written by us after a receive or pull).
    pub fn claim_new(&self, h: TextHash) -> bool {
        let mut s = self.lock();
        if let Some(i) = s.written.iter().position(|r| *r == h) {
            s.written.remove(i);
            s.last_seen = Some(h);
            return false;
        }
        if s.last_seen == Some(h) {
            return false;
        }
        s.last_seen = Some(h);
        true
    }

    /// Next sequence number: increasing, and above the wall clock in
    /// milliseconds so a restarted engine is not taken for a stale one.
    fn next_seq(&self) -> u64 {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let mut s = self.lock();
        s.seq = (s.seq + 1).max(now_ms);
        s.seq
    }

    fn record_sent(&self, peer: &str, bytes: usize) {
        let mut s = self.lock();
        s.sent += 1;
        s.last_sent = Some(ClipEvent {
            peer: peer.to_owned(),
            bytes: bytes as u64,
            at: now_secs(),
        });
    }

    fn record_received(&self, peer: &str, bytes: usize) {
        let mut s = self.lock();
        s.received += 1;
        s.last_received = Some(ClipEvent {
            peer: peer.to_owned(),
            bytes: bytes as u64,
            at: now_secs(),
        });
    }

    fn record_error(&self, e: String) {
        self.lock().last_error = Some(e);
    }

    /// The one `ClipboardPush` builder.
    fn push_msg(&self, text: String, seq: u64, manual: bool) -> ClipboardPush {
        ClipboardPush {
            text,
            origin: self.identity.fingerprint(),
            seq,
            manual,
        }
    }

    /// Dial `machine`, push `msg`, close (in the background). `auto` = an
    /// auto-mode copy: the answering engine must be approved here
    /// ([`Dialer::ensure_approved`]) and the copy still current
    /// ([`ClipSync::is_current`]) right before the push. Returns the peer's
    /// label, or `None` when an auto copy was dropped.
    async fn push_link(
        &self,
        machine: &Machine,
        local: &LocalInfo,
        msg: ClipboardPush,
        auto: Option<&Outgoing>,
    ) -> Result<Option<String>> {
        let mut link = self.dialer.dial(machine, local).await?;
        let res = async {
            if let Some(out) = auto {
                self.dialer
                    .ensure_approved(&link, machine, "not sent", NestError::Clipboard)
                    .await?;
                if !self.is_current(out) {
                    return Ok(false);
                }
            }
            link.clipboard_push(msg).await.map(|()| true)
        }
        .await;
        let label = link.label().to_owned();
        self.dialer.close_later(link);
        res.map(|sent| sent.then_some(label))
    }

    /// `nestwork clip push <peer>`: send this machine's clipboard text to the
    /// peer `target` resolves to. The peer is looked up only once there is
    /// something to send: an empty or concealed clipboard costs no Rayfish
    /// request and no dial. A manual push is applied whatever its sequence.
    pub async fn push_to(
        &self,
        target: impl std::future::Future<Output = Result<(Machine, LocalInfo)>>,
    ) -> Result<ClipReport> {
        let snap = super::read(&self.clipboard).await?;
        let text = snap
            .sendable()
            .map_err(|why| NestError::Clipboard(format!("{why}; nothing was sent")))?
            .to_owned();
        let hash = self.hash(&text);
        let bytes = text.len();
        let (machine, local) = target.await?;
        let msg = self.push_msg(text, self.next_seq(), true);
        let label = self
            .push_link(&machine, &local, msg, None)
            .await?
            .expect("a manual push is never dropped");
        self.record_sent(&label, bytes);
        tracing::info!(peer = %label, bytes, hash = %hash, "clipboard pushed");
        Ok(ClipReport {
            peer: label,
            bytes: bytes as u64,
        })
    }

    /// `nestwork clip pull <peer>`: fetch `machine`'s clipboard text and set
    /// it here. Only from an engine approved here (by key). Recorded as seen,
    /// so auto mode does not send it back.
    pub async fn pull(&self, machine: &Machine, local: &LocalInfo) -> Result<ClipReport> {
        let mut link = self.dialer.dial(machine, local).await?;
        let label = link.label().to_owned();
        let res = async {
            self.dialer
                .ensure_approved(&link, machine, "nothing changed here", NestError::Clipboard)
                .await?;
            link.clipboard_get().await
        }
        .await;
        self.dialer.close_later(link);
        let text = match res?.text {
            Some(t) if !t.is_empty() => t,
            _ => {
                return Err(NestError::Clipboard(format!(
                    "{label:?}: {}; nothing changed here",
                    Unsendable::NoText
                )));
            }
        };
        if text.len() > MAX_TEXT {
            return Err(NestError::Clipboard(format!(
                "{label:?} sent {} bytes, over the {MAX_TEXT} byte limit; nothing changed here",
                text.len()
            )));
        }
        let bytes = text.len();
        let hash = self.hash(&text);
        self.mark_written(hash);
        super::write(&self.clipboard, text).await?;
        self.record_received(&label, bytes);
        tracing::info!(peer = %label, bytes, hash = %hash, "clipboard pulled");
        Ok(ClipReport {
            peer: label,
            bytes: bytes as u64,
        })
    }

    /// `ClipboardPush` from an approved engine (the link server checked the
    /// key and the size before calling this). An auto push not newer than
    /// the last one applied from that key is refused, so the last copy wins.
    pub async fn receive(&self, peer: &LinkPeer, push: ClipboardPush) -> Result<(), RpcError> {
        let ClipboardPush {
            text, seq, manual, ..
        } = push;
        let name = clean(&peer.name, 64);
        if text.is_empty() {
            return Err(refused("empty clipboard text"));
        }
        if text.len() > MAX_TEXT {
            return Err(refused(Unsendable::TooLarge(text.len()).to_string()));
        }
        let hash = self.hash(&text);
        let bytes = text.len();
        // Keyed by the verified key, never by the claimed endpoint id.
        let key = peer.key.to_bytes();
        // One receive at a time, from the check to the sequence update.
        let _one = self.receiving.lock().await;
        if seq != 0 && !manual {
            let last = self.lock().last_in.get(&key).copied();
            if last.is_some_and(|l| seq <= l) {
                tracing::info!(peer = %name, bytes, "clipboard push older than the last copy received; refused");
                return Err(refused(STALE_MSG));
            }
        }
        // Before the write: the watcher must never see it as a new copy.
        self.mark_written(hash);
        if let Err(e) = super::write(&self.clipboard, text).await {
            // The cause, here on the receiving machine (NW-63); the sender
            // gets the fixed reason code only.
            let reason = e.clip_fault();
            tracing::warn!(peer = %name, bytes, ?reason, error = %e, "could not set the clipboard");
            return Err(RpcError::new(
                ErrorCode::Internal,
                "the clipboard could not be set on that machine",
            )
            .with_reason(reason));
        }
        // Only once applied: a failed write does not make a retry look stale.
        if seq != 0 {
            let mut s = self.lock();
            let last = s.last_in.get(&key).copied();
            if s.last_in.len() >= MAX_SENDERS && last.is_none() {
                s.last_in.clear();
            }
            s.last_in.insert(key, last.map_or(seq, |l| l.max(seq)));
        }
        self.record_received(&name, bytes);
        tracing::info!(peer = %name, bytes, hash = %hash, manual, "clipboard received");
        Ok(())
    }

    /// `ClipboardGet` from an approved engine. Where the OS cannot tell
    /// password-manager copies apart, only while auto mode is on here.
    pub async fn serve_get(&self, peer: &LinkPeer) -> Result<ClipboardContent, RpcError> {
        let name = clean(&peer.name, 64);
        if !self.clipboard.backend().detects_concealed() && !self.auto() {
            tracing::info!(peer = %name, "clipboard get refused: sharing is off (no concealed check)");
            return Err(RpcError::new(ErrorCode::SharingOff, SHARING_OFF_MSG));
        }
        let snap = super::read(&self.clipboard).await.map_err(|e| {
            let reason = e.clip_fault();
            tracing::warn!(peer = %name, ?reason, error = %e, "clipboard read failed");
            RpcError::new(ErrorCode::Internal, "the clipboard could not be read")
                .with_reason(reason)
        })?;
        let text = match snap.sendable() {
            Ok(t) => Some(t.to_owned()),
            Err(Unsendable::NoText) => None,
            Err(why) => {
                tracing::info!(peer = %name, reason = %why, "clipboard get refused");
                return Err(refused(why.to_string()));
            }
        };
        if let Some(t) = &text {
            self.record_sent(&name, t.len());
            tracing::info!(peer = %name, bytes = t.len(), "clipboard served");
        }
        Ok(ClipboardContent {
            text,
            origin: self.identity.fingerprint(),
            seq: 0,
        })
    }

    /// Prepare a new copy for auto mode, with its sequence number; `None`
    /// (and a log line, no text) when it must not leave: concealed, empty
    /// or too large. `generation` is [`ClipSync::generation`] as loaded
    /// before `snap` was read, so a copy read before a
    /// [`ClipSync::set_auto`] is never current after it.
    pub fn outgoing(&self, snap: &Snapshot, generation: u64) -> Option<Outgoing> {
        match snap.sendable() {
            Ok(text) => Some(Outgoing {
                text: Arc::from(text),
                hash: self.hash(text),
                seq: self.next_seq(),
                generation,
            }),
            Err(Unsendable::NoText) => None,
            Err(why) => {
                tracing::info!(reason = %why, "clipboard: copy not sent");
                None
            }
        }
    }

    /// Auto mode: the machines in `machines` to send to: not offline, and
    /// approved here. This is a cheap filter on the endpoint id the engine
    /// claimed when it was approved; [`ClipSync::send_auto_one`] decides on
    /// its key after the handshake.
    pub async fn auto_targets(&self, machines: Vec<Machine>) -> Vec<Machine> {
        let approved = match self.approvals.snapshot().await {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(error = %e, "clipboard: cannot read approvals; nothing sent");
                self.record_error(format!("cannot read approvals: {e}"));
                return Vec::new();
            }
        };
        machines
            .into_iter()
            .filter(|m| m.state != Online::Offline)
            .filter(|m| {
                approved
                    .approved
                    .iter()
                    .any(|a| a.endpoint_id == m.endpoint_id)
            })
            .collect()
    }

    /// Auto mode: send `out` to one machine, if the engine answering there
    /// is approved here by key. Logs and records the outcome (no text).
    pub async fn send_auto_one(&self, m: &Machine, local: &LocalInfo, out: &Outgoing) -> bool {
        let bytes = out.text.len();
        if !self.is_current(out) {
            tracing::debug!(bytes, hash = %out.hash, "clipboard: auto mode changed since this copy; not sent");
            return false;
        }
        let msg = self.push_msg(out.text.to_string(), out.seq, false);
        match self.push_link(m, local, msg, Some(out)).await {
            Ok(None) => {
                tracing::debug!(bytes, hash = %out.hash, "clipboard: auto mode changed during the dial; not sent");
                false
            }
            Ok(Some(label)) => {
                self.record_sent(&label, bytes);
                tracing::info!(peer = %label, bytes, hash = %out.hash, "clipboard sent (auto)");
                true
            }
            Err(e) => {
                let label = m.label();
                tracing::warn!(peer = %label, bytes, hash = %out.hash, error = %e, "clipboard: auto send failed");
                self.record_error(format!("{label:?}: {e}"));
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::MemoryClipboard;
    use crate::identity::Identity;
    use crate::link::rpc::ClipFault;

    struct Fx {
        _tmp: tempfile::TempDir,
        sync: Arc<ClipSync>,
        clip: MemoryClipboard,
        peer: LinkPeer,
    }

    fn fx() -> Fx {
        fx_with(MemoryClipboard::new())
    }

    fn fx_with(clip: MemoryClipboard) -> Fx {
        fx_with_timeout(clip, CLIPBOARD_TIMEOUT)
    }

    fn fx_with_timeout(clip: MemoryClipboard, clipboard_timeout: Duration) -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path().join("home")).unwrap();
        let opts = ClipOptions {
            clipboard: Arc::new(clip.clone()),
            clipboard_timeout,
            ..ClipOptions::default()
        };
        let sync = ClipSync::new(
            paths.clone(),
            RayClient::new(tmp.path().join("no-ray.sock")),
            Arc::new(Identity::generate().unwrap()),
            ApprovalStore::new(&paths),
            opts,
            false,
        )
        .unwrap();
        let other = Identity::generate().unwrap();
        Fx {
            _tmp: tmp,
            sync: Arc::new(sync),
            clip,
            peer: LinkPeer {
                key: other.public_key(),
                name: "desk".into(),
                endpoint_id: "claimed".into(),
            },
        }
    }

    fn auto_push(text: &str, seq: u64) -> ClipboardPush {
        ClipboardPush {
            text: text.into(),
            origin: String::new(),
            seq,
            manual: false,
        }
    }

    fn manual_push(text: &str, seq: u64) -> ClipboardPush {
        ClipboardPush {
            manual: true,
            ..auto_push(text, seq)
        }
    }

    #[tokio::test]
    async fn receive_sets_clipboard_and_marks_it_seen() {
        let f = fx();
        f.sync
            .receive(&f.peer, auto_push("hello", 5))
            .await
            .unwrap();
        assert_eq!(f.clip.text().as_deref(), Some("hello"));
        assert_eq!(f.sync.last_seen(), Some(f.sync.hash("hello")));
        // The watcher seeing it is not a new copy; seeing it again neither.
        assert!(!f.sync.claim_new(f.sync.hash("hello")));
        assert!(!f.sync.claim_new(f.sync.hash("hello")));
        // A copy made here afterwards is, and the same text copied again later too.
        assert!(f.sync.claim_new(f.sync.hash("mine")));
        assert!(!f.sync.claim_new(f.sync.hash("mine")));
        assert!(f.sync.claim_new(f.sync.hash("hello")));
        assert_eq!(f.sync.status().received, 1);
        assert_eq!(f.sync.status().last_received.unwrap().bytes, 5);
    }

    #[tokio::test]
    async fn stale_auto_push_is_refused_so_last_copy_wins() {
        let f = fx();
        f.sync
            .receive(&f.peer, auto_push("three", 30))
            .await
            .unwrap();
        // Arrives late (another connection): older sequence number. The
        // sender hears it was refused; it is not reported as delivered.
        let e = f
            .sync
            .receive(&f.peer, auto_push("two", 20))
            .await
            .unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (ErrorCode::Refused, STALE_MSG)
        );
        let e = f
            .sync
            .receive(&f.peer, auto_push("three-again", 30))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Refused);
        assert!(!e.message.contains("three"), "{e:?}");
        assert_eq!(f.clip.text().as_deref(), Some("three"));
        assert_eq!(f.clip.writes(), vec!["three".to_owned()]);
        assert_eq!(f.sync.status().received, 1);
        // Another sender has its own sequence.
        let other = LinkPeer {
            key: Identity::generate().unwrap().public_key(),
            ..f.peer.clone()
        };
        f.sync.receive(&other, auto_push("other", 1)).await.unwrap();
        assert_eq!(f.clip.text().as_deref(), Some("other"));
    }

    #[tokio::test]
    async fn manual_push_applies_whatever_its_sequence() {
        let f = fx();
        f.sync
            .receive(&f.peer, auto_push("auto", 50))
            .await
            .unwrap();
        // The user asked for it: applied even though its number is older.
        f.sync
            .receive(&f.peer, manual_push("manual", 40))
            .await
            .unwrap();
        assert_eq!(f.clip.text().as_deref(), Some("manual"));
        // It does not lower the bar for auto pushes.
        let e = f
            .sync
            .receive(&f.peer, auto_push("late", 45))
            .await
            .unwrap_err();
        assert_eq!(e.message, STALE_MSG);
        // A manual push with a newer number raises it.
        f.sync
            .receive(&f.peer, manual_push("m2", 60))
            .await
            .unwrap();
        assert!(f.sync.receive(&f.peer, auto_push("a", 55)).await.is_err());
        f.sync.receive(&f.peer, auto_push("a", 61)).await.unwrap();
        assert_eq!(f.clip.writes(), vec!["auto", "manual", "m2", "a"]);
    }

    /// Releases blocked clipboard writes when dropped, so a failing test
    /// does not leave a blocking thread (and the runtime) waiting forever.
    struct ReleaseWrites(MemoryClipboard);

    impl Drop for ReleaseWrites {
        fn drop(&mut self) {
            self.0.block_writes(false);
        }
    }

    async fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn pushes_handled_concurrently_still_let_the_newest_win() {
        let f = fx();
        let _release = ReleaseWrites(f.clip.clone());
        f.clip.block_writes(true);
        let receive = |text: &'static str, seq: u64| {
            let (sync, peer) = (f.sync.clone(), f.peer.clone());
            tokio::spawn(async move { sync.receive(&peer, auto_push(text, seq)).await })
        };
        // 11 is being written (the clipboard is slow) when 10 arrives on
        // another connection.
        let newer = receive("eleven", 11);
        wait_until("the first write", || f.clip.blocked_writes() == 1).await;
        let older = receive("ten", 10);
        // Without one receive at a time, 10 passes its check (11 is not
        // recorded yet) and reaches the clipboard: give it the chance.
        let until = std::time::Instant::now() + Duration::from_millis(300);
        while f.clip.blocked_writes() < 2 && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        f.clip.block_writes(false);
        newer.await.unwrap().unwrap();
        let e = older.await.unwrap().unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (ErrorCode::Refused, STALE_MSG)
        );
        assert_eq!(f.clip.writes(), vec!["eleven"]);
        assert_eq!(f.clip.text().as_deref(), Some("eleven"));
        assert_eq!(f.sync.status().received, 1);
    }

    /// A clipboard that never answers: a push fails at the deadline instead
    /// of hanging the link request, a later one fails at its own deadline
    /// without starting a second stuck write, and once the clipboard
    /// answers again pushes work (NW-17g).
    #[tokio::test]
    async fn receive_on_a_hung_clipboard_fails_at_the_deadline() {
        let limit = Duration::from_millis(200);
        let f = fx_with_timeout(MemoryClipboard::new(), limit);
        let _release = ReleaseWrites(f.clip.clone());
        f.clip.block_writes(true);
        for (text, seq) in [("one", 1), ("two", 2)] {
            let started = std::time::Instant::now();
            let e = tokio::time::timeout(
                Duration::from_secs(10),
                f.sync.receive(&f.peer, auto_push(text, seq)),
            )
            .await
            .expect("receive waited past its deadline")
            .unwrap_err();
            assert_eq!(e.code, ErrorCode::Internal, "{e:?}");
            assert_eq!(e.reason, Some(ClipFault::NotAnswering), "{e:?}");
            assert!(started.elapsed() >= limit, "{:?}", started.elapsed());
        }
        assert_eq!(
            f.clip.blocked_writes(),
            1,
            "one stuck write, not one per push"
        );
        assert_eq!(f.sync.status().received, 0);
        f.clip.block_writes(false);
        wait_until("the stuck write", || f.sync.clipboard().calls() == 0).await;
        // A failed write did not make the retry look stale.
        f.sync.receive(&f.peer, auto_push("two", 2)).await.unwrap();
        assert_eq!(f.clip.text().as_deref(), Some("two"));
    }

    /// The engine awaits the baseline at start (auto mode saved on): a hung
    /// clipboard must not hold the start up. The watcher's first good read
    /// becomes the baseline instead (NW-17g).
    #[tokio::test]
    async fn baseline_on_a_hung_clipboard_returns_at_the_deadline() {
        let limit = Duration::from_millis(200);
        let f = fx_with_timeout(MemoryClipboard::new(), limit);
        let _release = ReleaseReads(f.clip.clone());
        f.clip.copy("already there");
        f.clip.block_reads(true);
        tokio::time::timeout(Duration::from_secs(10), f.sync.take_baseline())
            .await
            .expect("take_baseline waited past its deadline");
        assert_eq!(f.clip.blocked_reads(), 1);
        // Still to be taken: the next successful read is the baseline.
        assert!(f.sync.settle_baseline(None));
        assert!(!f.sync.settle_baseline(None));
    }

    /// Releases blocked clipboard reads when dropped.
    struct ReleaseReads(MemoryClipboard);

    impl Drop for ReleaseReads {
        fn drop(&mut self) {
            self.0.block_reads(false);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_set_auto_leaves_memory_file_and_replies_agreeing() {
        let f = fx();
        for round in 0..10 {
            let calls: Vec<_> = (0..16)
                .map(|i| {
                    let sync = f.sync.clone();
                    let on = (i + round) % 2 == 0;
                    tokio::spawn(async move { (on, sync.set_auto(on).await.unwrap().auto) })
                })
                .collect();
            for c in calls {
                let (on, replied) = c.await.unwrap();
                assert_eq!(
                    replied, on,
                    "round {round}: a reply shows another call's state"
                );
            }
            let saved = ClipSettings::load(&f.sync.paths).unwrap().auto;
            assert_eq!(
                f.sync.auto(),
                saved,
                "round {round}: memory and clip.toml differ"
            );
        }
    }

    /// NW-63: the sender is told why, by a fixed code; a backend fault
    /// without a known kind is `Other`.
    #[tokio::test]
    async fn failed_write_sends_its_reason() {
        let f = fx();
        f.clip.fail_writes_as(Some(ClipFault::NoGraphicalSession));
        let e = f
            .sync
            .receive(&f.peer, manual_push("x", 1))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Internal);
        assert_eq!(e.reason, Some(ClipFault::NoGraphicalSession));
        assert_eq!(e.message, "the clipboard could not be set on that machine");
        f.clip.fail_writes_as(None);
        let e = f
            .sync
            .receive(&f.peer, manual_push("x", 1))
            .await
            .unwrap_err();
        assert_eq!(e.reason, Some(ClipFault::Other));
        f.clip.fail_writes(false);
        f.sync.receive(&f.peer, manual_push("x", 1)).await.unwrap();
    }

    #[tokio::test]
    async fn failed_write_does_not_make_the_retry_stale() {
        let f = fx();
        f.clip.fail_writes(true);
        let e = f
            .sync
            .receive(&f.peer, auto_push("x", 10))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Internal);
        f.clip.fail_writes(false);
        f.sync.receive(&f.peer, auto_push("x", 10)).await.unwrap();
        assert_eq!(f.clip.writes(), vec!["x"]);
        assert!(f.sync.receive(&f.peer, auto_push("y", 10)).await.is_err());
    }

    #[tokio::test]
    async fn every_set_auto_retires_earlier_copies() {
        let f = fx();
        f.sync.set_auto(true).await.unwrap();
        let snap = Snapshot {
            content: super::super::Content::Text("queued".into()),
            concealed: false,
        };
        let out = f.sync.outgoing(&snap, f.sync.generation()).unwrap();
        assert!(f.sync.is_current(&out));
        f.sync.set_auto(false).await.unwrap();
        assert!(!f.sync.is_current(&out));
        f.sync.set_auto(true).await.unwrap();
        assert!(!f.sync.is_current(&out), "off then on: still retired");
        // Even `on` while already on retires it.
        let out = f.sync.outgoing(&snap, f.sync.generation()).unwrap();
        f.sync.set_auto(true).await.unwrap();
        assert!(!f.sync.is_current(&out));
        // Dropped before any dial (no Rayfish here: a dial would fail and
        // be recorded as an error).
        let local = LocalInfo {
            name: "a".into(),
            endpoint_id: "ep-a".into(),
        };
        assert!(
            !f.sync
                .send_auto_one(&machine_for_test(), &local, &out)
                .await
        );
        assert_eq!(f.sync.status().last_error, None);
    }

    fn machine_for_test() -> Machine {
        Machine {
            endpoint_id: "ep".into(),
            short_id: "ep".into(),
            hostname: Some("b".into()),
            networks: Vec::new(),
            state: Online::Online,
            conn: None,
            rtt_ms: None,
            is_coordinator: false,
            own_device: false,
            incompatible: false,
            user_identity: None,
        }
    }

    #[tokio::test]
    async fn receive_refuses_empty_and_oversized() {
        let f = fx();
        let e = f.sync.receive(&f.peer, auto_push("", 1)).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Refused);
        let big = "x".repeat(MAX_TEXT + 1);
        let e = f
            .sync
            .receive(&f.peer, auto_push(&big, 2))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Refused);
        assert!(f.clip.writes().is_empty());
    }

    #[tokio::test]
    async fn serve_get_refuses_concealed_and_reports_no_text() {
        // A backend with the concealed check (macOS): served with auto off.
        let f = fx();
        assert!(!f.sync.auto());
        let c = f.sync.serve_get(&f.peer).await.unwrap();
        assert_eq!(c.text, None);
        f.clip.copy_non_text();
        assert_eq!(f.sync.serve_get(&f.peer).await.unwrap().text, None);
        f.clip.copy_concealed("pa55word");
        let e = f.sync.serve_get(&f.peer).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Refused);
        assert!(!e.message.contains("pa55word"));
        f.clip.copy("y".repeat(MAX_TEXT + 1));
        assert_eq!(
            f.sync.serve_get(&f.peer).await.unwrap_err().code,
            ErrorCode::Refused
        );
        f.clip.copy("fine");
        assert_eq!(
            f.sync.serve_get(&f.peer).await.unwrap().text.as_deref(),
            Some("fine")
        );
        assert!(f.sync.status().concealed_check);
    }

    #[tokio::test]
    async fn serve_get_without_concealed_check_needs_auto_mode() {
        let f = fx_with(MemoryClipboard::new().without_concealed_check());
        f.clip.copy("hunter2");
        assert!(!f.sync.status().concealed_check);
        let reads = f.clip.reads();
        let e = f.sync.serve_get(&f.peer).await.unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (ErrorCode::SharingOff, SHARING_OFF_MSG)
        );
        assert!(
            !e.message.contains('`'),
            "no command from this side: {}",
            e.message
        );
        assert_eq!(
            f.clip.reads(),
            reads,
            "refused before reading the clipboard"
        );
        f.sync.set_auto(true).await.unwrap();
        assert_eq!(
            f.sync.serve_get(&f.peer).await.unwrap().text.as_deref(),
            Some("hunter2")
        );
        f.sync.set_auto(false).await.unwrap();
        assert!(f.sync.serve_get(&f.peer).await.is_err());
    }

    #[tokio::test]
    async fn push_checks_the_clipboard_before_looking_up_the_peer() {
        let f = fx();
        let looked_up = || async { Err(NestError::Engine("peer looked up".into())) };
        let empty = f.sync.push_to(looked_up()).await.unwrap_err().to_string();
        assert!(empty.contains("empty or holds no text"), "{empty}");
        f.clip.copy("");
        assert!(f.sync.push_to(looked_up()).await.is_err());
        f.clip.copy_concealed("hunter2");
        let e = f.sync.push_to(looked_up()).await.unwrap_err().to_string();
        assert!(e.contains("concealed") && !e.contains("hunter2"), "{e}");
        f.clip.copy("y".repeat(MAX_TEXT + 1));
        let e = f.sync.push_to(looked_up()).await.unwrap_err().to_string();
        assert!(e.contains(&format!("{} bytes", MAX_TEXT + 1)), "{e}");
        f.clip.copy("y".repeat(MAX_TEXT));
        let e = f.sync.push_to(looked_up()).await.unwrap_err().to_string();
        assert!(e.contains("peer looked up"), "{e}");
    }

    #[tokio::test]
    async fn baseline_makes_the_current_copy_old() {
        let f = fx();
        f.clip.copy("before");
        f.sync.take_baseline().await;
        assert!(!f.sync.claim_new(f.sync.hash("before")));
        assert!(f.sync.claim_new(f.sync.hash("after")));
        // Unreadable at start: the first successful read is the baseline.
        let g = fx();
        g.clip.copy("x");
        g.clip.fail_reads(true);
        g.sync.take_baseline().await;
        assert!(g.sync.settle_baseline(Some(g.sync.hash("x"))));
        assert!(!g.sync.settle_baseline(Some(g.sync.hash("y"))));
        assert!(!g.sync.claim_new(g.sync.hash("x")));
    }

    #[test]
    fn outgoing_carries_one_sequence_number_and_no_text_in_debug() {
        let f = fx();
        let snap = |t: &str| Snapshot {
            content: super::super::Content::Text(t.into()),
            concealed: false,
        };
        let a = f.sync.outgoing(&snap("hunter2"), 0).unwrap();
        let b = f.sync.outgoing(&snap("next"), 0).unwrap();
        assert!(b.seq > a.seq);
        assert!(!format!("{a:?}").contains("hunter2"));
        let concealed = Snapshot {
            concealed: true,
            ..snap("pw")
        };
        assert!(f.sync.outgoing(&concealed, 0).is_none());
    }

    #[test]
    fn sequence_numbers_increase_past_the_clock() {
        let f = fx();
        let a = f.sync.next_seq();
        let b = f.sync.next_seq();
        assert!(b > a);
        assert!(a > 1_600_000_000_000, "{a}");
    }

    #[test]
    fn transfer_timeout_covers_lookup_dial_and_one_request() {
        let d = DialOptions::default();
        let t = transfer_timeout(&d);
        // Peer lookup + our identity (two Rayfish calls), dial, push, reply;
        // the close runs after the answer.
        let ray = crate::ray::client::DEFAULT_TIMEOUT;
        assert_eq!(
            t,
            ray + ray + d.deadline + d.link.write_timeout + d.link.read_timeout
        );
    }

    #[test]
    fn settings_round_trip_private_and_default_off() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path().join("home")).unwrap();
        assert_eq!(ClipSettings::load(&paths).unwrap(), ClipSettings::default());
        assert!(!ClipSettings::default().auto);
        ClipSettings { auto: true }.save(&paths).unwrap();
        assert!(ClipSettings::load(&paths).unwrap().auto);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(paths.clip_settings())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(paths.clip_settings(), "auto = \"yes\"").unwrap();
        assert!(ClipSettings::load(&paths).is_err());
    }
}
