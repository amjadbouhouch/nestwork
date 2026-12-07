//! Password-manager copy detection (macOS `org.nspasteboard.ConcealedType`). Slice S8. High review.
//!
//! The only file allowed to add `#![allow(unsafe_code)]` (checked by scripts/check.sh).
//! It does not need to: with objc2-app-kit 0.3.2 and objc2 0.6.5,
//! `NSPasteboard::generalPasteboard`, `NSPasteboard::types`,
//! `NSPasteboard::changeCount`, `NSArray::iter`, `NSString`'s `Display` and
//! `objc2::rc::autoreleasepool` are all safe functions, so this file has no
//! `unsafe` block at all.
//!
//! Convention (<http://nspasteboard.org>): password managers (1Password,
//! Bitwarden, KeePassXC, …) add the pasteboard type
//! `org.nspasteboard.ConcealedType` (a secret) or
//! `org.nspasteboard.TransientType` (not meant to persist) next to the text.
//! A copy with either marker is never sent to another machine.
//!
//! Other OSes: [`pasteboard_state`] reports "not concealed" and no change
//! count. Linux has the KDE convention (`x-kde-passwordManagerHint` MIME
//! type), but arboard 3.7.0 cannot read MIME types, so the check is not
//! implemented there yet ([`SUPPORTED`] is `false`). Without it, a machine
//! shares its clipboard with approved peers only while auto mode is on
//! there (`ClipSync::serve_get`), and `nestwork clip auto on` warns that
//! every copy, passwords included, is then shared.
//!
//! The marker and the text are two reads of the pasteboard; a copy can
//! land between them. [`checked_read`] compares the pasteboard's
//! `changeCount` before and after, retries once if it moved, then gives up
//! for this round, so the text read always belongs to the markers checked.
//!
//! Every AppKit call runs inside an autorelease pool: the engine calls this
//! from tokio's blocking threads, which have no pool of their own.
//!
//! Note: when this machine *receives* text, arboard's `exclude_from_history`
//! on macOS marks it `ConcealedType` too, so a received text is never
//! forwarded again from here (by design).

use crate::error::{NestError, Result};

/// Pasteboard types that mark a copy as not to be shared.
pub const CONCEALED_TYPES: [&str; 2] = [
    "org.nspasteboard.ConcealedType",
    "org.nspasteboard.TransientType",
];

/// Whether `pasteboard_type` is one of [`CONCEALED_TYPES`] (exact match, as
/// the convention specifies).
pub fn is_concealed_type(pasteboard_type: &str) -> bool {
    CONCEALED_TYPES.contains(&pasteboard_type)
}

/// Whether this OS can tell concealed copies apart (shown by `clip status`).
pub const SUPPORTED: bool = cfg!(target_os = "macos");

/// One look at the pasteboard's markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasteboardState {
    /// `NSPasteboard.changeCount` (macOS); `None` where the OS has none.
    pub change_count: Option<i64>,
    /// A concealed or transient marker is present.
    pub concealed: bool,
}

/// The general pasteboard's change count and markers. Blocking (AppKit
/// call); run it off the async runtime.
#[cfg(target_os = "macos")]
pub fn pasteboard_state() -> PasteboardState {
    use objc2_app_kit::NSPasteboard;

    objc2::rc::autoreleasepool(|_| {
        let pasteboard = NSPasteboard::generalPasteboard();
        let change_count = Some(pasteboard.changeCount() as i64);
        // `None` = the pasteboard could not be read: nothing to send anyway
        // (the text read fails the same way), so not concealed.
        let concealed = pasteboard
            .types()
            .is_some_and(|types| types.iter().any(|t| is_concealed_type(&t.to_string())));
        PasteboardState {
            change_count,
            concealed,
        }
    })
}

/// Other OSes: no check yet (see the module docs).
#[cfg(not(target_os = "macos"))]
pub fn pasteboard_state() -> PasteboardState {
    PasteboardState {
        change_count: None,
        concealed: false,
    }
}

/// The general pasteboard's change count alone (cheap; the watcher skips
/// its read while it stays the same). Blocking.
#[cfg(target_os = "macos")]
pub fn change_count() -> Option<i64> {
    use objc2_app_kit::NSPasteboard;

    objc2::rc::autoreleasepool(|_| Some(NSPasteboard::generalPasteboard().changeCount() as i64))
}

#[cfg(not(target_os = "macos"))]
pub fn change_count() -> Option<i64> {
    None
}

/// Read with `get` between two `probe`s. Concealed if either probe saw a
/// marker. If the change count moved during the read, the text may not
/// match the markers: try once more, then fail (the watcher tries again at
/// its next poll; a manual push or pull reports it).
pub fn checked_read<T>(
    mut probe: impl FnMut() -> PasteboardState,
    mut get: impl FnMut() -> Result<T>,
) -> Result<(T, bool)> {
    for _ in 0..2 {
        let before = probe();
        let value = get()?;
        let after = probe();
        if before.change_count == after.change_count {
            return Ok((value, before.concealed || after.concealed));
        }
    }
    Err(NestError::Clipboard(
        "the clipboard changed while it was being read; try again".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_match_exactly() {
        assert!(is_concealed_type("org.nspasteboard.ConcealedType"));
        assert!(is_concealed_type("org.nspasteboard.TransientType"));
        assert!(!is_concealed_type("org.nspasteboard.AutoGeneratedType"));
        assert!(!is_concealed_type("public.utf8-plain-text"));
        assert!(!is_concealed_type("org.nspasteboard.concealedtype"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn other_os_reports_not_concealed() {
        let s = pasteboard_state();
        assert!(!s.concealed && s.change_count.is_none());
        assert_eq!(change_count(), None);
        const { assert!(!SUPPORTED) };
    }

    fn probes(states: Vec<PasteboardState>) -> impl FnMut() -> PasteboardState {
        let mut it = states.into_iter();
        move || it.next().expect("probed too often")
    }

    fn st(count: i64, concealed: bool) -> PasteboardState {
        PasteboardState {
            change_count: Some(count),
            concealed,
        }
    }

    #[test]
    fn checked_read_keeps_a_stable_read_and_either_marker() {
        let (v, c) = checked_read(probes(vec![st(1, false), st(1, false)]), || Ok(7)).unwrap();
        assert_eq!((v, c), (7, false));
        let (_, c) = checked_read(probes(vec![st(1, false), st(1, true)]), || Ok(())).unwrap();
        assert!(c);
        let (_, c) = checked_read(probes(vec![st(1, true), st(1, false)]), || Ok(())).unwrap();
        assert!(c);
        // No change count (other OSes): one read.
        let none = PasteboardState {
            change_count: None,
            concealed: false,
        };
        assert!(checked_read(probes(vec![none, none]), || Ok(())).is_ok());
    }

    #[test]
    fn checked_read_retries_once_then_gives_up() {
        // A password copied during the first read: its markers are seen on
        // the retry, which is stable.
        let mut reads = 0;
        let (v, c) = checked_read(
            probes(vec![st(1, false), st(2, true), st(2, true), st(2, true)]),
            || {
                reads += 1;
                Ok(reads)
            },
        )
        .unwrap();
        assert_eq!((v, c), (2, true));
        // Changing during both reads: no text comes back.
        let e = checked_read(
            probes(vec![st(1, false), st(2, false), st(3, false), st(4, false)]),
            || Ok("x"),
        )
        .unwrap_err();
        assert!(e.to_string().contains("changed while"), "{e}");
        // A failing read is returned as is.
        let e = checked_read(probes(vec![st(1, false)]), || -> Result<()> {
            Err(NestError::Clipboard("closed".into()))
        })
        .unwrap_err();
        assert!(e.to_string().contains("closed"));
    }

    /// Writes to the real pasteboard: run by hand on a Mac with
    /// `cargo test -p nest-core concealed -- --ignored`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "needs the real pasteboard (overwrites what you copied)"]
    fn real_pasteboard_concealed_marker_is_seen() {
        use objc2_app_kit::NSPasteboard;
        use objc2_foundation::NSString;

        let pb = NSPasteboard::generalPasteboard();
        let plain = NSString::from_str("public.utf8-plain-text");
        pb.clearContents();
        assert!(pb.setString_forType(&NSString::from_str("not a real password"), &plain));
        let plain_state = pasteboard_state();
        assert!(!plain_state.concealed);
        assert_eq!(change_count(), plain_state.change_count);
        for marker in CONCEALED_TYPES {
            pb.clearContents();
            assert!(pb.setString_forType(&NSString::from_str("not a real password"), &plain));
            assert!(pb.setString_forType(&NSString::from_str(""), &NSString::from_str(marker)));
            let s = pasteboard_state();
            assert!(s.concealed, "{marker}");
            assert_ne!(s.change_count, plain_state.change_count);
        }
        pb.clearContents();
    }
}
