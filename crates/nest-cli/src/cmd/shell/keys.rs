//! Key events → the bytes an xterm sends. Slice X-W4, part of `shell` (High review).
//!
//! On Windows the console gives `nestwork shell` key events, not the bytes a
//! Unix terminal sends: raw console input carries no VT sequences unless
//! `ENABLE_VIRTUAL_TERMINAL_INPUT` is set, which crossterm does not do (and
//! `SetConsoleMode` is an `unsafe fn`). So the peer would see nothing for an
//! arrow key. [`encode_key`] turns one crossterm key event into what xterm
//! sends for it (the `TERM` we announce on Windows is `xterm-256color`), and
//! [`KeyInput`] decides which events are keystrokes. Pure, tested on every OS;
//! only the Windows input path ([`super::console`]) uses them.
//!
//! What xterm sends (ctlseqs, "PC-Style Function Keys"):
//! - cursor keys `CSI A`…`CSI D`, Home/End `CSI H`/`CSI F`; `SS3 A`… instead
//!   while the peer has switched on application cursor keys (DECCKM,
//!   `CSI ? 1 h`, e.g. vim and less through `smkx`);
//! - a modifier as a parameter: `CSI 1 ; m A`, `CSI 5 ; m ~`, with
//!   m = 1 + Shift 1 + Alt 2 + Ctrl 4;
//! - F1-F4 `SS3 P`…`SS3 S`, F5-F12 `CSI 15 ~`…`CSI 24 ~`; F13-F24 are
//!   Shift+F1-F12, as in xterm;
//! - Alt+key: `ESC` and then the key; Ctrl+letter: the control byte.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

const ESC: u8 = 0x1b;

/// How the peer asked cursor keys to be sent (DECCKM).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorKeys {
    /// `CSI A` (the default, and after a reset).
    #[default]
    Normal,
    /// `SS3 A` (after `CSI ? 1 h`).
    Application,
}

/// The bytes xterm sends for `key`, whatever its kind (press, repeat or
/// release; [`KeyInput`] filters kinds). Empty for keys a terminal sends
/// nothing for (Caps Lock, media keys, a lone modifier).
pub fn encode_key(key: &KeyEvent, cursor: CursorKeys) -> Vec<u8> {
    let m = key.modifiers;
    let alt = m.contains(KeyModifiers::ALT);
    let ctrl = m.contains(KeyModifiers::CONTROL);
    let shift = m.contains(KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Char(c) => encode_char(c, m),
        KeyCode::Enter => alt_prefixed(alt, b"\r"),
        KeyCode::Tab if shift => b"\x1b[Z".to_vec(),
        KeyCode::Tab => alt_prefixed(alt, b"\t"),
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        // xterm: Backspace sends DEL, Ctrl+Backspace BS.
        KeyCode::Backspace => alt_prefixed(alt, if ctrl { b"\x08" } else { b"\x7f" }),
        KeyCode::Esc => alt_prefixed(alt, &[ESC]),
        KeyCode::Null => vec![0],
        KeyCode::Up => cursor_key(b'A', m, cursor),
        KeyCode::Down => cursor_key(b'B', m, cursor),
        KeyCode::Right => cursor_key(b'C', m, cursor),
        KeyCode::Left => cursor_key(b'D', m, cursor),
        KeyCode::Home => cursor_key(b'H', m, cursor),
        KeyCode::End => cursor_key(b'F', m, cursor),
        KeyCode::Insert => tilde_key(2, m),
        KeyCode::Delete => tilde_key(3, m),
        KeyCode::PageUp => tilde_key(5, m),
        KeyCode::PageDown => tilde_key(6, m),
        KeyCode::F(n) => function_key(n, m),
        _ => Vec::new(),
    }
}

/// Pasted text as a terminal sends it: line ends become `\r` (Enter), as
/// xterm does, so each pasted line runs like a typed one.
pub fn encode_paste(text: &str) -> Vec<u8> {
    text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
}

/// xterm's modifier parameter: 1 + Shift 1 + Alt 2 + Ctrl 4.
fn modifier_param(m: KeyModifiers) -> u8 {
    1 + u8::from(m.contains(KeyModifiers::SHIFT))
        + 2 * u8::from(m.contains(KeyModifiers::ALT))
        + 4 * u8::from(m.contains(KeyModifiers::CONTROL))
}

fn alt_prefixed(alt: bool, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 1);
    if alt {
        out.push(ESC);
    }
    out.extend_from_slice(bytes);
    out
}

/// Arrows, Home, End: `CSI x` / `SS3 x`, or `CSI 1 ; m x` with modifiers
/// (xterm sends the modified form whatever DECCKM says).
fn cursor_key(final_byte: u8, m: KeyModifiers, cursor: CursorKeys) -> Vec<u8> {
    match modifier_param(m) {
        1 => match cursor {
            CursorKeys::Normal => vec![ESC, b'[', final_byte],
            CursorKeys::Application => vec![ESC, b'O', final_byte],
        },
        p => format!("\x1b[1;{p}{}", char::from(final_byte)).into_bytes(),
    }
}

/// Insert, Delete, PgUp, PgDn, F5-F12: `CSI n ~` or `CSI n ; m ~`.
fn tilde_key(n: u8, m: KeyModifiers) -> Vec<u8> {
    match modifier_param(m) {
        1 => format!("\x1b[{n}~").into_bytes(),
        p => format!("\x1b[{n};{p}~").into_bytes(),
    }
}

fn function_key(n: u8, m: KeyModifiers) -> Vec<u8> {
    // xterm: F13-F24 are Shift+F1-F12.
    let (n, m) = if (13..=24).contains(&n) {
        (n - 12, m | KeyModifiers::SHIFT)
    } else {
        (n, m)
    };
    match n {
        1..=4 => {
            let f = char::from(b"PQRS"[usize::from(n - 1)]);
            match modifier_param(m) {
                1 => format!("\x1bO{f}").into_bytes(),
                p => format!("\x1b[1;{p}{f}").into_bytes(),
            }
        }
        5..=12 => tilde_key([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)], m),
        _ => Vec::new(),
    }
}

/// A typed character. Shift is already in `c` (`A`, `!`).
fn encode_char(c: char, m: KeyModifiers) -> Vec<u8> {
    let ctrl = m.contains(KeyModifiers::CONTROL);
    let alt = m.contains(KeyModifiers::ALT);
    let mut utf8 = [0u8; 4];
    let text = c.encode_utf8(&mut utf8).as_bytes();
    // Windows reports AltGr as Ctrl+Alt. A character that is not a letter
    // with both held is an AltGr character (`@` and `€` on a German
    // keyboard, `ą` on a Polish one): send it as typed. Ctrl+Alt+letter is
    // a real chord: ESC and the control byte, as xterm sends it.
    if ctrl && alt && !c.is_ascii_alphabetic() {
        return text.to_vec();
    }
    let mut out = Vec::with_capacity(5);
    if alt {
        out.push(ESC);
    }
    match control_byte(c, m.contains(KeyModifiers::SHIFT)).filter(|_| ctrl) {
        Some(b) => out.push(b),
        None => out.extend_from_slice(text),
    }
    out
}

/// The control byte xterm sends for Ctrl+`c` (legacy keyboard mode). The
/// console reports Ctrl+Shift+2 (Ctrl-@ on a US keyboard) as Ctrl+Shift+`2`,
/// so the digit row maps like xterm's: 2 NUL, 3 ESC, 4 FS, 5 GS, 6 RS,
/// 7 US, 8 DEL.
fn control_byte(c: char, shift: bool) -> Option<u8> {
    Some(match c {
        'a'..='z' | 'A'..='Z' => c.to_ascii_lowercase() as u8 - b'a' + 1,
        '@' | ' ' | '2' => 0x00,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '7' | '/' => 0x1f,
        // Ctrl+Shift+minus is Ctrl-_ on a US keyboard.
        '-' if shift => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

/// How long after the last key press a key may still be held down. Windows
/// repeats a held key at least every second (keyboard delay at most 1 s),
/// so with no press for longer, no character key is down any more (unless
/// auto-repeat is off; see [`KeyInput`]).
pub const HELD_KEY_LIMIT: Duration = Duration::from_secs(2);

/// Most characters tracked as held down at once.
const MAX_HELD: usize = 16;

/// Most distinct characters remembered as typed by a key (a keyboard has
/// about 100 keys, a few characters each). Past it, no key-up is sent.
const MAX_PRESSED: usize = 512;

/// Which key events are keystrokes.
///
/// The Windows console reports a key-down and a key-up for every key:
/// only the down (press, or repeat while held) sends bytes. One key-up does
/// carry a character: the console delivers a character it cannot map to a
/// key of the current layout (an Alt+numpad code, and in pasted text a
/// symbol such as `€` on a US layout) as the release of the Alt key, with
/// no press before it. crossterm does not say which key a key-up belongs
/// to, so a character key-up is sent only when all of these hold:
///
/// - no press of that character was ever seen in this session (kept for
///   the whole session, never cleared): so the key-up of a key we saw go
///   down is never sent, whatever came between (a focus change, a long
///   hold, auto-repeat off), and nothing is sent twice;
/// - no character key is held down (pressed and not released, with a
///   press in the last [`HELD_KEY_LIMIT`]), which drops the key-up that
///   names another character than its press (Shift let go first: `!`
///   down, `1` up);
/// - no Ctrl (a chord whose press we missed).
///
/// The cost, chosen over ever doubling a key: a symbol the console
/// delivers on a key-up is dropped if the same character was typed with a
/// key earlier in the session (e.g. an Alt+numpad code for a letter on the
/// keyboard), or within [`HELD_KEY_LIMIT`] of a key-up that did not match
/// its press. One stray character remains possible: with auto-repeat off,
/// Shift let go first and the key then held longer than
/// [`HELD_KEY_LIMIT`], if that unshifted character was never typed before.
#[derive(Debug, Default)]
pub struct KeyInput {
    /// Characters pressed and not released yet (folded).
    held: Vec<char>,
    last_press: Option<Instant>,
    /// Every character a key press produced in this session (folded).
    pressed: Vec<char>,
    /// [`MAX_PRESSED`] reached: key-ups are never sent any more.
    pressed_full: bool,
}

impl KeyInput {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes for `key` (empty if it sends nothing). `now` is when it was read.
    pub fn feed(&mut self, key: &KeyEvent, cursor: CursorKeys, now: Instant) -> Vec<u8> {
        let stale = self
            .last_press
            .is_none_or(|t| now.saturating_duration_since(t) > HELD_KEY_LIMIT);
        if stale {
            self.held.clear();
        }
        match key.kind {
            KeyEventKind::Press | KeyEventKind::Repeat => {
                self.last_press = Some(now);
                if let KeyCode::Char(c) = key.code {
                    let c = fold(c);
                    if !self.held.contains(&c) && self.held.len() < MAX_HELD {
                        self.held.push(c);
                    }
                    if !self.pressed.contains(&c) {
                        if self.pressed.len() < MAX_PRESSED {
                            self.pressed.push(c);
                        } else {
                            self.pressed_full = true;
                        }
                    }
                }
                encode_key(key, cursor)
            }
            KeyEventKind::Release => {
                let KeyCode::Char(c) = key.code else {
                    return Vec::new();
                };
                let folded = fold(c);
                let was_held = !self.held.is_empty();
                self.held.retain(|&h| h != folded);
                // Only a character the console delivered on a key-up (see
                // the type doc): never the end of a keystroke we saw.
                let key_up_only = !was_held
                    && !self.pressed_full
                    && !self.pressed.contains(&folded)
                    && !key.modifiers.contains(KeyModifiers::CONTROL);
                if !key_up_only {
                    return Vec::new();
                }
                let mut utf8 = [0u8; 4];
                c.encode_utf8(&mut utf8).as_bytes().to_vec()
            }
        }
    }

    /// Forget held keys (the console lost or got focus: key-ups may have
    /// gone to another window). What was pressed is kept: a key-up of a
    /// key pressed before the focus change still sends nothing.
    pub fn reset(&mut self) {
        self.held.clear();
        self.last_press = None;
    }
}

/// One form per key: Shift may be let go before the key, so `A` then `a`.
fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventState;

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;

    fn key(code: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, m)
    }

    fn enc(code: KeyCode, m: KeyModifiers) -> Vec<u8> {
        encode_key(&key(code, m), CursorKeys::Normal)
    }

    fn app(code: KeyCode, m: KeyModifiers) -> Vec<u8> {
        encode_key(&key(code, m), CursorKeys::Application)
    }

    #[test]
    fn arrows_home_end_in_both_cursor_modes() {
        let golden: [(KeyCode, &[u8], &[u8]); 6] = [
            (KeyCode::Up, b"\x1b[A", b"\x1bOA"),
            (KeyCode::Down, b"\x1b[B", b"\x1bOB"),
            (KeyCode::Right, b"\x1b[C", b"\x1bOC"),
            (KeyCode::Left, b"\x1b[D", b"\x1bOD"),
            (KeyCode::Home, b"\x1b[H", b"\x1bOH"),
            (KeyCode::End, b"\x1b[F", b"\x1bOF"),
        ];
        for (code, normal, application) in golden {
            assert_eq!(enc(code, NONE), normal, "{code:?}");
            assert_eq!(app(code, NONE), application, "{code:?}");
        }
    }

    #[test]
    fn modifiers_on_cursor_keys_use_the_parameter_form() {
        assert_eq!(enc(KeyCode::Up, SHIFT), b"\x1b[1;2A");
        assert_eq!(enc(KeyCode::Down, ALT), b"\x1b[1;3B");
        assert_eq!(enc(KeyCode::Right, CTRL), b"\x1b[1;5C");
        assert_eq!(enc(KeyCode::Left, CTRL | SHIFT), b"\x1b[1;6D");
        assert_eq!(enc(KeyCode::Home, CTRL | ALT | SHIFT), b"\x1b[1;8H");
        // The modified form whatever DECCKM says.
        assert_eq!(app(KeyCode::Left, CTRL), b"\x1b[1;5D");
        assert_eq!(app(KeyCode::End, SHIFT), b"\x1b[1;2F");
    }

    #[test]
    fn editing_keys() {
        assert_eq!(enc(KeyCode::Insert, NONE), b"\x1b[2~");
        assert_eq!(enc(KeyCode::Delete, NONE), b"\x1b[3~");
        assert_eq!(enc(KeyCode::PageUp, NONE), b"\x1b[5~");
        assert_eq!(enc(KeyCode::PageDown, NONE), b"\x1b[6~");
        assert_eq!(enc(KeyCode::Delete, CTRL), b"\x1b[3;5~");
        assert_eq!(enc(KeyCode::PageUp, SHIFT), b"\x1b[5;2~");
        // Not affected by DECCKM.
        assert_eq!(app(KeyCode::PageDown, NONE), b"\x1b[6~");
    }

    #[test]
    fn function_keys_f1_to_f24() {
        let golden: [&[u8]; 12] = [
            b"\x1bOP",
            b"\x1bOQ",
            b"\x1bOR",
            b"\x1bOS",
            b"\x1b[15~",
            b"\x1b[17~",
            b"\x1b[18~",
            b"\x1b[19~",
            b"\x1b[20~",
            b"\x1b[21~",
            b"\x1b[23~",
            b"\x1b[24~",
        ];
        for (i, want) in golden.iter().enumerate() {
            let n = u8::try_from(i + 1).unwrap();
            assert_eq!(enc(KeyCode::F(n), NONE), *want, "F{n}");
        }
        assert_eq!(enc(KeyCode::F(1), SHIFT), b"\x1b[1;2P");
        assert_eq!(enc(KeyCode::F(4), CTRL), b"\x1b[1;5S");
        assert_eq!(enc(KeyCode::F(5), CTRL), b"\x1b[15;5~");
        assert_eq!(enc(KeyCode::F(12), ALT), b"\x1b[24;3~");
        // F13-F24 = Shift+F1-F12.
        assert_eq!(enc(KeyCode::F(13), NONE), b"\x1b[1;2P");
        assert_eq!(enc(KeyCode::F(17), NONE), b"\x1b[15;2~");
        assert_eq!(enc(KeyCode::F(24), CTRL), b"\x1b[24;6~");
        assert!(enc(KeyCode::F(0), NONE).is_empty());
        assert!(enc(KeyCode::F(25), NONE).is_empty());
    }

    #[test]
    fn enter_tab_backspace_esc() {
        assert_eq!(enc(KeyCode::Enter, NONE), b"\r");
        assert_eq!(enc(KeyCode::Enter, SHIFT), b"\r");
        assert_eq!(enc(KeyCode::Enter, ALT), b"\x1b\r");
        assert_eq!(enc(KeyCode::Tab, NONE), b"\t");
        assert_eq!(enc(KeyCode::Tab, SHIFT), b"\x1b[Z");
        assert_eq!(enc(KeyCode::BackTab, SHIFT), b"\x1b[Z");
        assert_eq!(enc(KeyCode::Backspace, NONE), b"\x7f");
        assert_eq!(enc(KeyCode::Backspace, CTRL), b"\x08");
        assert_eq!(enc(KeyCode::Backspace, ALT), b"\x1b\x7f");
        assert_eq!(enc(KeyCode::Esc, NONE), b"\x1b");
        assert_eq!(enc(KeyCode::Esc, ALT), b"\x1b\x1b");
        assert_eq!(enc(KeyCode::Null, NONE), b"\x00");
    }

    #[test]
    fn ctrl_letters_are_control_bytes() {
        for (i, c) in ('a'..='z').enumerate() {
            let want = vec![u8::try_from(i + 1).unwrap()];
            assert_eq!(enc(KeyCode::Char(c), CTRL), want, "Ctrl-{c}");
            assert_eq!(
                enc(KeyCode::Char(c.to_ascii_uppercase()), CTRL | SHIFT),
                want
            );
        }
        // Ctrl-C is a byte for the peer, never a local signal.
        assert_eq!(enc(KeyCode::Char('c'), CTRL), [0x03]);
        assert_eq!(enc(KeyCode::Char('d'), CTRL), [0x04]);
        assert_eq!(enc(KeyCode::Char('z'), CTRL), [0x1a]);
        assert_eq!(enc(KeyCode::Char('\\'), CTRL), [0x1c]);
    }

    #[test]
    fn ctrl_space_ctrl_at_and_the_digit_row() {
        assert_eq!(enc(KeyCode::Char(' '), CTRL), [0x00]);
        assert_eq!(enc(KeyCode::Char('@'), CTRL), [0x00]);
        assert_eq!(enc(KeyCode::Char('@'), CTRL | SHIFT), [0x00]);
        // What the console reports for Ctrl+Shift+2 (US Ctrl-@).
        assert_eq!(enc(KeyCode::Char('2'), CTRL | SHIFT), [0x00]);
        assert_eq!(enc(KeyCode::Char('['), CTRL), [0x1b]);
        assert_eq!(enc(KeyCode::Char(']'), CTRL), [0x1d]);
        assert_eq!(enc(KeyCode::Char('6'), CTRL | SHIFT), [0x1e]);
        assert_eq!(enc(KeyCode::Char('-'), CTRL | SHIFT), [0x1f]);
        assert_eq!(enc(KeyCode::Char('/'), CTRL), [0x1f]);
        assert_eq!(enc(KeyCode::Char('8'), CTRL), [0x7f]);
        // No control byte: the character itself, as xterm sends it.
        assert_eq!(enc(KeyCode::Char('-'), CTRL), b"-");
        assert_eq!(enc(KeyCode::Char(','), CTRL), b",");
        assert_eq!(enc(KeyCode::Char('é'), CTRL), "é".as_bytes());
    }

    #[test]
    fn alt_prefixes_esc() {
        assert_eq!(enc(KeyCode::Char('b'), ALT), b"\x1bb");
        assert_eq!(enc(KeyCode::Char('B'), ALT | SHIFT), b"\x1bB");
        assert_eq!(enc(KeyCode::Char('.'), ALT), b"\x1b.");
        assert_eq!(enc(KeyCode::Char('é'), ALT), "\x1bé".as_bytes());
        // Ctrl+Alt+letter: ESC and the control byte.
        assert_eq!(enc(KeyCode::Char('x'), CTRL | ALT), b"\x1b\x18");
    }

    #[test]
    fn altgr_characters_are_sent_as_typed() {
        // Windows reports AltGr as Ctrl+Alt.
        assert_eq!(enc(KeyCode::Char('@'), CTRL | ALT), b"@");
        assert_eq!(enc(KeyCode::Char('€'), CTRL | ALT), "€".as_bytes());
        assert_eq!(enc(KeyCode::Char('{'), CTRL | ALT), b"{");
        assert_eq!(enc(KeyCode::Char('ą'), CTRL | ALT), "ą".as_bytes());
        assert_eq!(enc(KeyCode::Char('\\'), CTRL | ALT | SHIFT), b"\\");
    }

    #[test]
    fn plain_bmp_and_non_bmp_characters_are_utf8() {
        assert_eq!(enc(KeyCode::Char('a'), NONE), b"a");
        assert_eq!(enc(KeyCode::Char('A'), SHIFT), b"A");
        assert_eq!(enc(KeyCode::Char('~'), SHIFT), b"~");
        assert_eq!(enc(KeyCode::Char('é'), NONE), "é".as_bytes());
        assert_eq!(enc(KeyCode::Char('日'), NONE), "日".as_bytes());
        assert_eq!(enc(KeyCode::Char('🦀'), NONE), b"\xf0\x9f\xa6\x80");
        assert_eq!(enc(KeyCode::Char('😀'), SHIFT), "😀".as_bytes());
    }

    #[test]
    fn keys_a_terminal_sends_nothing_for() {
        for code in [
            KeyCode::CapsLock,
            KeyCode::NumLock,
            KeyCode::ScrollLock,
            KeyCode::PrintScreen,
            KeyCode::Pause,
            KeyCode::Menu,
        ] {
            assert!(enc(code, NONE).is_empty(), "{code:?}");
        }
    }

    #[test]
    fn paste_turns_line_ends_into_enter() {
        assert_eq!(encode_paste("ls -l\n"), b"ls -l\r");
        assert_eq!(encode_paste("a\r\nb\nc"), b"a\rb\rc");
        assert_eq!(encode_paste("é 🦀 ~."), "é 🦀 ~.".as_bytes());
        assert_eq!(encode_paste(""), b"");
    }

    fn ev(code: KeyCode, m: KeyModifiers, kind: KeyEventKind) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: m,
            kind,
            state: KeyEventState::NONE,
        }
    }

    fn press(c: char) -> KeyEvent {
        ev(KeyCode::Char(c), NONE, KeyEventKind::Press)
    }

    fn release(c: char) -> KeyEvent {
        ev(KeyCode::Char(c), NONE, KeyEventKind::Release)
    }

    /// Feed events `ms` milliseconds apart; all bytes sent.
    fn typed(events: &[KeyEvent], ms: u64) -> Vec<u8> {
        let start = Instant::now();
        let mut input = KeyInput::new();
        let mut out = Vec::new();
        for (i, e) in events.iter().enumerate() {
            let at = start + Duration::from_millis(ms * u64::try_from(i).unwrap());
            out.extend(input.feed(e, CursorKeys::Normal, at));
        }
        out
    }

    #[test]
    fn key_up_does_not_send_twice() {
        assert_eq!(typed(&[press('l'), release('l')], 30), b"l");
        // Rolling over: the second press before the first release.
        let rolled = [press('l'), press('s'), release('l'), release('s')];
        assert_eq!(typed(&rolled, 30), b"ls");
        // Shift let go first: `A` pressed, `a` released.
        let shifted = [
            ev(KeyCode::Char('A'), SHIFT, KeyEventKind::Press),
            release('a'),
        ];
        assert_eq!(typed(&shifted, 30), b"A");
        // Releases of other keys never send.
        let enter = [
            ev(KeyCode::Enter, NONE, KeyEventKind::Press),
            ev(KeyCode::Enter, NONE, KeyEventKind::Release),
            ev(KeyCode::Up, NONE, KeyEventKind::Release),
        ];
        assert_eq!(typed(&enter, 30), b"\r");
        // Ctrl-C down and up: one 0x03.
        let ctrl_c = [
            ev(KeyCode::Char('c'), CTRL, KeyEventKind::Press),
            ev(KeyCode::Char('c'), CTRL, KeyEventKind::Release),
        ];
        assert_eq!(typed(&ctrl_c, 30), [0x03]);
    }

    #[test]
    fn a_held_key_repeats_and_is_released_once() {
        // Windows reports auto-repeat as more presses; a repeat event (kitty
        // keyboard protocol) is one more keystroke too, as a terminal sends.
        let held = [
            press('x'),
            press('x'),
            ev(KeyCode::Char('x'), NONE, KeyEventKind::Repeat),
            release('x'),
        ];
        assert_eq!(typed(&held, 40), b"xxx");
        let held_arrow = [
            ev(KeyCode::Left, NONE, KeyEventKind::Press),
            ev(KeyCode::Left, NONE, KeyEventKind::Repeat),
            ev(KeyCode::Left, NONE, KeyEventKind::Release),
        ];
        assert_eq!(typed(&held_arrow, 40), b"\x1b[D\x1b[D");
    }

    #[test]
    fn a_character_delivered_on_key_up_is_sent_once() {
        // Alt+numpad code or a pasted symbol the layout has no key for: only
        // the Alt key-up carries it.
        assert_eq!(typed(&[release('€')], 10), "€".as_bytes());
        assert_eq!(
            typed(&[press('a'), release('a'), release('→'), release('€')], 10),
            "a→€".as_bytes()
        );
        // Not while a key is held: that key-up is the end of a keystroke.
        assert_eq!(typed(&[press('a'), release('b')], 10), b"a");
        // A chord with Ctrl whose press we did not see: nothing.
        let ctrl = [ev(KeyCode::Char('c'), CTRL, KeyEventKind::Release)];
        assert!(typed(&ctrl, 10).is_empty());
    }

    #[test]
    fn a_key_whose_release_was_lost_stops_counting_after_the_limit() {
        let start = Instant::now();
        let mut input = KeyInput::new();
        let n = CursorKeys::Normal;
        assert_eq!(input.feed(&press('!'), n, start), b"!");
        // Shift let go first: `1` released, `!` still counted as held.
        assert!(input.feed(&release('1'), n, start).is_empty());
        let soon = start + Duration::from_millis(500);
        assert!(input.feed(&release('€'), n, soon).is_empty());
        let later = start + HELD_KEY_LIMIT + Duration::from_millis(1);
        assert_eq!(input.feed(&release('€'), n, later), "€".as_bytes());
        // Focus change forgets held keys at once.
        assert_eq!(input.feed(&press('q'), n, later), b"q");
        input.reset();
        assert_eq!(input.feed(&release('€'), n, later), "€".as_bytes());
    }

    #[test]
    fn a_focus_change_between_press_and_release_sends_once() {
        let mut input = KeyInput::new();
        let n = CursorKeys::Normal;
        let now = Instant::now();
        assert_eq!(input.feed(&press('x'), n, now), b"x");
        input.reset(); // focus lost
        input.reset(); // focus gained
        assert!(input.feed(&release('x'), n, now).is_empty());
        // Shifted, released unshifted, after a focus change: still once.
        let shift_a = ev(KeyCode::Char('A'), SHIFT, KeyEventKind::Press);
        assert_eq!(input.feed(&shift_a, n, now), b"A");
        input.reset();
        assert!(input.feed(&release('a'), n, now).is_empty());
    }

    #[test]
    fn a_long_hold_without_repeats_sends_once() {
        // Auto-repeat off (FilterKeys): one press, the release 3 s later.
        let mut input = KeyInput::new();
        let n = CursorKeys::Normal;
        let start = Instant::now();
        assert_eq!(input.feed(&press('é'), n, start), "é".as_bytes());
        let later = start + Duration::from_secs(3);
        assert!(input.feed(&release('é'), n, later).is_empty());
        // Same through a later focus change and a much longer hold.
        assert_eq!(input.feed(&press('k'), n, later), b"k");
        input.reset();
        let much_later = later + Duration::from_secs(60);
        assert!(input.feed(&release('k'), n, much_later).is_empty());
    }

    #[test]
    fn a_key_up_only_character_already_typed_with_a_key_is_dropped() {
        // The chosen cost: never double a key, so an Alt+numpad `a` after
        // typing `a` is lost.
        let mut input = KeyInput::new();
        let n = CursorKeys::Normal;
        let start = Instant::now();
        assert_eq!(input.feed(&press('a'), n, start), b"a");
        assert!(input.feed(&release('a'), n, start).is_empty());
        let later = start + Duration::from_secs(5);
        assert!(input.feed(&release('a'), n, later).is_empty());
        assert!(input.feed(&release('A'), n, later).is_empty());
        // A character never typed with a key still arrives.
        assert_eq!(input.feed(&release('€'), n, later), "€".as_bytes());
    }

    #[test]
    fn key_ups_stop_once_too_many_characters_were_typed() {
        let mut input = KeyInput::new();
        let n = CursorKeys::Normal;
        let now = Instant::now();
        let typed: Vec<char> = (0x4e00..)
            .filter_map(char::from_u32)
            .take(MAX_PRESSED + 1)
            .collect();
        for c in &typed {
            input.feed(&press(*c), n, now);
            input.feed(&release(*c), n, now);
        }
        // The last one was not remembered, and no key-up is sent any more.
        assert!(input.feed(&release(typed[MAX_PRESSED]), n, now).is_empty());
        assert!(input.feed(&release('€'), n, now).is_empty());
    }

    #[test]
    fn key_input_follows_the_cursor_mode() {
        let mut input = KeyInput::new();
        let up = key(KeyCode::Up, NONE);
        let now = Instant::now();
        assert_eq!(input.feed(&up, CursorKeys::Normal, now), b"\x1b[A");
        assert_eq!(input.feed(&up, CursorKeys::Application, now), b"\x1bOA");
    }
}
