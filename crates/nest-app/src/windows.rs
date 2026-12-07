//! Webview windows, created on demand and destroyed on close: Setup and Join
//! (S-M6), Invite (S-M7), Approvals (S-M8), All devices. Each loads a
//! local page from `ui/`; never a remote URL.
//!
//! S-M5: the menu's rows for these already exist and call [`open`]; it does
//! nothing until the slices that own each window fill it in.

use nest_ui::view::OpenKind;
use tauri::{AppHandle, Runtime};

/// Open the window (or run the setup step) for `kind`. Stub (S-M5).
pub fn open<R: Runtime>(app: &AppHandle<R>, kind: OpenKind) {
    let _ = (app, kind);
}
