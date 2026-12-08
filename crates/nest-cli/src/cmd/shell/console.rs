//! The Windows console side of `nestwork shell`. Slice X-W4, part of `shell` (High review).
//!
//! Unix terminals hand us the bytes to send; the Windows console hands us
//! key events (see [`super::keys`]). This module turns the console into what
//! `term::open_shell` expects, so the session code (and the `~.` escape,
//! which works on bytes) is the same on every OS:
//!
//! - [`ConsoleInput`]: console events → the bytes an xterm sends. A detached
//!   thread blocks in `crossterm::event::read` (like `term::detached_stdin`:
//!   it dies with the process, so the session end never waits for a key).
//!   In raw mode crossterm clears `ENABLE_PROCESSED_INPUT`, so Ctrl-C is a
//!   key event (sent as 0x03), not a console signal.
//! - [`watch_sizes`]: new window sizes for `window-change`. The console's own
//!   resize event reports the *buffer* size (a classic console window keeps
//!   thousands of rows of scrollback and sends nothing when only its height
//!   changes), so the size is read from the window, on its own thread (a
//!   console call), on each resize event and every [`RESIZE_POLL`].
//! - [`ConsoleOut`]: peer output → the console. Rust's console writer refuses
//!   bytes that are not UTF-8 (the session would end on the first stray byte
//!   of `cat` on a binary file), so invalid sequences become U+FFFD, as a
//!   terminal shows them. It also watches the output for the peer switching
//!   cursor keys to application mode (DECCKM), which [`super::keys`] needs.
//!
//! None of it calls the console except through the size and event sources
//! the caller passes in, so it is tested on every OS.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use crossterm::event::Event;
use nest_core::term::TermSize;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc;

use super::keys::{CursorKeys, KeyInput, encode_paste};

/// How often the window size is checked when the console sent no resize
/// event (a resize reaches the peer well within a second).
pub const RESIZE_POLL: Duration = Duration::from_millis(250);

/// The peer's cursor-key mode, shared by [`ConsoleOut`] (which sees the
/// peer switch it) and [`ConsoleInput`] (which encodes keys with it).
#[derive(Debug, Clone, Default)]
pub struct CursorMode(Arc<AtomicBool>);

impl CursorMode {
    pub fn get(&self) -> CursorKeys {
        if self.0.load(Ordering::SeqCst) {
            CursorKeys::Application
        } else {
            CursorKeys::Normal
        }
    }

    fn set(&self, keys: CursorKeys) {
        self.0
            .store(keys == CursorKeys::Application, Ordering::SeqCst);
    }
}

/// Start the console event reader on a detached thread (see the module
/// doc). Once per process, like `term::detached_stdin`. The channel ends if
/// the console cannot be read.
#[cfg(windows)]
pub fn console_events() -> io::Result<mpsc::Receiver<Event>> {
    /// Console events queued between the reader thread and the session.
    const EVENT_QUEUE: usize = 64;
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return Err(io::Error::other("the console reader is already running"));
    }
    let (tx, rx) = mpsc::channel(EVENT_QUEUE);
    std::thread::Builder::new()
        .name("nestwork-console".into())
        .spawn(move || {
            while let Ok(event) = crossterm::event::read() {
                if tx.blocking_send(event).is_err() {
                    break;
                }
            }
        })?;
    Ok(rx)
}

/// Console events as session input bytes. Ends (EOF) when the event
/// channel ends. Each resize event nudges [`watch_sizes`] through `resized`.
pub struct ConsoleInput {
    events: mpsc::Receiver<Event>,
    keys: KeyInput,
    cursor: CursorMode,
    resized: ResizeNudge,
    buf: Vec<u8>,
    pos: usize,
}

impl ConsoleInput {
    pub fn new(events: mpsc::Receiver<Event>, cursor: CursorMode, resized: ResizeNudge) -> Self {
        Self {
            events,
            keys: KeyInput::new(),
            cursor,
            resized,
            buf: Vec::new(),
            pos: 0,
        }
    }

    fn bytes_for(&mut self, event: Event) -> Vec<u8> {
        match event {
            Event::Key(key) => self.keys.feed(&key, self.cursor.get(), Instant::now()),
            Event::Paste(text) => encode_paste(&text),
            Event::Resize(..) => {
                // Full: a check is already due.
                let _ = self.resized.try_send(());
                Vec::new()
            }
            Event::FocusGained | Event::FocusLost => {
                self.keys.reset();
                Vec::new()
            }
            Event::Mouse(_) => Vec::new(),
        }
    }
}

impl AsyncRead for ConsoleInput {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        while this.pos >= this.buf.len() {
            match ready!(this.events.poll_recv(cx)) {
                None => return Poll::Ready(Ok(())),
                Some(event) => {
                    this.buf = this.bytes_for(event);
                    this.pos = 0;
                }
            }
        }
        let n = (this.buf.len() - this.pos).min(out.remaining());
        out.put_slice(&this.buf[this.pos..this.pos + n]);
        this.pos += n;
        Poll::Ready(Ok(()))
    }
}

/// The sending end of [`watch_sizes`]' nudges: [`ConsoleInput`] sends one
/// on each console resize event (dropped when one is already waiting).
pub type ResizeNudge = std::sync::mpsc::SyncSender<()>;

/// A nudge channel for [`ConsoleInput`] and [`watch_sizes`].
pub fn resize_nudges() -> (ResizeNudge, std::sync::mpsc::Receiver<()>) {
    std::sync::mpsc::sync_channel(1)
}

/// New window sizes: `size` is read on each nudge from `resized` and every
/// `period`; a size different from the last one (starting at `initial`, the
/// size the PTY was opened with) is sent. `size` is a console call, so it
/// runs on its own thread, never on a runtime thread. The thread ends at
/// its next wake after the receiver is dropped.
pub fn watch_sizes(
    initial: Option<TermSize>,
    size: impl Fn() -> Option<TermSize> + Send + 'static,
    resized: std::sync::mpsc::Receiver<()>,
    period: Duration,
) -> io::Result<mpsc::Receiver<TermSize>> {
    use std::sync::mpsc::RecvTimeoutError;

    let (tx, rx) = mpsc::channel(4);
    std::thread::Builder::new()
        .name("nestwork-resize".into())
        .spawn(move || {
            let mut last = initial;
            let mut nudges = true;
            loop {
                if nudges {
                    match resized.recv_timeout(period) {
                        Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => nudges = false,
                    }
                } else {
                    std::thread::sleep(period);
                }
                if tx.is_closed() {
                    return;
                }
                if let Some(now) = size().filter(|s| s.cols > 0 && s.rows > 0)
                    && last != Some(now)
                {
                    last = Some(now);
                    if tx.blocking_send(now).is_err() {
                        return;
                    }
                }
            }
        })?;
    Ok(rx)
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

/// Peer output for a console: invalid UTF-8 → U+FFFD (a sequence split
/// between writes is held until the rest arrives), and, with a
/// [`CursorMode`], DECCKM switches tracked. Every byte accepted is written
/// out before the next write or a flush returns.
pub struct ConsoleOut<W> {
    inner: W,
    /// Converted bytes not yet written to `inner`.
    out: Vec<u8>,
    written: usize,
    /// Start of a UTF-8 sequence that a later write completes (≤ 3 bytes).
    partial: Vec<u8>,
    modes: Option<(CursorScan, CursorMode)>,
}

impl<W> ConsoleOut<W> {
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            out: Vec::new(),
            written: 0,
            partial: Vec::new(),
            modes: None,
        }
    }

    /// Also track the peer's cursor-key mode into `cursor`.
    pub fn tracking(inner: W, cursor: CursorMode) -> Self {
        Self {
            modes: Some((CursorScan::default(), cursor)),
            ..Self::new(inner)
        }
    }
}

impl<W: AsyncWrite + Unpin> ConsoleOut<W> {
    /// Write out what is converted already.
    fn poll_drain(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.written < self.out.len() {
            let n = ready!(Pin::new(&mut self.inner).poll_write(cx, &self.out[self.written..]))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.written += n;
        }
        self.out.clear();
        self.written = 0;
        Poll::Ready(Ok(()))
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for ConsoleOut<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        ready!(this.poll_drain(cx))?;
        if let Some((scan, mode)) = &mut this.modes
            && let Some(keys) = scan.feed(buf)
        {
            mode.set(keys);
        }
        push_lossy(&mut this.out, &mut this.partial, buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        ready!(this.poll_drain(cx))?;
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if !this.partial.is_empty() {
            this.partial.clear();
            this.out.extend_from_slice(REPLACEMENT);
        }
        ready!(this.poll_drain(cx))?;
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}

const REPLACEMENT: &[u8] = "\u{FFFD}".as_bytes();

/// Append `input` to `out` as UTF-8, after `partial` (the unfinished
/// sequence of the previous call): each invalid sequence becomes U+FFFD; an
/// unfinished one at the end goes back into `partial`.
fn push_lossy(out: &mut Vec<u8>, partial: &mut Vec<u8>, input: &[u8]) {
    let joined;
    let mut rest = if partial.is_empty() {
        input
    } else {
        joined = [partial.as_slice(), input].concat();
        partial.clear();
        joined.as_slice()
    };
    loop {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.extend_from_slice(text.as_bytes());
                return;
            }
            Err(e) => {
                let (valid, after) = rest.split_at(e.valid_up_to());
                out.extend_from_slice(valid);
                match e.error_len() {
                    Some(bad) => {
                        out.extend_from_slice(REPLACEMENT);
                        rest = &after[bad..];
                    }
                    None => {
                        partial.extend_from_slice(after);
                        return;
                    }
                }
            }
        }
    }
}

/// Watches output for the sequences that set the cursor-key mode: DECSET /
/// DECRST 1 (`CSI ? 1 h` / `CSI ? 1 l`, also inside a list such as
/// `CSI ? 1 ; 1049 h`), soft reset (`CSI ! p`) and full reset (`ESC c`).
/// State carries across writes; parameters are bounded.
#[derive(Debug, Default)]
pub struct CursorScan {
    state: ScanState,
    private: bool,
    bang: bool,
    other_intermediate: bool,
    param: u16,
    has_one: bool,
    leading: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    #[default]
    Ground,
    Esc,
    Csi,
}

impl CursorScan {
    /// The cursor-key mode the last switch in `bytes` set, if any.
    pub fn feed(&mut self, bytes: &[u8]) -> Option<CursorKeys> {
        let mut result = None;
        for &b in bytes {
            match self.state {
                ScanState::Ground => {
                    if b == 0x1b {
                        self.state = ScanState::Esc;
                    }
                }
                ScanState::Esc => match b {
                    b'[' => {
                        *self = Self {
                            state: ScanState::Csi,
                            leading: true,
                            ..Self::default()
                        };
                    }
                    b'c' => {
                        result = Some(CursorKeys::Normal);
                        self.state = ScanState::Ground;
                    }
                    0x1b => {}
                    _ => self.state = ScanState::Ground,
                },
                ScanState::Csi => {
                    let leading = std::mem::replace(&mut self.leading, false);
                    match b {
                        b'?' if leading => self.private = true,
                        b'0'..=b'9' => {
                            self.param = self
                                .param
                                .saturating_mul(10)
                                .saturating_add(u16::from(b - b'0'));
                        }
                        b';' | b':' => self.end_param(),
                        b'!' => self.bang = true,
                        0x20..=0x2f => self.other_intermediate = true,
                        0x40..=0x7e => {
                            self.end_param();
                            let plain = !self.other_intermediate;
                            if plain && self.private && !self.bang && self.has_one {
                                match b {
                                    b'h' => result = Some(CursorKeys::Application),
                                    b'l' => result = Some(CursorKeys::Normal),
                                    _ => {}
                                }
                            }
                            if plain && self.bang && !self.private && b == b'p' {
                                result = Some(CursorKeys::Normal);
                            }
                            self.state = ScanState::Ground;
                        }
                        0x1b => self.state = ScanState::Esc,
                        0x18 | 0x1a => self.state = ScanState::Ground,
                        // Other private markers, controls inside a sequence.
                        _ => {}
                    }
                }
            }
        }
        result
    }

    fn end_param(&mut self) {
        if self.param == 1 {
            self.has_one = true;
        }
        self.param = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    use nest_core::term::EscapeParser;
    use nest_testkit::fake_term::FakeTerm;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn key(code: KeyCode, m: KeyModifiers, kind: KeyEventKind) -> Event {
        Event::Key(KeyEvent {
            code,
            modifiers: m,
            kind,
            state: KeyEventState::NONE,
        })
    }

    /// Press and release, as the Windows console reports a keystroke.
    fn stroke(code: KeyCode, m: KeyModifiers) -> [Event; 2] {
        [
            key(code, m, KeyEventKind::Press),
            key(code, m, KeyEventKind::Release),
        ]
    }

    /// All input bytes for `events` (the channel then ends).
    async fn input_for(
        events: Vec<Event>,
        cursor: CursorMode,
    ) -> (Vec<u8>, std::sync::mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel(events.len().max(1));
        for e in events {
            tx.send(e).await.unwrap();
        }
        drop(tx);
        let (resized_tx, resized_rx) = resize_nudges();
        let mut input = ConsoleInput::new(rx, cursor, resized_tx);
        let mut bytes = Vec::new();
        input.read_to_end(&mut bytes).await.unwrap();
        (bytes, resized_rx)
    }

    #[tokio::test]
    async fn keystrokes_become_bytes_once_with_ctrl_c_as_0x03() {
        let mut events = Vec::new();
        events.extend(stroke(KeyCode::Char('l'), KeyModifiers::NONE));
        events.extend(stroke(KeyCode::Char('c'), KeyModifiers::CONTROL));
        events.extend(stroke(KeyCode::Up, KeyModifiers::NONE));
        events.extend(stroke(KeyCode::Char('🦀'), KeyModifiers::NONE));
        events.push(Event::Paste("a\nb".into()));
        events.push(Event::FocusLost);
        let (bytes, _) = input_for(events, CursorMode::default()).await;
        assert_eq!(bytes, "l\x03\x1b[A🦀a\rb".as_bytes());
    }

    #[tokio::test]
    async fn tilde_dot_typed_as_keys_disconnects() {
        // The escape parser works on bytes; typed `~` `.` after Enter are the
        // bytes it looks for, as on Unix.
        let mut events = Vec::new();
        events.extend(stroke(KeyCode::Char('x'), KeyModifiers::NONE));
        events.extend(stroke(KeyCode::Enter, KeyModifiers::NONE));
        events.extend(stroke(KeyCode::Char('~'), KeyModifiers::SHIFT));
        events.extend(stroke(KeyCode::Char('.'), KeyModifiers::NONE));
        events.extend(stroke(KeyCode::Char('y'), KeyModifiers::NONE));
        let (bytes, _) = input_for(events, CursorMode::default()).await;
        assert_eq!(bytes, b"x\r~.y");
        let fed = EscapeParser::new().feed(&bytes);
        assert_eq!(fed.send, b"x\r");
        assert!(fed.disconnect);
    }

    #[tokio::test]
    async fn arrows_follow_the_mode_the_peer_set() {
        let cursor = CursorMode::default();
        let mut out = ConsoleOut::tracking(Vec::new(), cursor.clone());
        out.write_all(b"\x1b[?1h\x1b=").await.unwrap();
        let (bytes, _) = input_for(
            stroke(KeyCode::Up, KeyModifiers::NONE).to_vec(),
            cursor.clone(),
        )
        .await;
        assert_eq!(bytes, b"\x1bOA");
        out.write_all(b"\x1b[?1l").await.unwrap();
        let (bytes, _) = input_for(stroke(KeyCode::Up, KeyModifiers::NONE).to_vec(), cursor).await;
        assert_eq!(bytes, b"\x1b[A");
    }

    #[tokio::test]
    async fn a_focus_change_between_key_down_and_up_sends_once() {
        let events = vec![
            key(KeyCode::Char('x'), KeyModifiers::NONE, KeyEventKind::Press),
            Event::FocusLost,
            Event::FocusGained,
            key(
                KeyCode::Char('x'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            ),
        ];
        let (bytes, _) = input_for(events, CursorMode::default()).await;
        assert_eq!(bytes, b"x");
    }

    #[tokio::test]
    async fn resize_event_nudges_the_size_watcher() {
        let (_, resized) = input_for(vec![Event::Resize(1, 9001)], CursorMode::default()).await;
        assert_eq!(resized.try_recv(), Ok(()));
    }

    fn size(cols: u16, rows: u16) -> TermSize {
        TermSize { cols, rows }
    }

    #[tokio::test]
    async fn a_resize_reaches_the_channel_within_a_second_without_an_event() {
        // A classic console sends no event when only the height changes.
        let term = FakeTerm::new();
        term.set_size(size(80, 24));
        let source = term.clone();
        let (_nudge, resized) = resize_nudges();
        let mut sizes = watch_sizes(
            Some(size(80, 24)),
            move || source.size(),
            resized,
            RESIZE_POLL,
        )
        .unwrap();
        term.set_size(size(80, 40));
        let got = tokio::time::timeout(Duration::from_secs(1), sizes.recv()).await;
        assert_eq!(got.expect("no resize within 1 s"), Some(size(80, 40)));
        // Unchanged sizes are not sent again; the next change is.
        term.set_size(size(132, 40));
        let got = tokio::time::timeout(Duration::from_secs(1), sizes.recv()).await;
        assert_eq!(got.expect("no resize within 1 s"), Some(size(132, 40)));
    }

    #[tokio::test]
    async fn a_resize_event_is_checked_at_once() {
        let term = FakeTerm::new();
        term.set_size(size(80, 24));
        let source = term.clone();
        let (nudge, resized) = resize_nudges();
        // The watcher waits a whole hour between polls (and does not poll
        // at start): within the test, only the nudge can deliver the size.
        let mut sizes = watch_sizes(
            Some(size(80, 24)),
            move || source.size(),
            resized,
            Duration::from_secs(3600),
        )
        .unwrap();
        term.set_size(size(100, 30));
        nudge.try_send(()).unwrap();
        let got = tokio::time::timeout(Duration::from_secs(1), sizes.recv()).await;
        assert_eq!(got.expect("nudge not acted on"), Some(size(100, 30)));
        // An unknown or zero size is never sent.
        term.set_size(size(0, 30));
        nudge.try_send(()).unwrap();
        let got = tokio::time::timeout(Duration::from_millis(200), sizes.recv()).await;
        assert!(got.is_err(), "{got:?}");
    }

    #[tokio::test]
    async fn the_watcher_stops_when_the_session_drops_it() {
        // The size source lives on the watcher thread: when the thread ends,
        // it is dropped.
        let alive = Arc::new(());
        let held = alive.clone();
        let (_nudge, resized) = resize_nudges();
        let sizes = watch_sizes(
            None,
            move || {
                let _ = &held;
                None
            },
            resized,
            Duration::from_millis(10),
        )
        .unwrap();
        drop(sizes);
        let gone = async {
            while Arc::strong_count(&alive) > 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(1), gone)
            .await
            .expect("watcher thread still running");
    }

    async fn console_text(chunks: &[&[u8]]) -> Vec<u8> {
        let mut out = ConsoleOut::new(Vec::new());
        for c in chunks {
            out.write_all(c).await.unwrap();
        }
        out.shutdown().await.unwrap();
        out.inner
    }

    #[tokio::test]
    async fn output_keeps_utf8_and_replaces_invalid_bytes() {
        assert_eq!(
            console_text(&[b"plain \x1b[1mbold\x00"]).await,
            b"plain \x1b[1mbold\x00"
        );
        assert_eq!(console_text(&["é 🦀".as_bytes()]).await, "é 🦀".as_bytes());
        assert_eq!(
            console_text(&[b"a\xffb\xc3("]).await,
            "a\u{FFFD}b\u{FFFD}(".as_bytes()
        );
        // A character split between writes is joined, not replaced.
        let crab = "🦀".as_bytes();
        assert_eq!(
            console_text(&[&crab[..1], &crab[1..3], &crab[3..]]).await,
            crab
        );
        assert_eq!(
            console_text(&[b"x\xe2\x82", b"\xacy"]).await,
            "x€y".as_bytes()
        );
        // Unfinished at the end of the session: one replacement.
        assert_eq!(console_text(&[b"x\xf0\x9f"]).await, "x\u{FFFD}".as_bytes());
    }

    #[tokio::test]
    async fn output_is_written_before_a_flush_returns() {
        let mut out = ConsoleOut::new(Vec::new());
        out.write_all(b"hello").await.unwrap();
        out.flush().await.unwrap();
        assert_eq!(out.inner, b"hello");
    }

    #[test]
    fn cursor_scan_sees_decckm_in_any_split() {
        let mut s = CursorScan::default();
        assert_eq!(s.feed(b"\x1b[?1h"), Some(CursorKeys::Application));
        assert_eq!(s.feed(b"\x1b[?1l"), Some(CursorKeys::Normal));
        assert_eq!(s.feed(b"\x1b[?1049;1h"), Some(CursorKeys::Application));
        assert_eq!(s.feed(b"\x1b[?12;1;25l"), Some(CursorKeys::Normal));
        // Split anywhere.
        let seq = b"\x1b[?1h";
        for split in 1..seq.len() {
            let mut s = CursorScan::default();
            assert_eq!(s.feed(&seq[..split]), None);
            assert_eq!(
                s.feed(&seq[split..]),
                Some(CursorKeys::Application),
                "{split}"
            );
        }
        // Last switch wins.
        assert_eq!(s.feed(b"\x1b[?1h text \x1b[?1l"), Some(CursorKeys::Normal));
    }

    #[test]
    fn cursor_scan_ignores_other_modes_and_text() {
        let mut s = CursorScan::default();
        for not_it in [
            &b"\x1b[?1049h"[..],
            b"\x1b[?10h",
            b"\x1b[?11l",
            b"\x1b[?25;12h",
            b"\x1b[1h",
            b"\x1b[1;1H",
            b"\x1b[>1h",
            b"\x1b[?1$p",
            b"?1h [?1h",
            b"\x1b[?1\x18h",
        ] {
            let mut fresh = CursorScan::default();
            assert_eq!(fresh.feed(not_it), None, "{not_it:?}");
        }
        // `?01` is parameter 1.
        assert_eq!(s.feed(b"\x1b[?01h"), Some(CursorKeys::Application));
        // Resets go back to normal.
        assert_eq!(s.feed(b"\x1bc"), Some(CursorKeys::Normal));
        s.feed(b"\x1b[?1h");
        assert_eq!(s.feed(b"\x1b[!p"), Some(CursorKeys::Normal));
        // A huge parameter saturates instead of overflowing.
        assert_eq!(s.feed(b"\x1b[?99999999999999h"), None);
    }
}
