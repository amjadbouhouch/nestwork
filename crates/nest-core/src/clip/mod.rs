//! Clipboard: `Clipboard` trait, backends, watcher and peer sync. Slice S8.
//!
//! - [`Clipboard`]: blocking backend calls ([`ArboardClipboard`] for the
//!   system clipboard, [`MemoryClipboard`] for tests); async code goes through
//!   [`read`] and [`write`] on a [`GatedClipboard`], which run them in
//!   `spawn_blocking`, one at a time and with a deadline.
//! - [`concealed`]: password-manager copies (macOS pasteboard markers, Windows
//!   clipboard-exclusion formats) are
//!   never sent, by push or by auto mode.
//! - [`sync`]: push/pull to one peer, the receiving side of the link, and the
//!   auto-mode sender; [`watcher`]: polls the clipboard for new copies.
//!
//! Clipboard text never goes into logs, errors or `Debug` output: only its
//! size and a [`TextHash`] (salted per run, so a logged hash cannot be
//! matched against guessed passwords).

pub mod arboard_backend;
pub mod concealed;
pub mod memory;
pub mod sync;
pub mod watcher;

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};

use tokio::sync::Semaphore;

use crate::error::{NestError, Result};
use crate::link::rpc::ClipFault;

pub use arboard_backend::ArboardClipboard;
pub use memory::MemoryClipboard;
pub use sync::transfer_timeout;
pub use sync::{ClipEvent, ClipOptions, ClipReport, ClipSettings, ClipStatus, ClipSync};

/// Largest text sent or accepted, in UTF-8 bytes (nest-link's cap).
pub const MAX_TEXT: usize = crate::link::rpc::MAX_CLIPBOARD_TEXT;

/// What the clipboard holds. `Debug` shows the size only.
#[derive(Clone, PartialEq, Eq)]
pub enum Content {
    Text(String),
    /// Empty, or something that is not text (an image, files, …).
    NoText,
}

impl fmt::Debug for Content {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Content::Text(t) => write!(f, "Text({} bytes)", t.len()),
            Content::NoText => f.write_str("NoText"),
        }
    }
}

/// One read of the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub content: Content,
    /// A password manager marked the copy concealed or transient
    /// ([`concealed`]); it must not leave this machine.
    pub concealed: bool,
}

impl Snapshot {
    /// Non-empty text, if any.
    pub fn text(&self) -> Option<&str> {
        match &self.content {
            Content::Text(t) if !t.is_empty() => Some(t),
            _ => None,
        }
    }

    /// The text if it may leave this machine: not concealed, non-empty, at
    /// most [`MAX_TEXT`] bytes. The one check every sending path uses.
    pub fn sendable(&self) -> std::result::Result<&str, Unsendable> {
        if self.concealed {
            return Err(Unsendable::Concealed);
        }
        let text = self.text().ok_or(Unsendable::NoText)?;
        if text.len() > MAX_TEXT {
            return Err(Unsendable::TooLarge(text.len()));
        }
        Ok(text)
    }
}

/// Why a clipboard is not sent. `Display` holds no clipboard text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsendable {
    /// A password manager marked the copy (see [`concealed`]).
    Concealed,
    /// Empty, or not text.
    NoText,
    /// Size in bytes, over [`MAX_TEXT`].
    TooLarge(usize),
}

impl fmt::Display for Unsendable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unsendable::Concealed => f.write_str(
                "the clipboard holds a concealed copy (from a password manager); \
                 it never leaves this machine",
            ),
            Unsendable::NoText => f.write_str("the clipboard is empty or holds no text"),
            Unsendable::TooLarge(n) => write!(
                f,
                "the clipboard text is {n} bytes, over the {MAX_TEXT} byte limit"
            ),
        }
    }
}

/// A clipboard backend. Methods block (the system clipboard is a blocking
/// API); call them through [`read`] / [`write`] from async code.
pub trait Clipboard: Send + Sync + 'static {
    /// Read the clipboard and its concealed marker. Implementations check
    /// the marker before and after reading the text, so a copy that changes
    /// in between is still caught.
    fn read(&self) -> Result<Snapshot>;

    /// Replace the clipboard with `text`, asking clipboard-history tools to
    /// skip it where the OS has a convention for that.
    fn write(&self, text: &str) -> Result<()>;

    /// Backend name for `clip status`.
    fn name(&self) -> &'static str;

    /// Whether [`Clipboard::read`] can tell password-manager copies apart
    /// (macOS and Windows yes, Linux not yet). Without it, this machine shares its
    /// clipboard only while auto mode is on ([`sync::ClipSync::serve_get`]).
    fn detects_concealed(&self) -> bool;

    /// A number that changes whenever the clipboard changes, if the OS keeps
    /// one (macOS `changeCount`, Windows sequence number). Cheap; the watcher skips the read while it
    /// stays the same. Blocking.
    fn change_marker(&self) -> Option<i64> {
        None
    }
}

/// Longest wait for one clipboard call ([`GatedClipboard`]). Reading or
/// writing a working clipboard takes milliseconds.
pub const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(5);

/// A backend whose blocking calls run on a blocking thread, one at a time,
/// each bounded by a deadline. The system clipboard can hang (an X11 owner
/// that never answers, a stuck pasteboard server); a call past the deadline
/// returns an error. Its thread cannot be stopped, so it keeps the gate until
/// the call really returns: a hung backend ties up one blocking thread, not
/// one per watcher poll or per incoming push, and later calls fail at their
/// own deadline instead of piling up. Cheap to clone; clones share the gate.
#[derive(Clone)]
pub struct GatedClipboard {
    clip: Arc<dyn Clipboard>,
    gate: Arc<Semaphore>,
    timeout: Duration,
    /// Calls waiting for the gate or running (tests).
    calls: Arc<AtomicUsize>,
}

/// Counts a call in [`GatedClipboard::calls`] until dropped.
struct CallCount(Arc<AtomicUsize>);

impl Drop for CallCount {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl GatedClipboard {
    pub fn new(clip: Arc<dyn Clipboard>, timeout: Duration) -> Self {
        Self {
            clip,
            gate: Arc::new(Semaphore::new(1)),
            timeout,
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Calls waiting for the gate or running now, including one that timed
    /// out but whose backend call has not returned (tests).
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// The backend, for its non-blocking methods (`name`, `detects_concealed`).
    pub fn backend(&self) -> &Arc<dyn Clipboard> {
        &self.clip
    }

    /// Run `f` on a blocking thread once the gate is free; both the wait for
    /// the gate and the call share one deadline.
    async fn run<T: Send + 'static>(
        &self,
        what: &str,
        f: impl FnOnce(&dyn Clipboard) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let count = CallCount(self.calls.clone());
        let deadline = tokio::time::Instant::now() + self.timeout;
        let late = || NestError::ClipboardFault {
            fault: ClipFault::NotAnswering,
            message: format!(
                "{what} did not finish within {} s; the clipboard is not answering",
                self.timeout.as_secs_f32()
            ),
        };
        let permit = tokio::time::timeout_at(deadline, self.gate.clone().acquire_owned())
            .await
            .map_err(|_| late())?
            .map_err(|_| NestError::Clipboard(format!("{what}: clipboard closed")))?;
        let clip = self.clip.clone();
        let task = tokio::task::spawn_blocking(move || {
            let _held = (permit, count);
            f(clip.as_ref())
        });
        tokio::time::timeout_at(deadline, task)
            .await
            .map_err(|_| late())?
            .map_err(|e| NestError::Clipboard(format!("{what} failed: {e}")))?
    }
}

/// [`Clipboard::change_marker`] through the gate (`None` on failure or timeout).
pub async fn change_marker(clip: &GatedClipboard) -> Option<i64> {
    clip.run("reading the clipboard's change count", |c| {
        Ok(c.change_marker())
    })
    .await
    .ok()
    .flatten()
}

/// [`Clipboard::read`] through the gate.
pub async fn read(clip: &GatedClipboard) -> Result<Snapshot> {
    clip.run("reading the clipboard", |c| c.read()).await
}

/// [`Clipboard::write`] through the gate.
pub async fn write(clip: &GatedClipboard, text: String) -> Result<()> {
    clip.run("setting the clipboard", move |c| c.write(&text))
        .await
}

/// Salted SHA-256 of a clipboard text: compares copies without keeping them,
/// and is safe to log (the salt is random per [`Hasher`], never written down).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextHash([u8; 32]);

impl fmt::Display for TextHash {
    /// First 6 bytes in hex: enough to tell copies apart in a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in &self.0[..6] {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for TextHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TextHash({self})")
    }
}

/// Bytes of an oversized text that go into its hash.
pub const OVERSIZE_PREFIX: usize = 4096;

/// Makes [`TextHash`]es with one random salt.
#[derive(Clone)]
pub struct Hasher {
    salt: [u8; 32],
}

impl fmt::Debug for Hasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Hasher")
    }
}

impl Hasher {
    pub fn new() -> Result<Self> {
        let mut salt = [0u8; 32];
        crate::identity::os_random(&mut salt)?;
        Ok(Self { salt })
    }

    /// Text up to [`MAX_TEXT`] bytes is hashed whole. A longer text (never
    /// sendable) is hashed by its length and first [`OVERSIZE_PREFIX`] bytes
    /// only, so a huge clipboard costs little to poll; a different domain
    /// byte keeps the two kinds apart.
    pub fn hash(&self, text: &str) -> TextHash {
        let mut h = Sha256::new();
        h.update(self.salt);
        if text.len() <= MAX_TEXT {
            h.update([0u8]);
            h.update(text.as_bytes());
        } else {
            h.update([1u8]);
            h.update((text.len() as u64).to_le_bytes());
            h.update(&text.as_bytes()[..OVERSIZE_PREFIX]);
        }
        TextHash(h.finalize().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_shows_text() {
        let s = Snapshot {
            content: Content::Text("hunter2".into()),
            concealed: false,
        };
        let shown = format!("{s:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(shown.contains("7 bytes"), "{shown}");
    }

    #[test]
    fn hashes_are_salted_per_hasher() {
        let (a, b) = (Hasher::new().unwrap(), Hasher::new().unwrap());
        assert_eq!(a.hash("x"), a.hash("x"));
        assert_ne!(a.hash("x"), a.hash("y"));
        assert_ne!(a.hash("x"), b.hash("x"));
        // The unsalted digest of the text never shows up.
        let plain: [u8; 32] = Sha256::digest(b"x").into();
        assert_ne!(a.hash("x").0, plain);
        assert_eq!(a.hash("x").to_string().len(), 12);
    }

    #[test]
    fn oversized_text_hash_covers_length_and_prefix() {
        let h = Hasher::new().unwrap();
        let big = "a".repeat(MAX_TEXT + 1);
        let bigger = "a".repeat(MAX_TEXT + 2);
        let mut tail_differs = big.clone();
        tail_differs.replace_range(MAX_TEXT.., "b");
        assert_ne!(h.hash(&big), h.hash(&bigger));
        // Same length and prefix: same hash (neither is sendable anyway).
        assert_eq!(h.hash(&big), h.hash(&tail_differs));
        let mut head_differs = big.clone();
        head_differs.replace_range(..1, "b");
        assert_ne!(h.hash(&big), h.hash(&head_differs));
        let max = "a".repeat(MAX_TEXT);
        assert_ne!(h.hash(&max), h.hash(&big));
    }

    #[test]
    fn sendable_is_the_one_rule() {
        let snap = |content, concealed| Snapshot { content, concealed };
        assert_eq!(
            snap(Content::Text("x".into()), true).sendable(),
            Err(Unsendable::Concealed)
        );
        assert_eq!(
            snap(Content::NoText, false).sendable(),
            Err(Unsendable::NoText)
        );
        assert_eq!(
            snap(Content::Text(String::new()), false).sendable(),
            Err(Unsendable::NoText)
        );
        let max = "y".repeat(MAX_TEXT);
        assert_eq!(
            snap(Content::Text(max.clone()), false).sendable(),
            Ok(max.as_str())
        );
        let over = Content::Text("y".repeat(MAX_TEXT + 1));
        assert_eq!(
            snap(over, false).sendable(),
            Err(Unsendable::TooLarge(MAX_TEXT + 1))
        );
        assert!(Unsendable::TooLarge(9).to_string().contains("9 bytes"));
    }

    #[test]
    fn snapshot_text_skips_empty() {
        let empty = Snapshot {
            content: Content::Text(String::new()),
            concealed: false,
        };
        assert_eq!(empty.text(), None);
        let none = Snapshot {
            content: Content::NoText,
            concealed: false,
        };
        assert_eq!(none.text(), None);
    }
}
