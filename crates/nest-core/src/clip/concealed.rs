//! Password-manager copy detection (macOS `org.nspasteboard.ConcealedType`,
//! Windows clipboard-exclusion formats). Slices S8, X-W4. High review.
//!
//! The only file allowed to add `#![allow(unsafe_code)]` (checked by scripts/check.sh).
//! It does not need to: with objc2-app-kit 0.3.2 and objc2 0.6.5,
//! `NSPasteboard::generalPasteboard`, `NSPasteboard::types`,
//! `NSPasteboard::changeCount`, `NSArray::iter`, `NSString`'s `Display` and
//! `objc2::rc::autoreleasepool` are all safe functions, and on Windows
//! clipboard-win 5.5.0's `raw::register_format`, `raw::is_format_avail` and
//! `raw::seq_num` are too (clipboard-win-5.5.0/src/raw.rs:180,260,1248), so
//! this file has no `unsafe` block at all.
//!
//! Convention (<http://nspasteboard.org>): password managers (1Password,
//! Bitwarden, KeePassXC, …) add the pasteboard type
//! `org.nspasteboard.ConcealedType` (a secret) or
//! `org.nspasteboard.TransientType` (not meant to persist) next to the text.
//! A copy with either marker is never sent to another machine.
//!
//! Windows: password managers put one of [`WINDOWS_CONCEALED_FORMATS`] on
//! the clipboard next to the text (Microsoft's "Cloud Clipboard and
//! Clipboard History Formats", and the older `Clipboard Viewer Ignore`
//! that clipboard tools such as Ditto honour). The check is that such a
//! format is present ([`concealed_by_formats`]); a copy that puts
//! `CanIncludeInClipboardHistory` with the value 1 ("may be kept") is
//! skipped too: rare, and skipping errs on the side of not sending. The
//! change count is the clipboard sequence number.
//!
//! Linux: [`pasteboard_state`] reports "not concealed" and no change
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
//! on macOS marks it `ConcealedType` too (on Windows, the exclusion formats),
//! so a received text is never forwarded again from here (by design).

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

/// Windows clipboard formats that mark a copy as not to be shared.
pub const WINDOWS_CONCEALED_FORMATS: [&str; 3] = [
    "ExcludeClipboardContentFromMonitorProcessing",
    "CanIncludeInClipboardHistory",
    "Clipboard Viewer Ignore",
];

/// Whether a copy is concealed, from which [`WINDOWS_CONCEALED_FORMATS`]
/// `present` says are on the clipboard. `present` returns `None` when a
/// format cannot be looked up (not registered with the system): that copy
/// counts as concealed, so a failed check never sends a password.
pub fn concealed_by_formats(present: impl Fn(&str) -> Option<bool>) -> bool {
    WINDOWS_CONCEALED_FORMATS
        .iter()
        .any(|format| present(format).unwrap_or(true))
}

/// Whether this OS can tell concealed copies apart (shown by `clip status`).
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", windows));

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

/// The clipboard's sequence number and markers ([`concealed_by_formats`]).
/// Needs no open clipboard (`IsClipboardFormatAvailable`); the sequence
/// number pins the markers to the text read between two probes
/// ([`checked_read`]). Blocking (system calls); run it off the async runtime.
#[cfg(windows)]
pub fn pasteboard_state() -> PasteboardState {
    use clipboard_win::raw;

    windows_state(raw::seq_num().map(|n| n.get()), |name| {
        raw::register_format(name).map(|id| raw::is_format_avail(id.get()))
    })
}

/// One look at the Windows clipboard from its sequence number (`None`:
/// `GetClipboardSequenceNumber` gave 0, no access) and the markers
/// `present` reports ([`concealed_by_formats`]). Without a sequence number
/// a copy made during the read cannot be noticed ([`checked_read`]), so the
/// copy counts as concealed: fail closed.
pub fn windows_state(seq: Option<u32>, present: impl Fn(&str) -> Option<bool>) -> PasteboardState {
    PasteboardState {
        change_count: seq.map(i64::from),
        concealed: seq.is_none() || concealed_by_formats(present),
    }
}

/// Linux: no check yet (see the module docs).
#[cfg(not(any(target_os = "macos", windows)))]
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

/// The clipboard sequence number (`GetClipboardSequenceNumber`); `None`
/// without clipboard access. Blocking.
#[cfg(windows)]
pub fn change_count() -> Option<i64> {
    clipboard_win::raw::seq_num().map(|n| i64::from(n.get()))
}

#[cfg(not(any(target_os = "macos", windows)))]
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

    #[test]
    fn windows_format_present_means_skip() {
        // Nothing marked: shared.
        assert!(!concealed_by_formats(|_| Some(false)));
        // Any one marker: skipped.
        for marker in WINDOWS_CONCEALED_FORMATS {
            assert!(concealed_by_formats(|f| Some(f == marker)), "{marker}");
        }
        // A format that cannot be looked up: skipped (fail closed).
        assert!(concealed_by_formats(|f| (f
            != WINDOWS_CONCEALED_FORMATS[1])
            .then_some(false)));
        // Unrelated formats do not count.
        assert!(!concealed_by_formats(|f| Some(
            f == "CanUploadToCloudClipboard"
        )));
        // The names are exact (RegisterClipboardFormat is case-insensitive,
        // but a renamed constant here would silently stop matching).
        assert_eq!(
            WINDOWS_CONCEALED_FORMATS,
            [
                "ExcludeClipboardContentFromMonitorProcessing",
                "CanIncludeInClipboardHistory",
                "Clipboard Viewer Ignore"
            ]
        );
    }

    #[test]
    fn windows_without_a_sequence_number_is_concealed() {
        let plain = windows_state(Some(7), |_| Some(false));
        assert_eq!(plain.change_count, Some(7));
        assert!(!plain.concealed);
        // No sequence number: a mid-read copy could not be seen; skip.
        let blind = windows_state(None, |_| Some(false));
        assert_eq!(blind.change_count, None);
        assert!(blind.concealed);
        assert!(windows_state(Some(7), |f| Some(f == WINDOWS_CONCEALED_FORMATS[0])).concealed);
    }

    #[cfg(not(any(target_os = "macos", windows)))]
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

    /// Writes to the real clipboard: run by hand on Windows with
    /// `cargo test -p nest-core concealed -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore = "real clipboard"]
    fn real_clipboard_exclusion_formats_are_seen() {
        use arboard::SetExtWindows;

        let mut cb = arboard::Clipboard::new().unwrap();
        cb.set_text("not a real password").unwrap();
        let plain = pasteboard_state();
        assert!(!plain.concealed);
        assert!(plain.change_count.is_some());
        assert_eq!(change_count(), plain.change_count);
        cb.set()
            .exclude_from_monitoring()
            .text("not a real password")
            .unwrap();
        let s = pasteboard_state();
        assert!(s.concealed);
        assert_ne!(s.change_count, plain.change_count);
        cb.set()
            .exclude_from_history()
            .text("not a real password")
            .unwrap();
        assert!(pasteboard_state().concealed);
        // Only "not to the cloud": not one of the markers.
        cb.set()
            .exclude_from_cloud()
            .text("not a real password")
            .unwrap();
        assert!(!pasteboard_state().concealed);
        cb.clear().unwrap();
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
