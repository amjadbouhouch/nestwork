//! Webview windows, created on demand and destroyed on close: Setup and Join
//! (S-M6), Invite (S-M7), Approvals (S-M8), All devices. Each loads a
//! local page from `ui/`; never a remote URL.
//!
//! S-M5: the menu's rows for these already exist and call [`open`]; it does
//! nothing until the slices that own each window fill it in.

use nest_ui::view::OpenKind;
use tauri::{AppHandle, Runtime};

use crate::commands;

/// Open the window (or run the setup step) for `kind`. Kinds without a
/// window yet do nothing.
pub fn open<R: Runtime>(app: &AppHandle<R>, kind: OpenKind) {
    match kind {
        OpenKind::Approvals => commands::approvals::open_window(app),
        // Not built yet (S-M6, S-M7, later slices).
        OpenKind::AddDevice
        | OpenKind::JoinNetwork
        | OpenKind::SetupRayfish
        | OpenKind::StartRayfish
        | OpenKind::UpdateRayfish
        | OpenKind::OpenRayfishApp
        | OpenKind::RestartEngine => {}
    }
}
