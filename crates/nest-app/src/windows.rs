//! Webview windows, created on demand and destroyed on close: Setup and Join
//! (S-M6), Invite (S-M7), Approvals (S-M8), the main window (M-R2: "Open
//! Nestwork…"; "Add a device…" opens it on its Add page; on macOS and, since
//! X-WA4, Windows). Each loads a local page from `ui/`; never a remote URL.
//!
//! S-M5: the menu's rows for these already exist and call [`open`]; each
//! window's slice fills in its arm.

use nest_ui::view::main_window::Page;
use nest_ui::view::{OpenKind, Platform};
use tauri::{AppHandle, Runtime};

use crate::commands;

/// Open the window (or run the setup step) for `kind`.
pub fn open<R: Runtime>(app: &AppHandle<R>, kind: OpenKind) {
    match kind {
        OpenKind::Main => commands::main_window::open_window(app, Page::Devices),
        OpenKind::Files => commands::main_window::open_window(app, Page::Files),
        OpenKind::AddDevice if Platform::current().has_main_window() => {
            commands::main_window::open_window(app, Page::AddDevice)
        }
        OpenKind::AddDevice => commands::invite::open_window(app),
        OpenKind::Approvals => commands::approvals::open_window(app),
        OpenKind::SetupRayfish
        | OpenKind::StartRayfish
        | OpenKind::UpdateRayfish
        | OpenKind::JoinNetwork
        | OpenKind::OpenRayfishApp
        | OpenKind::RestartEngine => commands::setup::open(app, kind),
    }
}
