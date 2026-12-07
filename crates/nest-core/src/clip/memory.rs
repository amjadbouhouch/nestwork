//! In-memory clipboard for tests. Slice S8.
//!
//! Stands in for the system clipboard: tests "copy" with
//! [`MemoryClipboard::copy`] (or a concealed / non-text copy), and see what
//! the engine wrote with [`MemoryClipboard::text`] and
//! [`MemoryClipboard::writes`]. Cheap to clone; clones share one clipboard.

use std::sync::{Arc, Mutex};

use super::{Clipboard, Content, Snapshot};
use crate::error::{NestError, Result};

struct State {
    snapshot: Snapshot,
    reads: usize,
    /// Every text written by the engine, in order.
    writes: Vec<String>,
    fail_reads: bool,
}

#[derive(Clone)]
pub struct MemoryClipboard {
    state: Arc<Mutex<State>>,
}

/// Sizes only, like every clipboard type.
impl std::fmt::Debug for MemoryClipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = self.lock();
        f.debug_struct("MemoryClipboard")
            .field("snapshot", &s.snapshot)
            .field("reads", &s.reads)
            .field("writes", &s.writes.len())
            .finish()
    }
}

impl Default for MemoryClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryClipboard {
    /// An empty clipboard.
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                snapshot: Snapshot {
                    content: Content::NoText,
                    concealed: false,
                },
                reads: 0,
                writes: Vec::new(),
                fail_reads: false,
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The user copies `text`.
    pub fn copy(&self, text: impl Into<String>) {
        self.set(Content::Text(text.into()), false);
    }

    /// A password manager copies `text`, marked concealed.
    pub fn copy_concealed(&self, text: impl Into<String>) {
        self.set(Content::Text(text.into()), true);
    }

    /// The user copies something that is not text (an image, files).
    pub fn copy_non_text(&self) {
        self.set(Content::NoText, false);
    }

    fn set(&self, content: Content, concealed: bool) {
        self.lock().snapshot = Snapshot { content, concealed };
    }

    /// Current text, if the clipboard holds text.
    pub fn text(&self) -> Option<String> {
        match &self.lock().snapshot.content {
            Content::Text(t) => Some(t.clone()),
            Content::NoText => None,
        }
    }

    /// Texts written through [`Clipboard::write`], oldest first.
    pub fn writes(&self) -> Vec<String> {
        self.lock().writes.clone()
    }

    /// Number of [`Clipboard::read`] calls.
    pub fn reads(&self) -> usize {
        self.lock().reads
    }

    /// Make reads fail (a clipboard that cannot be opened).
    pub fn fail_reads(&self, fail: bool) {
        self.lock().fail_reads = fail;
    }
}

impl Clipboard for MemoryClipboard {
    fn read(&self) -> Result<Snapshot> {
        let mut s = self.lock();
        s.reads += 1;
        if s.fail_reads {
            return Err(NestError::Clipboard("test clipboard is unavailable".into()));
        }
        Ok(s.snapshot.clone())
    }

    fn write(&self, text: &str) -> Result<()> {
        let mut s = self.lock();
        s.snapshot = Snapshot {
            content: Content::Text(text.to_owned()),
            concealed: false,
        };
        s.writes.push(text.to_owned());
        Ok(())
    }

    fn name(&self) -> &'static str {
        "memory"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_shows_no_text() {
        let c = MemoryClipboard::new();
        c.copy("hunter2");
        c.write("s3cret").unwrap();
        let d = format!("{c:?}");
        assert!(!d.contains("hunter2") && !d.contains("s3cret"), "{d}");
    }
}
