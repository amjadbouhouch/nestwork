//! System clipboard via arboard, called in `spawn_blocking`. Slice S8.
//!
//! One `arboard::Clipboard` is opened on first use and kept: on Linux (X11)
//! the process that set the clipboard must stay alive and keep serving it,
//! and the engine is that long-lived process. arboard is built without its
//! default features, so on Linux it speaks X11 only (Wayland sessions work
//! through XWayland).
//!
//! Writes use arboard 3.7.0's "exclude from history" option:
//! - macOS (`SetExtApple::exclude_from_history`): adds the pasteboard type
//!   `org.nspasteboard.ConcealedType` (an empty string) next to the text;
//! - Linux (`SetExtLinux::exclude_from_history`): adds the MIME type
//!   `x-kde-passwordManagerHint` (value `secret`) on X11 and Wayland;
//! - Windows (`SetExtWindows`, X-W4): `exclude_from_history`,
//!   `exclude_from_cloud` and `exclude_from_monitoring` put the formats
//!   `CanIncludeInClipboardHistory` (0), `CanUploadToCloudClipboard` (0)
//!   and `ExcludeClipboardContentFromMonitorProcessing` next to the text
//!   (arboard-3.7.0/src/platform/windows.rs:798-843): what we write is
//!   neither kept in clipboard history (Win+V), nor synced to other
//!   devices, nor read by clipboard monitors.
//!
//! Every write goes through here: on Windows today that is received clip
//! text (the app's invite-code Copy is macOS-only until the Windows app).
//! On macOS and Windows our own writes read back as concealed and are never
//! forwarded again from here.

use std::sync::Mutex;

use super::{Clipboard, Content, Snapshot, concealed};
use crate::error::{NestError, Result};

/// The system clipboard.
#[derive(Default)]
pub struct ArboardClipboard {
    inner: Mutex<Option<arboard::Clipboard>>,
}

impl std::fmt::Debug for ArboardClipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ArboardClipboard")
    }
}

impl ArboardClipboard {
    pub fn new() -> Self {
        Self::default()
    }

    fn with<T>(&self, f: impl FnOnce(&mut arboard::Clipboard) -> Result<T>) -> Result<T> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(arboard::Clipboard::new().map_err(|e| unavailable(&e))?);
        }
        let cb = g.as_mut().expect("opened above");
        f(cb)
    }
}

/// arboard error → our error. Only the error kind is kept: arboard's
/// messages come from the OS and are not ours to vouch for.
fn unavailable(e: &arboard::Error) -> NestError {
    let why = match e {
        arboard::Error::ClipboardNotSupported => "not supported in this session",
        arboard::Error::ClipboardOccupied => "busy (held by another program); try again",
        arboard::Error::ConversionFailure => "its text could not be converted",
        _ => "cannot be opened (is there a desktop session?)",
    };
    NestError::Clipboard(format!("the system clipboard is {why}"))
}

impl Clipboard for ArboardClipboard {
    fn read(&self) -> Result<Snapshot> {
        // Markers checked before and after the text, with the change count
        // pinning all three to one copy (`concealed::checked_read`).
        let (content, concealed) = concealed::checked_read(concealed::pasteboard_state, || {
            self.with(|cb| match cb.get_text() {
                Ok(t) => Ok(Content::Text(t)),
                Err(arboard::Error::ContentNotAvailable) => Ok(Content::NoText),
                Err(e) => Err(unavailable(&e)),
            })
        })?;
        Ok(Snapshot { content, concealed })
    }

    fn write(&self, text: &str) -> Result<()> {
        self.with(|cb| {
            let set = cb.set();
            #[cfg(target_os = "macos")]
            let set = {
                use arboard::SetExtApple;
                set.exclude_from_history()
            };
            #[cfg(all(unix, not(target_os = "macos")))]
            let set = {
                use arboard::SetExtLinux;
                set.exclude_from_history()
            };
            #[cfg(windows)]
            let set = {
                use arboard::SetExtWindows;
                set.exclude_from_history()
                    .exclude_from_cloud()
                    .exclude_from_monitoring()
            };
            set.text(text).map_err(|e| unavailable(&e))
        })
    }

    fn name(&self) -> &'static str {
        "system"
    }

    fn detects_concealed(&self) -> bool {
        concealed::SUPPORTED
    }

    fn change_marker(&self) -> Option<i64> {
        concealed::change_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs the real clipboard (overwrites what you copied)"]
    fn real_clipboard_round_trip() {
        let cb = ArboardClipboard::new();
        cb.write("nestwork clipboard test").unwrap();
        let snap = cb.read().unwrap();
        assert_eq!(snap.text(), Some("nestwork clipboard test"));
        // Our own writes carry the exclude-from-history marker (macOS:
        // ConcealedType; Windows: the clipboard-exclusion formats).
        assert_eq!(snap.concealed, cfg!(any(target_os = "macos", windows)));
    }

    /// What we write on Windows (received clip text) stays out of clipboard
    /// history, cloud sync and monitors: all three exclusion formats are on
    /// the clipboard.
    #[cfg(windows)]
    #[test]
    #[ignore = "real clipboard"]
    fn windows_write_excludes_history_cloud_and_monitoring() {
        use clipboard_win::raw;

        ArboardClipboard::new()
            .write("nestwork clipboard write test")
            .unwrap();
        for format in [
            "CanIncludeInClipboardHistory",
            "CanUploadToCloudClipboard",
            "ExcludeClipboardContentFromMonitorProcessing",
        ] {
            let id = raw::register_format(format).unwrap();
            assert!(raw::is_format_avail(id.get()), "{format}");
        }
        assert!(concealed::pasteboard_state().concealed);
    }

    #[test]
    fn errors_keep_only_the_kind() {
        let e = unavailable(&arboard::Error::Unknown {
            description: "secret os text".into(),
        });
        assert!(!e.to_string().contains("secret"), "{e}");
    }
}
