//! Push/pull clipboard text to approved peers over nest-link. Slice S8. High review.
//!
//! [`ClipSync`] is the engine's clipboard state:
//! - **sending** ([`ClipSync::push`], auto mode via [`ClipSync::send_auto`]):
//!   non-empty text only, at most [`MAX_TEXT`] bytes, never a concealed copy;
//!   the peer is reached with the [`Dialer`] (mesh SSH → `link.sock`), and its
//!   link server decides whether we are approved there;
//! - **receiving** ([`ClipSync::receive`], the `ClipboardPush` handler): the
//!   link server has already checked that the sender's *key* is approved here
//!   (at the handshake and again for this request) and that the text fits the
//!   cap; we drop stale pushes (per-key sequence numbers), record the text's
//!   hash so the watcher does not send it back (no A → B → A echo), and set
//!   the clipboard with the exclude-from-history marker;
//! - **serving** ([`ClipSync::serve_get`], `ClipboardGet`): same rules as sending;
//! - **pulling** ([`ClipSync::pull`]): like receiving, from a peer we dialed.
//!
//! Auto mode sends only to engines whose key — verified in the handshake,
//! never the endpoint id they claim — is on our approved list.
//!
//! Nothing here logs or returns clipboard text: sizes, salted hashes and
//! peer names only.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinSet;

use super::{ArboardClipboard, Clipboard, Hasher, MAX_TEXT, TextHash, concealed};
use crate::approvals::{ApprovalStore, clean};
use crate::config::Paths;
use crate::error::{NestError, Result};
use crate::identity::{Identity, PUBLIC_KEY_LEN, private_fs};
use crate::link::dial::{DialOptions, Dialer, PeerLink};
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
}

impl std::fmt::Debug for ClipOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipOptions")
            .field("clipboard", &self.clipboard.name())
            .field("poll_interval", &self.poll_interval)
            .field("debounce", &self.debounce)
            .field("dial", &self.dial)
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
    /// This OS can tell password-manager copies apart (macOS).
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
    /// Last sequence number we sent.
    seq: u64,
    /// Texts written here by a receive or pull that the watcher has not
    /// seen on the clipboard yet (newest last). The watcher never sends them.
    written: std::collections::VecDeque<TextHash>,
    /// Per sender key: last sequence number applied (drops stale pushes).
    last_in: HashMap<[u8; PUBLIC_KEY_LEN], u64>,
    sent: u64,
    received: u64,
    last_sent: Option<ClipEvent>,
    last_received: Option<ClipEvent>,
    last_error: Option<String>,
}

/// Text on its way out. `Debug` shows the size and hash only.
#[derive(Clone)]
pub struct Outgoing {
    text: Arc<str>,
    hash: TextHash,
}

impl std::fmt::Debug for Outgoing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Outgoing({} bytes, {})", self.text.len(), self.hash)
    }
}

/// The engine's clipboard. Cheap to share (`Arc`).
pub struct ClipSync {
    paths: Paths,
    clipboard: Arc<dyn Clipboard>,
    identity: Arc<Identity>,
    approvals: ApprovalStore,
    dialer: Dialer,
    hasher: Hasher,
    opts: ClipOptions,
    auto: watch::Sender<bool>,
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

const CONCEALED_MSG: &str =
    "the clipboard holds a concealed copy (from a password manager); it never leaves this machine";
const NO_TEXT_MSG: &str = "the clipboard is empty or holds no text";

fn too_large(len: usize) -> String {
    format!("the clipboard text is {len} bytes, over the {MAX_TEXT} byte limit")
}

impl ClipSync {
    /// `auto` is the persisted setting ([`ClipSettings::load`]).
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
            clipboard: opts.clipboard.clone(),
            identity,
            approvals,
            dialer,
            hasher: Hasher::new()?,
            opts,
            auto: watch::channel(auto).0,
            state: Mutex::new(State::default()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn options(&self) -> &ClipOptions {
        &self.opts
    }

    pub fn dialer(&self) -> &Dialer {
        &self.dialer
    }

    pub fn clipboard(&self) -> &Arc<dyn Clipboard> {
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
    /// changes only if the file was written.
    pub async fn set_auto(&self, on: bool) -> Result<ClipStatus> {
        let paths = self.paths.clone();
        tokio::task::spawn_blocking(move || ClipSettings { auto: on }.save(&paths))
            .await
            .map_err(|e| NestError::Io(std::io::Error::other(format!("clip settings: {e}"))))??;
        if on && !self.auto() {
            // Baseline: what is on the clipboard now is not a new copy; only
            // copies made after this call returns are sent.
            if let Ok(snap) = super::read(&self.clipboard).await
                && let Some(t) = snap.text()
            {
                self.claim_new(self.hash(t));
            }
        }
        self.auto.send_replace(on);
        tracing::info!(auto = on, "clipboard auto mode changed");
        Ok(self.status())
    }

    pub fn status(&self) -> ClipStatus {
        let s = self.lock();
        ClipStatus {
            auto: self.auto(),
            backend: self.clipboard.name().to_owned(),
            concealed_check: concealed::SUPPORTED,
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

    pub fn set_last_seen(&self, h: Option<TextHash>) {
        self.lock().last_seen = h;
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

    /// The local text to send: non-empty, not concealed, within the cap.
    async fn sendable_text(&self) -> Result<String> {
        let snap = super::read(&self.clipboard).await?;
        if snap.concealed {
            return Err(NestError::Clipboard(format!(
                "{CONCEALED_MSG}; nothing was sent"
            )));
        }
        let Some(text) = snap.text() else {
            return Err(NestError::Clipboard(format!(
                "{NO_TEXT_MSG}; nothing was sent"
            )));
        };
        if text.len() > MAX_TEXT {
            return Err(NestError::Clipboard(format!(
                "{}; nothing was sent",
                too_large(text.len())
            )));
        }
        Ok(text.to_owned())
    }

    /// `nestwork clip push <peer>`: send this machine's clipboard text to
    /// `machine`.
    pub async fn push(&self, machine: &Machine, local: &LocalInfo) -> Result<ClipReport> {
        self.push_to(async { Ok((machine.clone(), local.clone())) })
            .await
    }

    /// [`ClipSync::push`] that looks the peer up (`target`) only once there
    /// is something to send: an empty or concealed clipboard costs no
    /// Rayfish request and no dial.
    pub async fn push_to(
        &self,
        target: impl std::future::Future<Output = Result<(Machine, LocalInfo)>>,
    ) -> Result<ClipReport> {
        let text = self.sendable_text().await?;
        let hash = self.hash(&text);
        let bytes = text.len();
        let (machine, local) = target.await?;
        let mut link = self.dialer.dial(&machine, &local).await?;
        let label = link.label().to_owned();
        let res = self.push_over(&mut link, text).await;
        link.close().await;
        res?;
        self.record_sent(&label, bytes);
        tracing::info!(peer = %label, bytes, hash = %hash, "clipboard pushed");
        Ok(ClipReport {
            peer: label,
            bytes: bytes as u64,
        })
    }

    async fn push_over(&self, link: &mut PeerLink, text: String) -> Result<()> {
        link.clipboard_push(ClipboardPush {
            text,
            origin: self.identity.fingerprint(),
            seq: self.next_seq(),
        })
        .await
    }

    /// `nestwork clip pull <peer>`: fetch `machine`'s clipboard text and set
    /// it here. Recorded as seen, so auto mode does not send it back.
    pub async fn pull(&self, machine: &Machine, local: &LocalInfo) -> Result<ClipReport> {
        let mut link = self.dialer.dial(machine, local).await?;
        let label = link.label().to_owned();
        let res = link.clipboard_get().await;
        link.close().await;
        let text = match res?.text {
            Some(t) if !t.is_empty() => t,
            _ => {
                return Err(NestError::Clipboard(format!(
                    "{label:?}: {NO_TEXT_MSG}; nothing changed here"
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
    /// key and the size before calling this).
    pub async fn receive(&self, peer: &LinkPeer, push: ClipboardPush) -> Result<(), RpcError> {
        let ClipboardPush { text, seq, .. } = push;
        if text.is_empty() {
            return Err(refused("empty clipboard text"));
        }
        if text.len() > MAX_TEXT {
            return Err(refused(too_large(text.len())));
        }
        let hash = self.hash(&text);
        let bytes = text.len();
        {
            let mut s = self.lock();
            // Keyed by the verified key, never by the claimed endpoint id.
            let key = peer.key.to_bytes();
            if seq != 0 {
                if s.last_in.get(&key).is_some_and(|last| seq <= *last) {
                    tracing::debug!(peer = %peer.name, bytes, "clipboard push older than the last one; dropped");
                    return Ok(());
                }
                if s.last_in.len() >= MAX_SENDERS && !s.last_in.contains_key(&key) {
                    s.last_in.clear();
                }
                s.last_in.insert(key, seq);
            }
        }
        // Before the write: the watcher must never see it as a new copy.
        self.mark_written(hash);
        if let Err(e) = super::write(&self.clipboard, text).await {
            tracing::warn!(peer = %peer.name, bytes, error = %e, "could not set the clipboard");
            return Err(RpcError::new(
                ErrorCode::Internal,
                "the clipboard could not be set on that machine",
            ));
        }
        let name = clean(&peer.name, 64);
        self.record_received(&name, bytes);
        tracing::info!(peer = %name, bytes, hash = %hash, "clipboard received");
        Ok(())
    }

    /// `ClipboardGet` from an approved engine.
    pub async fn serve_get(&self, peer: &LinkPeer) -> Result<ClipboardContent, RpcError> {
        let snap = super::read(&self.clipboard).await.map_err(|e| {
            tracing::warn!(error = %e, "clipboard read failed");
            RpcError::new(ErrorCode::Internal, "the clipboard could not be read")
        })?;
        if snap.concealed {
            tracing::info!(peer = %peer.name, "clipboard get refused: concealed copy");
            return Err(refused(CONCEALED_MSG));
        }
        let text = snap.text().map(str::to_owned);
        if let Some(t) = &text {
            if t.len() > MAX_TEXT {
                return Err(refused(too_large(t.len())));
            }
            self.record_sent(&clean(&peer.name, 64), t.len());
            tracing::info!(peer = %peer.name, bytes = t.len(), "clipboard served");
        }
        Ok(ClipboardContent {
            text,
            origin: self.identity.fingerprint(),
            seq: 0,
        })
    }

    /// Prepare a copy for auto mode; `None` (and a log line) when it must
    /// not leave: concealed, empty or too large.
    pub fn outgoing(&self, snap: &super::Snapshot) -> Option<Outgoing> {
        if snap.concealed {
            tracing::info!("clipboard: concealed copy (password manager); not sent");
            return None;
        }
        let text = snap.text()?;
        if text.len() > MAX_TEXT {
            tracing::info!(
                bytes = text.len(),
                max = MAX_TEXT,
                "clipboard: copy too large; not sent"
            );
            return None;
        }
        Some(Outgoing {
            text: Arc::from(text),
            hash: self.hash(text),
        })
    }

    /// Auto mode: send `out` to every approved, reachable machine in
    /// `machines`, all at once; one slow or offline peer does not hold up the
    /// others (each dial has its own deadline). Returns how many got it.
    pub async fn send_auto(
        self: &Arc<Self>,
        out: Outgoing,
        machines: Vec<Machine>,
        local: LocalInfo,
    ) -> usize {
        let approved = match self.approvals.snapshot().await {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(error = %e, "clipboard: cannot read approvals; nothing sent");
                self.record_error(format!("cannot read approvals: {e}"));
                return 0;
            }
        };
        // A cheap first filter on the endpoint id the engine claimed when it
        // was approved; the decision is made on its key after the handshake.
        let targets: Vec<Machine> = machines
            .into_iter()
            .filter(|m| m.state != Online::Offline)
            .filter(|m| {
                approved
                    .approved
                    .iter()
                    .any(|a| a.endpoint_id == m.endpoint_id)
            })
            .collect();
        if targets.is_empty() {
            tracing::debug!("clipboard: no approved machine online; nothing sent");
            return 0;
        }
        let seq = self.next_seq();
        let mut set = JoinSet::new();
        for m in targets {
            let (me, out, local) = (self.clone(), out.clone(), local.clone());
            set.spawn(async move {
                let label = m.label();
                (label, me.send_one(&m, &local, &out, seq).await)
            });
        }
        let mut ok = 0;
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok((label, Ok(()))) => {
                    ok += 1;
                    self.record_sent(&label, out.text.len());
                    tracing::info!(peer = %label, bytes = out.text.len(), hash = %out.hash, "clipboard sent (auto)");
                }
                Ok((label, Err(e))) => {
                    tracing::warn!(peer = %label, error = %e, "clipboard: auto send failed");
                    self.record_error(format!("{label:?}: {e}"));
                }
                Err(e) => tracing::warn!(error = %e, "clipboard: send task failed"),
            }
        }
        ok
    }

    async fn send_one(
        &self,
        m: &Machine,
        local: &LocalInfo,
        out: &Outgoing,
        seq: u64,
    ) -> Result<()> {
        let mut link = self.dialer.dial(m, local).await?;
        // The engine that answered proved its key: it must be approved here.
        let key = link.server().key;
        let res = match self.approvals.approved(&key).await {
            Ok(Some(_)) => {
                link.clipboard_push(ClipboardPush {
                    text: out.text.to_string(),
                    origin: self.identity.fingerprint(),
                    seq,
                })
                .await
            }
            Ok(None) => Err(NestError::Clipboard(format!(
                "the engine answering there ({}) is not approved here; not sent",
                key.fingerprint()
            ))),
            Err(e) => Err(e),
        };
        link.close().await;
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::MemoryClipboard;
    use crate::identity::Identity;

    struct Fx {
        _tmp: tempfile::TempDir,
        sync: Arc<ClipSync>,
        clip: MemoryClipboard,
        peer: LinkPeer,
    }

    fn fx() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path().join("home")).unwrap();
        let clip = MemoryClipboard::new();
        let opts = ClipOptions {
            clipboard: Arc::new(clip.clone()),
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

    fn push(text: &str, seq: u64) -> ClipboardPush {
        ClipboardPush {
            text: text.into(),
            origin: String::new(),
            seq,
        }
    }

    #[tokio::test]
    async fn receive_sets_clipboard_and_marks_it_seen() {
        let f = fx();
        f.sync.receive(&f.peer, push("hello", 5)).await.unwrap();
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
    async fn stale_or_repeated_push_is_dropped_so_last_copy_wins() {
        let f = fx();
        f.sync.receive(&f.peer, push("three", 30)).await.unwrap();
        // Arrives late (another connection): older sequence number.
        f.sync.receive(&f.peer, push("two", 20)).await.unwrap();
        f.sync
            .receive(&f.peer, push("three-again", 30))
            .await
            .unwrap();
        assert_eq!(f.clip.text().as_deref(), Some("three"));
        assert_eq!(f.clip.writes(), vec!["three".to_owned()]);
        // Another sender has its own sequence.
        let other = LinkPeer {
            key: Identity::generate().unwrap().public_key(),
            ..f.peer.clone()
        };
        f.sync.receive(&other, push("other", 1)).await.unwrap();
        assert_eq!(f.clip.text().as_deref(), Some("other"));
    }

    #[tokio::test]
    async fn receive_refuses_empty_and_oversized() {
        let f = fx();
        let e = f.sync.receive(&f.peer, push("", 1)).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Refused);
        let big = "x".repeat(MAX_TEXT + 1);
        let e = f.sync.receive(&f.peer, push(&big, 2)).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Refused);
        assert!(f.clip.writes().is_empty());
    }

    #[tokio::test]
    async fn serve_get_refuses_concealed_and_reports_no_text() {
        let f = fx();
        let c = f.sync.serve_get(&f.peer).await.unwrap();
        assert_eq!(c.text, None);
        f.clip.copy_non_text();
        assert_eq!(f.sync.serve_get(&f.peer).await.unwrap().text, None);
        f.clip.copy_concealed("pa55word");
        let e = f.sync.serve_get(&f.peer).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Refused);
        assert!(!e.message.contains("pa55word"));
        f.clip.copy("fine");
        assert_eq!(
            f.sync.serve_get(&f.peer).await.unwrap().text.as_deref(),
            Some("fine")
        );
    }

    #[tokio::test]
    async fn sendable_text_rules_and_messages_hold_no_text() {
        let f = fx();
        let empty = f.sync.sendable_text().await.unwrap_err().to_string();
        assert!(empty.contains("empty or holds no text"), "{empty}");
        f.clip.copy("");
        assert!(f.sync.sendable_text().await.is_err());
        f.clip.copy_concealed("hunter2");
        let e = f.sync.sendable_text().await.unwrap_err().to_string();
        assert!(e.contains("concealed") && !e.contains("hunter2"), "{e}");
        f.clip.copy("y".repeat(MAX_TEXT));
        assert_eq!(f.sync.sendable_text().await.unwrap().len(), MAX_TEXT);
        f.clip.copy("y".repeat(MAX_TEXT + 1));
        let e = f.sync.sendable_text().await.unwrap_err().to_string();
        assert!(e.contains(&format!("{} bytes", MAX_TEXT + 1)), "{e}");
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
    fn settings_round_trip_private_and_default_off() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path().join("home")).unwrap();
        assert_eq!(ClipSettings::load(&paths).unwrap(), ClipSettings::default());
        assert!(!ClipSettings::default().auto);
        ClipSettings { auto: true }.save(&paths).unwrap();
        assert!(ClipSettings::load(&paths).unwrap().auto);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(paths.clip_settings())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::write(paths.clip_settings(), "auto = \"yes\"").unwrap();
        assert!(ClipSettings::load(&paths).is_err());
    }
}
