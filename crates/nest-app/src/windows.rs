//! Webview windows, created on demand and destroyed on close: Setup
//! (S-M6), Approvals (S-M8), the main window (M-R2: "Open Nestwork…"; on
//! macOS and, since X-WA4, Windows). "Add a device…" and "Join a network…"
//! open the main window on its Add a device page, which holds the invite
//! and join flows (M-R4; they replaced the Invite and Join windows). Each
//! loads a local page from `ui/`; never a remote URL.
//!
//! S-M5: the menu's rows for these already exist and call [`open`]; each
//! window's slice fills in its arm.

use nest_ui::view::OpenKind;
use nest_ui::view::main_window::Page;
use tauri::{AppHandle, Runtime};

use crate::commands;

/// Open the window (or run the setup step) for `kind`.
pub fn open<R: Runtime>(app: &AppHandle<R>, kind: OpenKind) {
    match kind {
        OpenKind::Main => commands::main_window::open_window(app, Page::Devices),
        OpenKind::Files => commands::main_window::open_window(app, Page::Files),
        OpenKind::AddDevice | OpenKind::JoinNetwork => {
            commands::main_window::open_window(app, Page::AddDevice)
        }
        OpenKind::Approvals => commands::approvals::open_window(app),
        OpenKind::SetupRayfish
        | OpenKind::StartRayfish
        | OpenKind::UpdateRayfish
        | OpenKind::OpenRayfishApp
        | OpenKind::RestartEngine => commands::setup::open(app, kind),
    }
}
