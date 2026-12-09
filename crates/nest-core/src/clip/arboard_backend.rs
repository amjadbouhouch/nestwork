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

use std::ffi::OsStr;
use std::sync::Mutex;

use super::{Clipboard, Content, Snapshot, concealed};
use crate::error::{NestError, Result};
use crate::link::rpc::ClipFault;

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

    /// Run `f` on the clipboard, opening it first if needed. Errors stay
    /// arboard's, so the caller decides what to log and what to say.
    fn with<T>(
        &self,
        f: impl FnOnce(&mut arboard::Clipboard) -> std::result::Result<T, arboard::Error>,
    ) -> std::result::Result<T, arboard::Error> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(arboard::Clipboard::new()?);
        }
        let cb = g.as_mut().expect("opened above");
        f(cb)
    }
}

/// No graphical session to reach (NW-64): neither `DISPLAY` nor
/// `WAYLAND_DISPLAY` holds a non-empty value. Pure, so every OS tests it.
pub fn no_graphical_session(display: Option<&OsStr>, wayland: Option<&OsStr>) -> bool {
    let unset = |v: Option<&OsStr>| v.is_none_or(OsStr::is_empty);
    unset(display) && unset(wayland)
}

/// [`no_graphical_session`] for this process. Only Unix other than macOS
/// reaches its clipboard through `DISPLAY` / `WAYLAND_DISPLAY`; elsewhere
/// always `false`.
fn session_missing_here() -> bool {
    cfg!(all(unix, not(target_os = "macos")))
        && no_graphical_session(
            std::env::var_os("DISPLAY").as_deref(),
            std::env::var_os("WAYLAND_DISPLAY").as_deref(),
        )
}

/// What kind of failure an arboard error is. `session_missing`:
/// [`session_missing_here`], passed in so tests choose it.
fn fault_of(e: &arboard::Error, session_missing: bool) -> ClipFault {
    match e {
        arboard::Error::ClipboardOccupied => ClipFault::Busy,
        _ if session_missing => ClipFault::NoGraphicalSession,
        _ => ClipFault::Other,
    }
}

/// arboard error → our error. Only the error kind is kept: arboard's
/// messages come from the OS and are not ours to vouch for (they go to the
/// log only, [`Clipboard::write`]).
fn unavailable(e: &arboard::Error, session_missing: bool) -> NestError {
    let fault = fault_of(e, session_missing);
    let why = match (fault, e) {
        (ClipFault::Busy, _) => "is busy (held by another program); try again",
        (ClipFault::NoGraphicalSession, _) => {
            "cannot be used: this engine has no graphical session \
             (DISPLAY and WAYLAND_DISPLAY are both unset or empty)"
        }
        (_, arboard::Error::ClipboardNotSupported) => "is not supported in this session",
        (_, arboard::Error::ConversionFailure) => "could not convert its text",
        _ => "cannot be opened (is there a desktop session?)",
    };
    NestError::ClipboardFault {
        fault,
        message: format!("the system clipboard {why}"),
    }
}

impl Clipboard for ArboardClipboard {
    fn read(&self) -> Result<Snapshot> {
        // Markers checked before and after the text, with the change count
        // pinning all three to one copy (`concealed::checked_read`).
        let (content, concealed) = concealed::checked_read(concealed::pasteboard_state, || {
            self.with(|cb| match cb.get_text() {
                Ok(t) => Ok(Content::Text(t)),
                Err(arboard::Error::ContentNotAvailable) => Ok(Content::NoText),
                Err(e) => Err(e),
            })
            .map_err(|e| unavailable(&e, session_missing_here()))
        })?;
        Ok(Snapshot { content, concealed })
    }

    /// A failed write is logged here with arboard's own error text (it
    /// names the OS failure, never the text being written): writes are
    /// rare (received or pulled text), so the line cannot flood the log,
    /// unlike a read failure on every watcher poll (NW-63).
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
            set.text(text)
        })
        .map_err(|e| {
            let session_missing = session_missing_here();
            let fault = fault_of(&e, session_missing);
            let detail = crate::approvals::clean(&e.to_string(), 300);
            tracing::warn!(?fault, backend_error = %detail, "system clipboard: write failed");
            unavailable(&e, session_missing)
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
        for missing in [false, true] {
            let e = unavailable(
                &arboard::Error::Unknown {
                    description: "secret os text".into(),
                },
                missing,
            );
            assert!(!e.to_string().contains("secret"), "{e}");
        }
    }

    #[test]
    fn no_graphical_session_needs_both_unset_or_empty() {
        let v = |s: &'static str| Some(OsStr::new(s));
        assert!(no_graphical_session(None, None));
        assert!(no_graphical_session(v(""), None));
        assert!(no_graphical_session(None, v("")));
        assert!(no_graphical_session(v(""), v("")));
        assert!(!no_graphical_session(v(":0"), None));
        assert!(!no_graphical_session(None, v("wayland-0")));
        assert!(!no_graphical_session(v(":1"), v("wayland-0")));
    }

    #[test]
    fn faults_follow_the_error_kind_and_the_session() {
        let unknown = || arboard::Error::Unknown {
            description: "x".into(),
        };
        // Busy is busy, session or not.
        for missing in [false, true] {
            assert_eq!(
                fault_of(&arboard::Error::ClipboardOccupied, missing),
                ClipFault::Busy
            );
        }
        // Without a session every other failure is that.
        for e in [
            unknown(),
            arboard::Error::ClipboardNotSupported,
            arboard::Error::ConversionFailure,
        ] {
            assert_eq!(fault_of(&e, true), ClipFault::NoGraphicalSession);
            assert_eq!(fault_of(&e, false), ClipFault::Other);
        }
        let e = unavailable(&unknown(), true);
        assert_eq!(e.clip_fault(), ClipFault::NoGraphicalSession);
        assert_eq!(
            e.to_string(),
            "clipboard: the system clipboard cannot be used: this engine has no graphical \
             session (DISPLAY and WAYLAND_DISPLAY are both unset or empty)"
        );
        let e = unavailable(&unknown(), false);
        assert_eq!(e.clip_fault(), ClipFault::Other);
        assert!(e.to_string().contains("cannot be opened"), "{e}");
    }

    /// Only Unix other than macOS looks at DISPLAY / WAYLAND_DISPLAY.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn session_check_is_linux_only() {
        assert!(!session_missing_here());
    }
}
