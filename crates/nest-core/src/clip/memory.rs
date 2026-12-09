//! In-memory clipboard for tests. Slice S8.
//!
//! Stands in for the system clipboard: tests "copy" with
//! [`MemoryClipboard::copy`] (or a concealed / non-text copy), and see what
//! the engine wrote with [`MemoryClipboard::text`] and
//! [`MemoryClipboard::writes`]. Cheap to clone; clones share one clipboard.
//!
//! By default it behaves like the macOS backend: it tells concealed copies
//! apart and keeps a change counter ([`Clipboard::change_marker`]).
//! [`MemoryClipboard::without_concealed_check`] and
//! [`MemoryClipboard::without_change_marker`] make it behave like Linux.

use std::sync::{Arc, Condvar, Mutex};

use super::{Clipboard, Content, Snapshot};
use crate::error::{NestError, Result};
use crate::link::rpc::ClipFault;

struct State {
    snapshot: Snapshot,
    reads: usize,
    /// Every text written by the engine, in order.
    writes: Vec<String>,
    fail_reads: bool,
    fail_writes: bool,
    /// What a failing write reports ([`MemoryClipboard::fail_writes_as`]).
    write_fault: Option<ClipFault>,
    /// Bumped on every copy and write.
    changes: i64,
    /// Writes wait while this is set ([`MemoryClipboard::block_writes`]).
    block_writes: bool,
    /// Writes waiting on `block_writes`.
    blocked_writes: usize,
    /// Reads wait while this is set ([`MemoryClipboard::block_reads`]).
    block_reads: bool,
    /// Reads waiting on `block_reads`.
    blocked_reads: usize,
}

#[derive(Clone)]
pub struct MemoryClipboard {
    state: Arc<(Mutex<State>, Condvar)>,
    detects_concealed: bool,
    has_change_marker: bool,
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
            state: Arc::new((
                Mutex::new(State {
                    snapshot: Snapshot {
                        content: Content::NoText,
                        concealed: false,
                    },
                    reads: 0,
                    writes: Vec::new(),
                    fail_reads: false,
                    fail_writes: false,
                    write_fault: None,
                    changes: 0,
                    block_writes: false,
                    blocked_writes: 0,
                    block_reads: false,
                    blocked_reads: 0,
                }),
                Condvar::new(),
            )),
            detects_concealed: true,
            has_change_marker: true,
        }
    }

    /// Like an OS that cannot tell password-manager copies apart (Linux):
    /// [`Clipboard::detects_concealed`] is `false`.
    pub fn without_concealed_check(mut self) -> Self {
        self.detects_concealed = false;
        self
    }

    /// Like an OS without a change counter (Linux): every poll reads.
    pub fn without_change_marker(mut self) -> Self {
        self.has_change_marker = false;
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Make engine writes wait (`true`) until released (`false`): a receiver
    /// busy setting its clipboard.
    pub fn block_writes(&self, block: bool) {
        self.lock().block_writes = block;
        self.state.1.notify_all();
    }

    /// Writes waiting on [`MemoryClipboard::block_writes`].
    pub fn blocked_writes(&self) -> usize {
        self.lock().blocked_writes
    }

    /// Make reads wait (`true`) until released (`false`): a slow clipboard.
    /// A waiting read returns what was on the clipboard when it started.
    pub fn block_reads(&self, block: bool) {
        self.lock().block_reads = block;
        self.state.1.notify_all();
    }

    /// Reads waiting on [`MemoryClipboard::block_reads`].
    pub fn blocked_reads(&self) -> usize {
        self.lock().blocked_reads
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
        let mut s = self.lock();
        s.snapshot = Snapshot { content, concealed };
        s.changes += 1;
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

    /// Make writes fail.
    pub fn fail_writes(&self, fail: bool) {
        let mut s = self.lock();
        s.fail_writes = fail;
        s.write_fault = None;
    }

    /// Make writes fail like the system clipboard does: with `fault`, or
    /// (`None`) with an error of no known kind.
    pub fn fail_writes_as(&self, fault: Option<ClipFault>) {
        let mut s = self.lock();
        s.fail_writes = true;
        s.write_fault = fault;
    }
}

impl Clipboard for MemoryClipboard {
    fn read(&self) -> Result<Snapshot> {
        let mut s = self.lock();
        s.reads += 1;
        if s.fail_reads {
            return Err(NestError::Clipboard("test clipboard is unavailable".into()));
        }
        let snapshot = s.snapshot.clone();
        if s.block_reads {
            s.blocked_reads += 1;
            while s.block_reads {
                s = self.state.1.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            s.blocked_reads -= 1;
        }
        Ok(snapshot)
    }

    fn write(&self, text: &str) -> Result<()> {
        let mut s = self.lock();
        if s.block_writes {
            s.blocked_writes += 1;
            while s.block_writes {
                s = self.state.1.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            s.blocked_writes -= 1;
        }
        if s.fail_writes {
            return Err(match s.write_fault {
                Some(fault) => NestError::ClipboardFault {
                    fault,
                    message: format!("test clipboard refused the write ({fault:?})"),
                },
                None => NestError::Clipboard("test clipboard refused the write".into()),
            });
        }
        s.snapshot = Snapshot {
            content: Content::Text(text.to_owned()),
            concealed: false,
        };
        s.writes.push(text.to_owned());
        s.changes += 1;
        Ok(())
    }

    fn name(&self) -> &'static str {
        "memory"
    }

    fn detects_concealed(&self) -> bool {
        self.detects_concealed
    }

    fn change_marker(&self) -> Option<i64> {
        self.has_change_marker.then(|| self.lock().changes)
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

    #[test]
    fn change_marker_moves_on_copy_and_write_only() {
        let c = MemoryClipboard::new();
        let m0 = c.change_marker().unwrap();
        c.read().unwrap();
        assert_eq!(c.change_marker(), Some(m0));
        c.copy("a");
        let m1 = c.change_marker().unwrap();
        assert_ne!(m1, m0);
        c.write("b").unwrap();
        assert_ne!(c.change_marker(), Some(m1));
        assert_eq!(
            MemoryClipboard::new()
                .without_change_marker()
                .change_marker(),
            None
        );
    }

    #[test]
    fn blocked_write_waits_for_release() {
        let c = MemoryClipboard::new();
        c.block_writes(true);
        let w = {
            let c = c.clone();
            std::thread::spawn(move || c.write("late").unwrap())
        };
        while c.blocked_writes() == 0 {
            std::thread::yield_now();
        }
        assert!(c.writes().is_empty());
        c.block_writes(false);
        w.join().unwrap();
        assert_eq!(c.writes(), vec!["late"]);
    }

    #[test]
    fn blocked_read_returns_what_was_there_when_it_started() {
        let c = MemoryClipboard::new();
        c.copy("first");
        c.block_reads(true);
        let r = {
            let c = c.clone();
            std::thread::spawn(move || c.read().unwrap())
        };
        while c.blocked_reads() == 0 {
            std::thread::yield_now();
        }
        c.copy("second");
        c.block_reads(false);
        assert_eq!(r.join().unwrap().text(), Some("first"));
    }
}
