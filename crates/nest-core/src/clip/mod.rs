//! Clipboard: `Clipboard` trait, backends, watcher and peer sync. Slice S8.
//!
//! - [`Clipboard`]: blocking backend calls ([`ArboardClipboard`] for the
//!   system clipboard, [`MemoryClipboard`] for tests); async code goes through
//!   [`read`] and [`write`], which run them in `spawn_blocking`.
//! - [`concealed`]: password-manager copies (macOS pasteboard markers) are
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

use sha2::{Digest, Sha256};

use crate::error::{NestError, Result};

pub use arboard_backend::ArboardClipboard;
pub use memory::MemoryClipboard;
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
}

/// [`Clipboard::read`] on a blocking thread.
pub async fn read(clip: &Arc<dyn Clipboard>) -> Result<Snapshot> {
    let clip = clip.clone();
    tokio::task::spawn_blocking(move || clip.read())
        .await
        .map_err(|e| NestError::Clipboard(format!("reading the clipboard failed: {e}")))?
}

/// [`Clipboard::write`] on a blocking thread.
pub async fn write(clip: &Arc<dyn Clipboard>, text: String) -> Result<()> {
    let clip = clip.clone();
    tokio::task::spawn_blocking(move || clip.write(&text))
        .await
        .map_err(|e| NestError::Clipboard(format!("setting the clipboard failed: {e}")))?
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

    pub fn hash(&self, text: &str) -> TextHash {
        let mut h = Sha256::new();
        h.update(self.salt);
        h.update(text.as_bytes());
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
