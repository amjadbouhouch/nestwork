//! Webview windows, created on demand and destroyed on close: Setup and Join
//! (S-M6), Invite (S-M7), Approvals (S-M8), All devices. Each loads a
//! local page from `ui/`; never a remote URL.
//!
//! S-M5: the menu's rows for these already exist and call [`open`]; each
//! window's slice fills in its arm.

use nest_ui::view::OpenKind;
use tauri::{AppHandle, Runtime};

use crate::commands;

/// Open the window (or run the setup step) for `kind`.
pub fn open<R: Runtime>(app: &AppHandle<R>, kind: OpenKind) {
    match kind {
        OpenKind::AddDevice => crate::commands::invite::open_window(app),
        OpenKind::SetupRayfish
        | OpenKind::StartRayfish
        | OpenKind::UpdateRayfish
        | OpenKind::JoinNetwork
        | OpenKind::OpenRayfishApp
        | OpenKind::RestartEngine => commands::setup::open(app, kind),
        // Not built yet (S-M8).
        OpenKind::Approvals => {}
    }
}
